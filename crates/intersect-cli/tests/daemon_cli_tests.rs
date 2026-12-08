//! End-to-end tests for the `intersect daemon` CLI contract and the `intersect ui` client.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Output, Stdio};
use std::time::{Duration, Instant};

use intersect_daemon::VaultDaemonLock;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_intersect");

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        if Instant::now() >= deadline {
            panic!("the daemon socket never appeared at {}", path.display());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // The listener is bound just before the file is visible.
    std::thread::sleep(Duration::from_millis(100));
}

fn spawn_daemon(vault: &Path, socket: &Path) -> Child {
    let child = Process::new(BIN)
        .args([
            "daemon",
            "--vault",
            vault.to_str().unwrap(),
            "--socket",
            socket.to_str().unwrap(),
            "--mock",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    wait_for_socket(socket);
    child
}

fn kill_daemon(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn start_session(_vault: &Path, socket: &Path, topic: &str) -> String {
    let mut child = Process::new(BIN)
        .args([
            "--daemon-socket",
            socket.to_str().unwrap(),
            "--mock",
            "--json",
            "start",
            topic,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    let read = BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(read > 0, "the start client printed no frame");
    let frame: Value = serde_json::from_str(line.trim()).unwrap();
    let session_id = frame["session_id"].as_str().unwrap().to_owned();
    drop(child.stdin.take());
    let status = child.wait().unwrap();
    assert!(status.success(), "the start client failed");
    session_id
}

fn run_ui(socket: &Path, args: &[&str], json_mode: bool) -> Output {
    let mut command = Process::new(BIN);
    command.args(["--daemon-socket", socket.to_str().unwrap(), "--mock"]);
    if json_mode {
        command.arg("--json");
    }
    command.args(args).output().unwrap()
}

fn json_output(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
}

fn payload(tmp: &TempDir, name: &str, content: &str) -> PathBuf {
    let path = tmp.path().join(name);
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn daemon_stdio_answers_and_exits_cleanly_on_eof() {
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path();
    let socket = tmp.path().join("daemon.sock");
    let mut child = Process::new(BIN)
        .args([
            "daemon",
            "--stdio",
            "--vault",
            vault.to_str().unwrap(),
            "--mock",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "hello",
            "params": { "protocol_version": 1, "client_name": "stdio-test" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    let hello: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(
        hello["result"]["protocol_version"],
        json!(intersect_protocol::PROTOCOL_VERSION)
    );

    line.clear();
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 2, "method": "list_topics", "params": {} })
    )
    .unwrap();
    stdin.flush().unwrap();
    stdout.read_line(&mut line).unwrap();
    let topics: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(topics["result"]["topics"], json!([]));

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "the stdio daemon exited with {status}");

    // Clean EOF released the vault lock.
    let lock = VaultDaemonLock::acquire(vault, &socket)
        .expect("the stdio daemon must release the vault lock on EOF");
    drop(lock);
}

#[test]
fn daemon_accepts_flags_after_the_subcommand() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let child = spawn_daemon(tmp.path(), &socket);
    assert!(socket.exists(), "the daemon bound the --socket path");
    kill_daemon(child);
}

#[test]
fn ui_inspect_and_dispatch_round_trip() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let daemon = spawn_daemon(tmp.path(), &socket);
    let session_id = start_session(tmp.path(), &socket, "Raft Consensus");

    let inspected = run_ui(&socket, &["ui", "inspect"], true);
    assert!(inspected.status.success());
    let inspected = json_output(&inspected);
    assert_eq!(inspected["session_id"], json!(session_id));
    assert_eq!(inspected["kind"], json!("study"));
    assert!(inspected["view_seq"].as_u64().unwrap() > 0);
    assert_eq!(inspected["paused"], json!(false));

    // Global --json is accepted after the subcommand as well as before it.
    let after = Process::new(BIN)
        .args([
            "--daemon-socket",
            socket.to_str().unwrap(),
            "--mock",
            "ui",
            "inspect",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(after.status.success());

    let readable = run_ui(&socket, &["ui", "inspect"], false);
    assert!(readable.status.success());
    let text = String::from_utf8_lossy(&readable.stdout);
    assert!(text.contains("Session:"), "{text}");
    assert!(text.contains("Phase:"), "{text}");

    let pause = payload(&tmp, "pause.json", r#"{"type":"pause_session"}"#);
    let dispatched = run_ui(&socket, &["ui", "dispatch", pause.to_str().unwrap()], true);
    assert!(
        dispatched.status.success(),
        "{}",
        String::from_utf8_lossy(&dispatched.stderr)
    );
    let dispatched = json_output(&dispatched);
    assert_eq!(dispatched["accepted"]["accepted"], json!(true));
    assert_eq!(dispatched["view"]["header"]["paused"], json!(true));

    let inspected = run_ui(&socket, &["ui", "inspect"], true);
    assert!(inspected.status.success());
    assert_eq!(json_output(&inspected)["paused"], json!(true));

    kill_daemon(daemon);
}

#[test]
fn ui_reports_zero_and_multiple_sessions_bad_json_and_stale_seq() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let daemon = spawn_daemon(tmp.path(), &socket);

    let zero = run_ui(&socket, &["ui", "inspect"], true);
    assert!(!zero.status.success());
    assert!(
        String::from_utf8_lossy(&zero.stderr).contains("no open sessions"),
        "{}",
        String::from_utf8_lossy(&zero.stderr)
    );

    let session_id = start_session(tmp.path(), &socket, "Raft Consensus");
    let inspect = run_ui(&socket, &["ui", "inspect"], true);
    assert!(inspect.status.success());
    let view_seq = json_output(&inspect)["view_seq"].as_u64().unwrap();

    let bad = payload(&tmp, "bad.json", "not json");
    let bad_run = run_ui(
        &socket,
        &[
            "ui",
            "dispatch",
            bad.to_str().unwrap(),
            "--session",
            &session_id,
        ],
        true,
    );
    assert!(!bad_run.status.success());
    assert!(
        String::from_utf8_lossy(&bad_run.stderr).contains("invalid command JSON"),
        "{}",
        String::from_utf8_lossy(&bad_run.stderr)
    );

    let pause = payload(&tmp, "pause.json", r#"{"type":"pause_session"}"#);
    let stale = run_ui(
        &socket,
        &[
            "ui",
            "dispatch",
            pause.to_str().unwrap(),
            "--session",
            &session_id,
            "--expected-seq",
            "0",
        ],
        true,
    );
    assert!(!stale.status.success());
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("stale view"),
        "{}",
        String::from_utf8_lossy(&stale.stderr)
    );

    let accepted = run_ui(
        &socket,
        &[
            "ui",
            "dispatch",
            pause.to_str().unwrap(),
            "--session",
            &session_id,
            "--expected-seq",
            &view_seq.to_string(),
        ],
        true,
    );
    assert!(
        accepted.status.success(),
        "{}",
        String::from_utf8_lossy(&accepted.stderr)
    );

    let second = start_session(tmp.path(), &socket, "Paxos");
    let multiple = run_ui(&socket, &["ui", "inspect"], true);
    assert!(!multiple.status.success());
    let stderr = String::from_utf8_lossy(&multiple.stderr);
    assert!(stderr.contains("several sessions"), "{stderr}");
    assert!(stderr.contains(&session_id), "{stderr}");
    assert!(stderr.contains(&second), "{stderr}");

    let ambiguous_dispatch = run_ui(&socket, &["ui", "dispatch", pause.to_str().unwrap()], true);
    assert!(!ambiguous_dispatch.status.success());
    assert!(
        String::from_utf8_lossy(&ambiguous_dispatch.stderr).contains("several sessions"),
        "{}",
        String::from_utf8_lossy(&ambiguous_dispatch.stderr)
    );

    kill_daemon(daemon);
}

#[test]
fn daemon_and_client_honor_intersect_socket_env() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("env.sock");
    let daemon = Process::new(BIN)
        .args(["daemon", "--vault", tmp.path().to_str().unwrap(), "--mock"])
        .env("INTERSECT_SOCKET", &socket)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);

    let mut start = Process::new(BIN)
        .args(["--mock", "--json", "start", "Raft Consensus"])
        .env("INTERSECT_SOCKET", &socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(start.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let frame: Value = serde_json::from_str(line.trim()).unwrap();
    let session_id = frame["session_id"].as_str().unwrap().to_owned();
    drop(start.stdin.take());
    assert!(start.wait().unwrap().success());

    let inspected = Process::new(BIN)
        .args(["--mock", "--json", "ui", "inspect"])
        .env("INTERSECT_SOCKET", &socket)
        .output()
        .unwrap();
    assert!(inspected.status.success());
    assert_eq!(json_output(&inspected)["session_id"], json!(session_id));

    kill_daemon(daemon);
}

#[test]
fn embedded_cli_reports_session_held_without_taking_the_vault_lock() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let daemon = spawn_daemon(tmp.path(), &socket);
    let session_id = start_session(tmp.path(), &socket, "Raft Consensus");

    let embedded = Process::new(BIN)
        .args([
            "--embedded",
            "--vault",
            tmp.path().to_str().unwrap(),
            "--mock",
            "--json",
            "resume",
            &session_id,
        ])
        .output()
        .unwrap();
    assert!(!embedded.status.success());
    let stderr = String::from_utf8_lossy(&embedded.stderr);
    assert!(
        stderr.contains("held") || stderr.contains(socket.to_str().unwrap()),
        "expected a typed SessionHeld error, got: {stderr}"
    );

    // The live daemon still owns the vault and the session.
    assert!(socket.exists());
    kill_daemon(daemon);
}

#[test]
fn client_auto_spawns_a_daemon_when_no_socket_answers() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("auto.sock");

    let mut start = Process::new(BIN)
        .args([
            "--vault",
            tmp.path().to_str().unwrap(),
            "--daemon-socket",
            socket.to_str().unwrap(),
            "--mock",
            "--json",
            "start",
            "Raft Consensus",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(start.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let frame: Value = serde_json::from_str(line.trim()).unwrap();
    let session_id = frame["session_id"].as_str().unwrap().to_owned();
    drop(start.stdin.take());
    assert!(start.wait().unwrap().success());
    assert!(socket.exists(), "the client auto-spawned a daemon");

    let inspected = Process::new(BIN)
        .args([
            "--vault",
            tmp.path().to_str().unwrap(),
            "--daemon-socket",
            socket.to_str().unwrap(),
            "--mock",
            "--json",
            "ui",
            "inspect",
        ])
        .output()
        .unwrap();
    assert!(inspected.status.success());
    assert_eq!(json_output(&inspected)["session_id"], json!(session_id));

    // Kill the detached auto-spawned daemon by the pid in the vault lock.
    let lock = std::fs::read_to_string(tmp.path().join(".intersect-daemon.lock")).unwrap();
    let pid = lock.lines().next().unwrap().trim().to_owned();
    let _ = Process::new("kill").args(["-9", &pid]).status();
}

#[test]
fn daemon_idle_timeout_exits_and_releases_the_vault() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("idle.sock");
    let mut child = Process::new(BIN)
        .args([
            "daemon",
            "--vault",
            tmp.path().to_str().unwrap(),
            "--socket",
            socket.to_str().unwrap(),
            "--idle-timeout",
            "1",
            "--mock",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success(), "the idle daemon exited with {status}");
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the daemon did not exit after its idle grace");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!socket.exists(), "the idle daemon removed its socket");
    let lock = VaultDaemonLock::acquire(tmp.path(), &socket)
        .expect("the idle daemon released the vault lock");
    drop(lock);
}
