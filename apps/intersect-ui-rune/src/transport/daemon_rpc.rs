use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use intersect_domain::{ActiveWorkspaceView, Command};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc as tokio_mpsc;

use super::{ConnectionStatus, TransportError, TransportEvent, WorkspaceTransport};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonEndpoint {
    UnixSocket(PathBuf),
    Stdio,
}

#[derive(Debug, Serialize)]
struct JsonRpcRequest<'a> {
    jsonrpc: &'static str,
    id: u64,
    method: &'static str,
    params: &'a Command,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum IncomingFrame {
    EventEnvelope {
        event: String,
        view: ActiveWorkspaceView,
        #[serde(default)]
        header_only: bool,
    },
    JsonRpcNotification {
        method: String,
        params: NotificationParams,
    },
    JsonRpcError {
        error: RpcErrorPayload,
    },
    RawView(ActiveWorkspaceView),
}

#[derive(Debug, Deserialize)]
struct NotificationParams {
    view: ActiveWorkspaceView,
    #[serde(default)]
    header_only: bool,
}

#[derive(Debug, Deserialize)]
struct RpcErrorPayload {
    message: String,
}

/// JSON-RPC 2.0 + NDJSON event stream client over Unix socket or `--stdio`,
/// ready to drop in against M3 `intersect-daemon`.
pub struct DaemonRpcTransport {
    outbound: tokio_mpsc::UnboundedSender<String>,
    inbound: Mutex<mpsc::Receiver<TransportEvent>>,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    status: Arc<Mutex<ConnectionStatus>>,
    next_id: AtomicU64,
}

impl DaemonRpcTransport {
    pub fn connect(endpoint: DaemonEndpoint) -> Self {
        let (out_tx, out_rx) = tokio_mpsc::unbounded_channel::<String>();
        let (in_tx, in_rx) = mpsc::channel::<TransportEvent>();
        let waker: Arc<Mutex<Option<rune::Waker>>> = Arc::new(Mutex::new(None));
        let status = Arc::new(Mutex::new(ConnectionStatus::Connecting));

        let waker_bg = Arc::clone(&waker);
        let status_bg = Arc::clone(&status);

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
                rt.block_on(run_io_loop(endpoint, out_rx, in_tx, status_bg, waker_bg));
            })
            .expect("spawn daemon rpc thread");

        Self {
            outbound: out_tx,
            inbound: Mutex::new(in_rx),
            waker,
            status,
            next_id: AtomicU64::new(1),
        }
    }
}

impl WorkspaceTransport for DaemonRpcTransport {
    fn dispatch(&self, cmd: Command) -> Result<(), TransportError> {
        let req = JsonRpcRequest {
            jsonrpc: "2.0",
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            method: "dispatch_command",
            params: &cmd,
        };
        let mut line = serde_json::to_string(&req)
            .map_err(|e| TransportError::Serialization(e.to_string()))?;
        line.push('\n');
        self.outbound
            .send(line)
            .map_err(|_| TransportError::Disconnected("daemon writer closed".to_owned()))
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

fn parse_ndjson_line(line: &str) -> Option<TransportEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    match serde_json::from_str::<IncomingFrame>(trimmed) {
        Ok(IncomingFrame::EventEnvelope {
            event,
            view,
            header_only,
        }) => {
            let is_header_only = header_only
                || matches!(
                    event.as_str(),
                    "header_updated" | "difficulty_changed" | "session_paused" | "session_resumed"
                );
            Some(TransportEvent::ViewUpdated {
                view,
                is_header_only,
            })
        }
        Ok(IncomingFrame::JsonRpcNotification { method, params }) => {
            let is_header_only = params.header_only || method == "header_updated";
            Some(TransportEvent::ViewUpdated {
                view: params.view,
                is_header_only,
            })
        }
        Ok(IncomingFrame::JsonRpcError { error }) => Some(TransportEvent::Error(error.message)),
        Ok(IncomingFrame::RawView(view)) => Some(TransportEvent::ViewUpdated {
            view,
            is_header_only: false,
        }),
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
                                if let Some(ev) = parse_ndjson_line(&line) {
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
                                    if let Some(ev) = parse_ndjson_line(&line) {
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
