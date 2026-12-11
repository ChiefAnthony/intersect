//! In-process daemon core: the study and review runtimes, the shared `Core`, the single-writer
//! belief worker, the session manager, and the JSON-RPC transports.

pub mod beliefs;
pub mod core;
pub mod driver;
mod failure;
pub mod ingestion;
pub mod lock;
pub mod maintenance;
pub mod mcp;
pub mod review;
pub mod rpc;
pub mod runtime;
pub mod session;
pub(crate) mod settings;
pub mod transport;
pub mod watcher;

pub use beliefs::BeliefWorker;
pub use core::{IntoSharedProvider, ViewObserver};
pub use driver::Driver;
pub use ingestion::{IngestionError, SourceIngestionWorker};
pub use lock::{VaultDaemonLock, VaultLockError, daemon_lock_is_held};
pub use mcp::{DaemonHandleMcpBackend, McpBackend, serve_mcp_io, serve_mcp_stdio};
pub use review::ReviewRuntime;
pub use rpc::serve_connection;
pub use runtime::{RuntimeError, SessionRuntime};
pub use session::{
    Connection, Daemon, DaemonError, DaemonHandle, DaemonOptions, SessionEvent, SessionSubscription,
};
pub use transport::{
    DuplexTransport, StdioTransport, Transport, serve_stdio, spawn_duplex_connection,
};
#[cfg(unix)]
pub use transport::{UnixSocketTransport, bind_unix_listener, serve_unix};
pub use watcher::spawn_vault_watcher;
