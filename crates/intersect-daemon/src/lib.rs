//! In-process daemon core: the study and review runtimes, the shared `Core`, the single-writer
//! belief worker, and the session manager that Commit 4's transports serve.

pub mod beliefs;
pub mod core;
pub mod driver;
pub mod lock;
pub mod review;
pub mod runtime;
pub mod session;
pub mod watcher;

pub use beliefs::BeliefWorker;
pub use core::{IntoSharedProvider, ViewObserver};
pub use driver::Driver;
pub use lock::{VaultDaemonLock, VaultLockError};
pub use review::ReviewRuntime;
pub use runtime::{RuntimeError, SessionRuntime};
pub use session::{
    Connection, Daemon, DaemonError, DaemonHandle, DaemonOptions, SessionEvent, SessionSubscription,
};
pub use watcher::spawn_vault_watcher;
