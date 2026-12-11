#![allow(dead_code)]

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{
    Connection, Daemon, DaemonHandle, DaemonOptions, SessionEvent, SessionRuntime,
    spawn_duplex_connection,
};
use intersect_domain::{
    Command, ConfidencePct, SessionId, SourceChunk, SourceChunkRef, SourceId, SubskillId, TopicId,
    TrackPhase, UserSubmission,
};
use intersect_memory::VaultConfig;
use intersect_protocol::{
    DispatchCommandParams, InspectWorkspaceParams, InspectWorkspaceResult, StartTrackParams,
};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, Stream, dictionary};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::{Semaphore, broadcast};
use tokio::time::timeout;

pub const FRAME_TIMEOUT: Duration = Duration::from_secs(20);

pub type Recorded = Arc<Mutex<Vec<CompletionRequest>>>;

pub fn tid(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}

pub fn skid(raw: &str) -> SubskillId {
    SubskillId::new(raw).unwrap()
}

pub fn sid(raw: &str) -> SourceId {
    SourceId::new(raw).unwrap()
}

pub fn fast() -> Arc<dyn LlmProvider> {
    Arc::new(MockLlmProvider::new())
}

pub fn daemon_options(dir: &Path, provider: Arc<dyn LlmProvider>, mock: bool) -> DaemonOptions {
    let mut options = DaemonOptions::new(dir, provider);
    options.socket_path = dir.join("intersect.sock");
    options.start_watcher = false;
    options.mock = mock;
    options
}

pub fn options(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> DaemonOptions {
    daemon_options(tmp.path(), provider, false)
}

pub fn mock_options(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> DaemonOptions {
    daemon_options(tmp.path(), provider, true)
}

pub async fn start_daemon(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> Daemon {
    Daemon::start(options(tmp, provider)).await.unwrap()
}

pub async fn start_rpc(tmp: &TempDir, mock: bool) -> (Daemon, RpcClient) {
    let daemon = Daemon::start(daemon_options(tmp.path(), fast(), mock))
        .await
        .unwrap();
    let client = RpcClient::connect(&daemon.handle()).await;
    (daemon, client)
}

pub async fn start_rpc_with_recorder(tmp: &TempDir, mock: bool) -> (Daemon, RpcClient, Recorded) {
    let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn LlmProvider> =
        Arc::new(MockLlmProvider::with_recorder(Arc::clone(&recorded)));
    let daemon = Daemon::start(daemon_options(tmp.path(), provider, mock))
        .await
        .unwrap();
    let client = RpcClient::connect(&daemon.handle()).await;
    (daemon, client, recorded)
}

pub async fn start_recorded(tmp: &TempDir, mock: bool) -> (Daemon, Recorded) {
    let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
    let provider: Arc<dyn LlmProvider> =
        Arc::new(MockLlmProvider::with_recorder(Arc::clone(&recorded)));
    let daemon = Daemon::start(daemon_options(tmp.path(), provider, mock))
        .await
        .unwrap();
    (daemon, recorded)
}

/// Blocks every model call until the test opens the gate.
pub struct GateProvider {
    inner: MockLlmProvider,
    gate: Arc<Semaphore>,
}

impl GateProvider {
    pub fn new(gate: Arc<Semaphore>) -> Self {
        Self {
            inner: MockLlmProvider::new(),
            gate,
        }
    }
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

pub fn gated(gate: Arc<Semaphore>) -> Arc<dyn LlmProvider> {
    Arc::new(GateProvider::new(gate))
}

pub struct SpyProvider {
    inner: MockLlmProvider,
    calls: AtomicUsize,
    requests: Mutex<Vec<CompletionRequest>>,
}

impl Default for SpyProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl SpyProvider {
    pub fn new() -> Self {
        Self {
            inner: MockLlmProvider::new(),
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().unwrap().clone()
    }

    pub fn prompts_for_role(&self, role: &str) -> Vec<String> {
        let marker = format!("ROLE={role}");
        self.requests()
            .into_iter()
            .filter(|request| {
                request
                    .dynamic_prompt
                    .lines()
                    .next()
                    .is_some_and(|line| line.trim() == marker)
            })
            .map(|request| request.dynamic_prompt)
            .collect()
    }

    pub fn last_tutor_prompt(&self) -> String {
        self.prompts_for_role("tutor")
            .pop()
            .expect("a tutor prompt was recorded")
    }
}

impl LlmProvider for SpyProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(req.clone());
            self.inner.complete(req).await
        })
    }
}

pub struct RpcClient {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next_id: u64,
    pub frames: Vec<Value>,
}

impl RpcClient {
    pub fn new(stream: DuplexStream) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
            frames: Vec::new(),
        }
    }

    pub async fn connect(handle: &DaemonHandle) -> Self {
        let (client, server) = tokio::io::duplex(64 * 1024);
        spawn_duplex_connection(handle, server);
        Self::new(client)
    }

    pub async fn write_frame(&mut self, frame: &Value) {
        let mut line = serde_json::to_string(frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
    }

    pub async fn read_frame(&mut self) -> Value {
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
    pub async fn call_with_notifications(
        &mut self,
        method: &str,
        params: Value,
    ) -> (Value, Vec<Value>) {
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

    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        self.call_with_notifications(method, params).await.0
    }

    pub async fn call_ok(&mut self, method: &str, params: Value) -> Value {
        let frame = self.call(method, params).await;
        if let Some(error) = frame.get("error") {
            panic!("request `{method}` failed: {error}");
        }
        frame["result"].clone()
    }

    pub async fn call_error(&mut self, method: &str, params: Value) -> Value {
        let frame = self.call(method, params).await;
        frame
            .get("error")
            .cloned()
            .unwrap_or_else(|| panic!("request `{method}` unexpectedly succeeded: {frame}"))
    }

    pub async fn notification(&mut self) -> Value {
        self.read_frame().await
    }
}

pub fn hash_config() -> VaultConfig {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "hash".into();
    config.embeddings.model = "hash".into();
    config.embeddings.dimensions = intersect_domain::HASH_EMBEDDING_DIMS;
    config
}

pub fn page_stream(text: &str) -> Stream {
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(text.as_bytes().to_vec())]),
            Operation::new("ET", vec![]),
        ],
    };
    Stream::new(dictionary! {}, content.encode().unwrap())
}

pub fn build_pdf(pages: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut kids = Vec::new();
    for text in pages {
        let content_id = doc.add_object(page_stream(text));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

pub fn chunk_ref(chunk: &SourceChunk) -> SourceChunkRef {
    SourceChunkRef {
        source_id: chunk.source_id.clone(),
        chunk_index: chunk.chunk_index,
        citation: chunk.citation.clone(),
        content_hash: chunk.content_hash.clone(),
    }
}

pub fn track_params(topic: &str) -> StartTrackParams {
    StartTrackParams {
        topic: Some(topic.into()),
        capture_id: None,
        target_level: None,
        ambiguous: false,
        source_ids: Vec::new(),
        topic_id: None,
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

pub async fn wait_for_idle(handle: &DaemonHandle, session_id: &SessionId) {
    let mut subscription = handle.subscribe(session_id).unwrap();
    if !subscription.status.busy {
        return;
    }
    loop {
        match timeout(Duration::from_secs(30), subscription.receiver.recv())
            .await
            .expect("session never went idle")
        {
            Ok(SessionEvent::Status(status)) if !status.busy => return,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => panic!("session stream closed: {err}"),
        }
    }
}

pub async fn wait_until(
    connection: &Connection,
    label: &str,
    mut predicate: impl FnMut(&InspectWorkspaceResult) -> bool,
) -> InspectWorkspaceResult {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let result = connection
            .inspect_workspace(InspectWorkspaceParams { session_id: None })
            .unwrap();
        if predicate(&result) && !result.busy {
            return result;
        }
        if Instant::now() > deadline {
            panic!(
                "timed out waiting for {label}; phase={:?} surface={:?} busy={}",
                result.phase, result.view.surface, result.busy
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn submit_connection(
    connection: &Connection,
    submission: UserSubmission,
) -> InspectWorkspaceResult {
    let before = connection
        .inspect_workspace(InspectWorkspaceParams { session_id: None })
        .unwrap()
        .view_seq;
    connection
        .dispatch_command(DispatchCommandParams::Bare(Command::SubmitAnswer {
            submission,
        }))
        .await
        .unwrap();
    wait_until(connection, "committed turn", |result| {
        result.view_seq > before
    })
    .await
}

pub async fn complete_diagnostic_connection(connection: &Connection) {
    let mut guard = 0;
    loop {
        let current = connection
            .inspect_workspace(InspectWorkspaceParams { session_id: None })
            .unwrap();
        if current.phase != TrackPhase::Diagnostic {
            break;
        }
        submit_connection(connection, idk_submission()).await;
        guard += 1;
        assert!(guard < 8, "diagnostic did not finish");
    }
    connection
        .dispatch_command(DispatchCommandParams::Bare(Command::ConfirmPlacement {
            override_focus: None,
        }))
        .await
        .unwrap();
    wait_until(connection, "deep study", |result| {
        result.phase == TrackPhase::DeepStudySession
    })
    .await;
}

pub fn answer(text: &str, confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "reasoning through the invariant".into(),
        final_answer: text.into(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

pub fn idk_submission() -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "not sure".into(),
        final_answer: "idk".into(),
        confidence_pct: ConfidencePct::new(20).unwrap(),
    }
}

pub async fn submit_runtime(rt: &mut SessionRuntime, submission: UserSubmission) {
    rt.dispatch(Command::SubmitAnswer { submission })
        .await
        .unwrap();
}

pub async fn finish_diagnostic_runtime(rt: &mut SessionRuntime) {
    while rt.state().phase == TrackPhase::Diagnostic {
        submit_runtime(rt, idk_submission()).await;
    }
    rt.dispatch(Command::ConfirmPlacement {
        override_focus: None,
    })
    .await
    .unwrap();
}
