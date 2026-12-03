use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use fs4::fs_std::FileExt;
use chrono::{DateTime, Utc};
use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, CaptureId, CaptureItem, DebriefSummary, DomainError, DomainEvent, EVENT_SCHEMA_VERSION, EventEnvelope,
    EventSeq, EvidenceRecord, FsrsState, MappedCurriculum, MasteryLevel, PrerequisiteWeight,
    SessionId, SkillDag, Subskill, SubskillId, Topic, TopicId, VaultMutation,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::config::VaultConfig;

#[derive(Debug, Error)]
pub enum VaultError {
    #[error("io error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error("yaml error in {path}: {source}")]
    Yaml {
        path: PathBuf,
        #[source]
        source: serde_yaml_ng::Error,
    },
    #[error("toml error in {path}: {source}")]
    Toml {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("toml serialize error: {0}")]
    TomlSer(#[from] toml::ser::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("missing YAML frontmatter in {0}")]
    MissingFrontmatter(PathBuf),
    #[error("duplicate id `{id}` in {path}")]
    DuplicateId { id: String, path: PathBuf },
    #[error("corrupt event log {path}: {reason}")]
    CorruptEventLog { path: PathBuf, reason: String },
    #[error("session `{0}` is locked by another process")]
    SessionLocked(SessionId),
    #[error("subskill `{0}` not found in vault")]
    SubskillNotFound(SubskillId),
    #[error("belief `{0}` not found in vault")]
    BeliefNotFound(BeliefId),
}

/// A topic/subskill note that could not be parsed and was left out of the loaded DAG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedNote {
    pub path: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct DagLoad {
    pub dag: SkillDag,
    pub skipped: Vec<SkippedNote>,
}

/// Turns a parse failure (bad frontmatter, YAML, or wikilink) into a recorded skip. I/O errors
/// are real faults and still propagate.
fn skip_if_unparseable<T>(
    loaded: Result<T, VaultError>,
    path: &Path,
    skipped: &mut Vec<SkippedNote>,
) -> Result<Option<T>, VaultError> {
    match loaded {
        Ok(value) => Ok(Some(value)),
        Err(
            e @ (VaultError::MissingFrontmatter(_)
            | VaultError::Yaml { .. }
            | VaultError::Domain(_)),
        ) => {
            skipped.push(SkippedNote {
                path: path.to_path_buf(),
                reason: e.to_string(),
            });
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcileConflict {
    pub session_id: SessionId,
    pub seq: EventSeq,
    pub subskill_id: SubskillId,
    pub kind: ConflictKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictKind {
    /// The vault's mastery level differs from the event's `before_level`.
    Mastery {
        expected_before: MasteryLevel,
        actual_level: MasteryLevel,
    },
    /// The vault's `fsrs.last_reviewed` differs from the event's `before.last_reviewed`.
    Fsrs {
        expected_last_reviewed: Option<DateTime<Utc>>,
        actual_last_reviewed: Option<DateTime<Utc>>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub reapplied: usize,
    pub conflicts: Vec<ReconcileConflict>,
}

pub struct SessionLock {
    pub session_id: SessionId,
    _file: File,
}

impl Drop for SessionLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self._file);
    }
}

/// Vault-wide write lock guarding read-modify-write of shared subskill and topic files.
/// Lock order: a session lock may be held when taking this, never the reverse, and nothing
/// holding it may take a session lock or re-take this lock.
struct VaultWriteLock {
    _file: File,
}

impl Drop for VaultWriteLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self._file);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SubskillFrontmatter {
    id: SubskillId,
    title: String,
    #[serde(default)]
    topics: Vec<TopicId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    topic: Option<TopicId>,
    mastery_level: MasteryLevel,
    target_level: MasteryLevel,
    #[serde(default)]
    prerequisites: Vec<String>,
    #[serde(default)]
    prerequisite_weights: BTreeMap<SubskillId, PrerequisiteWeight>,
    #[serde(default)]
    fsrs: FsrsState,
    #[serde(default)]
    evidence_at_current_level: Vec<EvidenceRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    last_applied_events: BTreeMap<SessionId, EventSeq>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TopicFrontmatter {
    id: TopicId,
    title: String,
    target_level: MasteryLevel,
    #[serde(default)]
    subskills: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent_topic: Option<TopicId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BeliefsFrontmatter {
    #[serde(default)]
    beliefs: Vec<BeliefRecord>,
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Hand-rolled FNV-1a (64-bit): stable across Rust releases, unlike `DefaultHasher`.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(FNV_PRIME))
}

/// Deterministic belief id: `<subskill-slug>-<10 hex of FNV-1a(normalized proposition)>`.
/// Normalization lowercases and collapses whitespace so cosmetic rewordings converge.
pub fn belief_id_for(subskill: &SubskillId, proposition: &str) -> BeliefId {
    let normalized = proposition
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let hash = fnv1a64(normalized.as_bytes());
    BeliefId::new(format!("{}-{:010x}", subskill.as_str(), hash & 0xff_ffff_ffff))
        .expect("subskill slug plus hex is a valid slug")
}

/// Deterministic capture id: slug of the concept (max 40 chars) plus a UTC timestamp.
pub fn new_capture_id(concept: &str, now: DateTime<Utc>) -> CaptureId {
    let mut slug = intersect_domain::slugify(concept).unwrap_or_else(|_| "capture".to_owned());
    if slug.len() > 40 {
        slug.truncate(40);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    CaptureId::new(format!("{slug}-{}", now.format("%Y%m%d%H%M%S")))
        .expect("slug plus digits is a valid slug")
}

fn parse_wikilink_slug(raw: &str) -> Result<SubskillId, DomainError> {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix("[[")
        .and_then(|s| s.strip_suffix("]]"))
        .unwrap_or(trimmed);
    SubskillId::new(inner.trim())
}

fn format_wikilink(id: &SubskillId) -> String {
    format!("[[{}]]", id.as_str())
}

fn split_frontmatter<'a>(content: &'a str, path: &Path) -> Result<(&'a str, &'a str), VaultError> {
    let normalized = content.strip_prefix('\u{feff}').unwrap_or(content);
    let rest = normalized
        .strip_prefix("---\n")
        .or_else(|| normalized.strip_prefix("---\r\n"))
        .ok_or_else(|| VaultError::MissingFrontmatter(path.to_path_buf()))?;

    let end_idx = rest
        .find("\n---\n")
        .map(|i| (i, i + 5))
        .or_else(|| rest.find("\r\n---\r\n").map(|i| (i, i + 7)))
        .or_else(|| {
            rest.strip_suffix("\n---")
                .map(|prefix| (prefix.len(), rest.len()))
        })
        .ok_or_else(|| VaultError::MissingFrontmatter(path.to_path_buf()))?;

    Ok((&rest[..end_idx.0], &rest[end_idx.1..]))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| VaultError::Io {
        path: parent.to_path_buf(),
        source: e,
    })?;
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file"),
        std::process::id(),
        Uuid::new_v4()
    );
    let tmp_path = parent.join(tmp_name);
    let result = write_temp_and_rename(&tmp_path, path, bytes);
    if result.is_err() {
        // Best effort: the temp file may not exist if creation itself failed.
        let _ = fs::remove_file(&tmp_path);
        return result;
    }
    // The rename is only durable once the directory entry itself reaches disk.
    sync_dir(parent)
}

fn write_temp_and_rename(tmp_path: &Path, path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    let mut f = File::create(tmp_path).map_err(|e| VaultError::Io {
        path: tmp_path.to_path_buf(),
        source: e,
    })?;
    f.write_all(bytes).map_err(|e| VaultError::Io {
        path: tmp_path.to_path_buf(),
        source: e,
    })?;
    f.sync_all().map_err(|e| VaultError::Io {
        path: tmp_path.to_path_buf(),
        source: e,
    })?;
    drop(f);
    fs::rename(tmp_path, path).map_err(|e| VaultError::Io {
        path: path.to_path_buf(),
        source: e,
    })
}

/// Flushes a directory's entries (new files, renames) to disk. Directories cannot be opened for
/// syncing on non-unix platforms, so this is a no-op there.
fn sync_dir(dir: &Path) -> Result<(), VaultError> {
    #[cfg(unix)]
    {
        File::open(dir)
            .and_then(|d| d.sync_all())
            .map_err(|e| VaultError::Io {
                path: dir.to_path_buf(),
                source: e,
            })?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct VaultStore {
    root: PathBuf,
    /// Set when reconcile at open changed vault state the SQLite index has not seen.
    index_stale: Arc<AtomicBool>,
}

impl VaultStore {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, VaultError> {
        let store = Self::open_without_reconcile(root)?;
        let report = store.reconcile_all_sessions()?;
        if report.reapplied > 0 || !report.conflicts.is_empty() {
            store.index_stale.store(true, Ordering::SeqCst);
        }
        Ok(store)
    }

    pub fn open_without_reconcile(root: impl Into<PathBuf>) -> Result<Self, VaultError> {
        let store = Self {
            root: root.into(),
            index_stale: Arc::new(AtomicBool::new(false)),
        };
        store.ensure_layout()?;
        Ok(store)
    }

    /// Returns whether reconcile at open changed vault state, clearing the flag.
    pub fn take_index_stale(&self) -> bool {
        self.index_stale.swap(false, Ordering::SeqCst)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn index_path(&self) -> PathBuf {
        self.root.join(".intersect-index.sqlite")
    }

    pub fn config_path(&self) -> PathBuf {
        self.root.join("config.toml")
    }

    pub fn topics_dir(&self) -> PathBuf {
        self.root.join("topics")
    }

    pub fn subskills_dir(&self) -> PathBuf {
        self.root.join("subskills")
    }

    pub fn beliefs_dir(&self) -> PathBuf {
        self.root.join("beliefs")
    }

    pub fn captures_dir(&self) -> PathBuf {
        self.root.join("captures")
    }

    pub fn belief_path(&self, id: &BeliefId) -> PathBuf {
        self.beliefs_dir().join(format!("{}.md", id.as_str()))
    }

    pub fn capture_path(&self, id: &CaptureId) -> PathBuf {
        self.captures_dir().join(format!("{}.md", id.as_str()))
    }

    pub fn sessions_dir(&self) -> PathBuf {
        self.root.join("sessions")
    }

    pub fn sources_dir(&self) -> PathBuf {
        self.root.join("sources")
    }

    pub fn subskill_path(&self, id: &SubskillId) -> PathBuf {
        self.subskills_dir().join(format!("{}.md", id.as_str()))
    }

    pub fn topic_path(&self, id: &TopicId) -> PathBuf {
        self.topics_dir().join(format!("{}.md", id.as_str()))
    }

    pub fn session_events_path(&self, id: &SessionId) -> PathBuf {
        self.sessions_dir()
            .join(format!("{}.events.jsonl", id.as_str()))
    }

    pub fn session_debrief_path(&self, id: &SessionId) -> PathBuf {
        self.sessions_dir().join(format!("{}.md", id.as_str()))
    }

    pub fn vault_write_lock_path(&self) -> PathBuf {
        self.root.join(".vault-write.lock")
    }

    pub fn session_lock_path(&self, id: &SessionId) -> PathBuf {
        self.sessions_dir().join(format!("{}.lock", id.as_str()))
    }

    fn ensure_layout(&self) -> Result<(), VaultError> {
        for dir in [
            self.root.clone(),
            self.topics_dir(),
            self.subskills_dir(),
            self.beliefs_dir(),
            self.captures_dir(),
            self.sessions_dir(),
            self.sources_dir(),
        ] {
            fs::create_dir_all(&dir).map_err(|e| VaultError::Io { path: dir, source: e })?;
        }
        let cfg_path = self.config_path();
        if !cfg_path.exists() {
            let serialized = toml::to_string_pretty(&VaultConfig::default())?;
            atomic_write(&cfg_path, serialized.as_bytes())?;
        }
        Ok(())
    }

    pub fn load_config(&self) -> Result<VaultConfig, VaultError> {
        let path = self.config_path();
        let raw = fs::read_to_string(&path).map_err(|e| VaultError::Io {
            path: path.clone(),
            source: e,
        })?;
        toml::from_str(&raw).map_err(|e| VaultError::Toml { path, source: e })
    }

    pub fn save_config(&self, config: &VaultConfig) -> Result<(), VaultError> {
        let serialized = toml::to_string_pretty(config)?;
        atomic_write(&self.config_path(), serialized.as_bytes())
    }

    pub fn acquire_session_lock(&self, session_id: &SessionId) -> Result<SessionLock, VaultError> {
        let path = self.session_lock_path(session_id);
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(|e| VaultError::Io {
                path: path.clone(),
                source: e,
            })?;
        if !FileExt::try_lock_exclusive(&file).map_err(|e| VaultError::Io {
            path: path.clone(),
            source: e,
        })? {
            return Err(VaultError::SessionLocked(session_id.clone()));
        }
        Ok(SessionLock {
            session_id: session_id.clone(),
            _file: file,
        })
    }

    fn acquire_vault_write_lock(&self) -> Result<VaultWriteLock, VaultError> {
        let path = self.vault_write_lock_path();
        let io_err = |e| VaultError::Io {
            path: path.clone(),
            source: e,
        };
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .map_err(io_err)?;
        FileExt::lock_exclusive(&file).map_err(io_err)?;
        Ok(VaultWriteLock { _file: file })
    }

    pub fn append_events(
        &self,
        lock: &SessionLock,
        envelopes: &[EventEnvelope],
    ) -> Result<(), VaultError> {
        if envelopes.is_empty() {
            return Ok(());
        }
        let (existing, valid_len) = self.read_session_events(&lock.session_id)?;
        let mut expected_seq = existing
            .last()
            .map(|e| e.seq.next())
            .unwrap_or_else(|| EventSeq::new(1));

        let path = self.session_events_path(&lock.session_id);

        // Validate and serialize the whole batch before touching the file so a rejected batch
        // persists nothing.
        let mut buf = Vec::new();
        for env in envelopes {
            if env.seq != expected_seq {
                return Err(VaultError::CorruptEventLog {
                    path,
                    reason: format!(
                        "attempted non-contiguous append: expected seq {}, got {}",
                        expected_seq, env.seq
                    ),
                });
            }
            serde_json::to_writer(&mut buf, env)?;
            buf.push(b'\n');
            expected_seq = expected_seq.next();
        }

        let io_err = |e| VaultError::Io {
            path: path.clone(),
            source: e,
        };
        let newly_created = !path.exists();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(io_err)?;
        // Only the lock holder may repair a torn trailing line: lock-free readers never write.
        if file.metadata().map_err(io_err)?.len() > valid_len as u64 {
            file.set_len(valid_len as u64).map_err(io_err)?;
            file.sync_all().map_err(io_err)?;
        }
        // A crash can leave the last line complete but without its '\n'; terminate it so the
        // next event does not get glued onto it.
        if !ends_with_newline_or_empty(&path)? {
            buf.insert(0, b'\n');
        }
        file.write_all(&buf).map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
        if newly_created && let Some(parent) = path.parent() {
            sync_dir(parent)?;
        }
        Ok(())
    }

    /// Loads session events. Read-only: a single torn trailing line (a crash, or a live writer
    /// mid-append) is ignored but left on disk for the lock holder to repair in `append_events`.
    /// Fails hard on mid-file corruption or non-contiguous sequence numbers.
    pub fn load_session_events(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<EventEnvelope>, VaultError> {
        Ok(self.read_session_events(session_id)?.0)
    }

    /// Returns the valid events plus the byte length of the valid prefix of the log.
    fn read_session_events(
        &self,
        session_id: &SessionId,
    ) -> Result<(Vec<EventEnvelope>, usize), VaultError> {
        let path = self.session_events_path(session_id);
        if !path.exists() {
            return Ok((Vec::new(), 0));
        }
        let bytes = fs::read(&path).map_err(|e| VaultError::Io {
            path: path.clone(),
            source: e,
        })?;
        if bytes.is_empty() {
            return Ok((Vec::new(), 0));
        }

        // Split by '\n' preserving byte offsets so the valid prefix length is known exactly.
        let mut events = Vec::new();
        let mut offset = 0usize;
        let mut valid_len = bytes.len();
        let mut expected_seq = EventSeq::new(1);

        while offset < bytes.len() {
            let line_start = offset;
            let rel_nl = bytes[offset..].iter().position(|&b| b == b'\n');
            let (line_bytes, next_offset, is_last) = match rel_nl {
                Some(pos) => {
                    let end = offset + pos;
                    let after = end + 1;
                    (&bytes[offset..end], after, after >= bytes.len())
                }
                None => (&bytes[offset..], bytes.len(), true),
            };
            offset = next_offset;

            let trimmed = line_bytes
                .strip_suffix(b"\r")
                .unwrap_or(line_bytes);
            if trimmed.is_empty() {
                continue;
            }

            let parsed: Result<EventEnvelope, String> = std::str::from_utf8(trimmed)
                .map_err(|e| e.to_string())
                .and_then(|s| serde_json::from_str::<EventEnvelope>(s).map_err(|e| e.to_string()));

            match parsed {
                Ok(env) => {
                    if env.schema_version != EVENT_SCHEMA_VERSION {
                        return Err(VaultError::CorruptEventLog {
                            path,
                            reason: format!("unsupported schema_version {}", env.schema_version),
                        });
                    }
                    if env.seq != expected_seq {
                        return Err(VaultError::CorruptEventLog {
                            path,
                            reason: format!(
                                "sequence gap: expected {}, found {}",
                                expected_seq, env.seq
                            ),
                        });
                    }
                    expected_seq = expected_seq.next();
                    events.push(env);
                }
                Err(_err) if is_last => {
                    // Single torn trailing line: not part of the valid prefix.
                    valid_len = line_start;
                    break;
                }
                Err(err) => {
                    return Err(VaultError::CorruptEventLog {
                        path,
                        reason: format!("mid-file parse error at byte {line_start}: {err}"),
                    });
                }
            }
        }

        Ok((events, valid_len))
    }

    pub fn list_session_ids(&self) -> Result<Vec<SessionId>, VaultError> {
        let mut ids = Vec::new();
        for entry in fs::read_dir(self.sessions_dir()).map_err(|e| VaultError::Io {
            path: self.sessions_dir(),
            source: e,
        })? {
            let entry = entry.map_err(|e| VaultError::Io {
                path: self.sessions_dir(),
                source: e,
            })?;
            let name = entry.file_name();
            if let Some(stem) = name.to_str().and_then(|s| s.strip_suffix(".events.jsonl"))
                && let Ok(id) = SessionId::new(stem)
            {
                ids.push(id);
            }
        }
        ids.sort();
        Ok(ids)
    }

    pub fn load_subskill(&self, id: &SubskillId) -> Result<Subskill, VaultError> {
        let path = self.subskill_path(id);
        let content = fs::read_to_string(&path).map_err(|e| VaultError::Io {
            path: path.clone(),
            source: e,
        })?;
        let (yaml_str, body) = split_frontmatter(&content, &path)?;
        let fm: SubskillFrontmatter =
            serde_yaml_ng::from_str(yaml_str).map_err(|e| VaultError::Yaml {
                path: path.clone(),
                source: e,
            })?;

        let mut topics = fm.topics;
        if let Some(single) = fm.topic
            && !topics.contains(&single)
        {
            topics.push(single);
        }
        let mut prerequisites = Vec::with_capacity(fm.prerequisites.len());
        for raw in &fm.prerequisites {
            prerequisites.push(parse_wikilink_slug(raw)?);
        }

        Ok(Subskill {
            id: fm.id,
            title: fm.title,
            topics,
            mastery_level: fm.mastery_level,
            target_level: fm.target_level,
            prerequisites,
            prerequisite_weights: fm.prerequisite_weights,
            fsrs: fm.fsrs,
            evidence_at_current_level: fm.evidence_at_current_level,
            last_applied_events: fm.last_applied_events,
            notes_markdown: body.to_owned(),
        })
    }

    pub fn save_subskill(&self, subskill: &Subskill) -> Result<(), VaultError> {
        let fm = SubskillFrontmatter {
            id: subskill.id.clone(),
            title: subskill.title.clone(),
            topics: subskill.topics.clone(),
            topic: None,
            mastery_level: subskill.mastery_level,
            target_level: subskill.target_level,
            prerequisites: subskill.prerequisites.iter().map(format_wikilink).collect(),
            prerequisite_weights: subskill.prerequisite_weights.clone(),
            fsrs: subskill.fsrs.clone(),
            evidence_at_current_level: subskill.evidence_at_current_level.clone(),
            last_applied_events: subskill.last_applied_events.clone(),
        };
        let yaml = serde_yaml_ng::to_string(&fm).map_err(|e| VaultError::Yaml {
            path: self.subskill_path(&subskill.id),
            source: e,
        })?;
        let mut doc = String::new();
        doc.push_str("---\n");
        doc.push_str(&yaml);
        if !yaml.ends_with('\n') {
            doc.push('\n');
        }
        doc.push_str("---\n");
        doc.push_str(&subskill.notes_markdown);
        atomic_write(&self.subskill_path(&subskill.id), doc.as_bytes())
    }

    pub fn load_topic(&self, id: &TopicId) -> Result<Topic, VaultError> {
        let path = self.topic_path(id);
        let content = fs::read_to_string(&path).map_err(|e| VaultError::Io {
            path: path.clone(),
            source: e,
        })?;
        let (yaml_str, body) = split_frontmatter(&content, &path)?;
        let fm: TopicFrontmatter =
            serde_yaml_ng::from_str(yaml_str).map_err(|e| VaultError::Yaml {
                path: path.clone(),
                source: e,
            })?;
        let mut subskills = Vec::with_capacity(fm.subskills.len());
        for raw in &fm.subskills {
            subskills.push(parse_wikilink_slug(raw)?);
        }
        Ok(Topic {
            id: fm.id,
            title: fm.title,
            target_level: fm.target_level,
            subskills,
            parent_topic: fm.parent_topic,
            overview_markdown: body.to_owned(),
        })
    }

    pub fn save_topic(&self, topic: &Topic) -> Result<(), VaultError> {
        let fm = TopicFrontmatter {
            id: topic.id.clone(),
            title: topic.title.clone(),
            target_level: topic.target_level,
            subskills: topic.subskills.iter().map(format_wikilink).collect(),
            parent_topic: topic.parent_topic.clone(),
        };
        let yaml = serde_yaml_ng::to_string(&fm).map_err(|e| VaultError::Yaml {
            path: self.topic_path(&topic.id),
            source: e,
        })?;
        let mut doc = String::new();
        doc.push_str("---\n");
        doc.push_str(&yaml);
        if !yaml.ends_with('\n') {
            doc.push('\n');
        }
        doc.push_str("---\n");
        doc.push_str(&topic.overview_markdown);
        atomic_write(&self.topic_path(&topic.id), doc.as_bytes())
    }

    /// Loads the DAG, ignoring notes that fail to parse. Use `load_dag_report` to see which.
    pub fn load_dag(&self) -> Result<SkillDag, VaultError> {
        Ok(self.load_dag_report()?.dag)
    }

    /// Loads the DAG, skipping topic/subskill notes that are not valid vault documents (for
    /// example a plain Obsidian note without frontmatter) and reporting them in `skipped`.
    /// I/O failures and duplicate ids still fail the load. A valid subskill whose prerequisite
    /// was skipped (or is simply absent) keeps its dangling edge, as before.
    pub fn load_dag_report(&self) -> Result<DagLoad, VaultError> {
        let mut dag = SkillDag::new();
        let mut skipped = Vec::new();

        for entry in fs::read_dir(self.topics_dir()).map_err(|e| VaultError::Io {
            path: self.topics_dir(),
            source: e,
        })? {
            let entry = entry.map_err(|e| VaultError::Io {
                path: self.topics_dir(),
                source: e,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && let Ok(id) = TopicId::new(stem)
            {
                let Some(topic) = skip_if_unparseable(self.load_topic(&id), &path, &mut skipped)?
                else {
                    continue;
                };
                if dag.topics.contains_key(&topic.id) {
                    return Err(VaultError::DuplicateId {
                        id: topic.id.to_string(),
                        path,
                    });
                }
                dag.topics.insert(topic.id.clone(), topic);
            }
        }

        for entry in fs::read_dir(self.subskills_dir()).map_err(|e| VaultError::Io {
            path: self.subskills_dir(),
            source: e,
        })? {
            let entry = entry.map_err(|e| VaultError::Io {
                path: self.subskills_dir(),
                source: e,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("md")
                && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
                && let Ok(id) = SubskillId::new(stem)
            {
                let Some(sub) = skip_if_unparseable(self.load_subskill(&id), &path, &mut skipped)?
                else {
                    continue;
                };
                if dag.subskills.contains_key(&sub.id) {
                    return Err(VaultError::DuplicateId {
                        id: sub.id.to_string(),
                        path,
                    });
                }
                dag.subskills.insert(sub.id.clone(), sub);
            }
        }

        Ok(DagLoad { dag, skipped })
    }

    /// Loads every belief in `beliefs/`. Reads both the single-belief files written by
    /// `upsert_belief` and the M1 multi-belief files (`beliefs:` list in frontmatter).
    /// Single-belief files win over a multi-belief entry with the same id.
    pub fn load_beliefs(&self) -> Result<Vec<BeliefRecord>, VaultError> {
        let mut paths = Vec::new();
        for entry in fs::read_dir(self.beliefs_dir()).map_err(|e| VaultError::Io {
            path: self.beliefs_dir(),
            source: e,
        })? {
            let path = entry
                .map_err(|e| VaultError::Io {
                    path: self.beliefs_dir(),
                    source: e,
                })?
                .path();
            if path.extension().and_then(|e| e.to_str()) == Some("md") {
                paths.push(path);
            }
        }
        paths.sort();
        let mut by_id: BTreeMap<BeliefId, (bool, BeliefRecord)> = BTreeMap::new();
        for path in paths {
            let Ok(parsed) = Self::parse_belief_file(&path) else {
                continue;
            };
            for (single, rec) in parsed {
                match by_id.get(&rec.id) {
                    Some((true, _)) if !single => {}
                    _ => {
                        by_id.insert(rec.id.clone(), (single, rec));
                    }
                }
            }
        }
        Ok(by_id.into_values().map(|(_, r)| r).collect())
    }

    /// Parses one belief file into `(is_single_belief_file, record)` pairs.
    pub fn parse_belief_file(path: &Path) -> Result<Vec<(bool, BeliefRecord)>, VaultError> {
        let raw = fs::read_to_string(path).map_err(|e| VaultError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        let Ok((yaml, _)) = split_frontmatter(&raw, path) else {
            return Ok(Vec::new());
        };
        let yaml_err = |e| VaultError::Yaml {
            path: path.to_path_buf(),
            source: e,
        };
        let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(yaml).map_err(yaml_err)?;
        if value.get("beliefs").is_some() {
            let fm: BeliefsFrontmatter = serde_yaml_ng::from_value(value).map_err(yaml_err)?;
            Ok(fm.beliefs.into_iter().map(|b| (false, b)).collect())
        } else {
            let rec: BeliefRecord = serde_yaml_ng::from_value(value).map_err(yaml_err)?;
            Ok(vec![(true, rec)])
        }
    }

    /// Writes `beliefs/<id>.md` atomically. Re-upserting the same id rewrites the same file.
    pub fn upsert_belief(&self, belief: &BeliefRecord) -> Result<(), VaultError> {
        let path = self.belief_path(&belief.id);
        let yaml = serde_yaml_ng::to_string(belief).map_err(|e| VaultError::Yaml {
            path: path.clone(),
            source: e,
        })?;
        let status = match belief.status {
            BeliefStatus::ActiveMisconception => "active misconception",
            BeliefStatus::VerifiedMentalModel => "verified mental model",
            BeliefStatus::Resolved => "resolved",
        };
        let mut doc = format!("---\n{yaml}");
        if !yaml.ends_with('\n') {
            doc.push('\n');
        }
        doc.push_str(&format!(
            "---\n# Belief\n\n{}\n\n## Reasoning pattern\n\n{}\n\n## Status\n\n{status}\n",
            belief.proposition, belief.reasoning_pattern
        ));
        atomic_write(&path, doc.as_bytes())
    }

    pub fn set_belief_status(
        &self,
        id: &BeliefId,
        status: BeliefStatus,
        at: DateTime<Utc>,
    ) -> Result<BeliefRecord, VaultError> {
        let direct = self.belief_path(id);
        let mut belief = if direct.exists() {
            Self::parse_belief_file(&direct)?
                .into_iter()
                .map(|(_, b)| b)
                .find(|b| &b.id == id)
        } else {
            None
        };
        if belief.is_none() {
            belief = self.load_beliefs()?.into_iter().find(|b| &b.id == id);
        }
        let mut belief = belief.ok_or_else(|| VaultError::BeliefNotFound(id.clone()))?;
        belief.status = status;
        belief.updated_at = at;
        self.upsert_belief(&belief)?;
        Ok(belief)
    }

    pub fn parse_capture_file(path: &Path) -> Result<CaptureItem, VaultError> {
        let raw = fs::read_to_string(path).map_err(|e| VaultError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        let (yaml, _) = split_frontmatter(&raw, path)?;
        serde_yaml_ng::from_str(yaml).map_err(|e| VaultError::Yaml {
            path: path.to_path_buf(),
            source: e,
        })
    }

    pub fn save_capture(&self, capture: &CaptureItem) -> Result<(), VaultError> {
        let path = self.capture_path(&capture.id);
        let yaml = serde_yaml_ng::to_string(capture).map_err(|e| VaultError::Yaml {
            path: path.clone(),
            source: e,
        })?;
        let mut doc = format!("---\n{yaml}");
        if !yaml.ends_with('\n') {
            doc.push('\n');
        }
        doc.push_str(&format!("---\n# {}\n", capture.concept));
        if let Some(src) = &capture.source {
            match src.line {
                Some(line) => doc.push_str(&format!("\nSource: {}:{line}\n", src.path)),
                None => doc.push_str(&format!("\nSource: {}\n", src.path)),
            }
        }
        atomic_write(&path, doc.as_bytes())
    }

    pub fn load_capture(&self, id: &CaptureId) -> Result<CaptureItem, VaultError> {
        Self::parse_capture_file(&self.capture_path(id))
    }

    /// All captures, oldest first (ties broken by id).
    pub fn list_captures(&self) -> Result<Vec<CaptureItem>, VaultError> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.captures_dir()).map_err(|e| VaultError::Io {
            path: self.captures_dir(),
            source: e,
        })? {
            let path = entry
                .map_err(|e| VaultError::Io {
                    path: self.captures_dir(),
                    source: e,
                })?
                .path();
            if path.extension().and_then(|e| e.to_str()) == Some("md")
                && let Ok(item) = Self::parse_capture_file(&path)
            {
                out.push(item);
            }
        }
        out.sort_by(|a, b| (a.captured_at, &a.id).cmp(&(b.captured_at, &b.id)));
        Ok(out)
    }

    /// Non-destructively merges a newly mapped curriculum into the vault.
    /// Existing subskills preserve mastery, FSRS state, evidence, and body notes.
    pub fn merge_mapped_dag(
        &self,
        curriculum: &MappedCurriculum,
        target_level: MasteryLevel,
    ) -> Result<(), VaultError> {
        let mut seen = BTreeSet::new();
        let mut proposed_edges: BTreeMap<SubskillId, Vec<SubskillId>> = BTreeMap::new();
        for s in &curriculum.subskills {
            if !seen.insert(s.id.clone()) {
                return Err(DomainError::DuplicateSubskill(s.id.to_string()).into());
            }
            proposed_edges.insert(s.id.clone(), s.prerequisites.clone());
        }

        // Held to the end of the function: every load-modify-save below must be one critical
        // section. The helpers it calls (load_*/save_*) do not take the lock.
        let _write_guard = self.acquire_vault_write_lock()?;
        let existing = self.load_dag()?;
        existing.validate_acyclic_union(&proposed_edges)?;

        let topic_path = self.topic_path(&curriculum.topic_id);
        let topic = if topic_path.exists() {
            let mut existing_topic = self.load_topic(&curriculum.topic_id)?;
            for s in &curriculum.subskills {
                if !existing_topic.subskills.contains(&s.id) {
                    existing_topic.subskills.push(s.id.clone());
                }
            }
            existing_topic
        } else {
            Topic {
                id: curriculum.topic_id.clone(),
                title: curriculum.title.clone(),
                target_level,
                subskills: curriculum.subskills.iter().map(|s| s.id.clone()).collect(),
                parent_topic: None,
                overview_markdown: if curriculum.overview_markdown.is_empty() {
                    format!("# {}\n", curriculum.title)
                } else {
                    curriculum.overview_markdown.clone()
                },
            }
        };
        self.save_topic(&topic)?;

        for proposed in &curriculum.subskills {
            let path = self.subskill_path(&proposed.id);
            if path.exists() {
                let mut existing_sub = self.load_subskill(&proposed.id)?;
                if !existing_sub.topics.contains(&curriculum.topic_id) {
                    existing_sub.topics.push(curriculum.topic_id.clone());
                }
                for prereq in &proposed.prerequisites {
                    if !existing_sub.prerequisites.contains(prereq) {
                        existing_sub.prerequisites.push(prereq.clone());
                    }
                    if let Some(w) = proposed.prerequisite_weights.get(prereq) {
                        existing_sub
                            .prerequisite_weights
                            .entry(prereq.clone())
                            .or_insert(*w);
                    }
                }
                self.save_subskill(&existing_sub)?;
            } else {
                let notes = if proposed.initial_notes.is_empty() {
                    format!("# {}\n", proposed.title)
                } else {
                    proposed.initial_notes.clone()
                };
                let sub = Subskill {
                    id: proposed.id.clone(),
                    title: proposed.title.clone(),
                    topics: vec![curriculum.topic_id.clone()],
                    mastery_level: MasteryLevel::UNSEEN,
                    target_level,
                    prerequisites: proposed.prerequisites.clone(),
                    prerequisite_weights: proposed.prerequisite_weights.clone(),
                    fsrs: FsrsState::default(),
                    evidence_at_current_level: Vec::new(),
                    last_applied_events: BTreeMap::new(),
                    notes_markdown: notes,
                };
                self.save_subskill(&sub)?;
            }
        }

        Ok(())
    }

    pub fn apply_vault_mutation(
        &self,
        mutation: &VaultMutation,
        target_level: MasteryLevel,
    ) -> Result<Option<ReconcileConflict>, VaultError> {
        match mutation {
            VaultMutation::MergeCurriculum(curr) => {
                self.merge_mapped_dag(curr, target_level)?;
                Ok(None)
            }
            VaultMutation::ApplyMasteryUpdate {
                session_id,
                seq,
                subskill_id,
                before_level,
                after_level,
                evidence_added,
                evidence_cleared,
            } => self.apply_mastery_update_idempotent(
                session_id,
                *seq,
                subskill_id,
                *before_level,
                *after_level,
                evidence_added.as_ref(),
                *evidence_cleared,
            ),
            VaultMutation::WriteSessionDebrief {
                session_id,
                debrief,
            } => {
                self.write_session_debrief(session_id, debrief)?;
                Ok(None)
            }
            VaultMutation::ApplyFsrsUpdate {
                session_id,
                seq,
                subskill_id,
                before,
                after,
            } => self.apply_fsrs_update_idempotent(session_id, *seq, subskill_id, before, after),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_mastery_update_idempotent(
        &self,
        session_id: &SessionId,
        seq: EventSeq,
        subskill_id: &SubskillId,
        before_level: MasteryLevel,
        after_level: MasteryLevel,
        evidence_added: Option<&EvidenceRecord>,
        evidence_cleared: bool,
    ) -> Result<Option<ReconcileConflict>, VaultError> {
        let _write_guard = self.acquire_vault_write_lock()?;
        if !self.subskill_path(subskill_id).exists() {
            return Err(VaultError::SubskillNotFound(subskill_id.clone()));
        }
        let mut sub = self.load_subskill(subskill_id)?;

        // Already applied for this session: idempotent no-op.
        if sub
            .last_applied_events
            .get(session_id)
            .is_some_and(|applied| *applied >= seq)
        {
            return Ok(None);
        }

        // Guard against overwriting another session's newer promotion or manual Obsidian edit.
        // The event is consumed either way, so a stale event cannot be applied later if the
        // subskill happens to return to `before_level`.
        if sub.mastery_level != before_level {
            let conflict = ReconcileConflict {
                session_id: session_id.clone(),
                seq,
                subskill_id: subskill_id.clone(),
                kind: ConflictKind::Mastery {
                    expected_before: before_level,
                    actual_level: sub.mastery_level,
                },
            };
            sub.last_applied_events.insert(session_id.clone(), seq);
            self.save_subskill(&sub)?;
            return Ok(Some(conflict));
        }

        sub.mastery_level = after_level;
        if evidence_cleared {
            sub.evidence_at_current_level.clear();
        } else if let Some(ev) = evidence_added
            && !sub.evidence_at_current_level.contains(ev)
        {
            sub.evidence_at_current_level.push(ev.clone());
        }
        sub.last_applied_events.insert(session_id.clone(), seq);
        self.save_subskill(&sub)?;
        Ok(None)
    }

    pub fn apply_fsrs_update_idempotent(
        &self,
        session_id: &SessionId,
        seq: EventSeq,
        subskill_id: &SubskillId,
        before: &FsrsState,
        after: &FsrsState,
    ) -> Result<Option<ReconcileConflict>, VaultError> {
        let _write_guard = self.acquire_vault_write_lock()?;
        if !self.subskill_path(subskill_id).exists() {
            return Err(VaultError::SubskillNotFound(subskill_id.clone()));
        }
        let mut sub = self.load_subskill(subskill_id)?;
        if sub
            .last_applied_events
            .get(session_id)
            .is_some_and(|applied| *applied >= seq)
        {
            return Ok(None);
        }
        // Consume a conflicting event so it can never apply later, as mastery updates do.
        if sub.fsrs.last_reviewed != before.last_reviewed {
            let conflict = ReconcileConflict {
                session_id: session_id.clone(),
                seq,
                subskill_id: subskill_id.clone(),
                kind: ConflictKind::Fsrs {
                    expected_last_reviewed: before.last_reviewed,
                    actual_last_reviewed: sub.fsrs.last_reviewed,
                },
            };
            sub.last_applied_events.insert(session_id.clone(), seq);
            self.save_subskill(&sub)?;
            return Ok(Some(conflict));
        }
        sub.fsrs = after.clone();
        sub.last_applied_events.insert(session_id.clone(), seq);
        self.save_subskill(&sub)?;
        Ok(None)
    }

    pub fn write_session_debrief(
        &self,
        session_id: &SessionId,
        debrief: &DebriefSummary,
    ) -> Result<(), VaultError> {
        let mut md = format!("# Session {}\n\n{}\n", session_id.as_str(), debrief.summary_markdown);
        if !debrief.frontier_gains.is_empty() {
            md.push_str("\n## Frontier gains\n");
            for g in &debrief.frontier_gains {
                md.push_str(&format!("- {g}\n"));
            }
        }
        if !debrief.newly_recorded_misconceptions.is_empty() {
            md.push_str("\n## Recorded misconceptions\n");
            for m in &debrief.newly_recorded_misconceptions {
                md.push_str(&format!("- {m}\n"));
            }
        }
        atomic_write(&self.session_debrief_path(session_id), md.as_bytes())
    }

    /// Reconciles all session logs against subskill Markdown files on vault open,
    /// healing any crash between `.events.jsonl` fsync and `.md` atomic write.
    pub fn reconcile_all_sessions(&self) -> Result<ReconcileReport, VaultError> {
        let mut report = ReconcileReport::default();
        for session_id in self.list_session_ids()? {
            let sub_report = self.reconcile_session(&session_id)?;
            report.reapplied += sub_report.reapplied;
            report.conflicts.extend(sub_report.conflicts);
        }
        Ok(report)
    }

    pub fn reconcile_session(&self, session_id: &SessionId) -> Result<ReconcileReport, VaultError> {
        let mut report = ReconcileReport::default();
        let events = self.load_session_events(session_id)?;
        for env in &events {
            let subskill_id = match &env.event {
                DomainEvent::MasteryUpdated { subskill_id, .. }
                | DomainEvent::FsrsUpdated { subskill_id, .. } => subskill_id,
                _ => continue,
            };
            if !self.subskill_path(subskill_id).exists() {
                continue;
            }
            let sub = self.load_subskill(subskill_id)?;
            if sub
                .last_applied_events
                .get(session_id)
                .is_some_and(|applied| *applied >= env.seq)
            {
                continue;
            }
            let outcome = match &env.event {
                DomainEvent::MasteryUpdated {
                    before_level,
                    after_level,
                    evidence_added,
                    evidence_cleared,
                    ..
                } => self.apply_mastery_update_idempotent(
                    session_id,
                    env.seq,
                    subskill_id,
                    *before_level,
                    *after_level,
                    evidence_added.as_ref(),
                    *evidence_cleared,
                )?,
                DomainEvent::FsrsUpdated { before, after, .. } => self
                    .apply_fsrs_update_idempotent(session_id, env.seq, subskill_id, before, after)?,
                _ => continue,
            };
            match outcome {
                Some(conflict) => report.conflicts.push(conflict),
                None => report.reapplied += 1,
            }
        }
        Ok(report)
    }
}

fn ends_with_newline_or_empty(path: &Path) -> Result<bool, VaultError> {
    let io_err = |e| VaultError::Io {
        path: path.to_path_buf(),
        source: e,
    };
    let mut file = File::open(path).map_err(io_err)?;
    if file.metadata().map_err(io_err)?.len() == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::End(-1)).map_err(io_err)?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last).map_err(io_err)?;
    Ok(last[0] == b'\n')
}
