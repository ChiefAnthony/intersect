pub mod config;
pub mod index;
pub mod vault;
pub mod watcher;

pub use config::{
    EmbeddingConfig, HarnessKind, ProviderConfig, RoleModels, VaultConfig, WireProtocol,
};
pub use index::{FtsHit, SqliteIndex};
pub use vault::{
    ConflictKind, ReconcileConflict, ReconcileReport, SessionLock, VaultError, VaultStore,
    belief_id_for, new_capture_id,
};
pub use watcher::{SyncOutcome, VaultWatcher, WatcherHandle, sync_path};
