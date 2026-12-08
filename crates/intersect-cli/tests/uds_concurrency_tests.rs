//! Multi-client end-to-end tests over a real Unix Domain Socket.
//!
//! Every test spawns a real `intersect daemon` child and talks to it with real Unix-socket
//! clients. A drop guard kills the daemon even when an assertion fails.

use std::io;
use std::path::Path;
use std::process::{Child, Command as StdProcess, Stdio};
use std::time::{Duration, Instant};

use intersect_domain::{ConfidencePct, DomainEvent, SessionId, UserSubmission};
use intersect_memory::{VaultError, VaultStore};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time::timeout;

const BIN: &str = env!("CARGO_BIN_EXE_intersect");
const FRAME_TIMEOUT: Duration = Duration::from_secs(15);

/// Kills the daemon even if the test panics.
struct DaemonGuard {
    child: Child,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_daemon(vault: &Path, socket: &Path) -> DaemonGuard {
    let child = StdProcess::new(BIN)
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
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    DaemonGuard { child }
}

struct UdsClient {
    reader: BufReader<OwnedReadHalf>,
    writer: OwnedWriteHalf,
    next_id: u64,
}

impl UdsClient {
    async fn connect(path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(path).await?;
        let (reader, writer) = stream.into_split();
        Ok(Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
        })
    }

    async fn write_frame(&mut self, frame: &Value) -> io::Result<()> {
        let mut line = serde_json::to_string(frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await?;
        self.writer.flush().await
    }

    async fn read_frame(&mut self) -> Value {
        let mut line = String::new();
        let read = timeout(FRAME_TIMEOUT, self.reader.read_line(&mut line))
            .await
            .expect("timed out waiting for a daemon frame")
            .unwrap();
        assert!(read > 0, "the daemon closed the connection");
        serde_json::from_str(line.trim()).unwrap()
    }

    async fn call(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        let id = self.next_id;
        self.next_id += 1;
        self.write_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await
        .unwrap();
        let mut notifications = Vec::new();
        loop {
            let frame = self.read_frame().await;
            if frame.get("id") == Some(&json!(id)) {
                return (frame, notifications);
            }
            notifications.push(frame);
        }
    }

    async fn call_ok(&mut self, method: &str, params: Value) -> Value {
        let (frame, _) = self.call(method, params).await;
        if let Some(error) = frame.get("error") {
            panic!("request `{method}` failed: {error}");
        }
        frame["result"].clone()
    }

    async fn hello_ok(&mut self) -> bool {
        let (frame, _) = self
            .call(
                "hello",
                json!({ "protocol_version": 1, "client_name": "uds-e2e" }),
            )
            .await;
        frame.get("error").is_none()
    }

    async fn notification(&mut self) -> Value {
        self.read_frame().await
    }
}

async fn connect(path: &Path) -> UdsClient {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(mut client) = UdsClient::connect(path).await
            && client.hello_ok().await
        {
            return client;
        }
        if Instant::now() >= deadline {
            panic!("the daemon never answered at {}", path.display());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn is_idle(frame: &Value, session_id: &str) -> bool {
    frame.get("method").and_then(Value::as_str) == Some("session_status")
        && frame["params"]["session_id"] == json!(session_id)
        && frame["params"]["busy"] == json!(false)
}

fn is_view(frame: &Value) -> bool {
    frame.get("method").and_then(Value::as_str) == Some("view_updated")
}

async fn collect_until_idle(
    client: &mut UdsClient,
    session_id: &str,
    pending: &[Value],
) -> Vec<Value> {
    let mut frames = pending.to_vec();
    if frames.iter().any(|frame| is_idle(frame, session_id)) {
        return frames;
    }
    loop {
        let frame = client.notification().await;
        let idle = is_idle(&frame, session_id);
        frames.push(frame);
        if idle {
            return frames;
        }
    }
}

fn last_view(frames: &[Value]) -> Option<Value> {
    frames.iter().rev().find(|frame| is_view(frame)).cloned()
}

async fn start_session(client: &mut UdsClient) -> String {
    let result = client
        .call_ok(
            "start_track",
            json!({ "topic": "Raft Consensus", "ambiguous": false }),
        )
        .await;
    let session_id = result["session_id"].as_str().unwrap().to_owned();
    let view = client.notification().await;
    assert!(is_view(&view), "start_track must hydrate a view");
    let status = client.notification().await;
    assert_eq!(status["method"], json!("session_status"));
    if status["params"]["busy"] == json!(true) {
        collect_until_idle(client, &session_id, &[]).await;
    }
    session_id
}

async fn attach(client: &mut UdsClient, session_id: &str) -> (Value, Value) {
    let result = client
        .call_ok("attach_session", json!({ "session_id": session_id }))
        .await;
    assert_eq!(result["session_id"], json!(session_id));
    let view = client.notification().await;
    let status = client.notification().await;
    assert!(is_view(&view));
    assert_eq!(status["method"], json!("session_status"));
    if status["params"]["busy"] == json!(true) {
        collect_until_idle(client, session_id, &[]).await;
    }
    (view, status)
}

async fn inspect(client: &mut UdsClient) -> (Value, u64) {
    let result = client.call_ok("inspect_workspace", json!({})).await;
    (result["view"].clone(), result["view_seq"].as_u64().unwrap())
}

async fn dispatch_and_collect(
    client: &mut UdsClient,
    session_id: &str,
    command: Value,
    expected_seq: u64,
) -> Vec<Value> {
    let (frame, pending) = client
        .call(
            "dispatch_command",
            json!({ "command": command, "expected_seq": expected_seq }),
        )
        .await;
    if let Some(error) = frame.get("error") {
        panic!("dispatch failed: {error}");
    }
    collect_until_idle(client, session_id, &pending).await
}

fn answer() -> Value {
    let command = intersect_domain::Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum invariant".into(),
            final_answer: "a considered answer".into(),
            confidence_pct: ConfidencePct::new(85).unwrap(),
        },
    };
    serde_json::to_value(command).unwrap()
}

async fn submit_count(vault: &Path, session_id: &str) -> usize {
    let vault = VaultStore::open_without_reconcile(vault).unwrap();
    vault
        .load_session_events(&SessionId::new(session_id).unwrap())
        .unwrap()
        .iter()
        .filter(|envelope| matches!(envelope.event, DomainEvent::LearnerSubmitted { .. }))
        .count()
}

#[tokio::test]
async fn two_clients_receive_the_same_live_view_and_view_seq() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let _daemon = spawn_daemon(tmp.path(), &socket);
    let mut a = connect(&socket).await;
    let session_id = start_session(&mut a).await;
    let mut b = connect(&socket).await;
    attach(&mut b, &session_id).await;

    let (_, before_seq) = inspect(&mut a).await;
    let a_frames = dispatch_and_collect(
        &mut a,
        &session_id,
        json!({ "type": "pause_session" }),
        before_seq,
    )
    .await;
    let b_frames = collect_until_idle(&mut b, &session_id, &[]).await;

    let a_view = last_view(&a_frames).expect("originator saw a view");
    let b_view = last_view(&b_frames).expect("other client saw a view");
    assert_eq!(a_view["params"], b_view["params"]);
    assert_eq!(a_view["params"]["header_only"], json!(true));
    assert!(
        a_view["params"]["view_seq"].as_u64().unwrap() > before_seq,
        "the view sequence advanced"
    );
    let (_, after_seq) = inspect(&mut a).await;
    assert_eq!(a_view["params"]["view_seq"], json!(after_seq));
}

#[tokio::test]
async fn ui_dispatch_propagates_to_another_attached_client() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let _daemon = spawn_daemon(tmp.path(), &socket);
    let mut observer = connect(&socket).await;
    let session_id = start_session(&mut observer).await;
    let (_, before_seq) = inspect(&mut observer).await;

    let payload = tmp.path().join("pause.json");
    std::fs::write(&payload, r#"{"type":"pause_session"}"#).unwrap();
    let output = timeout(
        Duration::from_secs(20),
        tokio::process::Command::new(BIN)
            .args([
                "--daemon-socket",
                socket.to_str().unwrap(),
                "--mock",
                "--json",
                "ui",
                "dispatch",
                payload.to_str().unwrap(),
            ])
            .output(),
    )
    .await
    .expect("ui dispatch timed out")
    .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let frames = collect_until_idle(&mut observer, &session_id, &[]).await;
    let view = last_view(&frames).expect("the observer saw the dispatched view");
    assert_eq!(view["params"]["header_only"], json!(true));
    assert!(
        view["params"]["view_seq"].as_u64().unwrap() > before_seq,
        "the external dispatch advanced the view"
    );
}

#[tokio::test]
async fn reconnect_rehydrates_and_session_lock_survives() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let _daemon = spawn_daemon(tmp.path(), &socket);
    let mut a = connect(&socket).await;
    let session_id = start_session(&mut a).await;
    let (before_view, before_seq) = inspect(&mut a).await;

    let mut b = connect(&socket).await;
    attach(&mut b, &session_id).await;
    drop(b);

    let mut b = connect(&socket).await;
    let (view, _) = attach(&mut b, &session_id).await;
    assert_eq!(view["params"]["view"], before_view);
    assert_eq!(view["params"]["view_seq"], json!(before_seq));

    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    assert!(matches!(
        vault.acquire_session_lock(&SessionId::new(session_id.clone()).unwrap()),
        Err(VaultError::SessionLocked(_))
    ));
    drop(vault);

    let frames = dispatch_and_collect(
        &mut b,
        &session_id,
        json!({ "type": "set_difficulty", "direction": "harder" }),
        before_seq,
    )
    .await;
    let view = last_view(&frames).expect("the reconnected client can still drive");
    assert_eq!(view["params"]["header_only"], json!(true));
}

#[tokio::test]
async fn header_only_mutations_propagate_and_surface_changes_do_not() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let _daemon = spawn_daemon(tmp.path(), &socket);
    let mut a = connect(&socket).await;
    let session_id = start_session(&mut a).await;
    let mut b = connect(&socket).await;
    attach(&mut b, &session_id).await;
    let (before_view, mut seq) = inspect(&mut a).await;

    for command in [
        json!({ "type": "pause_session" }),
        json!({ "type": "resume_session" }),
        json!({ "type": "set_difficulty", "direction": "harder" }),
    ] {
        let a_frames = dispatch_and_collect(&mut a, &session_id, command, seq).await;
        let b_frames = collect_until_idle(&mut b, &session_id, &[]).await;
        let a_view = last_view(&a_frames).expect("originator view");
        let b_view = last_view(&b_frames).expect("observer view");
        assert_eq!(a_view["params"]["header_only"], json!(true));
        assert_eq!(a_view["params"]["view_seq"], b_view["params"]["view_seq"]);
        assert_eq!(a_view["params"]["view"]["surface"], before_view["surface"]);
        seq = a_view["params"]["view_seq"].as_u64().unwrap();
    }

    let a_frames =
        dispatch_and_collect(&mut a, &session_id, json!({ "type": "show_progress" }), seq).await;
    let a_view = last_view(&a_frames).expect("progress view");
    assert_eq!(a_view["params"]["header_only"], json!(false));
    let seq = a_view["params"]["view_seq"].as_u64().unwrap();
    let a_frames = dispatch_and_collect(
        &mut a,
        &session_id,
        json!({ "type": "return_to_study" }),
        seq,
    )
    .await;
    let a_view = last_view(&a_frames).expect("returned view");
    assert_eq!(a_view["params"]["header_only"], json!(false));
}

#[tokio::test]
async fn concurrent_conflicting_commands_yield_one_success_and_one_typed_error() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let _daemon = spawn_daemon(tmp.path(), &socket);
    let mut a = connect(&socket).await;
    let session_id = start_session(&mut a).await;
    let mut b = connect(&socket).await;
    attach(&mut b, &session_id).await;

    let before = submit_count(tmp.path(), &session_id).await;
    let (_, seq) = inspect(&mut a).await;
    let params = json!({
        "command": answer(),
        "expected_seq": seq,
    });
    let (a_result, b_result) = tokio::join!(
        a.call("dispatch_command", params.clone()),
        b.call("dispatch_command", params),
    );

    let successes = [&a_result.0, &b_result.0]
        .iter()
        .filter(|frame| frame.get("error").is_none())
        .count();
    assert_eq!(successes, 1, "exactly one command must be accepted");
    let error = [&a_result.0, &b_result.0]
        .iter()
        .find_map(|frame| frame.get("error"))
        .expect("the other command must fail");
    let kind = error["data"]["kind"].as_str().unwrap_or_default();
    assert!(
        kind == "busy" || kind == "stale_view",
        "unexpected conflict error: {error}"
    );

    if a_result.0.get("error").is_none() {
        collect_until_idle(&mut a, &session_id, &a_result.1).await;
    } else {
        collect_until_idle(&mut b, &session_id, &b_result.1).await;
    }
    let after = submit_count(tmp.path(), &session_id).await;
    assert_eq!(after, before + 1, "the turn must be applied exactly once");
}

#[tokio::test]
async fn second_daemon_and_embedded_cli_fail_fast_with_typed_errors() {
    let tmp = TempDir::new().unwrap();
    let socket = tmp.path().join("daemon.sock");
    let _daemon = spawn_daemon(tmp.path(), &socket);
    let mut a = connect(&socket).await;
    let session_id = start_session(&mut a).await;

    let second_socket = tmp.path().join("second.sock");
    let second = timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(BIN)
            .args([
                "daemon",
                "--vault",
                tmp.path().to_str().unwrap(),
                "--socket",
                second_socket.to_str().unwrap(),
                "--mock",
            ])
            .output(),
    )
    .await
    .expect("the second daemon must fail fast, not hang")
    .unwrap();
    assert!(!second.status.success());
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("already running") || stderr.contains("another intersect daemon"),
        "unexpected second-daemon error: {stderr}"
    );

    let embedded = timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(BIN)
            .args([
                "--embedded",
                "--vault",
                tmp.path().to_str().unwrap(),
                "--mock",
                "--json",
                "resume",
                &session_id,
            ])
            .output(),
    )
    .await
    .expect("the embedded CLI must fail fast, not hang")
    .unwrap();
    assert!(!embedded.status.success());
    let stderr = String::from_utf8_lossy(&embedded.stderr);
    assert!(
        stderr.contains("held") || stderr.contains(socket.to_str().unwrap()),
        "unexpected embedded error: {stderr}"
    );
}
