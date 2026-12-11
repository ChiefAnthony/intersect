use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, Utc};
use fs4::fs_std::FileExt;
use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, CaptureId, CaptureItem, CaptureStatus, DebriefSummary,
    DomainError, DomainEvent, EVENT_SCHEMA_VERSION, EventEnvelope, EventSeq, EvidenceRecord,
    FsrsState, MappedCurriculum, MasteryLevel, PrerequisiteWeight, SessionId, SkillDag,
    SourceChunkRef, SourceId, SourceScope, StudyLanguage, Subskill, SubskillId, Topic, TopicId,
    VaultMutation,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::config::{SettingsUpdate, VaultConfig};

#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("unknown provider `{0}`")]
    UnknownProvider(String),
    #[error(transparent)]
    Vault(#[from] VaultError),
}

/// A validated settings change: the exact file text to write and the resulting config
/// (with built-in providers merged).
#[derive(Debug, Clone)]
pub struct SettingsPlan {
    rendered: String,
    pub config: VaultConfig,
}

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
    #[error("source `{0}` not found in vault")]
    SourceNotFound(SourceId),
    #[error("topic `{0}` not found in vault")]
    TopicNotFound(TopicId),
    #[error("session `{0}` not found in vault")]
    SessionNotFound(SessionId),
    #[error("capture `{0}` not found in vault")]
    CaptureNotFound(CaptureId),
    #[error("source `{source_id}` is still used by {}", .topics.join(", "))]
    SourceInUse {
        source_id: SourceId,
        topics: Vec<String>,
    },
    #[error("{0}")]
    RemovalRefused(String),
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

#[derive(Debug, Clone, Copy)]
struct AppendTail {
    expected_seq: EventSeq,
    file_len: u64,
    ends_with_newline: bool,
}

#[derive(Debug, Clone)]
pub struct SessionLogHint {
    pub topic_id: TopicId,
    pub completed: bool,
    pub last_at: DateTime<Utc>,
}

pub struct SessionLock {
    pub session_id: SessionId,
    _file: File,
    tail: Mutex<Option<AppendTail>>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_anchors: Vec<SourceChunkRef>,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sources: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    source_scopes: Vec<SourceScope>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    placement_completed: bool,
    #[serde(default, skip_serializing_if = "StudyLanguage::is_english")]
    study_language: StudyLanguage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BeliefsFrontmatter {
    #[serde(default)]
    beliefs: Vec<BeliefRecord>,
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// Hand-rolled FNV-1a (64-bit): stable across Rust releases, unlike `DefaultHasher`.
pub(crate) fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(FNV_OFFSET, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(FNV_PRIME)
    })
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
    BeliefId::new(format!(
        "{}-{:010x}",
        subskill.as_str(),
        hash & 0xff_ffff_ffff
    ))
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
    SubskillId::new(wikilink_inner(raw))
}

/// Strips optional `[[…]]` wikilink syntax and surrounding whitespace.
pub(crate) fn wikilink_inner(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix("[[")
        .and_then(|s| s.strip_suffix("]]"))
        .unwrap_or(trimmed)
        .trim()
}

fn format_wikilink(id: &SubskillId) -> String {
    format_id_wikilink(id.as_str())
}

fn union_source_anchors(target: &mut Vec<SourceChunkRef>, incoming: &[SourceChunkRef]) {
    for anchor in incoming {
        if let Some(existing) = target.iter_mut().find(|existing| {
            existing.source_id == anchor.source_id && existing.chunk_index == anchor.chunk_index
        }) {
            // The same chunk re-anchored at a newer revision replaces the stale hash in place.
            *existing = anchor.clone();
        } else {
            target.push(anchor.clone());
        }
    }
}

fn parse_source_wikilink(raw: &str) -> Result<SourceId, DomainError> {
    SourceId::new(wikilink_inner(raw))
}

pub(crate) fn format_id_wikilink(id: &str) -> String {
    format!("[[{id}]]")
}

pub(super) fn render_frontmatter_doc<T: Serialize>(
    fm: &T,
    body: &str,
    path: &Path,
) -> Result<String, VaultError> {
    let yaml = serde_yaml_ng::to_string(fm).map_err(|e| VaultError::Yaml {
        path: path.to_path_buf(),
        source: e,
    })?;
    let mut doc = format!("---\n{yaml}");
    if !yaml.ends_with('\n') {
        doc.push('\n');
    }
    doc.push_str("---\n");
    doc.push_str(body);
    Ok(doc)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mtime_sec: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime_sec: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(not(unix))]
    modified: Option<std::time::SystemTime>,
}

impl FileStamp {
    fn from_metadata(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: meta.len(),
                ino: meta.ino(),
                mtime_sec: meta.mtime(),
                mtime_nsec: meta.mtime_nsec(),
                ctime_sec: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                len: meta.len(),
                modified: meta.modified().ok(),
            }
        }
    }

    fn of_path(path: &Path) -> Option<Self> {
        fs::metadata(path).ok().map(|m| Self::from_metadata(&m))
    }
}

#[derive(Debug, Clone)]
enum CachedParse<T> {
    Parsed(T),
    Skipped(String),
}

type BeliefFileEntries = Option<Vec<(bool, BeliefRecord)>>;

#[derive(Debug, Clone)]
struct DagSnapshot {
    topics_dir: Option<FileStamp>,
    subskills_dir: Option<FileStamp>,
    generation: u64,
    load: Arc<DagLoad>,
}

#[derive(Debug, Clone)]
struct BeliefsSnapshot {
    beliefs_dir: Option<FileStamp>,
    generation: u64,
    records: Arc<Vec<BeliefRecord>>,
}

#[derive(Debug, Default)]
struct DagCache {
    topics: HashMap<OsString, (FileStamp, CachedParse<Topic>)>,
    subskills: HashMap<OsString, (FileStamp, CachedParse<Subskill>)>,
    dag_snapshot: Option<DagSnapshot>,
    beliefs: HashMap<OsString, (FileStamp, BeliefFileEntries)>,
    beliefs_snapshot: Option<BeliefsSnapshot>,
    captures: HashMap<OsString, (FileStamp, Option<CaptureItem>)>,
    reconciled_clean: HashMap<OsString, (FileStamp, Option<FileStamp>)>,
}

pub(super) fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// True when `"track_completed"` appears as a JSON string value rather than the
/// `SessionDebriefSurface.track_completed` boolean field key.
fn line_may_be_track_completed(line: &[u8]) -> bool {
    let needle = b"\"track_completed\"";
    let mut start = 0;
    while let Some(rel) = line[start..]
        .windows(needle.len())
        .position(|w| w == needle)
    {
        let after = &line[start + rel + needle.len()..];
        let next_non_ws = after.iter().copied().find(|b| !b.is_ascii_whitespace());
        if next_non_ws != Some(b':') {
            return true;
        }
        start += rel + needle.len();
    }
    false
}

pub(super) fn list_md_files(dir: &Path) -> Result<Vec<PathBuf>, VaultError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| VaultError::Io {
        path: dir.to_path_buf(),
        source: e,
    })? {
        let entry = entry.map_err(|e| VaultError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;
        let name = entry.file_name();
        if Path::new(&name).extension().and_then(|e| e.to_str()) == Some("md") {
            entries.push((name, entry.path()));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries.into_iter().map(|(_, p)| p).collect())
}

fn list_md_files_with_stamps(dir: &Path) -> Result<Vec<(PathBuf, Option<FileStamp>)>, VaultError> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir).map_err(|e| VaultError::Io {
        path: dir.to_path_buf(),
        source: e,
    })? {
        let entry = entry.map_err(|e| VaultError::Io {
            path: dir.to_path_buf(),
            source: e,
        })?;
        let name = entry.file_name();
        if Path::new(&name).extension().and_then(|e| e.to_str()) == Some("md") {
            let stamp = entry.metadata().ok().map(|m| FileStamp::from_metadata(&m));
            entries.push((name, entry.path(), stamp));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries.into_iter().map(|(_, p, s)| (p, s)).collect())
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

/// Flushes a file or directory descriptor to the storage controller.
///
/// On macOS, `File::sync_all` and `File::sync_data` both call `fcntl(F_FULLFSYNC)` (~3-10 ms
/// per barrier). Calling POSIX `fsync` directly matches SQLite's default macOS durability while
/// staying durable across process crashes and restarts.
pub fn sync_file(file: &File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd;
        let fd = file.as_raw_fd();
        loop {
            let rc = unsafe { libc::fsync(fd) };
            if rc == 0 {
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            if err.kind() != std::io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), VaultError> {
    atomic_write_opt_dir_sync(path, bytes, true)
}

fn atomic_write_opt_dir_sync(
    path: &Path,
    bytes: &[u8],
    do_sync_dir: bool,
) -> Result<(), VaultError> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        fs::create_dir_all(parent).map_err(|e| VaultError::Io {
            path: parent.to_path_buf(),
            source: e,
        })?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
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
    if do_sync_dir {
        // The rename is only durable once the directory entry itself reaches disk.
        sync_dir(parent)?;
    }
    Ok(())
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
    sync_file(&f).map_err(|e| VaultError::Io {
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
            .and_then(|d| sync_file(&d))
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
    /// True while a `VaultWatcher` is actively invalidating this store on external edits.
    watcher_attached: Arc<AtomicBool>,
    /// Bumped whenever an external filesystem event invalidates cached directory snapshots.
    external_generation: Arc<AtomicU64>,
    /// Stamp-validated parsed topic/subskill cache shared across clones of this store.
    dag_cache: Arc<RwLock<DagCache>>,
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
            watcher_attached: Arc::new(AtomicBool::new(false)),
            external_generation: Arc::new(AtomicU64::new(0)),
            dag_cache: Arc::new(RwLock::new(DagCache::default())),
        };
        store.ensure_layout()?;
        Ok(store)
    }

    pub(crate) fn set_watcher_attached(&self, attached: bool) {
        self.watcher_attached.store(attached, Ordering::Release);
    }

    /// Invalidates cached directory snapshots so the next read re-validates on-disk files.
    pub fn invalidate_caches(&self) {
        self.external_generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut cache) = self.dag_cache.write() {
            cache.dag_snapshot = None;
            cache.beliefs_snapshot = None;
            cache.reconciled_clean.clear();
        }
    }

    /// Returns `true` when `path` is a Markdown note whose current on-disk stamp matches the
    /// entry this `VaultStore` already parsed or wrote, letting the watcher skip self-writes
    /// even when the OS delivers canonicalized paths (e.g. `/private/var` vs `/var` on macOS).
    pub(crate) fn matches_cached_stamp(&self, path: &Path) -> bool {
        let Some(name) = path.file_name() else {
            return false;
        };
        let Some(parent_name) = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
        else {
            return false;
        };
        let Some(stamp) = FileStamp::of_path(path) else {
            return false;
        };
        let Ok(cache) = self.dag_cache.read() else {
            return false;
        };
        match parent_name {
            "subskills" => cache.subskills.get(name).is_some_and(|(s, _)| *s == stamp),
            "topics" => cache.topics.get(name).is_some_and(|(s, _)| *s == stamp),
            "beliefs" => cache.beliefs.get(name).is_some_and(|(s, _)| *s == stamp),
            "captures" => cache.captures.get(name).is_some_and(|(s, _)| *s == stamp),
            _ => false,
        }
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
            fs::create_dir_all(&dir).map_err(|e| VaultError::Io {
                path: dir,
                source: e,
            })?;
        }
        let cfg_path = self.config_path();
        if !cfg_path.exists() {
            let serialized = toml::to_string_pretty(&VaultConfig::default())?;
            atomic_write(&cfg_path, serialized.as_bytes())?;
        }
        Ok(())
    }

    /// Loads `config.toml` with the built-in provider presets merged in for any id the file
    /// lacks. The file is not rewritten by the merge.
    pub fn load_config(&self) -> Result<VaultConfig, VaultError> {
        let (_, mut config) = self.read_config_file()?;
        config.merge_builtin_providers();
        Ok(config)
    }

    fn read_config_file(&self) -> Result<(String, VaultConfig), VaultError> {
        let path = self.config_path();
        let raw = fs::read_to_string(&path).map_err(|e| VaultError::Io {
            path: path.clone(),
            source: e,
        })?;
        let config = toml::from_str(&raw).map_err(|e| VaultError::Toml { path, source: e })?;
        Ok((raw, config))
    }

    /// Validates `update` against the file and computes the config that would result, without
    /// writing. Pair with [`Self::commit_settings_plan`].
    pub fn plan_settings_update(
        &self,
        update: &SettingsUpdate,
    ) -> Result<SettingsPlan, SettingsError> {
        let path = self.config_path();
        let (raw, file_config) = self.read_config_file()?;
        let mut merged = file_config.clone();
        merged.merge_builtin_providers();
        let mut table: toml::Table = raw.parse().map_err(|e| VaultError::Toml {
            path: path.clone(),
            source: e,
        })?;

        if let Some(id) = &update.default_provider {
            let Some(preset) = merged.providers.get(id) else {
                return Err(SettingsError::UnknownProvider(id.clone()));
            };
            table.insert("default_provider".into(), toml::Value::String(id.clone()));
            if !file_config.providers.contains_key(id) {
                // Keep the file self-describing once it names a provider it did not define.
                let entry = toml::Value::try_from(preset).map_err(VaultError::TomlSer)?;
                let providers = table
                    .entry("providers")
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if let toml::Value::Table(providers) = providers {
                    providers.insert(id.clone(), entry);
                }
            }
        }

        let mut models = merged.models.clone();
        models.apply(update);
        if models != merged.models {
            let entry = toml::Value::try_from(&models).map_err(VaultError::TomlSer)?;
            table.insert("models".into(), entry);
        }

        let mut efforts = merged.efforts.clone();
        efforts.apply(update);
        if efforts != merged.efforts {
            if efforts.is_unset() {
                table.remove("efforts");
            } else {
                let entry = toml::Value::try_from(&efforts).map_err(VaultError::TomlSer)?;
                table.insert("efforts".into(), entry);
            }
        }

        let rendered = toml::to_string_pretty(&table).map_err(VaultError::TomlSer)?;
        let mut config: VaultConfig =
            toml::from_str(&rendered).map_err(|e| VaultError::Toml { path, source: e })?;
        config.merge_builtin_providers();
        Ok(SettingsPlan { rendered, config })
    }

    /// Atomically writes a plan from [`Self::plan_settings_update`].
    pub fn commit_settings_plan(&self, plan: &SettingsPlan) -> Result<(), VaultError> {
        atomic_write(&self.config_path(), plan.rendered.as_bytes())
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
            tail: Mutex::new(None),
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
        let path = self.session_events_path(&lock.session_id);
        let io_err = |e| VaultError::Io {
            path: path.clone(),
            source: e,
        };

        let cached_tail = lock
            .tail
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .filter(|tail| fs::metadata(&path).map(|m| m.len()).ok() == Some(tail.file_len));

        let (mut expected_seq, valid_len, known_newline, needs_truncate) = match cached_tail {
            Some(tail) => (
                tail.expected_seq,
                tail.file_len as usize,
                Some(tail.ends_with_newline),
                false,
            ),
            None => {
                let (existing, valid_len) = self.read_session_events(&lock.session_id)?;
                let seq = existing
                    .last()
                    .map(|e| e.seq.next())
                    .unwrap_or_else(|| EventSeq::new(1));
                (seq, valid_len, None, true)
            }
        };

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

        let newly_created = cached_tail.is_none() && !path.exists();
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(io_err)?;
        let current_len = if needs_truncate {
            let len = file.metadata().map_err(io_err)?.len();
            if len > valid_len as u64 {
                file.set_len(valid_len as u64).map_err(io_err)?;
                sync_file(&file).map_err(io_err)?;
                valid_len as u64
            } else {
                len
            }
        } else {
            valid_len as u64
        };
        // A crash can leave the last line complete but without its '\n'; terminate it so the
        // next event does not get glued onto it.
        let needs_leading_newline = match known_newline {
            Some(true) => false,
            Some(false) => true,
            None => !ends_with_newline_or_empty(&path)?,
        };
        if needs_leading_newline {
            buf.insert(0, b'\n');
        }
        file.write_all(&buf).map_err(io_err)?;
        sync_file(&file).map_err(io_err)?;
        if newly_created && let Some(parent) = path.parent() {
            sync_dir(parent)?;
        }
        *lock.tail.lock().unwrap_or_else(|p| p.into_inner()) = Some(AppendTail {
            expected_seq,
            file_len: current_len + buf.len() as u64,
            ends_with_newline: true,
        });
        Ok(())
    }

    /// Reads just the first and last valid lines of a session log to determine its topic,
    /// completion status, and latest activity timestamp without deserializing intermediate turns.
    pub fn session_log_hint(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<SessionLogHint>, VaultError> {
        let path = self.session_events_path(session_id);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(VaultError::Io { path, source: e }),
        };
        if bytes.is_empty() {
            return Ok(None);
        }

        // Parse the first non-empty line to check for `session_started` and its `topic_id`.
        let first_line = bytes
            .split(|&b| b == b'\n')
            .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
            .find(|l| !l.is_empty());
        let Some(first_line) = first_line else {
            return Ok(None);
        };
        let Ok(first_str) = std::str::from_utf8(first_line) else {
            return Ok(None);
        };
        let Ok(first_env) = serde_json::from_str::<EventEnvelope>(first_str) else {
            return Ok(None);
        };
        let topic_id = match first_env.event {
            DomainEvent::SessionStarted { topic_id, .. } => topic_id,
            _ => return Ok(None),
        };

        // Scan backwards for the last valid envelope timestamp (ignoring a torn trailing line).
        let mut last_at = first_env.at;
        let mut seen_last = false;
        for line in bytes.rsplit(|&b| b == b'\n') {
            let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(s) = std::str::from_utf8(trimmed)
                && let Ok(env) = serde_json::from_str::<EventEnvelope>(s)
            {
                last_at = env.at;
                break;
            }
            if seen_last {
                break;
            }
            seen_last = true;
        }

        let completed = contains_subslice(&bytes, b"\"track_completed\"")
            && bytes.split(|&b| b == b'\n').any(|line| {
                let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
                line_may_be_track_completed(trimmed)
                    && std::str::from_utf8(trimmed)
                        .ok()
                        .and_then(|s| serde_json::from_str::<EventEnvelope>(s).ok())
                        .is_some_and(|env| matches!(env.event, DomainEvent::TrackCompleted { .. }))
            });
        Ok(Some(SessionLogHint {
            topic_id,
            completed,
            last_at,
        }))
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

            let trimmed = line_bytes.strip_suffix(b"\r").unwrap_or(line_bytes);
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

    fn parse_subskill_from_path(path: &Path) -> Result<Subskill, VaultError> {
        let content = fs::read_to_string(path).map_err(|e| VaultError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        let (yaml_str, body) = split_frontmatter(&content, path)?;
        let fm: SubskillFrontmatter =
            serde_yaml_ng::from_str(yaml_str).map_err(|e| VaultError::Yaml {
                path: path.to_path_buf(),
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
            source_anchors: fm.source_anchors,
        })
    }

    pub fn load_subskill(&self, id: &SubskillId) -> Result<Subskill, VaultError> {
        let path = self.subskill_path(id);
        let key = path.file_name().map(OsString::from);
        let stamp = FileStamp::of_path(&path);
        if let (Some(key), Some(stamp)) = (&key, stamp)
            && let Ok(cache) = self.dag_cache.read()
            && let Some((cached_stamp, CachedParse::Parsed(sub))) = cache.subskills.get(key)
            && *cached_stamp == stamp
        {
            return Ok(sub.clone());
        }
        let sub = Self::parse_subskill_from_path(&path)?;
        if let (Some(key), Some(stamp)) = (key, stamp)
            && let Ok(mut cache) = self.dag_cache.write()
        {
            cache
                .subskills
                .insert(key, (stamp, CachedParse::Parsed(sub.clone())));
        }
        Ok(sub)
    }

    pub fn save_subskill(&self, subskill: &Subskill) -> Result<(), VaultError> {
        self.save_subskill_inner(subskill, true)
    }

    fn save_subskill_inner(
        &self,
        subskill: &Subskill,
        do_sync_dir: bool,
    ) -> Result<(), VaultError> {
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
            source_anchors: subskill.source_anchors.clone(),
        };
        let path = self.subskill_path(&subskill.id);
        let doc = render_frontmatter_doc(&fm, &subskill.notes_markdown, &path)?;
        atomic_write_opt_dir_sync(&path, doc.as_bytes(), do_sync_dir)?;
        if let Some(key) = path.file_name().map(OsString::from)
            && let Ok(mut cache) = self.dag_cache.write()
        {
            if let Some(stamp) = FileStamp::of_path(&path) {
                cache
                    .subskills
                    .insert(key, (stamp, CachedParse::Parsed(subskill.clone())));
                let sub_dir_stamp = FileStamp::of_path(&self.subskills_dir());
                if let Some(ref mut snap) = cache.dag_snapshot {
                    Arc::make_mut(&mut snap.load)
                        .dag
                        .subskills
                        .insert(subskill.id.clone(), subskill.clone());
                    snap.subskills_dir = sub_dir_stamp;
                }
            } else {
                cache.subskills.remove(&key);
                cache.dag_snapshot = None;
            }
        }
        Ok(())
    }

    fn parse_topic_from_path(path: &Path) -> Result<Topic, VaultError> {
        let content = fs::read_to_string(path).map_err(|e| VaultError::Io {
            path: path.to_path_buf(),
            source: e,
        })?;
        let (yaml_str, body) = split_frontmatter(&content, path)?;
        let fm: TopicFrontmatter =
            serde_yaml_ng::from_str(yaml_str).map_err(|e| VaultError::Yaml {
                path: path.to_path_buf(),
                source: e,
            })?;
        let mut subskills = Vec::with_capacity(fm.subskills.len());
        for raw in &fm.subskills {
            subskills.push(parse_wikilink_slug(raw)?);
        }
        let mut sources = Vec::with_capacity(fm.sources.len());
        for raw in &fm.sources {
            sources.push(parse_source_wikilink(raw)?);
        }
        Ok(Topic {
            id: fm.id,
            title: fm.title,
            target_level: fm.target_level,
            subskills,
            parent_topic: fm.parent_topic,
            sources,
            overview_markdown: body.to_owned(),
            source_scopes: fm.source_scopes,
            placement_completed: fm.placement_completed,
            study_language: fm.study_language,
        })
    }

    pub fn load_topic(&self, id: &TopicId) -> Result<Topic, VaultError> {
        let path = self.topic_path(id);
        let key = path.file_name().map(OsString::from);
        let stamp = FileStamp::of_path(&path);
        if let (Some(key), Some(stamp)) = (&key, stamp)
            && let Ok(cache) = self.dag_cache.read()
            && let Some((cached_stamp, CachedParse::Parsed(topic))) = cache.topics.get(key)
            && *cached_stamp == stamp
        {
            return Ok(topic.clone());
        }
        let topic = Self::parse_topic_from_path(&path)?;
        if let (Some(key), Some(stamp)) = (key, stamp)
            && let Ok(mut cache) = self.dag_cache.write()
        {
            cache
                .topics
                .insert(key, (stamp, CachedParse::Parsed(topic.clone())));
        }
        Ok(topic)
    }

    pub fn save_topic(&self, topic: &Topic) -> Result<(), VaultError> {
        let fm = TopicFrontmatter {
            id: topic.id.clone(),
            title: topic.title.clone(),
            target_level: topic.target_level,
            subskills: topic.subskills.iter().map(format_wikilink).collect(),
            parent_topic: topic.parent_topic.clone(),
            sources: topic
                .sources
                .iter()
                .map(|source| format_id_wikilink(source.as_str()))
                .collect(),
            source_scopes: topic.source_scopes.clone(),
            placement_completed: topic.placement_completed,
            study_language: topic.study_language,
        };
        let path = self.topic_path(&topic.id);
        let doc = render_frontmatter_doc(&fm, &topic.overview_markdown, &path)?;
        atomic_write(&path, doc.as_bytes())?;
        if let Some(key) = path.file_name().map(OsString::from)
            && let Ok(mut cache) = self.dag_cache.write()
        {
            if let Some(stamp) = FileStamp::of_path(&path) {
                cache
                    .topics
                    .insert(key, (stamp, CachedParse::Parsed(topic.clone())));
                let topic_dir_stamp = FileStamp::of_path(&self.topics_dir());
                if let Some(ref mut snap) = cache.dag_snapshot {
                    Arc::make_mut(&mut snap.load)
                        .dag
                        .topics
                        .insert(topic.id.clone(), topic.clone());
                    snap.topics_dir = topic_dir_stamp;
                }
            } else {
                cache.topics.remove(&key);
                cache.dag_snapshot = None;
            }
        }
        Ok(())
    }

    /// Loads the DAG, ignoring notes that fail to parse. Use `load_dag_report` to see which.
    pub fn load_dag(&self) -> Result<SkillDag, VaultError> {
        Ok(self.load_dag_report_arc()?.dag.clone())
    }

    /// Loads the DAG as a shared `Arc<DagLoad>`, reusing the cached snapshot without cloning
    /// topics or subskills when no file stamps changed on disk.
    pub fn load_dag_report_arc(&self) -> Result<Arc<DagLoad>, VaultError> {
        let gen_before = self.external_generation.load(Ordering::Acquire);
        let topics_dir_stamp = FileStamp::of_path(&self.topics_dir());
        let subskills_dir_stamp = FileStamp::of_path(&self.subskills_dir());

        // Watcher-backed O(1) fast path: when `VaultWatcher` invalidates on external edits,
        // matching directory stamps + generation prove no topic or subskill changed on disk.
        if self.watcher_attached.load(Ordering::Acquire) {
            let cache = self
                .dag_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(snap) = &cache.dag_snapshot
                && snap.generation == gen_before
                && snap.topics_dir == topics_dir_stamp
                && snap.subskills_dir == subskills_dir_stamp
            {
                return Ok(Arc::clone(&snap.load));
            }
        }

        let topic_files = list_md_files_with_stamps(&self.topics_dir())?;
        let subskill_files = list_md_files_with_stamps(&self.subskills_dir())?;

        // Non-watcher fast path: verify every file stamp without cloning or rebuilding BTreeMaps.
        {
            let cache = self
                .dag_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(snap) = &cache.dag_snapshot {
                let topics_match = topic_files.len() == cache.topics.len()
                    && topic_files.iter().all(|(p, s)| {
                        s.is_some_and(|st| {
                            p.file_name()
                                .and_then(|n| cache.topics.get(n))
                                .is_some_and(|(cs, _)| *cs == st)
                        })
                    });
                let subskills_match = topics_match
                    && subskill_files.len() == cache.subskills.len()
                    && subskill_files.iter().all(|(p, s)| {
                        s.is_some_and(|st| {
                            p.file_name()
                                .and_then(|n| cache.subskills.get(n))
                                .is_some_and(|(cs, _)| *cs == st)
                        })
                    });
                if subskills_match {
                    return Ok(Arc::clone(&snap.load));
                }
            }
        }

        let mut dag = SkillDag::new();
        let mut skipped = Vec::new();
        let mut topic_updates: Vec<(OsString, FileStamp, CachedParse<Topic>)> = Vec::new();
        let mut subskill_updates: Vec<(OsString, FileStamp, CachedParse<Subskill>)> = Vec::new();

        {
            let cache = self
                .dag_cache
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());

            for (path, stamp) in &topic_files {
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if TopicId::new(stem).is_err() {
                    continue;
                }
                let fname = path.file_name();
                let cached = stamp.and_then(|s| {
                    fname
                        .and_then(|n| cache.topics.get(n))
                        .filter(|(cs, _)| *cs == s)
                        .map(|(_, entry)| entry)
                });
                let topic = match cached {
                    Some(CachedParse::Parsed(topic)) => topic.clone(),
                    Some(CachedParse::Skipped(reason)) => {
                        skipped.push(SkippedNote {
                            path: path.clone(),
                            reason: reason.clone(),
                        });
                        continue;
                    }
                    None => {
                        let before = skipped.len();
                        let loaded = skip_if_unparseable(
                            Self::parse_topic_from_path(path),
                            path,
                            &mut skipped,
                        )?;
                        match loaded {
                            Some(topic) => {
                                if let (Some(s), Some(n)) = (*stamp, fname) {
                                    topic_updates.push((
                                        n.to_os_string(),
                                        s,
                                        CachedParse::Parsed(topic.clone()),
                                    ));
                                }
                                topic
                            }
                            None => {
                                if let (Some(s), Some(n)) = (*stamp, fname)
                                    && skipped.len() > before
                                {
                                    topic_updates.push((
                                        n.to_os_string(),
                                        s,
                                        CachedParse::Skipped(skipped[before].reason.clone()),
                                    ));
                                }
                                continue;
                            }
                        }
                    }
                };
                if dag.topics.contains_key(&topic.id) {
                    return Err(VaultError::DuplicateId {
                        id: topic.id.to_string(),
                        path: path.clone(),
                    });
                }
                dag.topics.insert(topic.id.clone(), topic);
            }

            for (path, stamp) in &subskill_files {
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if SubskillId::new(stem).is_err() {
                    continue;
                }
                let fname = path.file_name();
                let cached = stamp.and_then(|s| {
                    fname
                        .and_then(|n| cache.subskills.get(n))
                        .filter(|(cs, _)| *cs == s)
                        .map(|(_, entry)| entry)
                });
                let sub = match cached {
                    Some(CachedParse::Parsed(sub)) => sub.clone(),
                    Some(CachedParse::Skipped(reason)) => {
                        skipped.push(SkippedNote {
                            path: path.clone(),
                            reason: reason.clone(),
                        });
                        continue;
                    }
                    None => {
                        let before = skipped.len();
                        let loaded = skip_if_unparseable(
                            Self::parse_subskill_from_path(path),
                            path,
                            &mut skipped,
                        )?;
                        match loaded {
                            Some(sub) => {
                                if let (Some(s), Some(n)) = (*stamp, fname) {
                                    subskill_updates.push((
                                        n.to_os_string(),
                                        s,
                                        CachedParse::Parsed(sub.clone()),
                                    ));
                                }
                                sub
                            }
                            None => {
                                if let (Some(s), Some(n)) = (*stamp, fname)
                                    && skipped.len() > before
                                {
                                    subskill_updates.push((
                                        n.to_os_string(),
                                        s,
                                        CachedParse::Skipped(skipped[before].reason.clone()),
                                    ));
                                }
                                continue;
                            }
                        }
                    }
                };
                if dag.subskills.contains_key(&sub.id) {
                    return Err(VaultError::DuplicateId {
                        id: sub.id.to_string(),
                        path: path.clone(),
                    });
                }
                dag.subskills.insert(sub.id.clone(), sub);
            }
        }

        let load = Arc::new(DagLoad { dag, skipped });
        let all_stamped = topic_files.iter().all(|(_, s)| s.is_some())
            && subskill_files.iter().all(|(_, s)| s.is_some());

        let mut cache = self
            .dag_cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (name, stamp, entry) in topic_updates {
            cache.topics.insert(name, (stamp, entry));
        }
        for (name, stamp, entry) in subskill_updates {
            cache.subskills.insert(name, (stamp, entry));
        }
        if cache.topics.len() > topic_files.len() {
            let live: BTreeSet<&std::ffi::OsStr> = topic_files
                .iter()
                .filter_map(|(p, _)| p.file_name())
                .collect();
            cache.topics.retain(|n, _| live.contains(n.as_os_str()));
        }
        if cache.subskills.len() > subskill_files.len() {
            let live: BTreeSet<&std::ffi::OsStr> = subskill_files
                .iter()
                .filter_map(|(p, _)| p.file_name())
                .collect();
            cache.subskills.retain(|n, _| live.contains(n.as_os_str()));
        }
        // Only cache the full snapshot when every valid-slug file is represented cleanly.
        if all_stamped
            && cache.topics.len() == topic_files.len()
            && cache.subskills.len() == subskill_files.len()
            && self.external_generation.load(Ordering::Acquire) == gen_before
        {
            cache.dag_snapshot = Some(DagSnapshot {
                topics_dir: topics_dir_stamp,
                subskills_dir: subskills_dir_stamp,
                generation: gen_before,
                load: Arc::clone(&load),
            });
        } else {
            cache.dag_snapshot = None;
        }

        Ok(load)
    }

    /// Loads the DAG, skipping topic/subskill notes that are not valid vault documents (for
    /// example a plain Obsidian note without frontmatter) and reporting them in `skipped`.
    /// I/O failures and duplicate ids still fail the load. A valid subskill whose prerequisite
    /// was skipped (or is simply absent) keeps its dangling edge, as before.
    pub fn load_dag_report(&self) -> Result<DagLoad, VaultError> {
        Ok((*self.load_dag_report_arc()?).clone())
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
            for source in &curriculum.sources {
                if !existing_topic.sources.contains(source) {
                    existing_topic.sources.push(source.clone());
                }
            }
            for scope in &curriculum.source_scopes {
                // A re-mapped scope at a newer revision replaces every stale revision for that
                // source, while scopes that already share the current revision still union.
                existing_topic.source_scopes.retain(|existing| {
                    existing.source_id != scope.source_id
                        || existing.source_content_hash == scope.source_content_hash
                });
                if !existing_topic.source_scopes.contains(scope) {
                    existing_topic.source_scopes.push(scope.clone());
                }
            }
            if existing_topic.parent_topic.is_none() && curriculum.parent_topic.is_some() {
                existing_topic.parent_topic = curriculum.parent_topic.clone();
            }
            existing_topic
        } else {
            Topic {
                id: curriculum.topic_id.clone(),
                title: curriculum.title.clone(),
                target_level,
                subskills: curriculum.subskills.iter().map(|s| s.id.clone()).collect(),
                parent_topic: curriculum.parent_topic.clone(),
                sources: curriculum.sources.clone(),
                overview_markdown: if curriculum.overview_markdown.is_empty() {
                    format!("# {}\n", curriculum.title)
                } else {
                    curriculum.overview_markdown.clone()
                },
                source_scopes: curriculum.source_scopes.clone(),
                placement_completed: false,
                study_language: StudyLanguage::English,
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
                union_source_anchors(&mut existing_sub.source_anchors, &proposed.resolved_anchors);
                self.save_subskill_inner(&existing_sub, false)?;
            } else {
                let notes = if proposed.initial_notes.is_empty() {
                    format!("# {}\n", proposed.title)
                } else {
                    proposed.initial_notes.clone()
                };
                let mut source_anchors = Vec::new();
                union_source_anchors(&mut source_anchors, &proposed.resolved_anchors);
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
                    source_anchors,
                };
                self.save_subskill_inner(&sub, false)?;
            }
        }
        if !curriculum.subskills.is_empty() {
            sync_dir(&self.subskills_dir())?;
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
            VaultMutation::MarkTopicPlaced { topic_id } => {
                self.mark_topic_placed(topic_id)?;
                Ok(None)
            }
        }
    }

    fn mark_topic_placed(&self, topic_id: &TopicId) -> Result<(), VaultError> {
        let _write_guard = self.acquire_vault_write_lock()?;
        let mut topic = self.load_topic(topic_id)?;
        if topic.placement_completed {
            return Ok(());
        }
        topic.placement_completed = true;
        self.save_topic(&topic)
    }

    fn update_subskill_idempotent(
        &self,
        session_id: &SessionId,
        seq: EventSeq,
        subskill_id: &SubskillId,
        apply: impl FnOnce(&mut Subskill) -> Option<ConflictKind>,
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
        let conflict = apply(&mut sub).map(|kind| ReconcileConflict {
            session_id: session_id.clone(),
            seq,
            subskill_id: subskill_id.clone(),
            kind,
        });
        sub.last_applied_events.insert(session_id.clone(), seq);
        self.save_subskill(&sub)?;
        Ok(conflict)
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
        self.update_subskill_idempotent(session_id, seq, subskill_id, |sub| {
            if sub.mastery_level != before_level {
                return Some(ConflictKind::Mastery {
                    expected_before: before_level,
                    actual_level: sub.mastery_level,
                });
            }
            sub.mastery_level = after_level;
            if evidence_cleared {
                sub.evidence_at_current_level.clear();
            } else if let Some(ev) = evidence_added
                && !sub.evidence_at_current_level.contains(ev)
            {
                sub.evidence_at_current_level.push(ev.clone());
            }
            None
        })
    }

    pub fn apply_fsrs_update_idempotent(
        &self,
        session_id: &SessionId,
        seq: EventSeq,
        subskill_id: &SubskillId,
        before: &FsrsState,
        after: &FsrsState,
    ) -> Result<Option<ReconcileConflict>, VaultError> {
        self.update_subskill_idempotent(session_id, seq, subskill_id, |sub| {
            if sub.fsrs.last_reviewed != before.last_reviewed {
                return Some(ConflictKind::Fsrs {
                    expected_last_reviewed: before.last_reviewed,
                    actual_last_reviewed: sub.fsrs.last_reviewed,
                });
            }
            sub.fsrs = after.clone();
            None
        })
    }

    pub fn write_session_debrief(
        &self,
        session_id: &SessionId,
        debrief: &DebriefSummary,
    ) -> Result<(), VaultError> {
        let mut md = format!(
            "# Session {}\n\n{}\n",
            session_id.as_str(),
            debrief.summary_markdown
        );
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

mod beliefs;
mod captures;
mod reconcile;
mod removal;
mod sources;

pub use removal::{RemovalOperation, RemovalOutcome, RemovalPreview, RemovalTarget, TopicRef};
pub use sources::source_id_for;
