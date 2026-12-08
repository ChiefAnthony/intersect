//! Deterministic Unix socket path placement.
//!
//! The socket never lives inside the vault. macOS caps Unix socket paths near 104 bytes, so
//! the vault is mapped to a short stable hex hash under a per-user runtime directory:
//!
//! 1. `$XDG_RUNTIME_DIR/intersect/<vault-hash>.sock`
//! 2. `~/.intersect/run/<vault-hash>.sock`
//!
//! The hash uses FNV-1a over the canonicalized path with only the standard library, so it is
//! stable across processes and Rust releases. No crypto crate is needed.

use std::path::{Path, PathBuf};

/// The environment inputs that select a runtime directory. Injecting them keeps path
/// resolution a pure function and lets tests cover both branches without mutating process env.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SocketEnv {
    pub xdg_runtime_dir: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl SocketEnv {
    pub fn from_process() -> Self {
        Self {
            xdg_runtime_dir: std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from),
            home: std::env::var_os("HOME").map(PathBuf::from),
        }
    }
}

/// The default socket path for `vault`, using the current process environment.
pub fn default_socket_path(vault: &Path) -> PathBuf {
    socket_path(vault, &SocketEnv::from_process())
}

/// The socket path for `vault` under an explicit environment.
pub fn socket_path(vault: &Path, env: &SocketEnv) -> PathBuf {
    let file = format!("{}.sock", vault_hash(vault));
    match &env.xdg_runtime_dir {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join("intersect").join(file),
        _ => env
            .home
            .clone()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".intersect")
            .join("run")
            .join(file),
    }
}

/// A deterministic 12-hex-character hash of the vault path.
pub fn vault_hash(vault: &Path) -> String {
    // Canonicalizing folds symlinks and `..` so two spellings of one vault share a socket.
    // A path that does not exist yet hashes lexically.
    let canonical = std::fs::canonicalize(vault).unwrap_or_else(|_| vault.to_path_buf());
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in canonical.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(xdg: Option<&str>, home: Option<&str>) -> SocketEnv {
        SocketEnv {
            xdg_runtime_dir: xdg.map(PathBuf::from),
            home: home.map(PathBuf::from),
        }
    }

    #[test]
    fn xdg_runtime_dir_wins() {
        let vault = Path::new("/tmp/example-vault");
        let path = socket_path(vault, &env(Some("/run/user/501"), Some("/home/learner")));
        assert_eq!(
            path,
            Path::new("/run/user/501")
                .join("intersect")
                .join(format!("{}.sock", vault_hash(vault)))
        );
    }

    #[test]
    fn falls_back_to_home_when_xdg_is_absent_or_empty() {
        let vault = Path::new("/tmp/example-vault");
        let file = format!("{}.sock", vault_hash(vault));
        assert_eq!(
            socket_path(vault, &env(None, Some("/home/learner"))),
            Path::new("/home/learner")
                .join(".intersect")
                .join("run")
                .join(&file)
        );
        assert_eq!(
            socket_path(vault, &env(Some(""), Some("/home/learner"))),
            Path::new("/home/learner")
                .join(".intersect")
                .join("run")
                .join(&file)
        );
    }

    #[test]
    fn hashing_is_deterministic_and_vault_specific() {
        let a = Path::new("/tmp/vault-a");
        let b = Path::new("/tmp/vault-b");
        assert_eq!(vault_hash(a), vault_hash(a));
        assert_ne!(vault_hash(a), vault_hash(b));
    }

    #[test]
    fn hash_is_twelve_lowercase_hex_characters() {
        let hash = vault_hash(Path::new("/tmp/example-vault"));
        assert_eq!(hash.len(), 12);
        assert!(
            hash.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
    }

    #[test]
    fn socket_path_is_short_enough_for_macos_and_outside_the_vault() {
        let vault =
            Path::new("/Users/someone/Library/Mobile Documents/very long vault name with spaces");
        let path = socket_path(vault, &env(Some("/run/user/501"), None));
        assert!(
            path.to_string_lossy().len() < 104,
            "socket path must fit macOS's limit: {}",
            path.display()
        );
        assert!(!path.starts_with(vault));
    }
}
