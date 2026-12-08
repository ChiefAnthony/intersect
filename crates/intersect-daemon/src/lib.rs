//! In-process daemon core: the study and review runtimes, the shared `Core`, and the
//! single-writer belief worker. Commit 3b moves these out of `intersect-cli` unchanged.

pub mod beliefs;
pub mod core;
pub mod driver;
pub mod review;
pub mod runtime;
pub mod watcher;

pub use core::IntoSharedProvider;
pub use driver::Driver;
pub use review::ReviewRuntime;
pub use runtime::{RuntimeError, SessionRuntime};
pub use watcher::spawn_vault_watcher;
