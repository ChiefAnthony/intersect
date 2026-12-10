use std::io::{BufRead, BufReader, Write};
use std::process::{Command as Process, Stdio};

use intersect_domain::{Command, ConfidencePct, SemanticSurface, SubskillId, UserSubmission};
use intersect_memory::VaultStore;
use serde_json::{Value, json};
use tempfile::TempDir;

mod common;
use common::{BIN, JsonSession, next_command};

#[test]
fn cli_daemon_mcp_subprocess_handles_handshake_capture_and_misconception() {
    let tmp = TempDir::new().unwrap();
    let mut child = Process::new(BIN)
        .args([
            "--vault",
            tmp.path().to_str().unwrap(),
            "--mock",
            "--embedded",
            "daemon",
            "--mcp",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    fn rpc(
        stdin: &mut std::process::ChildStdin,
        stdout: &mut BufReader<std::process::ChildStdout>,
        msg: Value,
    ) -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "intersect daemon --mcp closed stdout early");
        serde_json::from_str(line.trim()).unwrap()
    }

    let init = rpc(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "intersect-daemon");

    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdin.flush().unwrap();

    let cap = rpc(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "queue_study_item",
                "arguments": {
                    "concept": "Rust Pin invariants",
                    "source": "src/future.rs:88"
                }
            }
        }),
    );
    assert_eq!(cap["result"]["isError"], json!(false));

    let misc = rpc(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "log_misconception",
                "arguments": {
                    "subskill_id": "rust-pin-basics",
                    "proposition": "Pin prevents all mutation of the target value",
                    "reasoning_pattern": "Equated pinning with immutability"
                }
            }
        }),
    );
    assert_eq!(misc["result"]["isError"], json!(false));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "mcp daemon exited with {status}");

    // Verify durable Markdown files were written to the vault.
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let captures = vault.list_captures().unwrap();
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].concept, "Rust Pin invariants");
    assert_eq!(captures[0].source.as_ref().unwrap().line, Some(88));

    let beliefs = vault.load_beliefs().unwrap();
    assert_eq!(beliefs.len(), 1);
    assert_eq!(
        beliefs[0].subskills,
        vec![SubskillId::new("rust-pin-basics").unwrap()]
    );
    assert_eq!(
        beliefs[0].proposition,
        "Pin prevents all mutation of the target value"
    );
}

#[test]
fn cli_json_mode_runs_failing_then_passing_sandbox_exercise() {
    let tmp = TempDir::new().unwrap();
    let mut session = JsonSession::spawn(tmp.path(), &["start", "SQL Quorums"]);
    let mut frame = session.first.clone();

    let mut reached_sandbox = false;
    for _ in 0..25 {
        if matches!(
            frame.view.surface,
            SemanticSurface::SandboxExerciseSurface { .. }
        ) {
            reached_sandbox = true;
            break;
        }
        let cmd = next_command(&frame.view);
        frame = session.send(&cmd);
    }
    assert!(
        reached_sandbox,
        "never reached SandboxExerciseSurface in CLI JSON session, last={:?}",
        frame.view.surface
    );

    // 1. Failing Run Tests (submit_final: false).
    let fail_frame = session.send(&Command::SubmitAnswer {
        submission: UserSubmission::SandboxExercise {
            submitted_artifact: "SELECT 0;".into(),
            submit_final: false,
            confidence_pct: ConfidencePct::new(65).unwrap(),
        },
    });
    match &fail_frame.view.surface {
        SemanticSurface::SandboxExerciseSurface {
            last_runner_output: Some(out),
            ..
        } => {
            assert!(out.contains("FAIL:"), "expected FAIL output, got: {out}");
        }
        other => panic!("expected SandboxExerciseSurface with failure, got: {other:?}"),
    }

    // 2. Passing Submit Final (submit_final: true).
    let next_frame = session.send(&Command::SubmitAnswer {
        submission: UserSubmission::SandboxExercise {
            submitted_artifact: "SELECT COUNT(*) FROM votes WHERE granted = 1;".into(),
            submit_final: true,
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    });
    assert!(
        !matches!(
            next_frame.view.surface,
            SemanticSurface::SandboxExerciseSurface { .. }
        ),
        "expected tutor follow-up after final sandbox submission"
    );

    session.finish();
}
