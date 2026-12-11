use std::sync::Arc;
use std::time::Duration;

use intersect_agents::MockLlmProvider;
use intersect_daemon::{Daemon, DaemonHandleMcpBackend, DaemonOptions, SessionEvent, serve_mcp_io};
use intersect_domain::{
    Command, ConfidencePct, MasteryLevel, SandboxExerciseArtifact, SandboxLanguage,
    SemanticSurface, TestSpec, UserSubmission,
};
use intersect_protocol::{DispatchCommandParams, StartTrackParams};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

async fn send_mcp(
    writer: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    reader: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    frame: Value,
) -> Value {
    let encoded = serde_json::to_string(&frame).unwrap();
    writer.write_all(encoded.as_bytes()).await.unwrap();
    writer.write_all(b"\n").await.unwrap();
    writer.flush().await.unwrap();
    let mut line = String::new();
    let n = reader.read_line(&mut line).await.unwrap();
    assert!(n > 0, "MCP server closed unexpectedly");
    serde_json::from_str(line.trim()).unwrap()
}

fn tool_payload(resp: &Value) -> Value {
    assert_eq!(
        resp["result"]["isError"],
        json!(false),
        "tool error: {resp}"
    );
    let text = resp["result"]["content"][0]["text"].as_str().unwrap();
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn mcp_tools_drive_frontier_captures_misconceptions_and_live_open_surface() {
    let dir = tempfile::tempdir().unwrap();
    let mut opts = DaemonOptions::new(dir.path(), Arc::new(MockLlmProvider::new()));
    opts.start_watcher = false;
    let daemon = Daemon::start(opts).await.unwrap();
    let handle = daemon.handle();

    // Start an MCP server over a duplex stream backed by the same daemon handle.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (srv_r, srv_w) = tokio::io::split(server_io);
    let (cli_r, mut cli_w) = tokio::io::split(client_io);
    let mut cli_reader = BufReader::new(cli_r);

    let mcp_handle = handle.clone();
    let mcp_task = tokio::spawn(async move {
        let mut backend = DaemonHandleMcpBackend::new(mcp_handle);
        serve_mcp_io(srv_r, srv_w, &mut backend).await
    });

    // 1. Handshake + notifications/initialized + tools/list.
    let init = send_mcp(
        &mut cli_w,
        &mut cli_reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "intersect-daemon");

    // Notification carries no id and must produce no response.
    cli_w
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    cli_w.flush().await.unwrap();

    let listed = send_mcp(
        &mut cli_w,
        &mut cli_reader,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let tool_names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        tool_names,
        vec![
            "get_knowledge_frontier",
            "log_misconception",
            "queue_study_item",
            "open_surface"
        ]
    );

    // 2. open_surface with zero open sessions returns an MCP tool error cleanly.
    let no_session = send_mcp(
        &mut cli_w,
        &mut cli_reader,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "open_surface",
                "arguments": {
                    "surface": {
                        "type": "prompt_and_reason_surface",
                        "prompt_markdown": "Test?",
                        "hint_locked": false
                    }
                }
            }
        }),
    )
    .await;
    assert_eq!(no_session["result"]["isError"], json!(true));

    // 3. queue_study_item writes a pending capture visible via daemon list_captures.
    let queued = send_mcp(
        &mut cli_w,
        &mut cli_reader,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "queue_study_item",
                "arguments": {
                    "concept": "Raft figure 8 commit rule",
                    "source": "src/raft.rs:142"
                }
            }
        }),
    )
    .await;
    let queued_payload = tool_payload(&queued);
    assert_eq!(
        queued_payload["capture"]["concept"],
        "Raft figure 8 commit rule"
    );
    assert_eq!(queued_payload["capture"]["source"]["path"], "src/raft.rs");
    assert_eq!(queued_payload["capture"]["source"]["line"], 142);
    assert_eq!(handle.list_captures().unwrap().captures.len(), 1);

    // 4. Start a real study session via the daemon connection and wait for it to settle.
    let conn = handle.connect();
    let started = conn
        .start_track(StartTrackParams {
            topic: Some("SQL Joins".into()),
            capture_id: None,
            target_level: Some(MasteryLevel::INDEPENDENT),
            ambiguous: false,
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    let mut sub = handle.subscribe(&started.session_id).unwrap();

    // Wait until curriculum mapping + first diagnostic turn settle.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !handle.inspect(&started.session_id).unwrap().busy {
                break;
            }
            let _ = sub.receiver.recv().await;
        }
    })
    .await
    .unwrap();

    // 5. log_misconception persists to vault/beliefs/ and is idempotent on repeat calls.
    let frontier0 = tool_payload(
        &send_mcp(
            &mut cli_w,
            &mut cli_reader,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "get_knowledge_frontier", "arguments": {} }
            }),
        )
        .await,
    );
    let first_sub = frontier0["topics"][0]["subskills"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let log1 = tool_payload(
        &send_mcp(
            &mut cli_w,
            &mut cli_reader,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "log_misconception",
                    "arguments": {
                        "subskill_id": first_sub,
                        "proposition": "LEFT JOIN drops unmatched rows from the left table",
                        "reasoning_pattern": "Confused LEFT JOIN with INNER JOIN"
                    }
                }
            }),
        )
        .await,
    );
    let log2 = tool_payload(
        &send_mcp(
            &mut cli_w,
            &mut cli_reader,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "log_misconception",
                    "arguments": {
                        "subskill_id": first_sub,
                        "proposition": "LEFT JOIN drops unmatched rows from the left table",
                        "reasoning_pattern": "Confused LEFT JOIN with INNER JOIN"
                    }
                }
            }),
        )
        .await,
    );
    assert_eq!(log1["belief"]["id"], log2["belief"]["id"]);

    // Frontier now reflects the active misconception on that subskill.
    let frontier1 = tool_payload(
        &send_mcp(
            &mut cli_w,
            &mut cli_reader,
            json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": { "name": "get_knowledge_frontier", "arguments": {} }
            }),
        )
        .await,
    );
    let misconceptions = frontier1["topics"][0]["subskills"][0]["active_misconceptions"]
        .as_array()
        .unwrap();
    assert!(
        misconceptions
            .iter()
            .any(|m| { m.as_str() == Some("LEFT JOIN drops unmatched rows from the left table") })
    );

    // 6. open_surface pushes a SandboxExerciseSurface with hidden test_code; attached client
    // receives live view_updated with zero hidden fields leaked, and real SQL execution works.
    let sandbox_surface = SemanticSurface::SandboxExerciseSurface {
        starter_artifact: "SELECT 0;".into(),
        language: "sql".into(),
        exercise_prompt: "Count all rows in `items`.".into(),
        test_specs: vec![TestSpec {
            name: "row_count".into(),
            description: "Returns total row count.".into(),
        }],
        last_runner_output: None,
    };
    let sandbox_artifact = SandboxExerciseArtifact {
        language: SandboxLanguage::Sql,
        starter_artifact: "SELECT 0;".into(),
        exercise_prompt: "Count all rows in `items`.".into(),
        test_specs: vec![TestSpec {
            name: "row_count".into(),
            description: "Returns total row count.".into(),
        }],
        test_code: r#"{"setup":"CREATE TABLE items(id INT); INSERT INTO items VALUES (1),(2),(3);","expected":[[3]]}"#.into(),
        reference_solution: "SELECT COUNT(*) FROM items;".into(),
    };

    let opened = tool_payload(
        &send_mcp(
            &mut cli_w,
            &mut cli_reader,
            json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "open_surface",
                    "arguments": {
                        "surface": sandbox_surface,
                        "sandbox_artifact": sandbox_artifact
                    }
                }
            }),
        )
        .await,
    );
    let opened_str = serde_json::to_string(&opened).unwrap();
    assert!(!opened_str.contains("CREATE TABLE items"));
    assert!(!opened_str.contains("reference_solution"));

    // Attached client receives the live broadcast.
    let broadcast_view = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(SessionEvent::View(v)) = sub.receiver.recv().await
                && matches!(
                    v.view.surface,
                    SemanticSurface::SandboxExerciseSurface { .. }
                )
            {
                return v;
            }
        }
    })
    .await
    .unwrap();
    let broadcast_json = serde_json::to_string(&broadcast_view).unwrap();
    assert!(!broadcast_json.contains("CREATE TABLE items"));
    assert!(!broadcast_json.contains("reference_solution"));

    // Drive a failing Run Tests then a passing Run Tests on the MCP-opened surface.
    conn.dispatch_command(DispatchCommandParams::Bare(Command::SubmitAnswer {
        submission: UserSubmission::SandboxExercise {
            submitted_artifact: "SELECT 0;".into(),
            submit_final: false,
            confidence_pct: ConfidencePct::new(60).unwrap(),
        },
    }))
    .await
    .unwrap();
    let fail_view = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(SessionEvent::View(v)) = sub.receiver.recv().await
                && let SemanticSurface::SandboxExerciseSurface {
                    last_runner_output: Some(ref out),
                    ..
                } = v.view.surface
                && out.contains("FAIL:")
            {
                return out.clone();
            }
        }
    })
    .await
    .unwrap();
    assert!(fail_view.contains("expected [[3]]"), "got: {fail_view}");

    // Wait for busy=false before next run.
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !handle.inspect(&started.session_id).unwrap().busy {
                break;
            }
            let _ = sub.receiver.recv().await;
        }
    })
    .await
    .unwrap();

    conn.dispatch_command(DispatchCommandParams::Bare(Command::SubmitAnswer {
        submission: UserSubmission::SandboxExercise {
            submitted_artifact: "SELECT COUNT(*) FROM items;".into(),
            submit_final: false,
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    }))
    .await
    .unwrap();
    let pass_view = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Ok(SessionEvent::View(v)) = sub.receiver.recv().await
                && let SemanticSurface::SandboxExerciseSurface {
                    last_runner_output: Some(ref out),
                    ..
                } = v.view.surface
                && out.starts_with("PASS:")
            {
                return out.clone();
            }
        }
    })
    .await
    .unwrap();
    assert!(pass_view.starts_with("PASS:"));

    cli_w.shutdown().await.unwrap();
    drop(cli_w);
    drop(cli_reader);
    mcp_task.await.unwrap().unwrap();
    daemon.shutdown().await;
}

#[tokio::test]
async fn open_surface_without_session_id_rejects_multiple_open_study_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let mut opts = DaemonOptions::new(dir.path(), Arc::new(MockLlmProvider::new()));
    opts.start_watcher = false;
    let daemon = Daemon::start(opts).await.unwrap();
    let handle = daemon.handle();

    let conn1 = handle.connect();
    let conn2 = handle.connect();
    let s1 = conn1
        .start_track(StartTrackParams {
            topic: Some("Raft Consensus".into()),
            capture_id: None,
            target_level: Some(MasteryLevel::INDEPENDENT),
            ambiguous: false,
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    let s2 = conn2
        .start_track(StartTrackParams {
            topic: Some("Paxos Consensus".into()),
            capture_id: None,
            target_level: Some(MasteryLevel::INDEPENDENT),
            ambiguous: false,
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    assert_ne!(s1.session_id, s2.session_id);

    let err = handle
        .open_surface(intersect_protocol::OpenSurfaceParams {
            session_id: None,
            surface: SemanticSurface::SandboxExerciseSurface {
                starter_artifact: "SELECT 1;".into(),
                language: "sql".into(),
                exercise_prompt: "Count rows.".into(),
                test_specs: Vec::new(),
                last_runner_output: None,
            },
            flaw_artifact: None,
            sandbox_artifact: Some(SandboxExerciseArtifact {
                language: SandboxLanguage::Sql,
                starter_artifact: "SELECT 1;".into(),
                exercise_prompt: "Count rows.".into(),
                test_specs: Vec::new(),
                test_code: r#"{"setup":"CREATE TABLE t(x INT);","expected":[[1]]}"#.into(),
                reference_solution: "SELECT 1;".into(),
            }),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err, intersect_protocol::RpcError::InvalidParams { .. }),
        "expected InvalidParams when multiple study sessions are open, got: {err:?}"
    );

    daemon.shutdown().await;
}
