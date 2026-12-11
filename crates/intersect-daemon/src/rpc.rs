//! JSON-RPC 2.0 over NDJSON: one request per line, one response per request id, and id-less
//! notifications for view and status updates.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use intersect_domain::SessionId;
use intersect_protocol::{
    AttachSessionParams, BackfillEmbeddingsParams, CreateCaptureParams, DeleteCaptureParams,
    DeleteSessionParams, DeleteSourceParams, DeleteTopicParams, DetachSessionParams,
    DispatchCommandParams, GetKnowledgeFrontierParams, GetSettingsParams, GetSourceOutlineParams,
    HelloParams, INVALID_REQUEST, IngestSourceParams, InspectWorkspaceParams, JsonRpcError,
    JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, ListModelsParams, ListParams,
    LogMisconceptionParams, METHOD_NOT_FOUND, OpenSurfaceParams, PARSE_ERROR, PlanBookParams,
    PreviewRemovalParams, RebuildVaultParams, ResetTopicParams, ResumeSessionParams, RpcError,
    SetApiKeyParams, StartReviewParams, StartTrackParams, UpdateSettingsParams, methods,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{broadcast, mpsc};

use crate::session::{Connection, SessionEvent, SessionSubscription};
use crate::transport::Transport;

struct Closed;

struct ActiveGuard(Arc<AtomicUsize>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Handshake {
    hello_seen: bool,
    warned_v1: bool,
}

enum BindingChange {
    None,
    Bound(SessionId),
    Attached(Box<SessionSubscription>),
    Detached,
}

enum MethodError {
    Typed(RpcError),
    Standard(JsonRpcError),
}

struct MethodOutcome {
    result: Result<Value, MethodError>,
    binding: BindingChange,
}

struct Forwarder {
    handle: tokio::task::JoinHandle<()>,
}

impl Forwarder {
    fn abort(self) {
        self.handle.abort();
    }
}

struct Hydration {
    view_seq: u64,
}

impl Hydration {
    fn from(subscription: &SessionSubscription) -> Self {
        Self {
            view_seq: subscription.view.view_seq,
        }
    }

    /// Drop views at or before the snapshot the client just received, and statuses before it.
    /// A cascade can end without a new view, so a status at the same `view_seq` is news.
    fn accepts(&self, event: &SessionEvent) -> bool {
        match event {
            SessionEvent::View(view) => view.view_seq > self.view_seq,
            SessionEvent::Status(status) => status.view_seq >= self.view_seq,
            SessionEvent::Closed(_) => true,
        }
    }
}

/// Serves one connection until the peer closes or a write fails.
pub async fn serve_connection<T: Transport>(
    connection: Connection,
    transport: T,
    active: Arc<AtomicUsize>,
) -> std::io::Result<()> {
    active.fetch_add(1, Ordering::SeqCst);
    let _guard = ActiveGuard(active);

    let (reader, writer) = transport.split();
    let (out_tx, out_rx) = mpsc::unbounded_channel::<String>();
    let writer_task = tokio::spawn(writer_loop(writer, out_rx));

    let mut lines = BufReader::new(reader).lines();
    let mut handshake = Handshake::default();
    let mut forwarder: Option<Forwarder> = None;

    loop {
        let line = match lines.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(err) => return Err(err),
        };
        if line.trim().is_empty() {
            continue;
        }
        let binding = match handle_request(&connection, &line, &mut handshake, &out_tx).await {
            Ok(binding) => binding,
            Err(Closed) => break,
        };
        if !apply_binding(&connection, binding, &out_tx, &mut forwarder) {
            break;
        }
    }

    if let Some(forwarder) = forwarder.take() {
        forwarder.abort();
    }
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

async fn writer_loop<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut rx: mpsc::UnboundedReceiver<String>,
) {
    while let Some(line) = rx.recv().await {
        if writer.write_all(line.as_bytes()).await.is_err() {
            break;
        }
        if writer.write_all(b"\n").await.is_err() {
            break;
        }
        if writer.flush().await.is_err() {
            break;
        }
    }
}

async fn handle_request(
    connection: &Connection,
    line: &str,
    handshake: &mut Handshake,
    out_tx: &mpsc::UnboundedSender<String>,
) -> Result<BindingChange, Closed> {
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => {
            send_raw_error(
                out_tx,
                PARSE_ERROR,
                format!("parse error: {err}"),
                Value::Null,
            )?;
            return Ok(BindingChange::None);
        }
    };
    let request: JsonRpcRequest<Value> = match serde_json::from_value(value.clone()) {
        Ok(request) => request,
        Err(err) => {
            let id = value.get("id").cloned().unwrap_or(Value::Null);
            send_raw_error(
                out_tx,
                INVALID_REQUEST,
                format!("invalid request: {err}"),
                id,
            )?;
            return Ok(BindingChange::None);
        }
    };
    if request.jsonrpc != "2.0" {
        send_raw_error(
            out_tx,
            INVALID_REQUEST,
            "invalid request: jsonrpc must be \"2.0\"".into(),
            serde_json::to_value(&request.id).unwrap_or(Value::Null),
        )?;
        return Ok(BindingChange::None);
    }

    if request.method != methods::HELLO && !handshake.hello_seen && !handshake.warned_v1 {
        eprintln!("intersect daemon: client skipped hello; serving protocol version 1");
        handshake.warned_v1 = true;
    }

    let id = request.id.clone();
    if request.method == methods::HELLO {
        let params: HelloParams = match parse_required(request.params) {
            Ok(params) => params,
            Err(error) => {
                send_json(out_tx, &JsonRpcResponse::<Value>::failure(id, &error))?;
                return Ok(BindingChange::None);
            }
        };
        match connection.hello(params) {
            Ok(result) => {
                handshake.hello_seen = true;
                send_json(out_tx, &JsonRpcResponse::success(id, result))?;
                Ok(BindingChange::None)
            }
            Err(error @ RpcError::ProtocolMismatch { .. }) => {
                send_json(out_tx, &JsonRpcResponse::<Value>::failure(id, &error))?;
                // A mismatched client is not served.
                Err(Closed)
            }
            Err(error) => {
                send_json(out_tx, &JsonRpcResponse::<Value>::failure(id, &error))?;
                Ok(BindingChange::None)
            }
        }
    } else {
        let outcome = dispatch(connection, &request.method, request.params).await;
        match outcome.result {
            Ok(result) => send_json(out_tx, &JsonRpcResponse::success(id, result))?,
            Err(MethodError::Typed(error)) => {
                send_json(out_tx, &JsonRpcResponse::<Value>::failure(id, &error))?
            }
            Err(MethodError::Standard(error)) => send_json(
                out_tx,
                &JsonRpcResponse::<Value> {
                    jsonrpc: intersect_protocol::JSONRPC_VERSION.to_owned(),
                    id,
                    result: None,
                    error: Some(error),
                },
            )?,
        }
        Ok(outcome.binding)
    }
}

async fn dispatch(connection: &Connection, method: &str, params: Option<Value>) -> MethodOutcome {
    match method {
        methods::DISPATCH_COMMAND => {
            let params = match parse_required::<DispatchCommandParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.dispatch_command(params).await,
                BindingChange::None,
            )
        }
        methods::LIST_TOPICS => {
            if let Err(error) = parse_params_or_empty::<ListParams>(params) {
                return failure(error);
            }
            success(
                connection.daemon_handle().list_topics(),
                BindingChange::None,
            )
        }
        methods::LIST_SESSIONS => {
            if let Err(error) = parse_params_or_empty::<ListParams>(params) {
                return failure(error);
            }
            success(
                connection.daemon_handle().list_sessions(),
                BindingChange::None,
            )
        }
        methods::LIST_CAPTURES => {
            if let Err(error) = parse_params_or_empty::<ListParams>(params) {
                return failure(error);
            }
            success(
                connection.daemon_handle().list_captures(),
                BindingChange::None,
            )
        }
        methods::INSPECT_WORKSPACE => {
            let params = match parse_params_or_empty::<InspectWorkspaceParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(connection.inspect_workspace(params), BindingChange::None)
        }
        methods::START_TRACK => {
            let params = match parse_required::<StartTrackParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            match connection.start_track(params) {
                Ok(accepted) => {
                    let session_id = accepted.session_id.clone();
                    MethodOutcome {
                        result: to_value(accepted).map_err(MethodError::Typed),
                        binding: BindingChange::Bound(session_id),
                    }
                }
                Err(error) => failure(error),
            }
        }
        methods::INGEST_SOURCE => {
            let params = match parse_required::<IngestSourceParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(connection.ingest_source(params).await, BindingChange::None)
        }
        methods::LIST_SOURCES => {
            if let Err(error) = parse_params_or_empty::<ListParams>(params) {
                return failure(error);
            }
            success(connection.list_sources().await, BindingChange::None)
        }
        methods::GET_SOURCE_OUTLINE => {
            let params = match parse_required::<GetSourceOutlineParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().get_source_outline(params),
                BindingChange::None,
            )
        }
        methods::PLAN_BOOK => {
            let params = match parse_required::<PlanBookParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().plan_book(params),
                BindingChange::None,
            )
        }
        methods::RESUME_SESSION => {
            let params = match parse_params_or_empty::<ResumeSessionParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            match connection.resume_session(params).await {
                Ok((accepted, subscription)) => MethodOutcome {
                    result: to_value(accepted).map_err(MethodError::Typed),
                    binding: BindingChange::Attached(Box::new(subscription)),
                },
                Err(error) => failure(error),
            }
        }
        methods::START_REVIEW => {
            let params = match parse_params_or_empty::<StartReviewParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            match connection.start_review(params) {
                Ok(accepted) => {
                    let session_id = accepted.session_id.clone();
                    MethodOutcome {
                        result: to_value(accepted).map_err(MethodError::Typed),
                        binding: BindingChange::Bound(session_id),
                    }
                }
                Err(error) => failure(error),
            }
        }
        methods::ATTACH_SESSION => {
            let params = match parse_required::<AttachSessionParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            match connection.attach_session(params) {
                Ok((accepted, subscription)) => MethodOutcome {
                    result: to_value(accepted).map_err(MethodError::Typed),
                    binding: BindingChange::Attached(Box::new(subscription)),
                },
                Err(error) => failure(error),
            }
        }
        methods::DETACH_SESSION => {
            if let Err(error) = parse_params_or_empty::<DetachSessionParams>(params) {
                return failure(error);
            }
            success(connection.detach_session(), BindingChange::Detached)
        }
        methods::GET_KNOWLEDGE_FRONTIER => {
            let params = match parse_params_or_empty::<GetKnowledgeFrontierParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().get_knowledge_frontier(params),
                BindingChange::None,
            )
        }
        methods::LOG_MISCONCEPTION => {
            let params = match parse_required::<LogMisconceptionParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().log_misconception(params).await,
                BindingChange::None,
            )
        }
        methods::CREATE_CAPTURE => {
            let params = match parse_required::<CreateCaptureParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().create_capture(params),
                BindingChange::None,
            )
        }
        methods::GET_SETTINGS => {
            if let Err(error) = parse_params_or_empty::<GetSettingsParams>(params) {
                return failure(error);
            }
            success(
                connection.daemon_handle().get_settings(),
                BindingChange::None,
            )
        }
        methods::UPDATE_SETTINGS => {
            let params = match parse_params_or_empty::<UpdateSettingsParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().update_settings(params),
                BindingChange::None,
            )
        }
        methods::LIST_MODELS => {
            let params = match parse_required::<ListModelsParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().list_models(params).await,
                BindingChange::None,
            )
        }
        methods::SET_API_KEY => {
            let params = match parse_required::<SetApiKeyParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().set_api_key(params),
                BindingChange::None,
            )
        }
        methods::REBUILD_VAULT => {
            if let Err(error) = parse_params_or_empty::<RebuildVaultParams>(params) {
                return failure(error);
            }
            success(
                connection.daemon_handle().rebuild_vault().await,
                BindingChange::None,
            )
        }
        methods::BACKFILL_EMBEDDINGS => {
            let params = match parse_params_or_empty::<BackfillEmbeddingsParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().backfill_embeddings(params).await,
                BindingChange::None,
            )
        }
        methods::PREVIEW_REMOVAL => {
            let params = match parse_required::<PreviewRemovalParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().preview_removal(params),
                BindingChange::None,
            )
        }
        methods::DELETE_TOPIC => {
            let params = match parse_required::<DeleteTopicParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().delete_topic(params).await,
                BindingChange::None,
            )
        }
        methods::RESET_TOPIC => {
            let params = match parse_required::<ResetTopicParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().reset_topic(params).await,
                BindingChange::None,
            )
        }
        methods::DELETE_SESSION => {
            let params = match parse_required::<DeleteSessionParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().delete_session(params).await,
                BindingChange::None,
            )
        }
        methods::DELETE_SOURCE => {
            let params = match parse_required::<DeleteSourceParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().delete_source(params).await,
                BindingChange::None,
            )
        }
        methods::DELETE_CAPTURE => {
            let params = match parse_required::<DeleteCaptureParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().delete_capture(params).await,
                BindingChange::None,
            )
        }
        methods::OPEN_SURFACE => {
            let params = match parse_required::<OpenSurfaceParams>(params) {
                Ok(params) => params,
                Err(error) => return failure(error),
            };
            success(
                connection.daemon_handle().open_surface(params).await,
                BindingChange::None,
            )
        }
        _ => MethodOutcome {
            result: Err(MethodError::Standard(JsonRpcError {
                code: METHOD_NOT_FOUND,
                message: format!("method `{method}` not found"),
                data: None,
            })),
            binding: BindingChange::None,
        },
    }
}

fn success<T: Serialize>(result: Result<T, RpcError>, binding: BindingChange) -> MethodOutcome {
    MethodOutcome {
        result: result.and_then(to_value).map_err(MethodError::Typed),
        binding,
    }
}

fn to_value<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|err| RpcError::Internal {
        message: err.to_string(),
    })
}

fn failure(error: RpcError) -> MethodOutcome {
    MethodOutcome {
        result: Err(MethodError::Typed(error)),
        binding: BindingChange::None,
    }
}

fn parse_required<T: DeserializeOwned>(params: Option<Value>) -> Result<T, RpcError> {
    let params = params.ok_or_else(|| RpcError::InvalidParams {
        message: "missing params".into(),
    })?;
    serde_json::from_value(params).map_err(|err| RpcError::InvalidParams {
        message: err.to_string(),
    })
}

fn parse_params_or_empty<T: DeserializeOwned>(params: Option<Value>) -> Result<T, RpcError> {
    let params = params.unwrap_or_else(|| Value::Object(Default::default()));
    serde_json::from_value(params).map_err(|err| RpcError::InvalidParams {
        message: err.to_string(),
    })
}

fn send_json<T: Serialize>(
    out_tx: &mpsc::UnboundedSender<String>,
    value: &T,
) -> Result<(), Closed> {
    let line = serde_json::to_string(value).map_err(|_| Closed)?;
    out_tx.send(line).map_err(|_| Closed)
}

fn send_raw_error(
    out_tx: &mpsc::UnboundedSender<String>,
    code: i64,
    message: String,
    id: Value,
) -> Result<(), Closed> {
    let frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    });
    send_json(out_tx, &frame)
}

fn apply_binding(
    connection: &Connection,
    binding: BindingChange,
    out_tx: &mpsc::UnboundedSender<String>,
    forwarder: &mut Option<Forwarder>,
) -> bool {
    let subscription = match binding {
        BindingChange::None => return true,
        BindingChange::Detached => {
            if let Some(forwarder) = forwarder.take() {
                forwarder.abort();
            }
            return true;
        }
        BindingChange::Bound(session_id) => {
            match connection.daemon_handle().subscribe(&session_id) {
                Ok(subscription) => subscription,
                Err(error) => {
                    eprintln!(
                        "intersect daemon: could not hydrate {}: {error}",
                        session_id
                    );
                    return true;
                }
            }
        }
        BindingChange::Attached(subscription) => *subscription,
    };

    if let Some(forwarder) = forwarder.take() {
        forwarder.abort();
    }
    let view = JsonRpcNotification::new(methods::VIEW_UPDATED, subscription.view.clone());
    if send_json(out_tx, &view).is_err() {
        return false;
    }
    let status = JsonRpcNotification::new(methods::SESSION_STATUS, subscription.status.clone());
    if send_json(out_tx, &status).is_err() {
        return false;
    }
    let hydration = Hydration::from(&subscription);
    *forwarder = Some(spawn_forwarder(
        subscription.receiver,
        out_tx.clone(),
        hydration,
    ));
    true
}

fn spawn_forwarder(
    mut receiver: broadcast::Receiver<SessionEvent>,
    out_tx: mpsc::UnboundedSender<String>,
    hydration: Hydration,
) -> Forwarder {
    let handle = tokio::spawn(async move {
        loop {
            match receiver.recv().await {
                Ok(event) => {
                    if !hydration.accepts(&event) {
                        continue;
                    }
                    let line = match event {
                        SessionEvent::View(params) => {
                            let notification =
                                JsonRpcNotification::new(methods::VIEW_UPDATED, params);
                            serde_json::to_string(&notification)
                        }
                        SessionEvent::Status(params) => {
                            let notification =
                                JsonRpcNotification::new(methods::SESSION_STATUS, params);
                            serde_json::to_string(&notification)
                        }
                        SessionEvent::Closed(params) => {
                            let notification =
                                JsonRpcNotification::new(methods::SESSION_CLOSED, params);
                            serde_json::to_string(&notification)
                        }
                    };
                    let Ok(line) = line else { continue };
                    if out_tx.send(line).is_err() {
                        break;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    eprintln!(
                        "intersect daemon: a client missed {skipped} session updates; re-attach to rehydrate"
                    );
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
    Forwarder { handle }
}
