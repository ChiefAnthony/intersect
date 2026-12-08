use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use intersect_domain::Command;
use intersect_protocol::{
    DispatchCommandParams, HelloParams, HelloResult, JSONRPC_VERSION, JsonRpcNotification,
    JsonRpcRequest, JsonRpcResponse, PROTOCOL_VERSION, RequestId, RpcError, SessionStatusParams,
    ViewUpdatedParams, methods,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc as tokio_mpsc;

use super::{ConnectionStatus, ResponseError, TransportError, TransportEvent, WorkspaceTransport};

/// `hello` must be the first request on a connection, so it owns the lowest id.
const HELLO_REQUEST_ID: u64 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonEndpoint {
    UnixSocket(PathBuf),
    Stdio,
}

/// A frame decoded with the shared `intersect-protocol` types. The transport never
/// hand-rolls a wire shape; every variant wraps the crate's own type.
#[derive(Debug, Clone, PartialEq)]
enum WireFrame {
    Request(JsonRpcRequest<serde_json::Value>),
    Response(JsonRpcResponse<serde_json::Value>),
    ViewUpdated(JsonRpcNotification<ViewUpdatedParams>),
    SessionStatus(JsonRpcNotification<SessionStatusParams>),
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

/// JSON-RPC 2.0 + NDJSON event stream client over Unix socket or `--stdio`,
/// ready to drop in against M3 `intersect-daemon`.
pub struct DaemonRpcTransport {
    outbound: tokio_mpsc::UnboundedSender<String>,
    inbound: Mutex<mpsc::Receiver<TransportEvent>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    status: Arc<Mutex<ConnectionStatus>>,
    next_id: AtomicU64,
    pending: Arc<Mutex<HashSet<RequestId>>>,
}

impl DaemonRpcTransport {
    pub fn connect(endpoint: DaemonEndpoint) -> Self {
        let (out_tx, out_rx) = tokio_mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::channel::<TransportEvent>();
        let mut hello_line =
            serde_json::to_string(&hello_request()).expect("hello request is serializable");
        hello_line.push('\n');
        let _ = out_tx.send(hello_line);
        let waker: Arc<Mutex<Option<rune::Waker>>> = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(ConnectionStatus::Connecting));
        let pending: Arc<Mutex<HashSet<RequestId>>> = Arc::new(Mutex::new(HashSet::new()));

        let waker_bg = Arc::clone(&waker);
        let status_bg = Arc::clone(&status);
        let pending_bg = Arc::clone(&pending);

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
                    endpoint, out_rx, in_tx, status_bg, waker_bg, pending_bg,
                ));
            })
            .expect("spawn daemon rpc thread");

        Self {
            outbound: out_tx,
            inbound: Mutex::new(in_rx),
            waker,
            status,
            next_id: AtomicU64::new(HELLO_REQUEST_ID + 1),
            pending,
        }
    }
}

impl WorkspaceTransport for DaemonRpcTransport {
    fn dispatch(&self, cmd: Command) -> Result<RequestId, TransportError> {
        let id = RequestId::Number(self.next_id.fetch_add(1, Ordering::Relaxed));
        let req = JsonRpcRequest::new(
            id.clone(),
            methods::DISPATCH_COMMAND,
            DispatchCommandParams::Bare(cmd),
        );
        let mut line = serde_json::to_string(&req)
            .map_err(|e| TransportError::Serialization(e.to_string()))?;
        line.push('\n');
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id.clone());
        }
        match self.outbound.send(line) {
            Ok(()) => Ok(id),
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                Err(TransportError::Disconnected(
                    "daemon writer closed".to_owned(),
                ))
            }
        }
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

fn transport_event(
    frame: WireFrame,
    pending: &Mutex<HashSet<RequestId>>,
) -> Option<TransportEvent> {
    match frame {
        WireFrame::ViewUpdated(notification) => Some(TransportEvent::ViewUpdated {
            view: notification.params.view,
            is_header_only: notification.params.header_only,
            view_seq: notification.params.view_seq,
        }),
        WireFrame::SessionStatus(notification) => Some(TransportEvent::SessionStatus {
            busy: notification.params.busy,
            view_seq: notification.params.view_seq,
        }),
        WireFrame::Response(response) => response_event(response, pending),
        WireFrame::Notification(_) | WireFrame::Request(_) => None,
    }
}

fn response_event(
    response: JsonRpcResponse<serde_json::Value>,
    pending: &Mutex<HashSet<RequestId>>,
) -> Option<TransportEvent> {
    if response.id == RequestId::Number(HELLO_REQUEST_ID) {
        return hello_response_event(response);
    }
    let id = response.id;
    let was_pending = pending
        .lock()
        .map(|mut pending| pending.remove(&id))
        .unwrap_or(false);
    if !was_pending {
        return None;
    }
    let error = response.error.map(|error| match error.data {
        Some(error) => ResponseError::Typed(error),
        None => ResponseError::Message(error.message),
    });
    Some(TransportEvent::Response { id, error })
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

fn parse_ndjson_line(line: &str, pending: &Mutex<HashSet<RequestId>>) -> Option<TransportEvent> {
    match decode_frame(line) {
        Ok(Some(frame)) => transport_event(frame, pending),
        Ok(None) => None,
        Err(e) => Some(TransportEvent::Error(format!(
            "invalid daemon NDJSON frame: {e}"
        ))),
    }
}

async fn run_io_loop(
    endpoint: DaemonEndpoint,
    mut out_rx: tokio_mpsc::UnboundedReceiver<String>,
    in_tx: mpsc::Sender<TransportEvent>,
    status: Arc<Mutex<ConnectionStatus>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    pending: Arc<Mutex<HashSet<RequestId>>>,
) {
    match endpoint {
        DaemonEndpoint::Stdio => {
            emit_status(&in_tx, &status, &waker, ConnectionStatus::Connected);
            let mut reader = BufReader::new(tokio::io::stdin()).lines();
            let mut writer = tokio::io::stdout();
            loop {
                tokio::select! {
                    maybe_line = out_rx.recv() => {
                        let Some(line) = maybe_line else { break };
                        if let Err(e) = writer.write_all(line.as_bytes()).await {
                            emit_status(&in_tx, &status, &waker, ConnectionStatus::Disconnected { reason: e.to_string() });
                            break;
                        }
                        let _ = writer.flush().await;
                    }
                    read_res = reader.next_line() => {
                        match read_res {
                            Ok(Some(line)) => {
                                if let Some(ev) = parse_ndjson_line(&line, &pending) {
                                    emit_event(&in_tx, &waker, ev);
                                }
                            }
                            Ok(None) => {
                                emit_status(&in_tx, &status, &waker, ConnectionStatus::Disconnected { reason: "stdin closed".to_owned() });
                                break;
                            }
                            Err(e) => {
                                emit_status(&in_tx, &status, &waker, ConnectionStatus::Disconnected { reason: e.to_string() });
                                break;
                            }
                        }
                    }
                }
            }
        }
        DaemonEndpoint::UnixSocket(path) => {
            #[cfg(unix)]
            {
                let stream = match tokio::net::UnixStream::connect(&path).await {
                    Ok(s) => s,
                    Err(e) => {
                        emit_status(
                            &in_tx,
                            &status,
                            &waker,
                            ConnectionStatus::Disconnected {
                                reason: format!("{}: {e}", path.display()),
                            },
                        );
                        return;
                    }
                };
                emit_status(&in_tx, &status, &waker, ConnectionStatus::Connected);
                let (read_half, mut write_half) = stream.into_split();
                let mut reader = BufReader::new(read_half).lines();
                loop {
                    tokio::select! {
                        maybe_line = out_rx.recv() => {
                            let Some(line) = maybe_line else { break };
                            if let Err(e) = write_half.write_all(line.as_bytes()).await {
                                emit_status(&in_tx, &status, &waker, ConnectionStatus::Disconnected { reason: e.to_string() });
                                break;
                            }
                            let _ = write_half.flush().await;
                        }
                        read_res = reader.next_line() => {
                            match read_res {
                                Ok(Some(line)) => {
                                    if let Some(ev) = parse_ndjson_line(&line, &pending) {
                                        emit_event(&in_tx, &waker, ev);
                                    }
                                }
                                Ok(None) => {
                                    emit_status(&in_tx, &status, &waker, ConnectionStatus::Disconnected { reason: "daemon closed socket".to_owned() });
                                    break;
                                }
                                Err(e) => {
                                    emit_status(&in_tx, &status, &waker, ConnectionStatus::Disconnected { reason: e.to_string() });
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            #[cfg(not(unix))]
            {
                let _ = path;
                emit_status(
                    &in_tx,
                    &status,
                    &waker,
                    ConnectionStatus::Disconnected {
                        reason: "unix sockets unsupported on this platform".to_owned(),
                    },
                );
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
        let pending = Mutex::new(HashSet::new());
        let response_line = r#"{"jsonrpc":"2.0","id":7,"result":{"accepted":true,"view_seq":42}}"#;
        let Some(WireFrame::Response(response)) =
            decode_frame(response_line).expect("response decodes")
        else {
            panic!("not a response frame");
        };
        assert_eq!(
            transport_event(WireFrame::Response(response), &pending),
            None
        );

        pending
            .lock()
            .expect("pending lock")
            .insert(RequestId::Number(7));
        let Some(WireFrame::Response(response)) =
            decode_frame(response_line).expect("response decodes")
        else {
            panic!("not a response frame");
        };
        assert_eq!(
            transport_event(WireFrame::Response(response), &pending),
            Some(TransportEvent::Response {
                id: RequestId::Number(7),
                error: None,
            })
        );

        let error_line = r#"{"jsonrpc":"2.0","id":8,"error":{"code":-32001,"message":"the session is busy with an in-flight command","data":{"kind":"busy"}}}"#;
        let Some(WireFrame::Response(response)) = decode_frame(error_line).expect("error decodes")
        else {
            panic!("not an error response frame");
        };
        pending
            .lock()
            .expect("pending lock")
            .insert(RequestId::Number(8));
        assert_eq!(
            transport_event(WireFrame::Response(response), &pending),
            Some(TransportEvent::Response {
                id: RequestId::Number(8),
                error: Some(ResponseError::Typed(RpcError::Busy)),
            })
        );
    }
}
