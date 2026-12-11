use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use intersect_domain::{Command, SessionId, SourceId};
use intersect_protocol::{
    AUTO_EMBEDDER, AttachSessionParams, BackfillEmbeddingsParams, BackfillEmbeddingsResult,
    CreateCaptureParams, CreateCaptureResult, DetachSessionParams, DetachSessionResult,
    DispatchCommandParams, GetSettingsParams, GetSourceOutlineParams, GetSourceOutlineResult,
    HelloParams, HelloResult, IngestSourceParams, IngestSourceResult, InspectWorkspaceParams,
    InspectWorkspaceResult, JSONRPC_VERSION, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    ListModelsParams, ListModelsResult, ListParams, PROTOCOL_VERSION, PlanBookParams,
    PlanBookResult, PreviewRemovalParams, RebuildVaultParams, RebuildVaultResult, RemovalPreview,
    RemovalResult, RemovalTarget, RequestId, ResumeSessionParams, RpcError, SessionAccepted,
    SessionClosedParams, SessionStatusParams, SetApiKeyParams, SettingsResult, StartReviewParams,
    StartTrackParams, UpdateSettingsParams, ViewUpdatedParams, methods,
};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc as tokio_mpsc;

use super::{
    ConnectionStatus, MaintenanceAction, ResponseError, TransportError, TransportEvent,
    WorkspaceTransport,
};
use crate::launcher::{
    DaemonCommand, ProcessDaemonSystem, SpawnWait, backoff_delay, ensure_daemon,
    stop_outdated_daemon,
};

/// `hello` must be the first request on a connection, so it owns the lowest id.
const HELLO_REQUEST_ID: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonEndpoint {
    /// Connect to a Unix socket, auto-spawning `command` when nothing answers.
    UnixSocket {
        path: PathBuf,
        command: Option<DaemonCommand>,
    },
    /// Spawn the daemon as a child process and talk over its pipes.
    Stdio { command: DaemonCommand },
}

/// Request bookkeeping shared by the UI-facing transport and its I/O thread.
struct IoState {
    next_id: AtomicU64,
    pending: Mutex<HashMap<RequestId, PendingKind>>,
    last_session: Mutex<Option<SessionId>>,
    /// Bounds the attach/resume ping-pong when several clients reopen one session at once.
    reconnect_attempts: Mutex<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingKind {
    Dispatch,
    Attach,
    StartTrack,
    ResumeSession,
    StartReview,
    ListSessions,
    ListCaptures,
    ListTopics,
    ListSources,
    GetSourceOutline(SourceId),
    GetSettings,
    UpdateSettings,
    ListModels(String),
    SetApiKey,
    IngestSource,
    PlanBook,
    CreateCapture,
    RebuildVault,
    BackfillEmbeddings,
    Detach,
    PreviewRemoval,
    Remove,
    ReconnectAttach,
    ReconnectResume,
    ReconnectAttachRetry,
    ReconnectInspect,
}

impl IoState {
    fn new() -> Self {
        Self {
            next_id: AtomicU64::new(HELLO_REQUEST_ID + 1),
            pending: Mutex::new(HashMap::new()),
            last_session: Mutex::new(None),
            reconnect_attempts: Mutex::new(0),
        }
    }

    fn reconnect_retry(&self) -> bool {
        let Ok(mut attempts) = self.reconnect_attempts.lock() else {
            return false;
        };
        *attempts += 1;
        *attempts <= 40
    }

    fn reset_reconnect_attempts(&self) {
        if let Ok(mut attempts) = self.reconnect_attempts.lock() {
            *attempts = 0;
        }
    }
}

/// A frame decoded with the shared `intersect-protocol` types. The transport never
/// hand-rolls a wire shape; every variant wraps the crate's own type.
#[derive(Debug, Clone, PartialEq)]
enum WireFrame {
    Request(JsonRpcRequest<serde_json::Value>),
    Response(JsonRpcResponse<serde_json::Value>),
    ViewUpdated(JsonRpcNotification<ViewUpdatedParams>),
    SessionStatus(JsonRpcNotification<SessionStatusParams>),
    SessionClosed(JsonRpcNotification<SessionClosedParams>),
    Notification(JsonRpcNotification<serde_json::Value>),
}

fn hello_request() -> JsonRpcRequest<HelloParams> {
    JsonRpcRequest::new(
        HELLO_REQUEST_ID,
        methods::HELLO,
        HelloParams {
            protocol_version: PROTOCOL_VERSION,
            client_name: "rune-desktop".to_owned(),
        },
    )
}

fn request_line<P: serde::Serialize>(id: RequestId, method: &str, params: P) -> Option<String> {
    let request = JsonRpcRequest::new(id, method, params);
    let mut line = serde_json::to_string(&request).ok()?;
    line.push('\n');
    Some(line)
}

/// JSON-RPC 2.0 + NDJSON client over a Unix socket or a child daemon's pipes. Reconnects with
/// capped backoff and re-runs `hello` + `attach_session` for the last bound session.
pub struct DaemonRpcTransport {
    outbound: tokio_mpsc::UnboundedSender<String>,
    inbound: Mutex<mpsc::Receiver<TransportEvent>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    status: Arc<Mutex<ConnectionStatus>>,
    io: Arc<IoState>,
}

impl DaemonRpcTransport {
    pub fn connect(endpoint: DaemonEndpoint) -> Self {
        let (out_tx, out_rx) = tokio_mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::channel::<TransportEvent>();
        let waker: Arc<Mutex<Option<rune::Waker>>> = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(ConnectionStatus::Connecting));
        let io = Arc::new(IoState::new());

        let waker_bg = Arc::clone(&waker);
        let status_bg = Arc::clone(&status);
        let io_bg = Arc::clone(&io);

        std::thread::Builder::new()
            .name("intersect-daemon-rpc".to_owned())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        emit_status(
                            &in_tx,
                            &status_bg,
                            &waker_bg,
                            ConnectionStatus::Disconnected {
                                reason: format!("tokio init failed: {e}"),
                            },
                        );
                        return;
                    }
                };
                rt.block_on(run_io_loop(
                    endpoint, out_rx, in_tx, status_bg, waker_bg, io_bg,
                ));
            })
            .expect("spawn daemon rpc thread");

        Self {
            outbound: out_tx,
            inbound: Mutex::new(in_rx),
            waker,
            status,
            io,
        }
    }

    fn require_connected(&self) -> Result<(), TransportError> {
        match self.status() {
            ConnectionStatus::Connected => Ok(()),
            other => Err(TransportError::Disconnected(other.label())),
        }
    }

    fn send_request<P: serde::Serialize>(
        &self,
        method: &str,
        params: P,
        kind: PendingKind,
    ) -> Result<RequestId, TransportError> {
        self.require_connected()?;
        let id = RequestId::Number(self.io.next_id.fetch_add(1, Ordering::Relaxed));
        let mut line = request_line(id.clone(), method, params).ok_or_else(|| {
            TransportError::Serialization("request is not serializable".to_owned())
        })?;
        line.push('\n');
        if let Ok(mut pending) = self.io.pending.lock() {
            pending.insert(id.clone(), kind);
        }
        match self.outbound.send(line) {
            Ok(()) => Ok(id),
            Err(_) => {
                if let Ok(mut pending) = self.io.pending.lock() {
                    pending.remove(&id);
                }
                Err(TransportError::Disconnected(
                    "daemon writer closed".to_owned(),
                ))
            }
        }
    }
}

impl WorkspaceTransport for DaemonRpcTransport {
    fn dispatch(&self, cmd: Command) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::DISPATCH_COMMAND,
            DispatchCommandParams::Bare(cmd),
            PendingKind::Dispatch,
        )
    }

    fn attach_session(&self, session_id: SessionId) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::ATTACH_SESSION,
            AttachSessionParams { session_id },
            PendingKind::Attach,
        )
    }

    fn list_sessions(&self) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::LIST_SESSIONS,
            ListParams {},
            PendingKind::ListSessions,
        )
    }

    fn list_captures(&self) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::LIST_CAPTURES,
            ListParams {},
            PendingKind::ListCaptures,
        )
    }

    fn list_topics(&self) -> Result<RequestId, TransportError> {
        self.send_request(methods::LIST_TOPICS, ListParams {}, PendingKind::ListTopics)
    }

    fn list_sources(&self) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::LIST_SOURCES,
            ListParams {},
            PendingKind::ListSources,
        )
    }

    fn get_source_outline(&self, source_id: SourceId) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::GET_SOURCE_OUTLINE,
            GetSourceOutlineParams {
                source_id: source_id.clone(),
            },
            PendingKind::GetSourceOutline(source_id),
        )
    }

    fn get_settings(&self) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::GET_SETTINGS,
            GetSettingsParams {},
            PendingKind::GetSettings,
        )
    }

    fn list_models(&self, provider: &str) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::LIST_MODELS,
            ListModelsParams {
                provider: provider.to_owned(),
            },
            PendingKind::ListModels(provider.to_owned()),
        )
    }

    fn set_api_key(&self, params: SetApiKeyParams) -> Result<RequestId, TransportError> {
        self.send_request(methods::SET_API_KEY, params, PendingKind::SetApiKey)
    }

    fn update_settings(&self, params: UpdateSettingsParams) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::UPDATE_SETTINGS,
            params,
            PendingKind::UpdateSettings,
        )
    }

    fn ingest_source(&self, params: IngestSourceParams) -> Result<RequestId, TransportError> {
        self.send_request(methods::INGEST_SOURCE, params, PendingKind::IngestSource)
    }

    fn plan_book(&self, params: PlanBookParams) -> Result<RequestId, TransportError> {
        self.send_request(methods::PLAN_BOOK, params, PendingKind::PlanBook)
    }

    fn create_capture(&self, params: CreateCaptureParams) -> Result<RequestId, TransportError> {
        self.send_request(methods::CREATE_CAPTURE, params, PendingKind::CreateCapture)
    }

    fn rebuild_vault(&self) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::REBUILD_VAULT,
            RebuildVaultParams {},
            PendingKind::RebuildVault,
        )
    }

    fn backfill_embeddings(&self) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::BACKFILL_EMBEDDINGS,
            BackfillEmbeddingsParams {
                embedder: Some(AUTO_EMBEDDER.to_owned()),
            },
            PendingKind::BackfillEmbeddings,
        )
    }

    fn preview_removal(&self, target: RemovalTarget) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::PREVIEW_REMOVAL,
            PreviewRemovalParams { target },
            PendingKind::PreviewRemoval,
        )
    }

    fn remove(&self, target: RemovalTarget) -> Result<RequestId, TransportError> {
        let kind = PendingKind::Remove;
        match target {
            RemovalTarget::Topic {
                topic_id,
                delete_sources,
            } => self.send_request(
                methods::DELETE_TOPIC,
                intersect_protocol::DeleteTopicParams {
                    topic_id,
                    delete_sources,
                },
                kind,
            ),
            RemovalTarget::ResetTopic { topic_id } => self.send_request(
                methods::RESET_TOPIC,
                intersect_protocol::ResetTopicParams { topic_id },
                kind,
            ),
            RemovalTarget::Session { session_id } => self.send_request(
                methods::DELETE_SESSION,
                intersect_protocol::DeleteSessionParams { session_id },
                kind,
            ),
            RemovalTarget::Source { source_id } => self.send_request(
                methods::DELETE_SOURCE,
                intersect_protocol::DeleteSourceParams { source_id },
                kind,
            ),
            RemovalTarget::Capture { capture_id } => self.send_request(
                methods::DELETE_CAPTURE,
                intersect_protocol::DeleteCaptureParams { capture_id },
                kind,
            ),
        }
    }

    fn start_track(&self, params: StartTrackParams) -> Result<RequestId, TransportError> {
        self.send_request(methods::START_TRACK, params, PendingKind::StartTrack)
    }

    fn resume_session(&self, session_id: Option<SessionId>) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::RESUME_SESSION,
            ResumeSessionParams { session_id },
            PendingKind::ResumeSession,
        )
    }

    fn start_review(&self, quick: bool) -> Result<RequestId, TransportError> {
        self.send_request(
            methods::START_REVIEW,
            StartReviewParams { quick },
            PendingKind::StartReview,
        )
    }

    fn detach_session(&self) -> Result<RequestId, TransportError> {
        if let Ok(mut slot) = self.io.last_session.lock() {
            *slot = None;
        }
        self.send_request(
            methods::DETACH_SESSION,
            DetachSessionParams {},
            PendingKind::Detach,
        )
    }

    fn try_recv(&self) -> Option<TransportEvent> {
        self.inbound.lock().ok()?.try_recv().ok()
    }

    fn set_waker(&self, waker: rune::Waker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(waker);
        }
    }

    fn status(&self) -> ConnectionStatus {
        self.status
            .lock()
            .map(|s| s.clone())
            .unwrap_or(ConnectionStatus::Disconnected {
                reason: "status lock poisoned".to_owned(),
            })
    }
}

fn wake_ui(waker: &Arc<Mutex<Option<rune::Waker>>>) {
    if let Ok(guard) = waker.lock()
        && let Some(wake) = guard.as_ref()
    {
        wake();
    }
}

fn emit_event(
    in_tx: &mpsc::Sender<TransportEvent>,
    waker: &Arc<Mutex<Option<rune::Waker>>>,
    ev: TransportEvent,
) {
    let _ = in_tx.send(ev);
    wake_ui(waker);
}

fn emit_status(
    in_tx: &mpsc::Sender<TransportEvent>,
    status: &Arc<Mutex<ConnectionStatus>>,
    waker: &Arc<Mutex<Option<rune::Waker>>>,
    next: ConnectionStatus,
) {
    if let Ok(mut guard) = status.lock() {
        *guard = next.clone();
    }
    emit_event(in_tx, waker, TransportEvent::ConnectionChanged(next));
}

/// Decode one NDJSON line with the shared protocol types.
///
/// Requests are decoded too so the golden-fixture test can exercise every frame in
/// `crates/intersect-protocol/tests/fixtures/` through this one path.
fn decode_frame(line: &str) -> Result<Option<WireFrame>, String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let value: serde_json::Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON: {e}"))?;
    let object = value
        .as_object()
        .ok_or_else(|| "frame is not a JSON object".to_owned())?;
    if object.get("jsonrpc").and_then(|v| v.as_str()) != Some(JSONRPC_VERSION) {
        return Err("frame is not JSON-RPC 2.0".to_owned());
    }

    if object.contains_key("method") {
        if object.contains_key("id") {
            return serde_json::from_value::<JsonRpcRequest<serde_json::Value>>(value)
                .map(WireFrame::Request)
                .map(Some)
                .map_err(|e| format!("invalid request frame: {e}"));
        }
        let method = object
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        return match method {
            methods::VIEW_UPDATED => {
                serde_json::from_value::<JsonRpcNotification<ViewUpdatedParams>>(value)
                    .map(WireFrame::ViewUpdated)
                    .map(Some)
                    .map_err(|e| format!("invalid view_updated frame: {e}"))
            }
            methods::SESSION_STATUS => {
                serde_json::from_value::<JsonRpcNotification<SessionStatusParams>>(value)
                    .map(WireFrame::SessionStatus)
                    .map(Some)
                    .map_err(|e| format!("invalid session_status frame: {e}"))
            }
            methods::SESSION_CLOSED => {
                serde_json::from_value::<JsonRpcNotification<SessionClosedParams>>(value)
                    .map(WireFrame::SessionClosed)
                    .map(Some)
                    .map_err(|e| format!("invalid session_closed frame: {e}"))
            }
            _ => serde_json::from_value::<JsonRpcNotification<serde_json::Value>>(value)
                .map(WireFrame::Notification)
                .map(Some)
                .map_err(|e| format!("invalid notification frame: {e}")),
        };
    }

    if object.contains_key("id") {
        return serde_json::from_value::<JsonRpcResponse<serde_json::Value>>(value)
            .map(WireFrame::Response)
            .map(Some)
            .map_err(|e| format!("invalid response frame: {e}"));
    }

    Err("frame is neither a request, a response, nor a notification".to_owned())
}

/// A decoded frame plus an optional follow-up request the transport must write. The only
/// follow-up is the re-attach fallback: a restarted daemon answers `attach_session` with
/// `NotFound`, and only `resume_session` can reopen the session from its event log.
fn transport_event(frame: WireFrame, io: &IoState) -> (Option<TransportEvent>, Option<String>) {
    match frame {
        WireFrame::ViewUpdated(notification) => (
            Some(TransportEvent::ViewUpdated {
                view: notification.params.view,
                is_header_only: notification.params.header_only,
                view_seq: notification.params.view_seq,
            }),
            None,
        ),
        WireFrame::SessionStatus(notification) => (
            Some(TransportEvent::SessionStatus {
                busy: notification.params.busy,
                view_seq: notification.params.view_seq,
                error: notification.params.error,
            }),
            None,
        ),
        WireFrame::SessionClosed(notification) => (
            Some(TransportEvent::SessionClosed(notification.params)),
            None,
        ),
        WireFrame::Response(response) => response_event(response, io),
        WireFrame::Notification(_) | WireFrame::Request(_) => (None, None),
    }
}

fn reconnect_resume_line(io: &IoState) -> Option<String> {
    reconnect_session_line(io, PendingKind::ReconnectResume, methods::RESUME_SESSION)
}

fn reconnect_attach_line(io: &IoState) -> Option<String> {
    reconnect_session_line(
        io,
        PendingKind::ReconnectAttachRetry,
        methods::ATTACH_SESSION,
    )
}

/// `resume_session` binds without sending a snapshot, so hydrate explicitly. The snapshot
/// carries the same `view_seq`, which lets the draft rule keep the learner's draft.
fn reconnect_inspect_line(io: &IoState, session_id: SessionId) -> Option<String> {
    let id = RequestId::Number(io.next_id.fetch_add(1, Ordering::Relaxed));
    io.pending
        .lock()
        .ok()?
        .insert(id.clone(), PendingKind::ReconnectInspect);
    request_line(
        id,
        methods::INSPECT_WORKSPACE,
        InspectWorkspaceParams {
            session_id: Some(session_id),
        },
    )
}

fn reconnect_session_line(io: &IoState, kind: PendingKind, method: &str) -> Option<String> {
    let session_id = io
        .last_session
        .lock()
        .ok()
        .and_then(|session| session.clone())?;
    let id = RequestId::Number(io.next_id.fetch_add(1, Ordering::Relaxed));
    io.pending.lock().ok()?.insert(id.clone(), kind);
    if method == methods::RESUME_SESSION {
        request_line(
            id,
            method,
            ResumeSessionParams {
                session_id: Some(session_id),
            },
        )
    } else {
        request_line(id, method, AttachSessionParams { session_id })
    }
}

fn response_event(
    response: JsonRpcResponse<serde_json::Value>,
    io: &IoState,
) -> (Option<TransportEvent>, Option<String>) {
    if response.id == RequestId::Number(HELLO_REQUEST_ID) {
        return (hello_response_event(response), None);
    }
    let id = response.id;
    let Some(kind) = io
        .pending
        .lock()
        .ok()
        .and_then(|mut pending| pending.remove(&id))
    else {
        return (None, None);
    };

    if let Some(error) = response.error {
        let error = match error.data {
            Some(typed) => ResponseError::Typed(typed),
            None => ResponseError::Message(error.message),
        };
        return match kind {
            PendingKind::Dispatch => (
                Some(TransportEvent::Response {
                    id,
                    error: Some(error),
                }),
                None,
            ),
            PendingKind::ReconnectAttach => {
                if matches!(&error, ResponseError::Typed(RpcError::NotFound { .. }))
                    && io.reconnect_retry()
                    && let Some(line) = reconnect_resume_line(io)
                {
                    return (None, Some(line));
                }
                (Some(reconnect_error("re-attach", &error)), None)
            }
            PendingKind::ReconnectResume => {
                // Another client may have reopened the session first. The daemon reports
                // either `Internal { "already open" }` or `SessionHeld`; attaching now
                // succeeds because this daemon already holds the session.
                let reopened_elsewhere =
                    matches!(&error, ResponseError::Typed(RpcError::SessionHeld { .. }))
                        || matches!(
                            &error,
                            ResponseError::Typed(RpcError::Internal { message })
                                if message.contains("already open")
                        );
                if reopened_elsewhere
                    && io.reconnect_retry()
                    && let Some(line) = reconnect_attach_line(io)
                {
                    return (None, Some(line));
                }
                (Some(reconnect_error("reopen", &error)), None)
            }
            PendingKind::ReconnectAttachRetry => {
                // The other client may still be installing the session. Resume again; its
                // eventual `SessionHeld` sends us back to attach.
                if matches!(&error, ResponseError::Typed(RpcError::NotFound { .. }))
                    && io.reconnect_retry()
                    && let Some(line) = reconnect_resume_line(io)
                {
                    return (None, Some(line));
                }
                (Some(reconnect_error("re-attach", &error)), None)
            }
            PendingKind::GetSourceOutline(source_id) => (
                // An older daemon or a source without sections simply has no chooser.
                Some(TransportEvent::SourceOutlineUnavailable(source_id)),
                None,
            ),
            // An older daemon has no settings; the Study Desk simply shows no provider line.
            PendingKind::GetSettings => (Some(TransportEvent::SettingsUnavailable), None),
            PendingKind::UpdateSettings => {
                (Some(TransportEvent::SettingsUpdateFailed(error)), None)
            }
            PendingKind::ListModels(provider) => {
                (Some(TransportEvent::ModelsUnavailable(provider)), None)
            }
            PendingKind::SetApiKey => (Some(TransportEvent::ApiKeyFailed(error)), None),
            PendingKind::IngestSource => (Some(TransportEvent::SourceIngestFailed(error)), None),
            PendingKind::PlanBook => (Some(TransportEvent::BookPlanFailed(error)), None),
            PendingKind::PreviewRemoval => {
                (Some(TransportEvent::RemovalPreviewFailed(error)), None)
            }
            PendingKind::Remove => (Some(TransportEvent::RemovalFailed(error)), None),
            PendingKind::CreateCapture => (Some(TransportEvent::CaptureFailed(error)), None),
            PendingKind::RebuildVault => (
                Some(TransportEvent::MaintenanceFailed {
                    action: MaintenanceAction::RebuildIndex,
                    error,
                }),
                None,
            ),
            PendingKind::BackfillEmbeddings => (
                Some(TransportEvent::MaintenanceFailed {
                    action: MaintenanceAction::BackfillEmbeddings,
                    error,
                }),
                None,
            ),
            _ => (Some(TransportEvent::RequestFailed(error)), None),
        };
    }

    let Some(result) = response.result else {
        return (
            Some(TransportEvent::Error(format!(
                "daemon returned no result for request {id:?}"
            ))),
            None,
        );
    };

    match kind {
        PendingKind::Dispatch => (Some(TransportEvent::Response { id, error: None }), None),
        PendingKind::ReconnectAttach
        | PendingKind::ReconnectResume
        | PendingKind::ReconnectAttachRetry => {
            match serde_json::from_value::<SessionAccepted>(result) {
                Ok(accepted) => {
                    io.reset_reconnect_attempts();
                    if let Ok(mut slot) = io.last_session.lock() {
                        *slot = Some(accepted.session_id.clone());
                    }
                    let followup = if matches!(
                        kind,
                        PendingKind::ReconnectResume | PendingKind::ReconnectAttachRetry
                    ) {
                        reconnect_inspect_line(io, accepted.session_id.clone())
                    } else {
                        None
                    };
                    (Some(TransportEvent::SessionBound(accepted)), followup)
                }
                Err(error) => (
                    Some(TransportEvent::Error(format!(
                        "invalid session result: {error}"
                    ))),
                    None,
                ),
            }
        }
        PendingKind::ReconnectInspect => {
            match serde_json::from_value::<InspectWorkspaceResult>(result) {
                Ok(inspected) => (
                    Some(TransportEvent::ViewUpdated {
                        view: inspected.view,
                        is_header_only: false,
                        view_seq: inspected.view_seq,
                    }),
                    None,
                ),
                Err(error) => (
                    Some(TransportEvent::Error(format!(
                        "invalid workspace snapshot: {error}"
                    ))),
                    None,
                ),
            }
        }
        PendingKind::Attach
        | PendingKind::StartTrack
        | PendingKind::ResumeSession
        | PendingKind::StartReview => match serde_json::from_value::<SessionAccepted>(result) {
            Ok(accepted) => {
                if let Ok(mut slot) = io.last_session.lock() {
                    *slot = Some(accepted.session_id.clone());
                }
                (Some(TransportEvent::SessionBound(accepted)), None)
            }
            Err(error) => (
                Some(TransportEvent::Error(format!(
                    "invalid session result: {error}"
                ))),
                None,
            ),
        },
        PendingKind::ListSessions => (map_result(result, TransportEvent::SessionsListed), None),
        PendingKind::ListCaptures => (map_result(result, TransportEvent::CapturesListed), None),
        PendingKind::ListTopics => (map_result(result, TransportEvent::TopicsListed), None),
        PendingKind::ListSources => (map_result(result, TransportEvent::SourcesListed), None),
        PendingKind::GetSourceOutline(_) => (
            map_result::<GetSourceOutlineResult>(result, TransportEvent::SourceOutlineLoaded),
            None,
        ),
        PendingKind::GetSettings => (
            map_result::<SettingsResult>(result, TransportEvent::SettingsLoaded),
            None,
        ),
        PendingKind::UpdateSettings => (
            map_result::<SettingsResult>(result, TransportEvent::SettingsUpdated),
            None,
        ),
        PendingKind::ListModels(_) => (
            map_result::<ListModelsResult>(result, TransportEvent::ModelsListed),
            None,
        ),
        PendingKind::SetApiKey => (
            map_result::<SettingsResult>(result, TransportEvent::ApiKeySaved),
            None,
        ),
        PendingKind::IngestSource => (
            map_result::<IngestSourceResult>(result, TransportEvent::SourceIngested),
            None,
        ),
        PendingKind::PlanBook => (
            map_result::<PlanBookResult>(result, TransportEvent::BookPlanned),
            None,
        ),
        PendingKind::CreateCapture => (
            map_result::<CreateCaptureResult>(result, TransportEvent::CaptureCreated),
            None,
        ),
        PendingKind::PreviewRemoval => (
            map_result::<RemovalPreview>(result, TransportEvent::RemovalPreviewed),
            None,
        ),
        PendingKind::Remove => (
            map_result::<RemovalResult>(result, TransportEvent::RemovalDone),
            None,
        ),
        PendingKind::RebuildVault => (
            map_result::<RebuildVaultResult>(result, TransportEvent::VaultRebuilt),
            None,
        ),
        PendingKind::BackfillEmbeddings => (
            map_result::<BackfillEmbeddingsResult>(result, TransportEvent::EmbeddingsBackfilled),
            None,
        ),
        PendingKind::Detach => match serde_json::from_value::<DetachSessionResult>(result) {
            Ok(detached) => {
                if let Ok(mut slot) = io.last_session.lock() {
                    *slot = None;
                }
                (
                    Some(TransportEvent::SessionDetached(detached.session_id)),
                    None,
                )
            }
            Err(error) => (
                Some(TransportEvent::Error(format!(
                    "invalid detach result: {error}"
                ))),
                None,
            ),
        },
    }
}

fn reconnect_error(action: &str, error: &ResponseError) -> TransportEvent {
    match error {
        ResponseError::Message(message) => {
            TransportEvent::Error(format!("could not {action} the session: {message}"))
        }
        ResponseError::Typed(error) => {
            TransportEvent::Error(format!("could not {action} the session: {error}"))
        }
    }
}

fn map_result<T: serde::de::DeserializeOwned>(
    result: serde_json::Value,
    map: impl FnOnce(T) -> TransportEvent,
) -> Option<TransportEvent> {
    match serde_json::from_value(result) {
        Ok(value) => Some(map(value)),
        Err(error) => Some(TransportEvent::Error(format!(
            "invalid daemon result: {error}"
        ))),
    }
}

fn hello_response_event(response: JsonRpcResponse<serde_json::Value>) -> Option<TransportEvent> {
    if let Some(error) = response.error {
        return match error.data {
            Some(RpcError::ProtocolMismatch {
                client_version,
                server_version,
            }) => Some(TransportEvent::ProtocolMismatch {
                client_version,
                server_version,
            }),
            _ => Some(TransportEvent::Error(error.message)),
        };
    }
    let result = response.result?;
    match serde_json::from_value::<HelloResult>(result) {
        Ok(hello) if hello.protocol_version == PROTOCOL_VERSION => None,
        Ok(hello) => Some(TransportEvent::ProtocolMismatch {
            client_version: PROTOCOL_VERSION,
            server_version: hello.protocol_version,
        }),
        Err(error) => Some(TransportEvent::Error(format!(
            "invalid hello response: {error}"
        ))),
    }
}

fn parse_ndjson_line(line: &str, io: &IoState) -> (Option<TransportEvent>, Option<String>) {
    match decode_frame(line) {
        Ok(Some(frame)) => transport_event(frame, io),
        Ok(None) => (None, None),
        Err(e) => (
            Some(TransportEvent::Error(format!(
                "invalid daemon NDJSON frame: {e}"
            ))),
            None,
        ),
    }
}

fn handshake_lines(io: &IoState) -> Vec<String> {
    io.reset_reconnect_attempts();
    let mut lines = Vec::with_capacity(2);
    if let Ok(mut line) = serde_json::to_string(&hello_request()) {
        line.push('\n');
        lines.push(line);
    }
    let last_session = io
        .last_session
        .lock()
        .ok()
        .and_then(|session| session.clone());
    if let Some(session_id) = last_session {
        let id = RequestId::Number(io.next_id.fetch_add(1, Ordering::Relaxed));
        if let Ok(mut pending) = io.pending.lock() {
            pending.insert(id.clone(), PendingKind::ReconnectAttach);
        }
        if let Some(line) = request_line(
            id,
            methods::ATTACH_SESSION,
            AttachSessionParams { session_id },
        ) {
            lines.push(line);
        }
    }
    lines
}

async fn run_io_loop(
    endpoint: DaemonEndpoint,
    out_rx: tokio_mpsc::UnboundedReceiver<String>,
    in_tx: mpsc::Sender<TransportEvent>,
    status: Arc<Mutex<ConnectionStatus>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    io: Arc<IoState>,
) {
    match endpoint {
        DaemonEndpoint::UnixSocket { path, command } => {
            run_socket(path, command, out_rx, in_tx, status, waker, io).await;
        }
        DaemonEndpoint::Stdio { command } => {
            run_stdio(command, out_rx, in_tx, status, waker, io).await;
        }
    }
}

async fn run_socket(
    path: PathBuf,
    command: Option<DaemonCommand>,
    mut out_rx: tokio_mpsc::UnboundedReceiver<String>,
    in_tx: mpsc::Sender<TransportEvent>,
    status: Arc<Mutex<ConnectionStatus>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    io: Arc<IoState>,
) {
    let mut attempt = 0u32;
    let mut spawn_attempted = false;
    loop {
        if let Some(command) = command.as_ref()
            && !spawn_attempted
        {
            spawn_attempted = true;
            if let Some(vault) = &command.replaces_in {
                stop_outdated_daemon(&command.program, vault, &path);
            }
            if let Err(reason) =
                ensure_daemon(&path, command, &ProcessDaemonSystem, SpawnWait::default())
            {
                log_connection_detail("could not start the study daemon", &reason);
                emit_status(
                    &in_tx,
                    &status,
                    &waker,
                    ConnectionStatus::Disconnected {
                        reason: "the study daemon did not start".to_owned(),
                    },
                );
            }
        }

        match tokio::net::UnixStream::connect(&path).await {
            Ok(stream) => {
                attempt = 0;
                let handshake = handshake_lines(&io);
                emit_status(&in_tx, &status, &waker, ConnectionStatus::Connected);
                let (read_half, write_half) = stream.into_split();
                let end = run_connection(
                    write_half,
                    read_half,
                    handshake,
                    &mut out_rx,
                    &in_tx,
                    &waker,
                    &io,
                )
                .await;
                if let Ok(mut pending) = io.pending.lock() {
                    pending.clear();
                }
                while out_rx.try_recv().is_ok() {}
                let ConnectionEnd::Lost(reason) = end else {
                    return;
                };
                log_connection_detail("daemon connection ended", &reason);
                emit_status(
                    &in_tx,
                    &status,
                    &waker,
                    ConnectionStatus::Disconnected {
                        reason: "the connection to the study daemon ended".to_owned(),
                    },
                );
            }
            Err(error) => {
                log_connection_detail(
                    &format!("daemon connect failed at {}", path.display()),
                    &error.to_string(),
                );
                let reason = if spawn_attempted {
                    "waiting for the study daemon to start"
                } else {
                    "the study daemon is not reachable"
                };
                emit_status(
                    &in_tx,
                    &status,
                    &waker,
                    ConnectionStatus::Disconnected {
                        reason: reason.to_owned(),
                    },
                );
            }
        }

        let delay = backoff_delay(attempt);
        attempt = attempt.saturating_add(1);
        emit_status(
            &in_tx,
            &status,
            &waker,
            ConnectionStatus::Reconnecting {
                attempt,
                delay_ms: u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
            },
        );
        tokio::time::sleep(delay).await;
    }
}

async fn run_stdio(
    command: DaemonCommand,
    mut out_rx: tokio_mpsc::UnboundedReceiver<String>,
    in_tx: mpsc::Sender<TransportEvent>,
    status: Arc<Mutex<ConnectionStatus>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    io: Arc<IoState>,
) {
    let mut child = match tokio::process::Command::new(&command.program)
        .args(&command.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            log_connection_detail(
                &format!("could not start `{}`", command.display()),
                &error.to_string(),
            );
            emit_status(
                &in_tx,
                &status,
                &waker,
                ConnectionStatus::Disconnected {
                    reason: "the study daemon did not start".to_owned(),
                },
            );
            return;
        }
    };

    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        log_connection_detail("the daemon child did not expose pipes", &command.display());
        emit_status(
            &in_tx,
            &status,
            &waker,
            ConnectionStatus::Disconnected {
                reason: "the study daemon did not expose a stream".to_owned(),
            },
        );
        let _ = child.kill().await;
        return;
    };

    let handshake = handshake_lines(&io);
    emit_status(&in_tx, &status, &waker, ConnectionStatus::Connected);
    let end = run_connection(stdin, stdout, handshake, &mut out_rx, &in_tx, &waker, &io).await;

    let _ = child.kill().await;
    let _ = child.wait().await;
    if let ConnectionEnd::Lost(reason) = end {
        log_connection_detail("daemon connection ended", &reason);
        emit_status(
            &in_tx,
            &status,
            &waker,
            ConnectionStatus::Disconnected {
                reason: "the connection to the study daemon ended".to_owned(),
            },
        );
    }
}

/// Raw transport detail goes to stderr so support can still read it; the status bar stays calm.
fn log_connection_detail(context: &str, detail: &str) {
    eprintln!("[intersect-ui-rune] {context}: {detail}");
}

enum ConnectionEnd {
    Lost(String),
    Shutdown,
}

async fn run_connection<R, W>(
    mut writer: W,
    reader: R,
    handshake: Vec<String>,
    out_rx: &mut tokio_mpsc::UnboundedReceiver<String>,
    in_tx: &mpsc::Sender<TransportEvent>,
    waker: &Arc<Mutex<Option<rune::Waker>>>,
    io: &IoState,
) -> ConnectionEnd
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    for line in handshake {
        if let Err(error) = writer.write_all(line.as_bytes()).await {
            return ConnectionEnd::Lost(error.to_string());
        }
    }
    if let Err(error) = writer.flush().await {
        return ConnectionEnd::Lost(error.to_string());
    }

    let mut reader = BufReader::new(reader).lines();
    loop {
        tokio::select! {
            maybe_line = out_rx.recv() => {
                let Some(line) = maybe_line else { return ConnectionEnd::Shutdown };
                if let Err(error) = writer.write_all(line.as_bytes()).await {
                    return ConnectionEnd::Lost(error.to_string());
                }
                if let Err(error) = writer.flush().await {
                    return ConnectionEnd::Lost(error.to_string());
                }
            }
            read_res = reader.next_line() => {
                match read_res {
                    Ok(Some(line)) => {
                        let (event, followup) = parse_ndjson_line(&line, io);
                        if let Some(followup) = followup {
                            // Give a concurrent client's reopen time to install the session
                            // before this client retries the attach/resume handshake.
                            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                            if let Err(error) = writer.write_all(followup.as_bytes()).await {
                                return ConnectionEnd::Lost(error.to_string());
                            }
                            if let Err(error) = writer.flush().await {
                                return ConnectionEnd::Lost(error.to_string());
                            }
                        }
                        if let Some(ev) = event {
                            emit_event(in_tx, waker, ev);
                        }
                    }
                    Ok(None) => return ConnectionEnd::Lost("daemon closed the connection".to_owned()),
                    Err(error) => return ConnectionEnd::Lost(error.to_string()),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn fixtures_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../crates/intersect-protocol/tests/fixtures")
    }

    fn assert_fixture_frame(name: &str, frame: &WireFrame) {
        let stem = name.strip_suffix(".ndjson").unwrap_or(name);
        if stem.ends_with(".request") {
            let WireFrame::Request(request) = frame else {
                panic!("{name}: expected a request frame, got {frame:?}");
            };
            let expected_method = stem.split('.').next().unwrap_or_default();
            assert_eq!(request.method, expected_method, "{name}: method drifted");
        } else if stem.ends_with(".response") {
            assert!(
                matches!(frame, WireFrame::Response(_)),
                "{name}: expected a response frame, got {frame:?}"
            );
        } else if stem == "view_updated.notification" {
            assert!(
                matches!(frame, WireFrame::ViewUpdated(_)),
                "{name}: expected a view_updated frame, got {frame:?}"
            );
        } else if stem == "session_status.notification" {
            assert!(
                matches!(frame, WireFrame::SessionStatus(_)),
                "{name}: expected a session_status frame, got {frame:?}"
            );
        } else if stem == "errors" {
            let WireFrame::Response(response) = frame else {
                panic!("{name}: expected an error response, got {frame:?}");
            };
            let error = response
                .error
                .as_ref()
                .unwrap_or_else(|| panic!("{name}: expected an error object"));
            assert!(!error.message.is_empty(), "{name}: error has no message");
            assert!(error.data.is_some(), "{name}: error has no typed data");
            assert!(
                response.result.is_none(),
                "{name}: error response carries a result"
            );
        } else {
            panic!("{name}: unrecognized golden fixture; classify it in this test");
        }
    }

    #[test]
    fn every_golden_fixture_decodes_through_the_transport() {
        let dir = fixtures_dir();
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("golden fixture directory") {
            let path = entry.expect("fixture entry").path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("ndjson") {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .expect("fixture file name")
                .to_owned();
            let text = std::fs::read_to_string(&path).expect("fixture contents");
            let mut frames = 0usize;
            for (index, line) in text.lines().enumerate() {
                if line.trim().is_empty() {
                    continue;
                }
                let frame = decode_frame(line)
                    .unwrap_or_else(|e| panic!("{name}:{}: {e}", index + 1))
                    .unwrap_or_else(|| panic!("{name}:{}: empty frame", index + 1));
                assert_fixture_frame(&name, &frame);
                frames += 1;
            }
            assert!(frames > 0, "{name}: fixture has no frames");
            names.push(name);
        }
        assert!(
            names.len() >= 26,
            "expected at least 26 golden fixtures, found {}: {names:?}",
            names.len()
        );
    }

    #[test]
    fn hello_request_matches_the_golden_fixture() {
        let golden = std::fs::read_to_string(fixtures_dir().join("hello.request.ndjson"))
            .expect("hello.request.ndjson");
        let line = serde_json::to_string(&hello_request()).expect("hello serializes");
        assert_eq!(line, golden.trim());
    }

    #[test]
    fn hello_response_is_validated_against_the_protocol_version() {
        let golden = std::fs::read_to_string(fixtures_dir().join("hello.response.ndjson"))
            .expect("hello.response.ndjson");
        let Some(WireFrame::Response(accepted)) = decode_frame(&golden).expect("hello decodes")
        else {
            panic!("hello.response.ndjson is not a response frame");
        };
        assert_eq!(hello_response_event(accepted), None);

        let mismatch = r#"{"jsonrpc":"2.0","id":1,"result":{"protocol_version":2,"daemon_version":"9.9.9","vault":"/v"}}"#;
        let Some(WireFrame::Response(response)) = decode_frame(mismatch).expect("mismatch decodes")
        else {
            panic!("mismatch result is not a response frame");
        };
        assert_eq!(
            hello_response_event(response),
            Some(TransportEvent::ProtocolMismatch {
                client_version: PROTOCOL_VERSION,
                server_version: 2,
            })
        );

        let typed = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32005,"message":"protocol version mismatch","data":{"kind":"protocol_mismatch","client_version":0,"server_version":1}}}"#;
        let Some(WireFrame::Response(response)) = decode_frame(typed).expect("typed error decodes")
        else {
            panic!("typed hello error is not a response frame");
        };
        assert_eq!(
            hello_response_event(response),
            Some(TransportEvent::ProtocolMismatch {
                client_version: 0,
                server_version: 1,
            })
        );
    }

    #[test]
    fn responses_only_surface_for_pending_request_ids() {
        let io = IoState::new();
        let response_line = r#"{"jsonrpc":"2.0","id":7,"result":{"accepted":true,"view_seq":42}}"#;
        let Some(WireFrame::Response(response)) =
            decode_frame(response_line).expect("response decodes")
        else {
            panic!("not a response frame");
        };
        assert_eq!(
            transport_event(WireFrame::Response(response), &io),
            (None, None)
        );

        io.pending
            .lock()
            .expect("pending lock")
            .insert(RequestId::Number(7), PendingKind::Dispatch);
        let Some(WireFrame::Response(response)) =
            decode_frame(response_line).expect("response decodes")
        else {
            panic!("not a response frame");
        };
        assert_eq!(
            transport_event(WireFrame::Response(response), &io),
            (
                Some(TransportEvent::Response {
                    id: RequestId::Number(7),
                    error: None,
                }),
                None
            )
        );

        let error_line = r#"{"jsonrpc":"2.0","id":8,"error":{"code":-32001,"message":"the session is busy with an in-flight command","data":{"kind":"busy"}}}"#;
        let Some(WireFrame::Response(response)) = decode_frame(error_line).expect("error decodes")
        else {
            panic!("not an error response frame");
        };
        io.pending
            .lock()
            .expect("pending lock")
            .insert(RequestId::Number(8), PendingKind::Dispatch);
        assert_eq!(
            transport_event(WireFrame::Response(response), &io),
            (
                Some(TransportEvent::Response {
                    id: RequestId::Number(8),
                    error: Some(ResponseError::Typed(RpcError::Busy)),
                }),
                None
            )
        );
    }

    #[test]
    fn a_restarted_daemon_falls_back_from_attach_to_resume() {
        let io = IoState::new();
        *io.last_session.lock().expect("last session lock") =
            Some(SessionId::new("sess-00000001").expect("valid session id"));
        io.pending
            .lock()
            .expect("pending lock")
            .insert(RequestId::Number(2), PendingKind::ReconnectAttach);

        let line = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32004,"message":"not found","data":{"kind":"not_found","what":"session sess-00000001"}}}"#;
        let Some(WireFrame::Response(response)) =
            decode_frame(line).expect("not-found response decodes")
        else {
            panic!("not a response frame");
        };
        let (event, followup) = transport_event(WireFrame::Response(response), &io);
        assert_eq!(event, None);
        let followup = followup.expect("attach NotFound must queue a resume");
        assert!(followup.contains("\"method\":\"resume_session\""));
        assert!(followup.contains("\"session_id\":\"sess-00000001\""));
    }

    #[test]
    fn handshake_re_hellos_and_re_attaches_the_last_session() {
        let io = IoState::new();
        assert_eq!(handshake_lines(&io).len(), 1);

        *io.last_session.lock().expect("last session lock") =
            Some(SessionId::new("sess-00000001").expect("valid session id"));
        let lines = handshake_lines(&io);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"method\":\"hello\""));
        assert!(lines[1].contains("\"method\":\"attach_session\""));
        assert!(lines[1].contains("\"session_id\":\"sess-00000001\""));
    }
}
