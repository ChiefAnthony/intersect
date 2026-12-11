//! Live vault watcher: keeps the SQLite index in step with external edits (Obsidian, editors).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use intersect_domain::{BeliefId, CaptureId, SourceId, SubskillId, TopicId};
use notify::{EventKind, RecursiveMode, Watcher};
use thiserror::Error;

use crate::chunker::{SourceError, chunk_source_path_with_mode};
use crate::index::{IndexError, SqliteIndex, embedding_settings};
use crate::vault::{VaultError, VaultStore};

const DEBOUNCE: Duration = Duration::from_millis(200);
/// Upper bound on how long a steady stream of events can postpone a flush.
const MAX_DELAY: Duration = Duration::from_secs(1);

#[derive(Debug, Error)]
pub enum WatcherError {
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error(transparent)]
    Index(#[from] IndexError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error("file watcher error: {0}")]
    Notify(#[from] notify::Error),
    #[error("failed to spawn watcher thread: {0}")]
    Thread(std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    Subskill,
    Topic,
    Belief,
    Capture,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOutcome {
    Upserted(SyncKind),
    Deleted(SyncKind),
    /// Not a watched file (wrong directory, extension, or an unusable name).
    Ignored,
}

struct WatchedDirs {
    entries: Vec<(PathBuf, SyncKind)>,
}

impl WatchedDirs {
    fn new(vault: &VaultStore) -> Self {
        let entries = [
            (vault.subskills_dir(), SyncKind::Subskill),
            (vault.topics_dir(), SyncKind::Topic),
            (vault.beliefs_dir(), SyncKind::Belief),
            (vault.captures_dir(), SyncKind::Capture),
            (vault.sources_dir(), SyncKind::Source),
        ]
        .into_iter()
        .filter_map(|(dir, kind)| fs::canonicalize(dir).ok().map(|canon| (canon, kind)))
        .collect();
        Self { entries }
    }

    fn classify(&self, path: &Path) -> Option<(SyncKind, String)> {
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            return None;
        }
        let stem = path.file_stem()?.to_str()?;
        if stem.starts_with('.') {
            return None;
        }
        let parent = fs::canonicalize(path.parent()?).ok()?;
        let kind = self
            .entries
            .iter()
            .find(|(dir, _)| *dir == parent)
            .map(|(_, k)| *k)?;
        Some((kind, stem.to_owned()))
    }
}

/// Syncs one changed path into the index: upsert if the file exists, delete the row if not.
/// A file that fails to parse returns `Err` and leaves the index untouched.
pub fn sync_path(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    path: &Path,
) -> Result<SyncOutcome, WatcherError> {
    let dirs = WatchedDirs::new(vault);
    sync_path_with_dirs(vault, index, &dirs, path)
}

fn sync_path_with_dirs(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    dirs: &WatchedDirs,
    path: &Path,
) -> Result<SyncOutcome, WatcherError> {
    let Some((kind, stem)) = dirs.classify(path) else {
        return Ok(SyncOutcome::Ignored);
    };
    let exists = path.exists();
    match kind {
        SyncKind::Subskill => {
            let Ok(id) = SubskillId::new(&stem) else {
                return Ok(SyncOutcome::Ignored);
            };
            if exists {
                index.upsert_subskill(&vault.load_subskill(&id)?)?;
            } else {
                index.delete_subskill(&id)?;
            }
        }
        SyncKind::Topic => {
            let Ok(id) = TopicId::new(&stem) else {
                return Ok(SyncOutcome::Ignored);
            };
            if exists {
                index.upsert_topic(&vault.load_topic(&id)?)?;
            } else {
                index.delete_topic(&id)?;
            }
        }
        SyncKind::Belief => {
            let Ok(id) = BeliefId::new(&stem) else {
                return Ok(SyncOutcome::Ignored);
            };
            if exists {
                for (_, belief) in VaultStore::parse_belief_file(path)? {
                    index.upsert_belief(&belief)?;
                }
            } else {
                index.delete_belief(&id)?;
            }
        }
        SyncKind::Capture => {
            let Ok(id) = CaptureId::new(&stem) else {
                return Ok(SyncOutcome::Ignored);
            };
            if exists {
                index.upsert_capture(&VaultStore::parse_capture_file(path)?)?;
            } else {
                index.delete_capture(&id)?;
            }
        }
        SyncKind::Source => {
            let Ok(id) = SourceId::new(&stem) else {
                return Ok(SyncOutcome::Ignored);
            };
            if exists {
                let record = vault.load_source(&id)?;
                // A metadata-only write (for example `link_source_topic` adding a topic) must
                // not re-chunk or re-embed, which would erase cloud vectors the watcher cannot
                // recreate. Only a changed content hash or a missing index entry re-chunks.
                let indexed_hash = index.source_content_hash(&id)?;
                let has_chunks = !index.list_source_chunks(&id, 1)?.is_empty();
                if indexed_hash.as_deref() == Some(record.content_hash.as_str()) && has_chunks {
                    index.upsert_source_record(&record)?;
                } else {
                    let config = vault.load_config()?;
                    let chunked = chunk_source_path_with_mode(
                        &id,
                        Path::new(&record.origin_path),
                        config.sources.pdf_extractor,
                    )?;
                    let (model, dims) = embedding_settings(&config);
                    let vectors = (config.embeddings.provider == "hash").then(|| {
                        chunked
                            .chunks
                            .iter()
                            .map(|chunk| intersect_domain::hash_embed(&chunk.content, dims))
                            .collect::<Vec<_>>()
                    });
                    index.upsert_source_with_sections(
                        &record,
                        &chunked.chunks,
                        &chunked.sections,
                        vectors
                            .as_ref()
                            .map(|vectors| (model.as_str(), dims, vectors.as_slice())),
                    )?;
                }
            } else {
                index.delete_source(&id)?;
            }
        }
    }
    Ok(if exists {
        SyncOutcome::Upserted(kind)
    } else {
        SyncOutcome::Deleted(kind)
    })
}

enum Msg {
    Fs(notify::Result<notify::Event>),
    Stop,
}

pub struct VaultWatcher;

impl VaultWatcher {
    /// Starts a watcher thread with its own `VaultStore` and SQLite connection.
    pub fn spawn(vault_root: PathBuf) -> Result<WatcherHandle, WatcherError> {
        let vault = VaultStore::open_without_reconcile(&vault_root)?;
        Self::spawn_inner(vault, false)
    }

    /// Starts a watcher thread bound to an existing `VaultStore`, invalidating its caches on
    /// external edits, skipping self-writes, and opening its SQLite connection off the boot path.
    pub fn spawn_for_vault(vault: VaultStore) -> Result<WatcherHandle, WatcherError> {
        Self::spawn_inner(vault, true)
    }

    fn spawn_inner(vault: VaultStore, shared_vault: bool) -> Result<WatcherHandle, WatcherError> {
        let mut initial_index = if shared_vault {
            None
        } else {
            Some(SqliteIndex::open_or_rebuild(&vault)?)
        };
        let (tx, rx) = mpsc::channel::<Msg>();
        let fs_tx = tx.clone();
        let cb_vault = if shared_vault {
            Some(vault.clone())
        } else {
            None
        };
        let mut watcher =
            notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
                if let (Some(v), Ok(event)) = (&cb_vault, &res)
                    && !matches!(event.kind, EventKind::Access(_))
                    && event.paths.iter().any(|p| {
                        p.extension().and_then(|e| e.to_str()) == Some("md")
                            && !v.matches_cached_stamp(p)
                    })
                {
                    v.invalidate_caches();
                }
                let _ = fs_tx.send(Msg::Fs(res));
            })?;
        watcher.watch(vault.root(), RecursiveMode::Recursive)?;
        if shared_vault {
            vault.set_watcher_attached(true);
        }

        let dirs = WatchedDirs::new(&vault);
        let thread = thread::Builder::new()
            .name("intersect-vault-watcher".into())
            .spawn(move || {
                let _watcher = watcher; // dropped (and unwatched) when the thread exits
                let mut pending: BTreeSet<PathBuf> = BTreeSet::new();
                let mut first_at = Instant::now();
                let mut last_at = Instant::now();
                loop {
                    let msg = if pending.is_empty() {
                        rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                    } else {
                        let due = (last_at + DEBOUNCE).min(first_at + MAX_DELAY);
                        rx.recv_timeout(due.saturating_duration_since(Instant::now()))
                    };
                    match msg {
                        Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                        Ok(Msg::Fs(Ok(event))) => {
                            if matches!(event.kind, EventKind::Access(_)) {
                                continue;
                            }
                            if pending.is_empty() {
                                first_at = Instant::now();
                            }
                            last_at = Instant::now();
                            pending.extend(event.paths);
                            if last_at.duration_since(first_at) < MAX_DELAY {
                                continue;
                            }
                        }
                        Ok(Msg::Fs(Err(err))) => {
                            eprintln!("intersect watcher: notify error: {err}");
                            continue;
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    let batch = std::mem::take(&mut pending);
                    let to_sync: Vec<PathBuf> = if shared_vault {
                        batch
                            .into_iter()
                            .filter(|p| !vault.matches_cached_stamp(p))
                            .collect()
                    } else {
                        batch.into_iter().collect()
                    };
                    if to_sync.is_empty() {
                        continue;
                    }
                    let index = match initial_index.as_mut() {
                        Some(idx) => idx,
                        None => match SqliteIndex::open_or_rebuild(&vault) {
                            Ok(idx) => initial_index.insert(idx),
                            Err(err) => {
                                eprintln!("intersect watcher: index open failed: {err}");
                                continue;
                            }
                        },
                    };
                    for path in to_sync {
                        if let Err(err) = sync_path_with_dirs(&vault, index, &dirs, &path) {
                            eprintln!("intersect watcher: skipping {}: {err}", path.display());
                        }
                    }
                }
                if shared_vault {
                    vault.set_watcher_attached(false);
                }
            })
            .map_err(WatcherError::Thread)?;

        Ok(WatcherHandle {
            tx,
            thread: Some(thread),
        })
    }
}

pub struct WatcherHandle {
    tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

impl WatcherHandle {
    /// True while the watcher thread is running.
    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Stops the watcher and joins its thread. Safe to call more than once.
    pub fn stop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
