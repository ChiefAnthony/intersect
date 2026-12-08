//! Vault watcher spawn used by the CLI's interactive sessions.

use std::path::Path;

use intersect_memory::{VaultWatcher, WatcherHandle};

/// Starts the index watcher, or returns `None` after logging when it cannot start.
pub fn spawn_vault_watcher(vault_path: &Path) -> Option<WatcherHandle> {
    match VaultWatcher::spawn(vault_path.to_path_buf()) {
        Ok(handle) => Some(handle),
        Err(err) => {
            eprintln!("intersect: vault watcher not started: {err}");
            None
        }
    }
}
