//! Transport tests over the in-memory duplex backend, plus the Unix socket bind rules.

use std::sync::Arc;
use std::time::Duration;

use intersect_agents::provider::{BoxFuture, mock_flaw_artifact_json};
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{Daemon, DaemonHandle, DaemonOptions, spawn_duplex_connection};
use intersect_domain::{
    ActiveWorkspaceView, CodeSpan, Command, ConfidencePct, DomainEvent, FlawSpotterArtifact,
    SemanticSurface, SessionId, SubskillId, TrackPhase, UserSubmission,
};
use intersect_memory::{VaultError, VaultStore};
use intersect_protocol::PROTOCOL_VERSION;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::Semaphore;
use tokio::time::timeout;

const FRAME_TIMEOUT: Duration = Duration::from_secs(15);

fn fast() -> Arc<dyn LlmProvider> {
    Arc::new(MockLlmProvider::new())
}

fn options(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> DaemonOptions {
    let mut options = DaemonOptions::new(tmp.path(), provider);
    options.socket_path = tmp.path().join("intersect.sock");
    options.start_watcher = false;
    options
}

async fn start(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> Daemon {
    Daemon::start(options(tmp, provider)).await.unwrap()
}

struct RpcClient {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next_id: u64,
    frames: Vec<Value>,
}

impl RpcClient {
    fn new(stream: DuplexStream) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
            frames: Vec::new(),
        }
    }

    async fn write_frame(&mut self, frame: &Value) {
        let mut line = serde_json::to_string(frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    async fn read_frame(&mut self) -> Value {
        let mut line = String::new();
        let read = timeout(FRAME_TIMEOUT, self.reader.read_line(&mut line))
            .await
            .expect("timed out waiting for a daemon frame")
            .unwrap();
        assert!(read > 0, "the daemon closed the connection");
        let frame: Value = serde_json::from_str(line.trim()).unwrap();
        self.frames.push(frame.clone());
        frame
    }

    /// Sends a request and reads until its response, collecting notifications that arrived first.
    async fn call(&mut self, method: &str, params: Value) -> (Value, Vec<Value>) {
        let id = self.next_id;
        self.next_id += 1;
        self.write_frame(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .await;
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

    async fn notification(&mut self) -> Value {
        self.read_frame().await
    }
}

async fn connect(handle: &DaemonHandle) -> RpcClient {
    let (client, server) = tokio::io::duplex(64 * 1024);
    spawn_duplex_connection(handle, server);
    RpcClient::new(client)
}

fn is_method(frame: &Value, method: &str) -> bool {
    frame.get("method").and_then(Value::as_str) == Some(method)
}

fn is_idle(frame: &Value, session_id: &str) -> bool {
    is_method(frame, "session_status")
        && frame["params"]["session_id"] == json!(session_id)
        && frame["params"]["busy"] == json!(false)
}

async fn wait_idle_with(client: &mut RpcClient, session_id: &str, pending: &[Value]) {
    if pending.iter().any(|frame| is_idle(frame, session_id)) {
        return;
    }
    loop {
        let frame = client.notification().await;
        if is_idle(&frame, session_id) {
            return;
        }
    }
}

async fn wait_idle(client: &mut RpcClient, session_id: &str) {
    wait_idle_with(client, session_id, &[]).await;
}

/// Starts a study track and consumes its hydration frames.
async fn start_study(client: &mut RpcClient) -> String {
    let result = client
        .call_ok(
            "start_track",
            json!({ "topic": "Raft Consensus", "ambiguous": false }),
        )
        .await;
    let session_id = result["session_id"].as_str().unwrap().to_owned();
    let view = client.notification().await;
    assert!(is_method(&view, "view_updated"));
    assert!(view.get("id").is_none());
    assert_eq!(view["params"]["header_only"], json!(false));
    let status = client.notification().await;
    assert!(is_method(&status, "session_status"));
    assert!(status.get("id").is_none());
    if status["params"]["busy"] == json!(true) {
        wait_idle(client, &session_id).await;
    }
    session_id
}

/// Binds a second client to an existing session and consumes its hydration frames.
async fn attach(client: &mut RpcClient, session_id: &str) -> (Value, Value) {
    let result = client
        .call_ok("attach_session", json!({ "session_id": session_id }))
        .await;
    assert_eq!(result["session_id"], json!(session_id));
    let view = client.notification().await;
    assert!(is_method(&view, "view_updated"));
    assert!(view.get("id").is_none());
    assert_eq!(view["params"]["header_only"], json!(false));
    let status = client.notification().await;
    assert!(is_method(&status, "session_status"));
    assert!(status.get("id").is_none());
    (view, status)
}

async fn inspect(client: &mut RpcClient) -> (ActiveWorkspaceView, u64) {
    let result = client.call_ok("inspect_workspace", json!({})).await;
    (
        serde_json::from_value(result["view"].clone()).unwrap(),
        result["view_seq"].as_u64().unwrap(),
    )
}

fn good_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum intersection".into(),
            final_answer: "a considered answer".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    }
}

fn idk_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "not sure".into(),
            final_answer: "idk".into(),
            confidence_pct: ConfidencePct::new(20).unwrap(),
        },
    }
}

fn flaw_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::FlawSpotter {
            selected_spans: vec![CodeSpan {
                start_line: 3,
                end_line: 3,
            }],
            explanation: "the inclusive range reads one element past the end".into(),
            confidence_pct: ConfidencePct::new(80).unwrap(),
        },
    }
}

fn next_command(view: &ActiveWorkspaceView) -> Option<Command> {
    match &view.surface {
        SemanticSurface::SkillMapSurface {
            placement_review: true,
            ..
        } => Some(Command::ConfirmPlacement {
            override_focus: None,
        }),
        SemanticSurface::SessionDebriefSurface {
            track_completed: false,
            ..
        } => Some(Command::StartNextBlock),
        SemanticSurface::SessionDebriefSurface {
            track_completed: true,
            ..
        } => None,
        SemanticSurface::FlawSpotterSurface { .. } => Some(flaw_answer()),
        _ if view.header.phase == TrackPhase::Diagnostic => Some(idk_answer()),
        _ => Some(good_answer()),
    }
}

async fn dispatch_view(
    client: &mut RpcClient,
    session_id: &str,
    command: Command,
    expected_seq: u64,
) -> (ActiveWorkspaceView, u64) {
    let command = serde_json::to_value(command).unwrap();
    let (response, pending) = client
        .call(
            "dispatch_command",
            json!({ "command": command, "expected_seq": expected_seq }),
        )
        .await;
    if let Some(error) = response.get("error") {
        panic!("dispatch failed: {error}");
    }
    wait_idle_with(client, session_id, &pending).await;
    inspect(client).await
}

#[tokio::test]
async fn two_clients_attached_to_one_session_receive_the_same_broadcast() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let mut a = connect(&handle).await;
    let session_id = start_study(&mut a).await;
    let mut b = connect(&handle).await;
    attach(&mut b, &session_id).await;

    let (_, view_seq) = inspect(&mut a).await;
    let (response, notifications) = a
        .call(
            "dispatch_command",
            json!({
                "command": { "type": "set_difficulty", "direction": "harder" },
                "expected_seq": view_seq,
            }),
        )
        .await;
    assert!(response.get("result").is_some());
    let a_view = match notifications
        .iter()
        .find(|frame| is_method(frame, "view_updated"))
    {
        Some(view) => view.clone(),
        None => loop {
            let frame = a.notification().await;
            if is_method(&frame, "view_updated") {
                break frame;
            }
        },
    };
    let b_view = loop {
        let frame = b.notification().await;
        if is_method(&frame, "view_updated") {
            break frame;
        }
    };
    assert_eq!(a_view["params"]["view"], b_view["params"]["view"]);
    assert_eq!(a_view["params"]["header_only"], json!(true));
    assert_eq!(b_view["params"]["header_only"], json!(true));
    assert!(a_view.get("id").is_none());
    assert!(b_view.get("id").is_none());

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn responses_carry_ids_and_notifications_do_not() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let mut client = connect(&handle).await;
    let session_id = start_study(&mut client).await;

    // start_track's response carried its request id; start_study already verified the
    // hydration frames had none.
    let (response, _) = client.call("inspect_workspace", json!({})).await;
    assert!(response.get("id").is_some());

    let result = client.call_ok("detach_session", json!({})).await;
    assert_eq!(result["session_id"], json!(session_id));
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn hello_mismatch_v1_fallback_and_unbound_dispatch() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();

    let mut client = connect(&handle).await;
    let hello = client
        .call_ok(
            "hello",
            json!({ "protocol_version": PROTOCOL_VERSION, "client_name": "test" }),
        )
        .await;
    assert_eq!(hello["protocol_version"], json!(PROTOCOL_VERSION));
    let (response, _) = client
        .call("dispatch_command", json!({ "type": "show_progress" }))
        .await;
    assert_eq!(response["error"]["data"]["kind"], json!("not_attached"));

    // A connection that skips hello is served as v1.
    let mut legacy = connect(&handle).await;
    let topics = legacy.call_ok("list_topics", json!({})).await;
    assert_eq!(topics["topics"], json!([]));

    // A mismatched hello gets ProtocolMismatch.
    let mut mismatched = connect(&handle).await;
    let (response, _) = mismatched
        .call(
            "hello",
            json!({ "protocol_version": PROTOCOL_VERSION + 1, "client_name": "old" }),
        )
        .await;
    assert_eq!(
        response["error"]["data"]["kind"],
        json!("protocol_mismatch")
    );

    assert!(daemon.shutdown().await);
}

struct GateProvider {
    inner: MockLlmProvider,
    gate: Arc<Semaphore>,
}

impl LlmProvider for GateProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            let permit = self
                .gate
                .acquire()
                .await
                .map_err(|_| AgentError::ProviderHttp {
                    status: 500,
                    body: "gate closed".into(),
                })?;
            permit.forget();
            self.inner.complete(req).await
        })
    }
}

#[tokio::test]
async fn reconnect_attach_rehydrates_and_an_in_flight_cascade_survives() {
    let tmp = TempDir::new().unwrap();
    let gate = Arc::new(Semaphore::new(0));
    let provider: Arc<dyn LlmProvider> = Arc::new(GateProvider {
        inner: MockLlmProvider::new(),
        gate: Arc::clone(&gate),
    });
    let daemon = start(&tmp, provider).await;
    let handle = daemon.handle();

    let mut first = connect(&handle).await;
    let result = first
        .call_ok("start_track", json!({ "topic": "Raft Consensus" }))
        .await;
    let session_id = result["session_id"].as_str().unwrap().to_owned();
    let view = first.notification().await;
    assert!(is_method(&view, "view_updated"));
    assert_eq!(
        view["params"]["view"]["header"]["phase"],
        json!("curriculum_mapping")
    );
    let status = first.notification().await;
    assert_eq!(status["params"]["busy"], json!(true));
    let hydration_seq = view["params"]["view_seq"].as_u64().unwrap();
    drop(first);

    // Reconnect while curriculum mapping is still blocked.
    let mut second = connect(&handle).await;
    let (attached_view, attached_status) = attach(&mut second, &session_id).await;
    assert_eq!(attached_status["params"]["busy"], json!(true));
    assert_eq!(attached_view["params"]["view_seq"], json!(hydration_seq));
    assert!(
        handle
            .inspect(&SessionId::new(session_id.clone()).unwrap())
            .unwrap()
            .busy
    );

    // The session lock is still held while the cascade is in flight.
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    assert!(matches!(
        vault.acquire_session_lock(&SessionId::new(session_id.clone()).unwrap()),
        Err(VaultError::SessionLocked(_))
    ));

    gate.add_permits(64);
    let mut saw_new_view = false;
    loop {
        let frame = second.notification().await;
        if is_method(&frame, "view_updated")
            && frame["params"]["view_seq"].as_u64().unwrap() > hydration_seq
        {
            saw_new_view = true;
            assert_ne!(
                frame["params"]["view"]["header"]["phase"],
                json!("curriculum_mapping")
            );
        }
        if is_idle(&frame, &session_id) {
            break;
        }
    }
    assert!(saw_new_view, "the cascade continued after the reconnect");
    assert!(
        !handle
            .inspect(&SessionId::new(session_id).unwrap())
            .unwrap()
            .busy
    );

    assert!(daemon.shutdown().await);
}

#[cfg(unix)]
#[tokio::test]
async fn unix_bind_removes_a_stale_file_and_sets_mode_0600() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("runtime/intersect.sock");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"stale").unwrap();

    let listener = intersect_daemon::bind_unix_listener(&path).unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    assert!(metadata.file_type().is_socket());
    assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
    drop(listener);
}

/// A mock tutor whose question/explanation text never names a subskill. The protocol test is
/// about what the daemon projects, not about what an authoring model chooses to write.
struct SanitizingProvider {
    inner: MockLlmProvider,
    ids: Vec<String>,
}

impl LlmProvider for SanitizingProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            let response = self.inner.complete(req).await?;
            if !req.dynamic_prompt.starts_with("ROLE=tutor") {
                return Ok(response);
            }
            let Ok(mut value) = serde_json::from_str::<Value>(&response.content) else {
                return Ok(response);
            };
            scrub(&mut value, &self.ids);
            Ok(CompletionResponse {
                content: serde_json::to_string(&value).unwrap(),
            })
        })
    }
}

fn scrub(value: &mut Value, ids: &[String]) {
    match value {
        Value::String(text) => {
            for id in ids {
                *text = text.replace(id, "the current skill");
            }
        }
        Value::Array(items) => {
            for item in items {
                scrub(item, ids);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                scrub(item, ids);
            }
        }
        _ => {}
    }
}

fn read_events(root: &std::path::Path, session_id: &str) -> Vec<DomainEvent> {
    let vault = VaultStore::open_without_reconcile(root).unwrap();
    vault
        .load_session_events(&SessionId::new(session_id).unwrap())
        .unwrap()
        .into_iter()
        .map(|envelope| envelope.event)
        .collect()
}

/// Drives through diagnostic, placement, and block one, then presses into block two so the
/// capture starts with the first block already behind it.
async fn drive_to_block_two(client: &mut RpcClient, session_id: &str) {
    let (mut view, mut view_seq) = inspect(client).await;
    let mut left_first_block = false;
    for _ in 0..160 {
        if view.header.phase == TrackPhase::DeepStudySession && left_first_block {
            return;
        }
        let was_debrief = matches!(
            view.surface,
            SemanticSurface::SessionDebriefSurface {
                track_completed: false,
                ..
            }
        );
        let command = next_command(&view).expect("the track completed before block two");
        (view, view_seq) = dispatch_view(client, session_id, command, view_seq).await;
        if was_debrief {
            left_first_block = true;
        }
    }
    panic!("never reached block two");
}

#[tokio::test]
async fn no_hidden_target_or_answer_key_crosses_the_wire() {
    let tmp = TempDir::new().unwrap();
    let ids: Vec<String> = [
        "raft-consensus-foundations",
        "raft-consensus-mechanics",
        "raft-consensus-edge-cases",
        "raft-consensus-synthesis",
    ]
    .iter()
    .map(|id| (*id).to_owned())
    .collect();
    let provider: Arc<dyn LlmProvider> = Arc::new(SanitizingProvider {
        inner: MockLlmProvider::new(),
        ids,
    });
    let daemon = start(&tmp, provider).await;
    let handle = daemon.handle();

    // Client A drives through placement and block one. Its frames include the placement SkillMap
    // and the block-one debrief, which legitimately list the curriculum and are not the window
    // under test. The wire window starts when client B attaches at the opening of block two.
    let mut a = connect(&handle).await;
    let session_id = start_study(&mut a).await;
    drive_to_block_two(&mut a, &session_id).await;
    drop(a);

    let mut b = connect(&handle).await;
    let (attached_view, attached_status) = attach(&mut b, &session_id).await;
    assert_eq!(
        attached_view["params"]["view"]["header"]["phase"],
        json!("deep_study_session")
    );
    assert_eq!(attached_status["params"]["busy"], json!(false));
    let (mut view, mut view_seq) = inspect(&mut b).await;

    let mut hidden: Option<SubskillId> = None;
    let mut flaw_seen = false;
    for _ in 0..220 {
        let events = read_events(tmp.path(), &session_id);
        flaw_seen = events
            .iter()
            .any(|event| matches!(event, DomainEvent::FlawSpotterPresented { .. }));
        let passing: std::collections::BTreeSet<String> = events
            .iter()
            .filter_map(|event| match event {
                DomainEvent::SurpriseReviewResolved {
                    target,
                    passed: true,
                    ..
                } => Some(target.as_str().to_owned()),
                _ => None,
            })
            .collect();
        hidden = events.iter().find_map(|event| match event {
            DomainEvent::SurpriseReviewStarted { target, .. }
                if passing.contains(target.as_str()) =>
            {
                Some(target.clone())
            }
            _ => None,
        });
        if hidden.is_some() && flaw_seen {
            break;
        }
        if view.header.phase == TrackPhase::Completed {
            break;
        }
        let Some(command) = next_command(&view) else {
            break;
        };
        (view, view_seq) = dispatch_view(&mut b, &session_id, command, view_seq).await;
    }

    let hidden = hidden.expect("a passing surprise review must occur in block two");
    assert!(flaw_seen, "a FlawSpotter turn must occur");

    let wire = serde_json::to_string(&b.frames).unwrap();
    assert!(
        !wire.contains(hidden.as_str()),
        "the hidden surprise target `{hidden}` crossed the wire"
    );
    assert!(
        !wire.contains("flaw_spans"),
        "the flaw span key crossed the wire"
    );
    assert!(
        !wire.contains("answer_explanation"),
        "the answer explanation key crossed the wire"
    );
    let artifact: FlawSpotterArtifact = serde_json::from_str(&mock_flaw_artifact_json()).unwrap();
    assert!(
        !wire.contains(&artifact.answer_explanation),
        "the FlawSpotter answer key crossed the wire"
    );

    assert!(daemon.shutdown().await);
}

#[cfg(unix)]
#[tokio::test]
async fn unix_server_serves_and_exits_idle_removing_the_socket() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let socket_path = daemon.socket_path().to_path_buf();
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(intersect_daemon::serve_unix(
        daemon,
        Some(Duration::from_millis(100)),
        shutdown_rx,
    ));

    for _ in 0..100 {
        if socket_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(socket_path.exists(), "the server bound the socket");

    let stream = tokio::net::UnixStream::connect(&socket_path).await.unwrap();
    let mut reader = BufReader::new(stream);
    let request = serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "list_topics",
        "params": {}
    }))
    .unwrap();
    reader
        .get_mut()
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let response: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(response["result"]["topics"], json!([]));
    drop(reader);

    let result = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server exited after the idle grace")
        .expect("server task");
    result.expect("server result");
    assert!(
        !socket_path.exists(),
        "the socket file is removed on clean exit"
    );
    drop(shutdown_tx);

    // The vault lock was released, so a fresh daemon can start on the same vault.
    let second = Daemon::start(options(&tmp, fast())).await.unwrap();
    assert!(second.shutdown().await);
}
