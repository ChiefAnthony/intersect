//! Thin JSON-RPC client for `intersect daemon`.
//!
//! Every CLI command uses this path, either over a Unix socket or an in-memory duplex pair
//! started by `--embedded`. Responses are correlated by request id; notifications update the
//! cached view and busy state but are never treated as responses.

use std::path::{Path, PathBuf};
use std::process::{Command as ProcessCommand, Stdio};
use std::time::{Duration, Instant};

use intersect_daemon::{Daemon, DaemonOptions, McpBackend, spawn_duplex_connection};
use intersect_domain::{
    ActiveWorkspaceView, CaptureItem, CaptureStatus, Command, SessionId, SourceId,
};
use intersect_protocol::{
    AttachSessionParams, CreateCaptureParams, CreateCaptureResult, DetachSessionParams,
    DetachSessionResult, DispatchCommandEnvelope, DispatchCommandParams, DispatchCommandResult,
    GetKnowledgeFrontierParams, GetKnowledgeFrontierResult, GetSettingsParams,
    GetSourceOutlineParams, GetSourceOutlineResult, HelloParams, HelloResult, IngestSourceParams,
    IngestSourceResult, InspectWorkspaceParams, InspectWorkspaceResult, JsonRpcRequest,
    ListCapturesResult, ListParams, ListSessionsResult, ListSourcesResult, ListTopicsResult,
    LogMisconceptionParams, LogMisconceptionResult, OpenSurfaceParams, OpenSurfaceResult,
    PROTOCOL_VERSION, PlanBookParams, PlanBookResult, PreviewRemovalParams, RemovalPreview,
    RemovalResult, RemovalTarget, ResumeSessionParams, RpcError, SessionAccepted,
    SessionStatusParams, SettingsResult, StartReviewParams, StartTrackParams, UpdateSettingsParams,
    ViewUpdatedParams, methods,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("daemon I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("daemon protocol error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("daemon error {code}: {message}")]
    Rpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    #[error("the daemon closed the connection")]
    Closed,
    #[error("daemon startup failed: {0}")]
    Daemon(Box<intersect_daemon::DaemonError>),
    #[error("{0}")]
    Message(String),
}

impl From<intersect_daemon::DaemonError> for ClientError {
    fn from(error: intersect_daemon::DaemonError) -> Self {
        Self::Daemon(Box::new(error))
    }
}

impl ClientError {
    fn rpc(error: &Value) -> Self {
        Self::Rpc {
            code: error.get("code").and_then(Value::as_i64).unwrap_or(-32603),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("daemon error")
                .to_owned(),
            data: error.get("data").cloned(),
        }
    }

    pub fn data_kind(&self) -> Option<&str> {
        match self {
            Self::Rpc {
                data: Some(data), ..
            } => data.get("kind").and_then(Value::as_str),
            _ => None,
        }
    }

    fn is_protocol_mismatch(&self) -> bool {
        self.data_kind() == Some("protocol_mismatch")
    }
}

/// Flags forwarded to an auto-spawned daemon.
#[derive(Debug, Clone, Default)]
pub struct SpawnOptions {
    pub mock: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
}

pub struct DaemonClient {
    reader: Option<BufReader<Box<dyn AsyncRead + Unpin + Send>>>,
    writer: Option<Box<dyn AsyncWrite + Unpin + Send>>,
    next_id: u64,
    binding: Option<SessionId>,
    view: Option<ActiveWorkspaceView>,
    view_seq: u64,
    busy: bool,
    embedded: Option<Daemon>,
}

impl DaemonClient {
    fn from_stream<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            reader: Some(BufReader::new(Box::new(reader))),
            writer: Some(Box::new(writer)),
            next_id: 1,
            binding: None,
            view: None,
            view_seq: 0,
            busy: false,
            embedded: None,
        }
    }

    /// Connects to an existing Unix socket and performs `hello`.
    #[cfg(unix)]
    async fn try_connect(path: &Path) -> Result<Option<Self>, ClientError> {
        let stream = match tokio::net::UnixStream::connect(path).await {
            Ok(stream) => stream,
            Err(_) => return Ok(None),
        };
        let (reader, writer) = stream.into_split();
        let mut client = Self::from_stream(reader, writer);
        match tokio::time::timeout(Duration::from_secs(5), client.handshake("intersect-cli")).await
        {
            Ok(Ok(_)) => Ok(Some(client)),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(ClientError::Message(format!(
                "the daemon at `{}` did not answer hello",
                path.display()
            ))),
        }
    }

    /// Connects to a daemon that is already running; `None` when nothing answers.
    #[cfg(unix)]
    pub async fn connect_existing(socket_path: &Path) -> Result<Option<Self>, ClientError> {
        Self::try_connect(socket_path).await
    }

    /// Connects to a daemon, spawning a detached one if none answers.
    #[cfg(unix)]
    pub async fn connect_or_spawn(
        vault_path: &Path,
        socket_path: &Path,
        spawn: &SpawnOptions,
    ) -> Result<Self, ClientError> {
        if let Ok(Some(client)) = Self::try_connect(socket_path).await {
            return Ok(client);
        }
        spawn_daemon(vault_path, socket_path, spawn)?;

        let deadline = Instant::now() + Duration::from_secs(30);
        let mut last_error = None;
        loop {
            match Self::try_connect(socket_path).await {
                Ok(Some(client)) => return Ok(client),
                Ok(None) => {}
                Err(error) if error.is_protocol_mismatch() => return Err(error),
                Err(error) => last_error = Some(error),
            }
            if Instant::now() >= deadline {
                return Err(last_error.unwrap_or_else(|| {
                    ClientError::Message(format!(
                        "the daemon did not become ready at `{}`",
                        socket_path.display()
                    ))
                }));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// Starts an in-process daemon over an in-memory duplex pair (no socket, no vault lock).
    pub async fn connect_embedded(
        vault_path: &Path,
        socket_path: PathBuf,
        provider: std::sync::Arc<dyn intersect_agents::LlmProvider>,
        provider_id: Option<String>,
        model_override: Option<String>,
        start_watcher: bool,
        mock: bool,
    ) -> Result<Self, ClientError> {
        let mut options = DaemonOptions::new(vault_path, provider);
        options.provider_id = provider_id;
        options.socket_path = socket_path;
        options.model_override = model_override;
        options.start_watcher = start_watcher;
        options.acquire_vault_lock = false;
        options.reconcile = !intersect_daemon::daemon_lock_is_held(vault_path);
        options.mock = mock;
        let daemon = Daemon::start(options).await?;
        let (client, server) = tokio::io::duplex(64 * 1024);
        spawn_duplex_connection(&daemon.handle(), server);
        let (reader, writer) = tokio::io::split(client);
        let mut client = Self::from_stream(reader, writer);
        client.handshake("intersect-cli").await?;
        client.embedded = Some(daemon);
        Ok(client)
    }

    pub async fn handshake(&mut self, client_name: &str) -> Result<HelloResult, ClientError> {
        self.request(
            methods::HELLO,
            HelloParams {
                protocol_version: PROTOCOL_VERSION,
                client_name: client_name.into(),
            },
        )
        .await
    }

    pub async fn start_track(
        &mut self,
        params: StartTrackParams,
    ) -> Result<SessionAccepted, ClientError> {
        self.busy = true;
        let accepted: SessionAccepted = match self.request(methods::START_TRACK, params).await {
            Ok(accepted) => accepted,
            Err(error) => {
                self.busy = false;
                return Err(error);
            }
        };
        self.bind(accepted.session_id.clone(), accepted.view_seq);
        self.hydrate(&accepted.session_id).await?;
        Ok(accepted)
    }

    pub async fn ingest_source(
        &mut self,
        params: IngestSourceParams,
    ) -> Result<IngestSourceResult, ClientError> {
        self.request(methods::INGEST_SOURCE, params).await
    }

    pub async fn list_sources(&mut self) -> Result<ListSourcesResult, ClientError> {
        self.request(methods::LIST_SOURCES, ListParams {}).await
    }

    pub async fn get_source_outline(
        &mut self,
        source_id: &SourceId,
    ) -> Result<GetSourceOutlineResult, ClientError> {
        self.request(
            methods::GET_SOURCE_OUTLINE,
            GetSourceOutlineParams {
                source_id: source_id.clone(),
            },
        )
        .await
    }

    pub async fn plan_book(
        &mut self,
        params: PlanBookParams,
    ) -> Result<PlanBookResult, ClientError> {
        self.request(methods::PLAN_BOOK, params).await
    }

    pub async fn preview_removal(
        &mut self,
        target: &RemovalTarget,
    ) -> Result<RemovalPreview, ClientError> {
        self.request(
            methods::PREVIEW_REMOVAL,
            PreviewRemovalParams {
                target: target.clone(),
            },
        )
        .await
    }

    /// Deletes or starts over whatever `target` names, through the matching daemon method.
    pub async fn remove(&mut self, target: &RemovalTarget) -> Result<RemovalResult, ClientError> {
        match target {
            RemovalTarget::Topic {
                topic_id,
                delete_sources,
            } => {
                self.request(
                    methods::DELETE_TOPIC,
                    intersect_protocol::DeleteTopicParams {
                        topic_id: topic_id.clone(),
                        delete_sources: *delete_sources,
                    },
                )
                .await
            }
            RemovalTarget::ResetTopic { topic_id } => {
                self.request(
                    methods::RESET_TOPIC,
                    intersect_protocol::ResetTopicParams {
                        topic_id: topic_id.clone(),
                    },
                )
                .await
            }
            RemovalTarget::Session { session_id } => {
                self.request(
                    methods::DELETE_SESSION,
                    intersect_protocol::DeleteSessionParams {
                        session_id: session_id.clone(),
                    },
                )
                .await
            }
            RemovalTarget::Source { source_id } => {
                self.request(
                    methods::DELETE_SOURCE,
                    intersect_protocol::DeleteSourceParams {
                        source_id: source_id.clone(),
                    },
                )
                .await
            }
            RemovalTarget::Capture { capture_id } => {
                self.request(
                    methods::DELETE_CAPTURE,
                    intersect_protocol::DeleteCaptureParams {
                        capture_id: capture_id.clone(),
                    },
                )
                .await
            }
        }
    }

    pub async fn resume_session(
        &mut self,
        params: ResumeSessionParams,
    ) -> Result<SessionAccepted, ClientError> {
        self.busy = true;
        let accepted: SessionAccepted = match self.request(methods::RESUME_SESSION, params).await {
            Ok(accepted) => accepted,
            Err(error) => {
                self.busy = false;
                return Err(error);
            }
        };
        self.bind(accepted.session_id.clone(), accepted.view_seq);
        self.hydrate(&accepted.session_id).await?;
        Ok(accepted)
    }

    pub async fn start_review(
        &mut self,
        params: StartReviewParams,
    ) -> Result<SessionAccepted, ClientError> {
        self.busy = true;
        let accepted: SessionAccepted = match self.request(methods::START_REVIEW, params).await {
            Ok(accepted) => accepted,
            Err(error) => {
                self.busy = false;
                return Err(error);
            }
        };
        self.bind(accepted.session_id.clone(), accepted.view_seq);
        self.hydrate(&accepted.session_id).await?;
        Ok(accepted)
    }

    pub async fn attach_session(
        &mut self,
        session_id: SessionId,
    ) -> Result<SessionAccepted, ClientError> {
        self.busy = true;
        let accepted: SessionAccepted = match self
            .request(methods::ATTACH_SESSION, AttachSessionParams { session_id })
            .await
        {
            Ok(accepted) => accepted,
            Err(error) => {
                self.busy = false;
                return Err(error);
            }
        };
        self.bind(accepted.session_id.clone(), accepted.view_seq);
        self.hydrate(&accepted.session_id).await?;
        Ok(accepted)
    }

    pub async fn dispatch(
        &mut self,
        command: Command,
        expected_seq: Option<u64>,
    ) -> Result<DispatchCommandResult, ClientError> {
        self.busy = true;
        let params = match expected_seq {
            Some(expected_seq) => DispatchCommandParams::Envelope(DispatchCommandEnvelope {
                command,
                expected_seq: Some(expected_seq),
            }),
            None => DispatchCommandParams::Bare(command),
        };
        let result = match self.request(methods::DISPATCH_COMMAND, params).await {
            Ok(result) => result,
            Err(error) => {
                // A synchronous rejection (StaleView, Busy, validation) did not start a
                // cascade; refresh the cached busy state before returning the error.
                let _ = self.refresh().await;
                return Err(error);
            }
        };
        self.wait_idle().await?;
        self.refresh().await?;
        Ok(result)
    }

    pub async fn list_sessions(&mut self) -> Result<ListSessionsResult, ClientError> {
        self.request(methods::LIST_SESSIONS, ListParams {}).await
    }

    pub async fn list_topics(&mut self) -> Result<ListTopicsResult, ClientError> {
        self.request(methods::LIST_TOPICS, ListParams {}).await
    }

    pub async fn get_settings(&mut self) -> Result<SettingsResult, ClientError> {
        self.request(methods::GET_SETTINGS, GetSettingsParams {})
            .await
    }

    pub async fn update_settings(
        &mut self,
        params: UpdateSettingsParams,
    ) -> Result<SettingsResult, ClientError> {
        self.request(methods::UPDATE_SETTINGS, params).await
    }

    pub async fn list_captures(&mut self) -> Result<ListCapturesResult, ClientError> {
        self.request(methods::LIST_CAPTURES, ListParams {}).await
    }

    pub async fn inspect_workspace(
        &mut self,
        params: InspectWorkspaceParams,
    ) -> Result<InspectWorkspaceResult, ClientError> {
        self.request(methods::INSPECT_WORKSPACE, params).await
    }

    pub async fn get_knowledge_frontier(
        &mut self,
        params: GetKnowledgeFrontierParams,
    ) -> Result<GetKnowledgeFrontierResult, ClientError> {
        self.request(methods::GET_KNOWLEDGE_FRONTIER, params).await
    }

    pub async fn log_misconception(
        &mut self,
        params: LogMisconceptionParams,
    ) -> Result<LogMisconceptionResult, ClientError> {
        self.request(methods::LOG_MISCONCEPTION, params).await
    }

    pub async fn create_capture(
        &mut self,
        params: CreateCaptureParams,
    ) -> Result<CreateCaptureResult, ClientError> {
        self.request(methods::CREATE_CAPTURE, params).await
    }

    pub async fn open_surface(
        &mut self,
        params: OpenSurfaceParams,
    ) -> Result<OpenSurfaceResult, ClientError> {
        self.request(methods::OPEN_SURFACE, params).await
    }

    pub async fn detach(&mut self) -> Result<DetachSessionResult, ClientError> {
        let result = self
            .request(methods::DETACH_SESSION, DetachSessionParams {})
            .await?;
        self.binding = None;
        self.busy = false;
        Ok(result)
    }

    pub async fn pending_captures(&mut self) -> Result<Vec<CaptureItem>, ClientError> {
        let captures = self.list_captures().await?;
        Ok(captures
            .captures
            .into_iter()
            .filter(|capture| capture.status == CaptureStatus::Pending)
            .collect())
    }

    pub fn session_id(&self) -> Option<&SessionId> {
        self.binding.as_ref()
    }

    pub fn view(&self) -> Option<&ActiveWorkspaceView> {
        self.view.as_ref()
    }

    pub fn view_seq(&self) -> u64 {
        self.view_seq
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn is_finished(&self) -> bool {
        self.view
            .as_ref()
            .is_some_and(|view| view.header.phase == intersect_domain::TrackPhase::Completed)
    }

    pub fn is_paused(&self) -> bool {
        self.view.as_ref().is_some_and(|view| view.header.paused)
    }

    pub async fn shutdown(mut self) -> Result<(), ClientError> {
        self.reader.take();
        self.writer.take();
        if let Some(daemon) = self.embedded.take() {
            daemon.shutdown().await;
        }
        Ok(())
    }

    fn bind(&mut self, session_id: SessionId, view_seq: u64) {
        self.binding = Some(session_id);
        self.view_seq = view_seq;
        self.busy = true;
    }

    async fn hydrate(&mut self, session_id: &SessionId) -> Result<(), ClientError> {
        let mut saw_view = false;
        let mut saw_status = false;
        while !(saw_view && saw_status) {
            let frame = self.read_frame().await?;
            if is_view_for(&frame, session_id) {
                saw_view = true;
            }
            if is_status_for(&frame, session_id) {
                saw_status = true;
            }
        }
        self.wait_idle().await?;
        self.refresh().await
    }

    async fn refresh(&mut self) -> Result<(), ClientError> {
        let result: InspectWorkspaceResult = self
            .request(
                methods::INSPECT_WORKSPACE,
                InspectWorkspaceParams::default(),
            )
            .await?;
        self.binding = Some(result.session_id);
        self.view_seq = result.view_seq;
        self.busy = result.busy;
        self.view = Some(result.view);
        Ok(())
    }

    async fn wait_idle(&mut self) -> Result<(), ClientError> {
        if !self.busy {
            return Ok(());
        }
        let wait = async {
            loop {
                self.read_frame().await?;
                if !self.busy {
                    return Ok(());
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(600), wait)
            .await
            .map_err(|_| {
                ClientError::Message("timed out waiting for the session to settle".into())
            })?
    }

    async fn request<P: Serialize, R: DeserializeOwned>(
        &mut self,
        method: &str,
        params: P,
    ) -> Result<R, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let request = JsonRpcRequest::new(id, method, params);
        let line = serde_json::to_string(&request)?;
        self.write_line(&line).await?;
        loop {
            let frame = self.read_frame().await?;
            if frame.get("id") == Some(&serde_json::json!(id)) {
                if let Some(error) = frame.get("error") {
                    return Err(ClientError::rpc(error));
                }
                let result = frame.get("result").cloned().unwrap_or(Value::Null);
                return Ok(serde_json::from_value(result)?);
            }
        }
    }

    async fn write_line(&mut self, line: &str) -> Result<(), ClientError> {
        let writer = self.writer.as_mut().ok_or(ClientError::Closed)?;
        writer.write_all(line.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
        Ok(())
    }

    async fn read_frame(&mut self) -> Result<Value, ClientError> {
        let reader = self.reader.as_mut().ok_or(ClientError::Closed)?;
        let mut line = String::new();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            return Err(ClientError::Closed);
        }
        let frame: Value = serde_json::from_str(line.trim())?;
        self.observe(&frame);
        Ok(frame)
    }

    fn observe(&mut self, frame: &Value) {
        let Some(method) = frame.get("method").and_then(Value::as_str) else {
            return;
        };
        let params = &frame["params"];
        match method {
            methods::VIEW_UPDATED => {
                if let Ok(params) = serde_json::from_value::<ViewUpdatedParams>(params.clone())
                    && self.binding.as_ref() == Some(&params.session_id)
                {
                    self.view = Some(params.view);
                    self.view_seq = params.view_seq;
                }
            }
            methods::SESSION_STATUS => {
                if let Ok(params) = serde_json::from_value::<SessionStatusParams>(params.clone())
                    && self.binding.as_ref() == Some(&params.session_id)
                {
                    self.busy = params.busy;
                    self.view_seq = params.view_seq;
                }
            }
            _ => {}
        }
    }
}

fn client_err_to_rpc(err: ClientError) -> RpcError {
    if let ClientError::Rpc {
        data: Some(data), ..
    } = &err
        && let Ok(typed) = serde_json::from_value::<RpcError>(data.clone())
    {
        return typed;
    }
    RpcError::Internal {
        message: err.to_string(),
    }
}

impl McpBackend for DaemonClient {
    fn get_knowledge_frontier<'a>(
        &'a mut self,
        params: GetKnowledgeFrontierParams,
    ) -> intersect_daemon::mcp::BoxFuture<'a, Result<GetKnowledgeFrontierResult, RpcError>> {
        Box::pin(async move {
            DaemonClient::get_knowledge_frontier(self, params)
                .await
                .map_err(client_err_to_rpc)
        })
    }

    fn log_misconception<'a>(
        &'a mut self,
        params: LogMisconceptionParams,
    ) -> intersect_daemon::mcp::BoxFuture<'a, Result<LogMisconceptionResult, RpcError>> {
        Box::pin(async move {
            DaemonClient::log_misconception(self, params)
                .await
                .map_err(client_err_to_rpc)
        })
    }

    fn create_capture<'a>(
        &'a mut self,
        params: CreateCaptureParams,
    ) -> intersect_daemon::mcp::BoxFuture<'a, Result<CreateCaptureResult, RpcError>> {
        Box::pin(async move {
            DaemonClient::create_capture(self, params)
                .await
                .map_err(client_err_to_rpc)
        })
    }

    fn open_surface<'a>(
        &'a mut self,
        params: OpenSurfaceParams,
    ) -> intersect_daemon::mcp::BoxFuture<'a, Result<OpenSurfaceResult, RpcError>> {
        Box::pin(async move {
            DaemonClient::open_surface(self, params)
                .await
                .map_err(client_err_to_rpc)
        })
    }
}

fn is_view_for(frame: &Value, session_id: &SessionId) -> bool {
    frame.get("method").and_then(Value::as_str) == Some(methods::VIEW_UPDATED)
        && frame["params"]["session_id"] == serde_json::json!(session_id.as_str())
}

fn is_status_for(frame: &Value, session_id: &SessionId) -> bool {
    frame.get("method").and_then(Value::as_str) == Some(methods::SESSION_STATUS)
        && frame["params"]["session_id"] == serde_json::json!(session_id.as_str())
}

#[cfg(unix)]
fn spawn_daemon(
    vault_path: &Path,
    socket_path: &Path,
    options: &SpawnOptions,
) -> Result<(), ClientError> {
    let executable = std::env::current_exe()?;
    let mut command = ProcessCommand::new(executable);
    command
        .arg("daemon")
        .arg("--vault")
        .arg(vault_path)
        .arg("--socket")
        .arg(socket_path);
    if options.mock {
        command.arg("--mock");
    }
    if let Some(provider) = &options.provider {
        command.arg("--provider").arg(provider);
    }
    if let Some(model) = &options.model {
        command.arg("--model").arg(model);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command.spawn()?;
    Ok(())
}
