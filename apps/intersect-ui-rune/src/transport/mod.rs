pub mod daemon_rpc;
pub mod fixture;

use intersect_domain::{ActiveWorkspaceView, Command};
use intersect_protocol::{RequestId, RpcError};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TransportError {
    #[error("transport is disconnected: {0}")]
    Disconnected(String),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("io error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    Fixture,
    Connecting,
    Connected,
    Disconnected { reason: String },
}

impl ConnectionStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Fixture => "Fixture".to_owned(),
            Self::Connecting => "Connecting…".to_owned(),
            Self::Connected => "Daemon Connected".to_owned(),
            Self::Disconnected { reason } => format!("Disconnected ({reason})"),
        }
    }
}

/// A JSON-RPC error response. The daemon types every protocol error, but framing-layer
/// errors may carry only a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseError {
    Typed(RpcError),
    Message(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransportEvent {
    /// New workspace projection arrived from the daemon.
    /// When `is_header_only` is true, only `active_view.header` changed and
    /// ephemeral drafts should be preserved.
    ViewUpdated {
        view: ActiveWorkspaceView,
        is_header_only: bool,
        view_seq: u64,
    },
    /// The session actor entered or left an effect cascade. Drives the "thinking"
    /// indicator for every attached client.
    SessionStatus {
        busy: bool,
        view_seq: u64,
    },
    /// The response to a request this client sent. `id` is the request id returned
    /// by `dispatch`.
    Response {
        id: RequestId,
        error: Option<ResponseError>,
    },
    /// The daemon and this client speak different protocol versions. Blocks dispatch.
    ProtocolMismatch {
        client_version: u32,
        server_version: u32,
    },
    ConnectionChanged(ConnectionStatus),
    Error(String),
}

pub trait WorkspaceTransport: Send + Sync {
    /// Send `cmd` and return the request id whose response will resolve it.
    fn dispatch(&self, cmd: Command) -> Result<RequestId, TransportError>;
    fn try_recv(&self) -> Option<TransportEvent>;
    fn set_waker(&self, waker: rune::Waker);
    fn status(&self) -> ConnectionStatus;
}
