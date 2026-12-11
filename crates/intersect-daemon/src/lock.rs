//! Vault-level daemon lock. One daemon per vault.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use fs4::fs_std::FileExt;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum VaultLockError {
    #[error("another intersect daemon is already running for this vault (socket: {socket_path:?})")]
    AlreadyRunning { socket_path: Option<String> },
    #[error("vault lock I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

/// The `<vault>/.intersect-daemon.lock` file, holding the daemon pid and socket path.
pub struct VaultDaemonLock {
    file: File,
}

impl VaultDaemonLock {
    /// Takes the exclusive vault lock. A failed try-lock means a live daemon holds it; the
    /// stored socket path is returned so a second instance can report where to connect.
    pub fn acquire(vault: &Path, socket_path: &Path) -> Result<Self, VaultLockError> {
        let path = vault.join(".intersect-daemon.lock");
        let io = |source| VaultLockError::Io {
            path: path.clone(),
            source,
        };
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(io)?;
        if !FileExt::try_lock_exclusive(&file).map_err(io)? {
            return Err(VaultLockError::AlreadyRunning {
                socket_path: read_holder(&path),
            });
        }
        let mut writer = &file;
        writer.set_len(0).map_err(io)?;
        writeln!(writer, "{}", std::process::id()).map_err(io)?;
        writeln!(writer, "{}", socket_path.display()).map_err(io)?;
        intersect_memory::sync_file(&file).map_err(io)?;
        Ok(Self { file })
    }
}

impl Drop for VaultDaemonLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.file);
    }
}

fn read_holder(path: &Path) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    content
        .lines()
        .nth(1)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
}

/// The socket path recorded by the live vault daemon, if any. An embedded CLI uses this to
/// report `SessionHeld { socket_path }` when a session lock is already taken.
pub fn daemon_lock_socket(vault: &Path) -> Option<String> {
    read_holder(&vault.join(".intersect-daemon.lock"))
}

/// True when a live process holds `<vault>/.intersect-daemon.lock`. Does not write the file.
pub fn daemon_lock_is_held(vault: &Path) -> bool {
    let path = vault.join(".intersect-daemon.lock");
    let Ok(file) = OpenOptions::new().read(true).write(true).open(&path) else {
        return false;
    };
    match FileExt::try_lock_exclusive(&file) {
        Ok(true) => {
            let _ = FileExt::unlock(&file);
            false
        }
        _ => true,
    }
}
