pub mod daemon_rpc;
pub mod fixture;

use intersect_domain::{ActiveWorkspaceView, Command};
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

#[derive(Debug, Clone, PartialEq)]
pub enum TransportEvent {
    /// New workspace projection arrived from the engine/daemon.
    /// When `is_header_only` is true, only `active_view.header` changed and
    /// ephemeral drafts should be preserved.
    ViewUpdated {
        view: ActiveWorkspaceView,
        is_header_only: bool,
    },
    ConnectionChanged(ConnectionStatus),
    Error(String),
}

pub trait WorkspaceTransport: Send + Sync {
    fn dispatch(&self, cmd: Command) -> Result<(), TransportError>;
    fn try_recv(&self) -> Option<TransportEvent>;
    fn set_waker(&self, waker: rune::Waker);
    fn status(&self) -> ConnectionStatus;
}
