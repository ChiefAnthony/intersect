//! API keys the learner typed into the app. They live outside the vault, so syncing or sharing
//! a vault never shares them, in a file only its owner can read. Each is filed under the
//! environment variable it stands in for (a provider's `api_key_env`).

use std::collections::BTreeMap;
use std::fmt;
use std::io::{Error, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static FILE_OVERRIDE: OnceLock<PathBuf> = OnceLock::new();
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Points this process at another credentials file. Only the first call counts; tests use it
/// to stay out of the real one.
pub fn use_credentials_file(path: PathBuf) {
    let _ = FILE_OVERRIDE.set(path);
}

/// `$INTERSECT_CREDENTIALS_FILE`, else `~/.intersect/credentials.toml`.
fn credentials_file() -> Option<PathBuf> {
    if let Some(path) = FILE_OVERRIDE.get() {
        return Some(path.clone());
    }
    let set = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    set("INTERSECT_CREDENTIALS_FILE")
        .map(PathBuf::from)
        .or_else(|| {
            set("HOME").map(|home| {
                PathBuf::from(home)
                    .join(".intersect")
                    .join("credentials.toml")
            })
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeySource {
    /// Typed into the app.
    Stored,
    Environment,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey {
    pub value: String,
    pub source: ApiKeySource,
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKey")
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// The key for `env`: the stored one, else the environment's. Blank counts as unset.
pub fn api_key(env: &str) -> Option<ApiKey> {
    let env = env.trim();
    if env.is_empty() {
        return None;
    }
    let stored = credentials_file()
        .and_then(|path| load(&path).ok())
        .and_then(|mut keys| keys.remove(env))
        .map(|value| (value, ApiKeySource::Stored));
    let environment = || {
        std::env::var(env)
            .ok()
            .map(|value| (value, ApiKeySource::Environment))
    };
    stored
        .filter(|(value, _)| !value.trim().is_empty())
        .or_else(environment)
        .filter(|(value, _)| !value.trim().is_empty())
        .map(|(value, source)| ApiKey { value, source })
}

/// Stores the key for `env`; an empty key removes it.
pub fn store_api_key(env: &str, key: &str) -> std::io::Result<()> {
    let _serial = WRITE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let path = credentials_file()
        .ok_or_else(|| Error::new(ErrorKind::NotFound, "no home folder to keep API keys in"))?;
    let mut keys = load(&path)?;
    if key.is_empty() {
        keys.remove(env);
    } else {
        keys.insert(env.to_owned(), key.to_owned());
    }
    save(&path, &keys)
}

/// Errors never quote the file: it holds secrets.
fn load(path: &Path) -> std::io::Result<BTreeMap<String, String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|_| {
            Error::new(
                ErrorKind::InvalidData,
                format!("{} is not a valid key file", path.display()),
            )
        }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(error) => Err(error),
    }
}

fn save(path: &Path, keys: &BTreeMap<String, String>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let text = toml::to_string(keys).map_err(|_| ErrorKind::InvalidData)?;
    let temp = path.with_extension(format!("toml.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&temp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options
        .open(&temp)
        .and_then(|mut file| {
            file.write_all(text.as_bytes())?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}
