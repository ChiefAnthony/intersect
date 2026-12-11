//! Daemon session manager: one actor per active session, shared services, and the safe
//! projection the transports serve.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use chrono::{Duration, Utc};
use intersect_agents::{
    AgentError, LlmProvider, ProviderRegistry, SwappableProvider, UnavailableProvider, models,
};
use intersect_domain::{
    ActiveWorkspaceView, BeliefRecord, BeliefStatus, CaptureItem, CaptureStatus, Command, Effect,
    FlawSpotterArtifact, SandboxExerciseArtifact, SchedulerConfig, SemanticSurface, SessionId,
    SkillDag, SourceId, SourceRecord, SourceScope, SourceSection, StudyLanguage, SubskillId, Topic,
    TopicId, plan_book_chapters, slugify,
};
use intersect_engine::{fsrs::retrievability, pacer::is_due, review_queue};
use intersect_memory::index::IndexError;
use intersect_memory::{
    ProviderConfig, RoleEfforts, RoleModels, SettingsError, SettingsUpdate, SqliteIndex,
    VaultConfig, VaultError, VaultStore, VaultWatcher, WatcherHandle, new_capture_id,
    store_api_key,
};
use intersect_protocol::{
    AttachSessionParams, BackfillEmbeddingsParams, BackfillEmbeddingsResult, CreateCaptureParams,
    CreateCaptureResult, DeleteSourceParams, DeleteTopicParams, DetachSessionResult,
    DispatchCommandParams, DispatchCommandResult, FrontierSubskillSummary,
    GetKnowledgeFrontierParams, GetKnowledgeFrontierResult, GetSourceOutlineParams,
    GetSourceOutlineResult, HelloParams, HelloResult, IngestSourceParams, IngestSourceResult,
    InspectWorkspaceParams, InspectWorkspaceResult, ListCapturesResult, ListModelsParams,
    ListModelsResult, ListSessionsResult, ListSourcesResult, ListTopicsResult,
    LogMisconceptionParams, LogMisconceptionResult, ModelInfo, OpenSurfaceParams,
    OpenSurfaceResult, PROTOCOL_VERSION, PlanBookParams, PlanBookResult, PreviewRemovalParams,
    RebuildVaultResult, RemovalPreview, RemovalResult, RemovalTarget, ResetTopicParams,
    ResumeSessionParams, RpcError, SessionAccepted, SessionClosedParams, SessionKind,
    SessionStatusParams, SessionSummary, SetApiKeyParams, SettingsResult, SourceSummary,
    StartReviewParams, StartTrackParams, TopicFrontierSummary, TopicSummary, UpdateSettingsParams,
    ViewUpdatedParams,
};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::beliefs::{BeliefWorker, DRAIN_TIMEOUT};
use crate::core::{Core, ViewObserver};
use crate::failure::learner_message;
use crate::ingestion::{IngestionError, SourceIngestionWorker};
use crate::lock::{VaultDaemonLock, VaultLockError};
use crate::review::ReviewRuntime;
use crate::runtime::{RuntimeError, SessionRuntime, StartTrackInput, derive_allow_code_exercises};
use crate::settings::{settings_result, settings_update, validate_api_key, validate_efforts};

mod removal;

/// How many notifications a slow subscriber may fall behind before it starts losing frames.
const BROADCAST_CAPACITY: usize = 256;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error(transparent)]
    Index(#[from] IndexError),
    #[error(transparent)]
    Lock(#[from] VaultLockError),
}

/// Everything a daemon needs to start. The caller builds the provider from its CLI flags.
pub struct DaemonOptions {
    pub vault_path: PathBuf,
    pub provider: Arc<dyn LlmProvider>,
    /// Id of the provider the caller built (a `--provider` override). When unset the daemon
    /// assumes it is the config's `default_provider`.
    pub provider_id: Option<String>,
    pub socket_path: PathBuf,
    pub model_override: Option<String>,
    pub start_watcher: bool,
    /// A full daemon takes `<vault>/.intersect-daemon.lock`. An `--embedded` CLI sets this to
    /// false so it can coexist with a live daemon while still taking per-session locks.
    pub acquire_vault_lock: bool,
    /// Run `VaultStore::open` reconciliation. An embedded CLI with a live daemon sets this to
    /// false so it never rewrites session logs the daemon is appending to.
    pub reconcile: bool,
    /// Allow offline hash embedding for tests and explicit mock runs.
    pub mock: bool,
}

impl DaemonOptions {
    pub fn new(vault_path: impl Into<PathBuf>, provider: Arc<dyn LlmProvider>) -> Self {
        let vault_path = vault_path.into();
        let socket_path = intersect_protocol::default_socket_path(&vault_path);
        Self {
            vault_path,
            provider,
            provider_id: None,
            socket_path,
            model_override: None,
            start_watcher: true,
            acquire_vault_lock: true,
            reconcile: true,
            mock: false,
        }
    }
}

/// The daemon lives for one vault. Dropping it releases the vault-level lock.
pub struct Daemon {
    inner: Arc<DaemonInner>,
    _vault_lock: Option<VaultDaemonLock>,
}

impl Daemon {
    pub async fn start(options: DaemonOptions) -> Result<Self, DaemonError> {
        // Take the vault lock before opening (and reconciling) the vault so a second daemon
        // fails fast without touching shared state.
        std::fs::create_dir_all(&options.vault_path).map_err(|source| VaultError::Io {
            path: options.vault_path.clone(),
            source,
        })?;
        let vault_lock = if options.acquire_vault_lock {
            Some(VaultDaemonLock::acquire(
                &options.vault_path,
                &options.socket_path,
            )?)
        } else {
            None
        };
        let vault = if options.reconcile {
            VaultStore::open(&options.vault_path)?
        } else {
            VaultStore::open_without_reconcile(&options.vault_path)?
        };
        let mut config = vault.load_config()?;
        if let Some(model) = &options.model_override {
            Core::override_models(&mut config, model);
        }
        let swappable = Arc::new(SwappableProvider::new(options.provider));
        let provider: Arc<dyn LlmProvider> = Arc::clone(&swappable) as Arc<dyn LlmProvider>;
        let active_provider = options
            .provider_id
            .clone()
            .unwrap_or_else(|| config.default_provider.clone());
        let models = Arc::new(RwLock::new(config.models.clone()));
        let efforts = Arc::new(RwLock::new(config.efforts.clone()));
        let worker_index = SqliteIndex::open_or_rebuild(&vault)?;
        let beliefs = Arc::new(BeliefWorker::spawn(
            vault.clone(),
            worker_index,
            Arc::clone(&provider),
            config.models.extractor.clone(),
            config.efforts.extractor.clone(),
        ));
        let ingestion = Arc::new(SourceIngestionWorker::spawn(
            vault.clone(),
            SqliteIndex::open_or_rebuild(&vault)?,
            config.clone(),
            options.mock,
        ));
        let watcher = if options.start_watcher {
            match VaultWatcher::spawn(vault.root().to_path_buf()) {
                Ok(handle) => Some(handle),
                Err(err) => {
                    eprintln!("intersect daemon: vault watcher not started: {err}");
                    None
                }
            }
        } else {
            None
        };
        Ok(Self {
            inner: Arc::new(DaemonInner {
                vault,
                config,
                provider,
                swappable,
                models,
                efforts,
                active_provider: Mutex::new(active_provider),
                settings_lock: Mutex::new(()),
                beliefs,
                ingestion,
                mock: options.mock,
                watcher: Mutex::new(watcher),
                sessions: Mutex::new(HashMap::new()),
                bindings: Mutex::new(HashMap::new()),
                next_conn: AtomicU64::new(1),
                socket_path: options.socket_path,
                removal_gate: tokio::sync::Mutex::new(()),
            }),
            _vault_lock: vault_lock,
        })
    }

    pub fn handle(&self) -> DaemonHandle {
        DaemonHandle {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.inner.socket_path
    }

    pub fn vault_path(&self) -> &Path {
        self.inner.vault.root()
    }

    /// Stops every actor, drains the one belief worker, and releases the vault lock.
    pub async fn shutdown(self) -> bool {
        self.inner.shutdown().await
    }
}

/// A cheap, cloneable handle used by connections and transports.
#[derive(Clone)]
pub struct DaemonHandle {
    inner: Arc<DaemonInner>,
}

impl DaemonHandle {
    pub fn connect(&self) -> Connection {
        Connection {
            daemon: self.clone(),
            id: self.inner.next_conn.fetch_add(1, Ordering::Relaxed),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.inner.socket_path
    }

    pub fn vault_path(&self) -> &Path {
        self.inner.vault.root()
    }

    pub fn hello(&self, params: HelloParams) -> Result<HelloResult, RpcError> {
        self.inner.hello(params)
    }

    pub fn list_topics(&self) -> Result<ListTopicsResult, RpcError> {
        self.inner.list_topics()
    }

    pub fn get_settings(&self) -> Result<SettingsResult, RpcError> {
        self.inner.get_settings()
    }

    pub async fn list_models(
        &self,
        params: ListModelsParams,
    ) -> Result<ListModelsResult, RpcError> {
        self.inner.list_models(params).await
    }

    pub fn set_api_key(&self, params: SetApiKeyParams) -> Result<SettingsResult, RpcError> {
        self.inner.set_api_key(params)
    }

    pub fn update_settings(
        &self,
        params: UpdateSettingsParams,
    ) -> Result<SettingsResult, RpcError> {
        self.inner.update_settings(params)
    }

    pub fn get_source_outline(
        &self,
        params: GetSourceOutlineParams,
    ) -> Result<GetSourceOutlineResult, RpcError> {
        self.inner.get_source_outline(params)
    }

    pub fn plan_book(&self, params: PlanBookParams) -> Result<PlanBookResult, RpcError> {
        self.inner.plan_book(params)
    }

    pub async fn rebuild_vault(&self) -> Result<RebuildVaultResult, RpcError> {
        self.inner.rebuild_vault().await
    }

    pub async fn backfill_embeddings(
        &self,
        params: BackfillEmbeddingsParams,
    ) -> Result<BackfillEmbeddingsResult, RpcError> {
        self.inner.backfill_embeddings(params).await
    }

    pub fn list_sessions(&self) -> Result<ListSessionsResult, RpcError> {
        self.inner.list_sessions()
    }

    /// What deleting or starting over would change, counted by the same plan that runs it.
    pub fn preview_removal(
        &self,
        params: PreviewRemovalParams,
    ) -> Result<RemovalPreview, RpcError> {
        self.inner.preview_removal(&params.target)
    }

    pub async fn delete_topic(&self, params: DeleteTopicParams) -> Result<RemovalResult, RpcError> {
        self.inner
            .remove(RemovalTarget::Topic {
                topic_id: params.topic_id,
                delete_sources: params.delete_sources,
            })
            .await
    }

    pub async fn reset_topic(&self, params: ResetTopicParams) -> Result<RemovalResult, RpcError> {
        self.inner
            .remove(RemovalTarget::ResetTopic {
                topic_id: params.topic_id,
            })
            .await
    }

    pub async fn delete_session(
        &self,
        params: intersect_protocol::DeleteSessionParams,
    ) -> Result<RemovalResult, RpcError> {
        self.inner
            .remove(RemovalTarget::Session {
                session_id: params.session_id,
            })
            .await
    }

    pub async fn delete_source(
        &self,
        params: DeleteSourceParams,
    ) -> Result<RemovalResult, RpcError> {
        self.inner
            .remove(RemovalTarget::Source {
                source_id: params.source_id,
            })
            .await
    }

    pub async fn delete_capture(
        &self,
        params: intersect_protocol::DeleteCaptureParams,
    ) -> Result<RemovalResult, RpcError> {
        self.inner
            .remove(RemovalTarget::Capture {
                capture_id: params.capture_id,
            })
            .await
    }

    pub fn list_captures(&self) -> Result<ListCapturesResult, RpcError> {
        self.inner.list_captures()
    }

    pub fn subscribe(&self, session_id: &SessionId) -> Result<SessionSubscription, RpcError> {
        self.inner.subscribe(session_id)
    }

    pub fn inspect(&self, session_id: &SessionId) -> Result<InspectWorkspaceResult, RpcError> {
        self.inner.inspect(session_id)
    }

    pub fn get_knowledge_frontier(
        &self,
        params: GetKnowledgeFrontierParams,
    ) -> Result<GetKnowledgeFrontierResult, RpcError> {
        self.inner.get_knowledge_frontier(params)
    }

    pub async fn log_misconception(
        &self,
        params: LogMisconceptionParams,
    ) -> Result<LogMisconceptionResult, RpcError> {
        self.inner.log_misconception(params).await
    }

    pub fn create_capture(
        &self,
        params: CreateCaptureParams,
    ) -> Result<CreateCaptureResult, RpcError> {
        self.inner.create_capture(params)
    }

    pub async fn open_surface(
        &self,
        params: OpenSurfaceParams,
    ) -> Result<OpenSurfaceResult, RpcError> {
        self.inner.open_surface(params).await
    }

    /// The one belief worker shared by every session. Exposed for diagnostics and tests.
    pub fn belief_worker(&self) -> Arc<BeliefWorker> {
        Arc::clone(&self.inner.beliefs)
    }

    /// The one source-ingestion worker shared by every connection. Exposed for diagnostics and
    /// tests that must observe shutdown/drain behavior.
    pub fn ingestion_worker(&self) -> Arc<SourceIngestionWorker> {
        Arc::clone(&self.inner.ingestion)
    }

    /// The worker a session actor uses. Must always be the daemon's single worker.
    pub fn session_belief_worker(&self, session_id: &SessionId) -> Option<Arc<BeliefWorker>> {
        self.inner
            .sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(session_id).map(|s| Arc::clone(&s.beliefs)))
    }

    /// True while any session actor is inside an effect cascade.
    pub fn has_in_flight_work(&self) -> bool {
        self.inner
            .sessions
            .lock()
            .ok()
            .map(|sessions| {
                sessions.values().any(|handle| {
                    handle
                        .shared
                        .lock()
                        .map(|shared| shared.busy)
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false)
    }
}

/// One in-process client connection. Binds to at most one session at a time.
#[derive(Clone)]
pub struct Connection {
    daemon: DaemonHandle,
    id: u64,
}

impl Connection {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The daemon behind this connection, for subscriptions and read methods.
    pub fn daemon_handle(&self) -> DaemonHandle {
        self.daemon.clone()
    }

    /// The session this connection is bound to, if any.
    pub fn bound_session(&self) -> Option<SessionId> {
        self.daemon
            .inner
            .bindings
            .lock()
            .ok()
            .and_then(|bindings| bindings.get(&self.id).cloned())
    }

    pub fn hello(&self, params: HelloParams) -> Result<HelloResult, RpcError> {
        self.daemon.hello(params)
    }

    pub fn start_track(&self, params: StartTrackParams) -> Result<SessionAccepted, RpcError> {
        let handle = self.daemon.inner.spawn_study(params)?;
        let accepted = SessionAccepted {
            session_id: handle.id.clone(),
            view_seq: handle.view_seq(),
        };
        self.bind(handle.id.clone());
        Ok(accepted)
    }

    pub async fn ingest_source(
        &self,
        params: IngestSourceParams,
    ) -> Result<IngestSourceResult, RpcError> {
        self.daemon.inner.ingest_source(params).await
    }

    pub async fn list_sources(&self) -> Result<ListSourcesResult, RpcError> {
        self.daemon.inner.list_sources().await
    }

    /// Binds the connection to a session, reopening it from disk when it is not in memory.
    /// Idempotent: resuming an already-open session returns that live handle and pushes a full
    /// `header_only: false` snapshot, and a paused session is resumed before the snapshot.
    pub async fn resume_session(
        &self,
        params: ResumeSessionParams,
    ) -> Result<(SessionAccepted, SessionSubscription), RpcError> {
        let handle = self.daemon.inner.spawn_resume(params)?;
        self.daemon.inner.ensure_resumed(&handle).await?;
        let subscription = self.daemon.inner.subscribe(&handle.id)?;
        let accepted = SessionAccepted {
            session_id: handle.id.clone(),
            view_seq: subscription.view.view_seq,
        };
        self.bind(handle.id.clone());
        Ok((accepted, subscription))
    }

    pub fn start_review(&self, params: StartReviewParams) -> Result<SessionAccepted, RpcError> {
        let handle = self.daemon.inner.spawn_review(params)?;
        let accepted = SessionAccepted {
            session_id: handle.id.clone(),
            view_seq: handle.view_seq(),
        };
        self.bind(handle.id.clone());
        Ok(accepted)
    }

    /// Binds the connection and returns the response plus the immediate full snapshot the
    /// transport sends as a `header_only: false` view notification.
    pub fn attach_session(
        &self,
        params: AttachSessionParams,
    ) -> Result<(SessionAccepted, SessionSubscription), RpcError> {
        let subscription = self.daemon.inner.subscribe(&params.session_id)?;
        let accepted = SessionAccepted {
            session_id: params.session_id.clone(),
            view_seq: subscription.view.view_seq,
        };
        self.bind(params.session_id);
        Ok((accepted, subscription))
    }

    pub fn detach_session(&self) -> Result<DetachSessionResult, RpcError> {
        let session_id = self
            .daemon
            .inner
            .bindings
            .lock()
            .ok()
            .and_then(|mut bindings| bindings.remove(&self.id))
            .ok_or(RpcError::NotAttached)?;
        Ok(DetachSessionResult { session_id })
    }

    pub async fn dispatch_command(
        &self,
        params: DispatchCommandParams,
    ) -> Result<DispatchCommandResult, RpcError> {
        let (command, expected_seq) = params.into_parts();
        let session_id = self.bound()?;
        let handle = self.daemon.inner.session(&session_id)?;

        if let Some(expected) = expected_seq {
            let current = handle.view_seq();
            if expected != current {
                return Err(RpcError::StaleView {
                    current_seq: current,
                });
            }
        }
        if !handle.try_begin() {
            return Err(RpcError::Busy);
        }
        let (reply, accepted) = oneshot::channel();
        if handle
            .tx
            .send(ActorCommand::Dispatch {
                command: Box::new(command),
                reply,
            })
            .is_err()
        {
            handle.set_busy(false);
            return Err(RpcError::Internal {
                message: "session actor is gone".into(),
            });
        }
        match accepted.await {
            Ok(result) => result,
            Err(_) => {
                handle.set_busy(false);
                Err(RpcError::Internal {
                    message: "session actor dropped the command".into(),
                })
            }
        }
    }

    pub fn inspect_workspace(
        &self,
        params: InspectWorkspaceParams,
    ) -> Result<InspectWorkspaceResult, RpcError> {
        let session_id = match params.session_id {
            Some(session_id) => session_id,
            None => self.bound()?,
        };
        self.daemon.inner.inspect(&session_id)
    }

    fn bind(&self, session_id: SessionId) {
        if let Ok(mut bindings) = self.daemon.inner.bindings.lock() {
            bindings.insert(self.id, session_id);
        }
    }

    fn bound(&self) -> Result<SessionId, RpcError> {
        self.daemon
            .inner
            .bindings
            .lock()
            .ok()
            .and_then(|bindings| bindings.get(&self.id).cloned())
            .ok_or(RpcError::NotAttached)
    }
}

/// The current snapshot and the live event stream of one session.
pub struct SessionSubscription {
    pub session_id: SessionId,
    pub view: ViewUpdatedParams,
    pub status: SessionStatusParams,
    pub receiver: broadcast::Receiver<SessionEvent>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionEvent {
    View(Box<ViewUpdatedParams>),
    Status(SessionStatusParams),
    /// The session was closed because its track was deleted or started over, or it was deleted.
    Closed(SessionClosedParams),
}

/// A parent book topic: no parent, no subskills of its own, and at least one child chapter.
fn is_book_container(dag: &SkillDag, topic: &Topic) -> bool {
    topic.parent_topic.is_none()
        && topic.subskills.is_empty()
        && dag
            .topics
            .values()
            .any(|child| child.parent_topic.as_ref() == Some(&topic.id))
}

fn topic_summary(dag: &SkillDag, topic: &Topic) -> TopicSummary {
    TopicSummary {
        topic_id: topic.id.clone(),
        title: topic.title.clone(),
        target_level: topic.target_level,
        subskill_count: topic.subskills.len(),
        parent_topic: topic.parent_topic.clone(),
        sources: topic.sources.clone(),
        is_book_container: is_book_container(dag, topic),
    }
}

fn source_summary(record: &SourceRecord) -> SourceSummary {
    SourceSummary {
        source_id: record.id.clone(),
        title: record.title.clone(),
        kind: record.kind,
        origin_path: record.origin_path.clone(),
        chunk_count: record.chunk_count,
        ingested_at: record.ingested_at,
        topics: record.topics.clone(),
    }
}

fn pluralize(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn map_source_error(err: VaultError, source_id: &SourceId) -> RpcError {
    match err {
        VaultError::SourceNotFound(_) => RpcError::NotFound {
            what: format!("source {source_id}"),
        },
        other => RpcError::Internal {
            message: other.to_string(),
        },
    }
}

fn push_source_id(ids: &mut Vec<SourceId>, seen: &mut BTreeSet<SourceId>, id: &SourceId) {
    if seen.insert(id.clone()) {
        ids.push(id.clone());
    }
}

fn push_scope(scopes: &mut Vec<SourceScope>, scope: &SourceScope) {
    if !scopes.contains(scope) {
        scopes.push(scope.clone());
    }
}

/// A slug bounded for a namespaced topic id, never empty and never ending in a hyphen.
fn bounded_slug(input: &str, max_len: usize, fallback: &str) -> String {
    let mut slug = slugify(input).unwrap_or_default();
    if slug.is_empty() {
        slug = fallback.to_owned();
    }
    if slug.len() > max_len {
        slug.truncate(max_len);
        while slug.ends_with('-') {
            slug.pop();
        }
    }
    if slug.is_empty() {
        fallback.to_owned()
    } else {
        slug
    }
}

/// True when a pinned scope's root section already owns this exact source section.
/// Checking the root section (`first()`) keeps chapter ownership stable when nested subsections
/// are folded into a chapter's scope, without letting a subsection request hijack its parent.
fn scope_owns_section(scope: &SourceScope, source_id: &SourceId, section_index: u32) -> bool {
    &scope.source_id == source_id && scope.section_indices.first() == Some(&section_index)
}

/// The existing chapter under `parent` that already owns this source section, if any.
fn chapter_owning_section(
    dag: &SkillDag,
    parent: &TopicId,
    source_id: &SourceId,
    section_index: u32,
) -> Option<TopicId> {
    dag.topics
        .values()
        .find(|topic| {
            topic.parent_topic.as_ref() == Some(parent)
                && topic
                    .source_scopes
                    .iter()
                    .any(|scope| scope_owns_section(scope, source_id, section_index))
        })
        .map(|topic| topic.id.clone())
}

/// Deterministic chapter id: reuse an existing child of this book that may own this section,
/// otherwise take the first free suffix so two sections titled "Introduction" still get
/// distinct ids. A child scoped to a different section or source is never reused.
fn chapter_topic_id(
    dag: &SkillDag,
    parent: &TopicId,
    book_slug: &str,
    ordinal: usize,
    section: &SourceSection,
    source_id: &SourceId,
    used: &mut BTreeSet<String>,
) -> Result<TopicId, RpcError> {
    let section_slug = bounded_slug(&section.title, 48, "chapter");
    let base = format!("{book_slug}-ch{ordinal:02}-{section_slug}");
    let mut candidate = base.clone();
    let mut suffix = 2usize;
    loop {
        let free = !used.contains(&candidate);
        let reusable = match dag
            .topics
            .get(
                &TopicId::new(candidate.clone()).map_err(|err| RpcError::InvalidParams {
                    message: format!("invalid chapter topic id `{candidate}`: {err}"),
                })?,
            ) {
            Some(existing) => {
                existing.parent_topic.as_ref() == Some(parent)
                    && (existing.source_scopes.is_empty()
                        || existing.source_scopes.iter().any(|scope| {
                            scope_owns_section(scope, source_id, section.section_index)
                        }))
            }
            None => true,
        };
        if free && reusable {
            used.insert(candidate.clone());
            return TopicId::new(candidate).map_err(|err| RpcError::InvalidParams {
                message: format!("invalid chapter topic id: {err}"),
            });
        }
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
}

struct DaemonInner {
    vault: VaultStore,
    /// Startup snapshot. Provider and model settings live in `models` / `active_provider`.
    config: VaultConfig,
    /// The one provider every session and worker shares; `swappable` replaces its client.
    provider: Arc<dyn LlmProvider>,
    swappable: Arc<SwappableProvider>,
    /// Live per-role models, read by every open session on its next LLM call.
    models: Arc<RwLock<RoleModels>>,
    efforts: Arc<RwLock<RoleEfforts>>,
    active_provider: Mutex<String>,
    settings_lock: Mutex<()>,
    beliefs: Arc<BeliefWorker>,
    ingestion: Arc<SourceIngestionWorker>,
    mock: bool,
    watcher: Mutex<Option<WatcherHandle>>,
    sessions: Mutex<HashMap<SessionId, Arc<SessionHandle>>>,
    bindings: Mutex<HashMap<u64, SessionId>>,
    next_conn: AtomicU64,
    socket_path: PathBuf,
    /// Serializes deletes and start-overs, which close sessions and rewrite many files.
    removal_gate: tokio::sync::Mutex<()>,
}

/// Propositions of the beliefs currently recorded as active misconceptions for `subskill`.
fn active_misconceptions_for(beliefs: &[BeliefRecord], subskill: &SubskillId) -> Vec<String> {
    beliefs
        .iter()
        .filter(|belief| {
            belief.status == BeliefStatus::ActiveMisconception
                && belief.subskills.contains(subskill)
        })
        .map(|belief| belief.proposition.clone())
        .collect()
}

/// Fills a Skill Map view's nodes from the vault's current beliefs. Other surfaces are left
/// untouched, so this only refreshes what the client can already see.
fn enrich_skill_map_misconceptions(vault: &VaultStore, view: &mut ActiveWorkspaceView) {
    let SemanticSurface::SkillMapSurface { nodes, .. } = &mut view.surface else {
        return;
    };
    let beliefs = vault.load_beliefs().unwrap_or_default();
    for node in nodes {
        node.active_misconceptions = active_misconceptions_for(&beliefs, &node.id);
    }
}

impl DaemonInner {
    fn enrich_skill_map_misconceptions(&self, view: &mut ActiveWorkspaceView) {
        enrich_skill_map_misconceptions(&self.vault, view);
    }

    async fn shutdown(&self) -> bool {
        let handles: Vec<Arc<SessionHandle>> = self
            .sessions
            .lock()
            .map(|mut sessions| sessions.drain().map(|(_, handle)| handle).collect())
            .unwrap_or_default();
        for handle in handles {
            let (reply, done) = oneshot::channel();
            let sent = handle.tx.send(ActorCommand::Shutdown { reply }).is_ok();
            let stopped = sent && tokio::time::timeout(DRAIN_TIMEOUT, done).await.is_ok();
            if !stopped
                && let Ok(mut task) = handle.task.lock()
                && let Some(task) = task.take()
            {
                task.abort();
            }
        }
        let watcher = self
            .watcher
            .lock()
            .ok()
            .and_then(|mut watcher| watcher.take());
        if let Some(mut watcher) = watcher {
            watcher.stop();
        }
        let beliefs_ok = self.beliefs.shutdown(DRAIN_TIMEOUT).await;
        let ingestion_ok = self.ingestion.shutdown_default().await;
        beliefs_ok && ingestion_ok
    }

    fn hello(&self, params: HelloParams) -> Result<HelloResult, RpcError> {
        if params.protocol_version != PROTOCOL_VERSION {
            return Err(RpcError::ProtocolMismatch {
                client_version: params.protocol_version,
                server_version: PROTOCOL_VERSION,
            });
        }
        Ok(HelloResult {
            protocol_version: PROTOCOL_VERSION,
            daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
            vault: self.vault.root().display().to_string(),
        })
    }

    fn live_models(&self) -> RoleModels {
        self.models
            .read()
            .map(|models| models.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn live_efforts(&self) -> RoleEfforts {
        self.efforts
            .read()
            .map(|efforts| efforts.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn live_provider_id(&self) -> String {
        self.active_provider
            .lock()
            .map(|id| id.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn get_settings(&self) -> Result<SettingsResult, RpcError> {
        // Re-read the file so providers added or edited on disk show up without a restart.
        let config = self.vault.load_config().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        Ok(settings_result(
            &config,
            &self.live_provider_id(),
            &self.live_models(),
            &self.live_efforts(),
        ))
    }

    fn configured_provider(&self, id: &str) -> Result<(VaultConfig, ProviderConfig), RpcError> {
        let config = self.vault.load_config().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        let provider =
            config
                .providers
                .get(id)
                .cloned()
                .ok_or_else(|| RpcError::InvalidParams {
                    message: format!("unknown provider `{id}`"),
                })?;
        Ok((config, provider))
    }

    /// Asks the provider which models it offers. A provider that cannot answer is not an
    /// error: the presets stand in and `error` says why.
    async fn list_models(&self, params: ListModelsParams) -> Result<ListModelsResult, RpcError> {
        let ListModelsParams { provider: id } = params;
        let (_, provider) = self.configured_provider(&id)?;
        let (options, error) = match models::list_models(&id, &provider).await {
            Ok(options) => (options, None),
            Err(error) => (models::preset_models(&id), Some(error.to_string())),
        };
        Ok(ListModelsResult {
            provider: id,
            models: options
                .into_iter()
                .map(|model| ModelInfo {
                    id: model.id,
                    label: model.label,
                    effort_levels: model.effort_levels,
                })
                .collect(),
            error,
        })
    }

    /// Stores (or, with an empty key, removes) a provider's API key. When that provider is the
    /// one in use, its client is rebuilt so the next call uses the change.
    fn set_api_key(&self, params: SetApiKeyParams) -> Result<SettingsResult, RpcError> {
        let _serial = self.settings_lock.lock().map_err(|_| RpcError::Internal {
            message: "settings lock is poisoned".into(),
        })?;
        let (config, provider) = self.configured_provider(&params.provider)?;
        let key = params.key.trim();
        validate_api_key(&params.provider, &provider, key)?;
        store_api_key(provider.api_key_env.trim(), key).map_err(|err| RpcError::Internal {
            message: format!("the API key could not be saved: {err}"),
        })?;
        if !self.mock && params.provider == self.live_provider_id() {
            let next = ProviderRegistry::build_shared_client(&config, Some(&params.provider))
                .unwrap_or_else(|err| Arc::new(UnavailableProvider::new(err.to_string())));
            self.swappable.swap(next);
        }
        self.get_settings()
    }

    /// Validates, writes `config.toml` atomically, then swaps the shared provider and the live
    /// models. Open sessions pick both up on their next LLM call; a call already in flight
    /// finishes on the old client.
    fn update_settings(&self, params: UpdateSettingsParams) -> Result<SettingsResult, RpcError> {
        let _serial = self.settings_lock.lock().map_err(|_| RpcError::Internal {
            message: "settings lock is poisoned".into(),
        })?;
        // Model names and efforts belong to one provider: a switch must not carry the old
        // provider's across, so unnamed roles take the new one's recommendation or default.
        let update = settings_update(params).with_provider_defaults(&self.live_provider_id());
        if update == SettingsUpdate::default() {
            return self.get_settings();
        }
        let provider_after = update
            .default_provider
            .clone()
            .unwrap_or_else(|| self.live_provider_id());
        validate_efforts(&update, &provider_after)?;
        let plan = self
            .vault
            .plan_settings_update(&update)
            .map_err(|err| match err {
                SettingsError::UnknownProvider(id) => RpcError::InvalidParams {
                    message: format!("unknown provider `{id}`"),
                },
                SettingsError::Vault(err) => RpcError::Internal {
                    message: err.to_string(),
                },
            })?;

        // Build the replacement before writing, so a provider that cannot start (for example a
        // missing API key) is refused and leaves both the file and the live daemon untouched.
        let next_provider = match &update.default_provider {
            Some(id) if !self.mock && *id != self.live_provider_id() => Some(
                ProviderRegistry::build_shared_client(&plan.config, Some(id)).map_err(|err| {
                    RpcError::InvalidParams {
                        message: format!("provider `{id}` cannot be used: {err}"),
                    }
                })?,
            ),
            _ => None,
        };

        self.vault
            .commit_settings_plan(&plan)
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;

        if let Some(next) = next_provider {
            self.swappable.swap(next);
        }
        if let Some(id) = &update.default_provider
            && let Ok(mut active) = self.active_provider.lock()
        {
            *active = id.clone();
        }
        let extractor = {
            let mut models = self
                .models
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            models.apply(&update);
            models.extractor.clone()
        };
        let extractor_effort = {
            let mut efforts = self
                .efforts
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            efforts.apply(&update);
            efforts.extractor.clone()
        };
        self.beliefs.set_target(extractor, extractor_effort);

        Ok(settings_result(
            &plan.config,
            &self.live_provider_id(),
            &self.live_models(),
            &self.live_efforts(),
        ))
    }

    fn list_topics(&self) -> Result<ListTopicsResult, RpcError> {
        let dag = self.vault.load_dag().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        let topics = dag
            .topics
            .values()
            .map(|topic| topic_summary(&dag, topic))
            .collect();
        Ok(ListTopicsResult { topics })
    }

    fn get_source_outline(
        &self,
        params: GetSourceOutlineParams,
    ) -> Result<GetSourceOutlineResult, RpcError> {
        let source = self
            .vault
            .load_source(&params.source_id)
            .map_err(|err| map_source_error(err, &params.source_id))?;
        let index =
            SqliteIndex::open_or_rebuild(&self.vault).map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        let sections = index
            .list_source_sections(&params.source_id)
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        Ok(GetSourceOutlineResult {
            source: source_summary(&source),
            sections,
        })
    }

    fn plan_book(&self, params: PlanBookParams) -> Result<PlanBookResult, RpcError> {
        let source = self
            .vault
            .load_source(&params.source_id)
            .map_err(|err| map_source_error(err, &params.source_id))?;
        let study_language = match params.study_language.as_deref().map(str::trim) {
            Some(code) if !code.is_empty() => {
                StudyLanguage::from_code(code).ok_or_else(|| RpcError::InvalidParams {
                    message: format!("unknown study language `{code}`; use `en` or `sv`"),
                })?
            }
            _ => self
                .config
                .study_language
                .unwrap_or(source.detected_language),
        };
        let mut index =
            SqliteIndex::open_or_rebuild(&self.vault).map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        let sections = index
            .list_source_sections(&params.source_id)
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        if sections.is_empty() {
            return Err(RpcError::InvalidParams {
                message: "source has no extracted outline sections".into(),
            });
        }

        let requested: BTreeSet<u32> = params.section_indices.iter().copied().collect();
        if !requested.is_empty() {
            for section_index in &requested {
                if !sections
                    .iter()
                    .any(|section| section.section_index == *section_index)
                {
                    return Err(RpcError::InvalidParams {
                        message: format!("unknown section index {section_index}"),
                    });
                }
            }
        }
        let planned = plan_book_chapters(&sections, &params.section_indices);

        let book_title = params
            .title
            .as_deref()
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| source.title.clone());
        let target_level = params
            .target_level
            .unwrap_or(self.config.default_target_level);
        let parent_id = TopicId::from_title(&book_title)
            .or_else(|_| TopicId::new(source.id.as_str()))
            .map_err(|err| RpcError::InvalidParams {
                message: format!("could not derive book topic id: {err}"),
            })?;
        let dag = self.vault.load_dag().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        if let Some(existing) = dag.topics.get(&parent_id) {
            if !existing.subskills.is_empty() {
                return Err(RpcError::InvalidParams {
                    message: format!(
                        "topic `{parent_id}` already has skills; pass a different --title for this book"
                    ),
                });
            }
            if !existing.sources.is_empty() && !existing.sources.contains(&source.id) {
                let other = existing
                    .sources
                    .iter()
                    .map(|id| id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(RpcError::InvalidParams {
                    message: format!(
                        "topic `{parent_id}` already belongs to source '{other}'; pass a different --title for this book"
                    ),
                });
            }
        }

        let book_slug = bounded_slug(&book_title, 48, "book");
        let mut used = BTreeSet::new();
        let mut chapter_topics = Vec::with_capacity(planned.len());
        for chapter in &planned {
            let section = &chapter.root_section;
            let ordinal = chapter.ordinal;
            let child_id =
                match chapter_owning_section(&dag, &parent_id, &source.id, section.section_index) {
                    Some(existing_id) => {
                        used.insert(existing_id.as_str().to_owned());
                        existing_id
                    }
                    None => chapter_topic_id(
                        &dag, &parent_id, &book_slug, ordinal, section, &source.id, &mut used,
                    )?,
                };
            let existing = dag.topics.get(&child_id);
            let scope = SourceScope {
                source_id: source.id.clone(),
                source_content_hash: source.content_hash.clone(),
                section_indices: chapter.section_indices.clone(),
                page_start: chapter.page_start,
                page_end: chapter.page_end,
            };
            let overview_markdown = existing
                .map(|topic| topic.overview_markdown.clone())
                .filter(|overview| !overview.trim().is_empty())
                .unwrap_or_else(|| {
                    format!(
                        "# {}\n\nChapter {ordinal} of *{}*.\n",
                        section.title, book_title
                    )
                });
            let topic = Topic {
                id: child_id,
                title: section.title.clone(),
                target_level,
                subskills: existing
                    .map(|topic| topic.subskills.clone())
                    .unwrap_or_default(),
                parent_topic: Some(parent_id.clone()),
                overview_markdown,
                sources: vec![source.id.clone()],
                source_scopes: vec![scope],
                placement_completed: existing.is_some_and(|topic| topic.placement_completed),
                study_language,
            };
            chapter_topics.push(topic);
        }

        let parent = Topic {
            id: parent_id.clone(),
            title: book_title.clone(),
            target_level,
            subskills: Vec::new(),
            parent_topic: None,
            overview_markdown: format!(
                "# {book_title}\n\n{} from *{}*.\n",
                pluralize(planned.len(), "chapter", "chapters"),
                source.title
            ),
            sources: vec![source.id.clone()],
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language,
        };

        // One write lock: preserve concurrently mapped subskills and update the source atomically.
        let (saved_parent, saved_chapters, saved_source) = self
            .vault
            .save_planned_book(&parent, &chapter_topics, &source.id)
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        for topic in std::iter::once(&saved_parent).chain(saved_chapters.iter()) {
            index
                .upsert_topic(topic)
                .map_err(|err| RpcError::Internal {
                    message: err.to_string(),
                })?;
        }
        index
            .upsert_source_record(&saved_source)
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;

        let dag = self.vault.load_dag().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        let parent_topic = dag
            .topics
            .get(&saved_parent.id)
            .map(|topic| topic_summary(&dag, topic))
            .ok_or_else(|| RpcError::Internal {
                message: "book container was not saved".into(),
            })?;
        let chapter_topics = saved_chapters
            .iter()
            .filter_map(|topic| dag.topics.get(&topic.id))
            .map(|topic| topic_summary(&dag, topic))
            .collect();
        Ok(PlanBookResult {
            parent_topic,
            chapter_topics,
        })
    }

    fn list_captures(&self) -> Result<ListCapturesResult, RpcError> {
        let captures = self
            .vault
            .list_captures()
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        Ok(ListCapturesResult { captures })
    }

    fn get_knowledge_frontier(
        &self,
        params: GetKnowledgeFrontierParams,
    ) -> Result<GetKnowledgeFrontierResult, RpcError> {
        let dag = self.vault.load_dag().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        let beliefs = self.vault.load_beliefs().unwrap_or_default();
        let now = Utc::now();
        let cfg = SchedulerConfig {
            desired_retention: self.config.desired_retention,
            ..SchedulerConfig::default()
        };

        let topic_ids: Vec<TopicId> = match params.topic_id {
            Some(ref id) => {
                if !dag.topics.contains_key(id) {
                    return Err(RpcError::NotFound {
                        what: format!("topic {id}"),
                    });
                }
                vec![id.clone()]
            }
            None => dag.topics.keys().cloned().collect(),
        };

        let mut topics = Vec::with_capacity(topic_ids.len());
        for tid in topic_ids {
            let Some(topic) = dag.topics.get(&tid) else {
                continue;
            };
            let frontier = dag.knowledge_frontier(&tid);
            let mut due_count = 0usize;
            let mut subskills = Vec::new();
            for sub in dag.topic_subskills(&tid) {
                let due = is_due(sub, now, &cfg);
                if due {
                    due_count += 1;
                }
                let active_misconceptions = active_misconceptions_for(&beliefs, &sub.id);
                subskills.push(FrontierSubskillSummary {
                    id: sub.id.clone(),
                    title: sub.title.clone(),
                    mastery_level: sub.mastery_level,
                    target_level: sub.target_level,
                    retrievability: retrievability(&sub.fsrs, now),
                    on_frontier: frontier.contains(&sub.id),
                    is_due: due,
                    active_misconceptions,
                });
            }
            topics.push(TopicFrontierSummary {
                topic_id: tid,
                title: topic.title.clone(),
                target_level: topic.target_level,
                due_count,
                frontier,
                subskills,
            });
        }
        Ok(GetKnowledgeFrontierResult { topics })
    }

    async fn log_misconception(
        &self,
        params: LogMisconceptionParams,
    ) -> Result<LogMisconceptionResult, RpcError> {
        let proposition = params.proposition.trim().to_owned();
        if proposition.is_empty() {
            return Err(RpcError::InvalidParams {
                message: "proposition must not be empty".into(),
            });
        }
        let reasoning_pattern = params.reasoning_pattern.trim().to_owned();
        if reasoning_pattern.is_empty() {
            return Err(RpcError::InvalidParams {
                message: "reasoning_pattern must not be empty".into(),
            });
        }
        let belief = self
            .beliefs
            .record_belief(
                params.subskill_id,
                proposition,
                reasoning_pattern,
                BeliefStatus::ActiveMisconception,
            )
            .await
            .map_err(|message| RpcError::Internal { message })?;
        Ok(LogMisconceptionResult { belief })
    }

    fn create_capture(&self, params: CreateCaptureParams) -> Result<CreateCaptureResult, RpcError> {
        let concept = params.concept.trim().to_owned();
        if concept.is_empty() {
            return Err(RpcError::InvalidParams {
                message: "concept must not be empty".into(),
            });
        }
        let now = Utc::now();
        let mut id = new_capture_id(&concept, now);
        let mut bump = 0;
        while self.vault.capture_path(&id).exists() {
            bump += 1;
            id = new_capture_id(&concept, now + Duration::seconds(bump));
        }
        let capture = CaptureItem {
            id,
            concept,
            source: params.source,
            captured_at: now,
            status: CaptureStatus::Pending,
        };
        self.vault
            .save_capture(&capture)
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        let mut index =
            SqliteIndex::open_or_rebuild(&self.vault).map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        index
            .upsert_capture(&capture)
            .map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        Ok(CreateCaptureResult { capture })
    }

    async fn open_surface(&self, params: OpenSurfaceParams) -> Result<OpenSurfaceResult, RpcError> {
        let handle = match params.session_id {
            Some(ref session_id) => self.session(session_id)?,
            None => {
                let study_handles: Vec<Arc<SessionHandle>> = self
                    .sessions
                    .lock()
                    .map_err(|_| RpcError::Internal {
                        message: "session table is poisoned".into(),
                    })?
                    .values()
                    .filter(|h| h.kind == SessionKind::Study)
                    .cloned()
                    .collect();
                match study_handles.len() {
                    0 => {
                        return Err(RpcError::NotFound {
                            what: "open study session".into(),
                        });
                    }
                    1 => study_handles.into_iter().next().unwrap(),
                    n => {
                        return Err(RpcError::InvalidParams {
                            message: format!(
                                "{n} study sessions are open; specify `session_id` explicitly"
                            ),
                        });
                    }
                }
            }
        };

        if !handle.try_begin() {
            return Err(RpcError::Busy);
        }
        let (reply, done) = oneshot::channel();
        if handle
            .tx
            .send(ActorCommand::OpenSurface {
                surface: Box::new(params.surface),
                sandbox_artifact: params.sandbox_artifact.map(Box::new),
                flaw_artifact: params.flaw_artifact.map(Box::new),
                reply,
            })
            .is_err()
        {
            handle.set_busy(false);
            return Err(RpcError::Internal {
                message: "session actor is gone".into(),
            });
        }
        match done.await {
            Ok(result) => result,
            Err(_) => {
                handle.set_busy(false);
                Err(RpcError::Internal {
                    message: "session actor dropped open_surface".into(),
                })
            }
        }
    }

    fn list_sessions(&self) -> Result<ListSessionsResult, RpcError> {
        let handles: Vec<Arc<SessionHandle>> = self
            .sessions
            .lock()
            .map(|sessions| sessions.values().cloned().collect())
            .map_err(|_| RpcError::Internal {
                message: "session table is poisoned".into(),
            })?;
        let mut sessions = Vec::with_capacity(handles.len());
        for handle in handles {
            let (view, last_activity_at) = {
                let shared = handle.shared.lock().map_err(|_| RpcError::Internal {
                    message: "session snapshot is poisoned".into(),
                })?;
                (shared.view.clone(), shared.last_activity_at)
            };
            sessions.push(SessionSummary {
                session_id: handle.id.clone(),
                kind: handle.kind,
                topic: handle.topic.clone(),
                phase: view.header.phase,
                stage: view.header.stage,
                paused: view.header.paused,
                last_activity_at,
                // Stealth-safe: the header never shows a surprise target.
                visible_focus: view.header.visible_focus.clone(),
                attached_clients: self.attached_count(&handle.id),
            });
        }
        sessions.sort_by(|a, b| a.session_id.cmp(&b.session_id));
        Ok(ListSessionsResult { sessions })
    }

    fn inspect(&self, session_id: &SessionId) -> Result<InspectWorkspaceResult, RpcError> {
        let handle = self.session(session_id)?;
        let (mut view, view_seq, busy) = {
            let shared = handle.shared.lock().map_err(|_| RpcError::Internal {
                message: "session snapshot is poisoned".into(),
            })?;
            (shared.view.clone(), shared.view_seq, shared.busy)
        };
        self.enrich_skill_map_misconceptions(&mut view);
        Ok(InspectWorkspaceResult {
            session_id: session_id.clone(),
            kind: handle.kind,
            topic: handle.topic.clone(),
            phase: view.header.phase,
            stage: view.header.stage,
            view_seq,
            paused: view.header.paused,
            attached_clients: self.attached_count(session_id),
            busy,
            view,
        })
    }

    fn subscribe(&self, session_id: &SessionId) -> Result<SessionSubscription, RpcError> {
        let handle = self.session(session_id)?;
        // Subscribe before reading the snapshot: the client can ignore frames whose view_seq
        // does not exceed the snapshot it received.
        let receiver = handle.broadcast.subscribe();
        let (mut view, view_seq, busy, error) = {
            let shared = handle.shared.lock().map_err(|_| RpcError::Internal {
                message: "session snapshot is poisoned".into(),
            })?;
            (
                shared.view.clone(),
                shared.view_seq,
                shared.busy,
                shared.error.clone(),
            )
        };
        self.enrich_skill_map_misconceptions(&mut view);
        Ok(SessionSubscription {
            session_id: session_id.clone(),
            view: ViewUpdatedParams {
                session_id: session_id.clone(),
                view_seq,
                view,
                header_only: false,
            },
            status: SessionStatusParams {
                session_id: session_id.clone(),
                busy,
                view_seq,
                error,
            },
            receiver,
        })
    }

    fn session(&self, session_id: &SessionId) -> Result<Arc<SessionHandle>, RpcError> {
        self.sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(session_id).cloned())
            .ok_or_else(|| RpcError::NotFound {
                what: format!("session {session_id}"),
            })
    }

    fn attached_count(&self, session_id: &SessionId) -> usize {
        self.bindings
            .lock()
            .map(|bindings| {
                bindings
                    .values()
                    .filter(|bound| *bound == session_id)
                    .count()
            })
            .unwrap_or(0)
    }

    fn spawn_study(&self, params: StartTrackParams) -> Result<Arc<SessionHandle>, RpcError> {
        let dag = self.vault.load_dag().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        let explicit = params
            .topic_id
            .as_ref()
            .and_then(|id| dag.topics.get(id))
            .cloned();
        let named = params
            .topic
            .as_deref()
            .and_then(|title| TopicId::from_title(title).ok())
            .and_then(|id| dag.topics.get(&id))
            .cloned();
        let existing = explicit.or(named);

        let (topic_prompt, capture_id) = match (&params.topic, &params.capture_id) {
            (Some(topic), _) => (topic.clone(), None),
            (None, Some(capture_id)) => {
                let capture =
                    self.vault
                        .load_capture(capture_id)
                        .map_err(|_| RpcError::NotFound {
                            what: format!("capture {capture_id}"),
                        })?;
                (capture.concept, Some(capture_id.clone()))
            }
            (None, None) => {
                let topic_id = params
                    .topic_id
                    .as_ref()
                    .ok_or_else(|| RpcError::InvalidParams {
                        message: "start_track requires `topic`, `capture_id`, or `topic_id`".into(),
                    })?;
                let topic = dag.topics.get(topic_id).ok_or_else(|| RpcError::NotFound {
                    what: format!("topic {topic_id}"),
                })?;
                (topic.title.clone(), None)
            }
        };

        if let Some(existing) = &existing
            && is_book_container(&dag, existing)
        {
            let chapters: Vec<String> = dag
                .topics
                .values()
                .filter(|child| child.parent_topic.as_ref() == Some(&existing.id))
                .map(|child| format!("{} ({})", child.title, child.id))
                .collect();
            let hint = if chapters.is_empty() {
                "the book has no child chapters yet".to_owned()
            } else {
                format!("choose a child chapter: {}", chapters.join(", "))
            };
            return Err(RpcError::InvalidParams {
                message: format!(
                    "cannot start book container `{}` directly; {hint}",
                    existing.id
                ),
            });
        }

        let mut effective_source_ids = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut referenced_source_ids = Vec::new();
        let mut referenced_seen = BTreeSet::new();
        let mut effective_scopes = Vec::new();
        for id in &params.source_ids {
            push_source_id(&mut effective_source_ids, &mut seen_ids, id);
            push_source_id(&mut referenced_source_ids, &mut referenced_seen, id);
        }
        for scope in &params.source_scopes {
            push_source_id(&mut effective_source_ids, &mut seen_ids, &scope.source_id);
            push_scope(&mut effective_scopes, scope);
        }
        if let Some(existing) = &existing {
            for id in &existing.sources {
                push_source_id(&mut effective_source_ids, &mut seen_ids, id);
                push_source_id(&mut referenced_source_ids, &mut referenced_seen, id);
            }
            for scope in &existing.source_scopes {
                push_source_id(&mut effective_source_ids, &mut seen_ids, &scope.source_id);
                push_scope(&mut effective_scopes, scope);
            }
        }

        for id in &referenced_source_ids {
            self.vault.load_source(id).map_err(|_| RpcError::NotFound {
                what: format!("source {id}"),
            })?;
        }

        let index =
            SqliteIndex::open_or_rebuild(&self.vault).map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        for scope in &mut effective_scopes {
            if scope.source_content_hash.is_empty() {
                scope.source_content_hash = index
                    .source_content_hash(&scope.source_id)
                    .map_err(|err| RpcError::Internal {
                        message: err.to_string(),
                    })?
                    .ok_or_else(|| RpcError::InvalidParams {
                        message: format!("source `{}` is not indexed", scope.source_id),
                    })?;
            }
        }
        for id in &effective_source_ids {
            if effective_scopes.iter().any(|scope| &scope.source_id == id) {
                continue;
            }
            let hash = index
                .source_content_hash(id)
                .map_err(|err| RpcError::Internal {
                    message: err.to_string(),
                })?
                .ok_or_else(|| RpcError::InvalidParams {
                    message: format!("source `{id}` is not indexed"),
                })?;
            effective_scopes.push(SourceScope {
                source_id: id.clone(),
                source_content_hash: hash,
                section_indices: Vec::new(),
                page_start: None,
                page_end: None,
            });
        }
        index
            .verify_source_scopes(&effective_scopes)
            .map_err(|err| RpcError::InvalidParams {
                message: err.to_string(),
            })?;
        if !effective_scopes.is_empty() {
            let matching = index
                .list_scoped_chunks(&effective_scopes, 1)
                .map_err(|err| RpcError::InvalidParams {
                    message: err.to_string(),
                })?;
            if matching.is_empty() {
                return Err(RpcError::InvalidParams {
                    message: "the selected source scope contains no indexed chunks; choose a different chapter or page range".into(),
                });
            }
        }

        let parent_topic = params.parent_topic.clone().or_else(|| {
            existing
                .as_ref()
                .and_then(|topic| topic.parent_topic.clone())
        });
        let allow_code_exercises = derive_allow_code_exercises(&self.vault, &effective_source_ids)
            .map_err(|err| self.map_runtime_error(err))?;
        let core = self.core_for_actor()?;
        let (mut runtime, effects) = SessionRuntime::start_track_pending(
            core,
            StartTrackInput {
                topic_prompt,
                topic_id: params.topic_id.clone(),
                target_level: params.target_level,
                ambiguous_intent: params.ambiguous,
                allow_code_exercises,
                source_ids: effective_source_ids,
                source_scopes: effective_scopes,
                parent_topic,
            },
        )
        .map_err(|err| self.map_runtime_error(err))?;
        if let Some(capture_id) = &capture_id {
            runtime
                .mark_capture_mapped(capture_id)
                .map_err(|err| self.map_runtime_error(err))?;
        }
        self.install(
            ActiveRuntime::Study(Box::new(runtime)),
            InitialWork::Effects(effects),
            SessionKind::Study,
        )
    }

    fn spawn_resume(&self, params: ResumeSessionParams) -> Result<Arc<SessionHandle>, RpcError> {
        let session_id = match params.session_id {
            Some(session_id) => session_id,
            None => SessionRuntime::find_latest_session(&self.vault, None).map_err(|_| {
                RpcError::NotFound {
                    what: "open study session".into(),
                }
            })?,
        };
        if let Some(handle) = self.open_session(&session_id) {
            return Ok(handle);
        }
        let core = self.core_for_actor()?;
        let (runtime, kind) = if session_id.as_str().starts_with("rev-") {
            (
                ActiveRuntime::Review(Box::new(
                    ReviewRuntime::resume_pending(core, session_id)
                        .map_err(|err| self.map_runtime_error(err))?,
                )),
                SessionKind::Review,
            )
        } else {
            (
                ActiveRuntime::Study(Box::new(
                    SessionRuntime::resume_pending(core, session_id)
                        .map_err(|err| self.map_runtime_error(err))?,
                )),
                SessionKind::Study,
            )
        };
        self.install(runtime, InitialWork::Recover, kind)
    }

    /// Waits for an actor's startup recovery to unpause it, then resumes a session that is still
    /// paused. A bounded wait keeps a stuck recovery from hanging the RPC forever.
    async fn ensure_resumed(&self, handle: &Arc<SessionHandle>) -> Result<(), RpcError> {
        let mut waited = 0u32;
        loop {
            let (paused, busy) = {
                let shared = handle.shared.lock().map_err(|_| RpcError::Internal {
                    message: "session snapshot is poisoned".into(),
                })?;
                (shared.view.header.paused, shared.busy)
            };
            if !paused {
                // Retrying a failed step: go busy before the snapshot, so the client sees the
                // retry start instead of the old error again.
                if handle.has_failed() {
                    if handle.try_begin()
                        && handle
                            .tx
                            .send(ActorCommand::Recover { retry: true })
                            .is_err()
                    {
                        handle.set_busy(false);
                        return Err(RpcError::Internal {
                            message: "session actor is gone".into(),
                        });
                    }
                } else if !busy {
                    let _ = handle.tx.send(ActorCommand::Recover { retry: false });
                }
                return Ok(());
            }
            if busy && waited < 250 {
                waited += 1;
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
                continue;
            }
            let (reply, accepted) = oneshot::channel();
            if handle
                .tx
                .send(ActorCommand::Dispatch {
                    command: Box::new(Command::ResumeSession),
                    reply,
                })
                .is_err()
            {
                return Err(RpcError::Internal {
                    message: "session actor is gone".into(),
                });
            }
            return match accepted.await {
                Ok(result) => result.map(|_| ()),
                Err(_) => Err(RpcError::Internal {
                    message: "session actor dropped the resume command".into(),
                }),
            };
        }
    }

    fn open_session(&self, session_id: &SessionId) -> Option<Arc<SessionHandle>> {
        self.sessions
            .lock()
            .ok()
            .and_then(|sessions| sessions.get(session_id).cloned())
    }

    fn spawn_review(&self, params: StartReviewParams) -> Result<Arc<SessionHandle>, RpcError> {
        let dag = self.vault.load_dag().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        if review_queue(&dag, params.quick, Utc::now()).is_empty() {
            return Err(RpcError::NothingDue);
        }
        let core = self.core_for_actor()?;
        let (runtime, effects) = ReviewRuntime::start_pending(core, params.quick)
            .map_err(|err| self.map_runtime_error(err))?;
        self.install(
            ActiveRuntime::Review(Box::new(runtime)),
            InitialWork::Effects(effects),
            SessionKind::Review,
        )
    }

    fn install(
        &self,
        mut runtime: ActiveRuntime,
        initial: InitialWork,
        kind: SessionKind,
    ) -> Result<Arc<SessionHandle>, RpcError> {
        let session_id = runtime.session_id().clone();
        let topic = runtime.topic();
        let mut initial_view = runtime.active_view().clone();
        self.enrich_skill_map_misconceptions(&mut initial_view);
        let shared = Arc::new(Mutex::new(SharedState {
            view: initial_view,
            view_seq: runtime.last_seq(),
            busy: true,
            error: None,
            last_activity_at: Utc::now(),
        }));
        let (broadcast, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (tx, rx) = mpsc::unbounded_channel();
        let handle = Arc::new(SessionHandle {
            id: session_id.clone(),
            kind,
            topic,
            shared: Arc::clone(&shared),
            tx,
            broadcast: broadcast.clone(),
            beliefs: Arc::clone(&self.beliefs),
            task: Mutex::new(None),
        });
        {
            let mut sessions = self.sessions.lock().map_err(|_| RpcError::Internal {
                message: "session table is poisoned".into(),
            })?;
            if sessions.contains_key(&session_id) {
                return Err(RpcError::Internal {
                    message: format!("session {session_id} is already open"),
                });
            }
            sessions.insert(session_id, Arc::clone(&handle));
        }
        runtime.set_view_observer(make_observer(Arc::clone(&handle), self.vault.clone()));
        // Bracket the cascade before the actor task can finish it.
        handle.set_busy(true);
        let task = spawn_actor(
            runtime,
            initial,
            Arc::clone(&handle),
            self.vault.clone(),
            rx,
        );
        if let Ok(mut slot) = handle.task.lock() {
            *slot = Some(task);
        }
        Ok(handle)
    }

    fn core_for_actor(&self) -> Result<Core, RpcError> {
        let index =
            SqliteIndex::open_or_rebuild(&self.vault).map_err(|err| RpcError::Internal {
                message: err.to_string(),
            })?;
        Ok(Core::from_shared(
            self.vault.clone(),
            index,
            Arc::clone(&self.provider),
            self.config.clone(),
            Arc::clone(&self.beliefs),
            self.mock,
        )
        .with_live_models(Arc::clone(&self.models))
        .with_live_efforts(Arc::clone(&self.efforts)))
    }

    async fn ingest_source(
        &self,
        params: IngestSourceParams,
    ) -> Result<IngestSourceResult, RpcError> {
        self.ingestion
            .ingest_source(params)
            .await
            .map_err(map_ingestion_error)
    }

    /// Rebuilds the index from the vault's files. The rebuild reconciles every session log, so it
    /// is refused while a session is mid-turn or a client is attached to one.
    async fn rebuild_vault(&self) -> Result<RebuildVaultResult, RpcError> {
        let handles: Vec<Arc<SessionHandle>> = self
            .sessions
            .lock()
            .map(|sessions| sessions.values().cloned().collect())
            .map_err(|_| RpcError::Internal {
                message: "session table is poisoned".into(),
            })?;
        for handle in handles {
            let busy = handle
                .shared
                .lock()
                .map(|shared| shared.busy)
                .unwrap_or(true);
            if busy || self.attached_count(&handle.id) > 0 {
                return Err(RpcError::Engine {
                    message: "a study session is open; close it before rebuilding the index".into(),
                });
            }
        }
        self.ingestion.rebuild().await.map_err(map_ingestion_error)
    }

    async fn backfill_embeddings(
        &self,
        params: BackfillEmbeddingsParams,
    ) -> Result<BackfillEmbeddingsResult, RpcError> {
        self.ingestion
            .backfill(params.embedder)
            .await
            .map_err(map_ingestion_error)
    }

    async fn list_sources(&self) -> Result<ListSourcesResult, RpcError> {
        Ok(ListSourcesResult {
            sources: self
                .ingestion
                .list_sources()
                .await
                .map_err(map_ingestion_error)?,
        })
    }

    fn map_runtime_error(&self, err: RuntimeError) -> RpcError {
        match err {
            RuntimeError::Vault(VaultError::SessionLocked(_)) => RpcError::SessionHeld {
                socket_path: crate::lock::daemon_lock_socket(self.vault.root())
                    .unwrap_or_else(|| self.socket_path.display().to_string()),
            },
            RuntimeError::Vault(err) => RpcError::Internal {
                message: err.to_string(),
            },
            RuntimeError::Engine(err) => RpcError::Engine {
                message: err.to_string(),
            },
            RuntimeError::Domain(err) => RpcError::Engine {
                message: err.to_string(),
            },
            RuntimeError::NoSessionsFound => RpcError::NotFound {
                what: "open session".into(),
            },
            other => RpcError::Internal {
                message: other.to_string(),
            },
        }
    }
}

fn map_ingestion_error(err: IngestionError) -> RpcError {
    match &err {
        IngestionError::NotFound(path) => RpcError::NotFound {
            what: format!("source path {path}"),
        },
        IngestionError::Io(_) => RpcError::InvalidParams {
            message: err.to_string(),
        },
        IngestionError::Agent(AgentError::Config(_)) => RpcError::InvalidParams {
            message: err.to_string(),
        },
        IngestionError::Source(
            intersect_memory::SourceError::Unsupported(_)
            | intersect_memory::SourceError::EmptySource(_)
            | intersect_memory::SourceError::NoText(_)
            | intersect_memory::SourceError::Pdf { .. },
        ) => RpcError::InvalidParams {
            message: err.to_string(),
        },
        _ => RpcError::Engine {
            message: err.to_string(),
        },
    }
}

struct SharedState {
    view: ActiveWorkspaceView,
    view_seq: u64,
    busy: bool,
    /// Learner-facing reason the last cascade failed; cleared when the next one starts.
    error: Option<String>,
    last_activity_at: chrono::DateTime<Utc>,
}

struct SessionHandle {
    id: SessionId,
    kind: SessionKind,
    topic: Option<TopicId>,
    shared: Arc<Mutex<SharedState>>,
    tx: mpsc::UnboundedSender<ActorCommand>,
    broadcast: broadcast::Sender<SessionEvent>,
    beliefs: Arc<BeliefWorker>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SessionHandle {
    fn view_seq(&self) -> u64 {
        self.shared
            .lock()
            .map(|shared| shared.view_seq)
            .unwrap_or(0)
    }

    fn try_begin(&self) -> bool {
        let view_seq = {
            let Ok(mut shared) = self.shared.lock() else {
                return false;
            };
            if shared.busy {
                return false;
            }
            shared.busy = true;
            shared.error = None;
            shared.last_activity_at = Utc::now();
            shared.view_seq
        };
        self.send_status(true, view_seq, None);
        true
    }

    fn has_failed(&self) -> bool {
        self.shared
            .lock()
            .map(|shared| shared.error.is_some())
            .unwrap_or(false)
    }

    /// Goes idle, showing `error` to clients when a step is still owed.
    fn settle(&self, error: Option<String>) {
        let view_seq = {
            let Ok(mut shared) = self.shared.lock() else {
                return;
            };
            shared.busy = false;
            shared.error = error.clone();
            shared.view_seq
        };
        self.send_status(false, view_seq, error);
    }

    fn set_busy(&self, busy: bool) {
        let view_seq = {
            let Ok(mut shared) = self.shared.lock() else {
                return;
            };
            shared.busy = busy;
            shared.error = None;
            if busy {
                shared.last_activity_at = Utc::now();
            }
            shared.view_seq
        };
        self.send_status(busy, view_seq, None);
    }

    fn send_status(&self, busy: bool, view_seq: u64, error: Option<String>) {
        let _ = self
            .broadcast
            .send(SessionEvent::Status(SessionStatusParams {
                session_id: self.id.clone(),
                busy,
                view_seq,
                error,
            }));
    }
}

fn make_observer(handle: Arc<SessionHandle>, vault: VaultStore) -> ViewObserver {
    Arc::new(move |view: &ActiveWorkspaceView, view_seq: u64| {
        let mut view = view.clone();
        enrich_skill_map_misconceptions(&vault, &mut view);
        let params = {
            let Ok(mut shared) = handle.shared.lock() else {
                return;
            };
            if shared.view == view {
                return;
            }
            let header_only =
                shared.view.surface == view.surface && shared.view.header != view.header;
            shared.view = view.clone();
            shared.view_seq = view_seq;
            shared.last_activity_at = Utc::now();
            ViewUpdatedParams {
                session_id: handle.id.clone(),
                view_seq,
                view,
                header_only,
            }
        };
        let _ = handle.broadcast.send(SessionEvent::View(Box::new(params)));
    })
}

enum ActorCommand {
    Dispatch {
        command: Box<Command>,
        reply: oneshot::Sender<Result<DispatchCommandResult, RpcError>>,
    },
    OpenSurface {
        surface: Box<SemanticSurface>,
        sandbox_artifact: Option<Box<SandboxExerciseArtifact>>,
        flaw_artifact: Option<Box<FlawSpotterArtifact>>,
        reply: oneshot::Sender<Result<OpenSurfaceResult, RpcError>>,
    },
    /// Runs whatever step the session owes. `retry` means the last cascade failed and the
    /// sender already marked the session busy.
    Recover {
        retry: bool,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

enum InitialWork {
    Effects(Vec<Effect>),
    Recover,
}

enum ActiveRuntime {
    Study(Box<SessionRuntime>),
    Review(Box<ReviewRuntime>),
}

impl ActiveRuntime {
    fn session_id(&self) -> &SessionId {
        match self {
            Self::Study(runtime) => runtime.as_ref().session_id(),
            Self::Review(runtime) => runtime.as_ref().session_id(),
        }
    }

    fn topic(&self) -> Option<TopicId> {
        match self {
            Self::Study(runtime) => Some(runtime.as_ref().state().topic_id.clone()),
            Self::Review(_) => None,
        }
    }

    fn active_view(&self) -> &ActiveWorkspaceView {
        match self {
            Self::Study(runtime) => runtime.as_ref().active_view(),
            Self::Review(runtime) => runtime.as_ref().active_view(),
        }
    }

    fn last_seq(&self) -> u64 {
        match self {
            Self::Study(runtime) => runtime.as_ref().state().last_seq.as_u64(),
            Self::Review(runtime) => runtime.as_ref().state().last_seq.as_u64(),
        }
    }

    fn set_view_observer(&mut self, observer: ViewObserver) {
        match self {
            Self::Study(runtime) => runtime.as_mut().set_view_observer(observer),
            Self::Review(runtime) => runtime.as_mut().set_view_observer(observer),
        }
    }

    fn dispatch_pending(&mut self, command: Command) -> Result<Vec<Effect>, RuntimeError> {
        match self {
            Self::Study(runtime) => runtime.as_mut().dispatch_pending(command),
            Self::Review(runtime) => runtime.as_mut().dispatch_pending(command),
        }
    }

    fn open_surface_pending(
        &mut self,
        surface: SemanticSurface,
        sandbox_artifact: Option<SandboxExerciseArtifact>,
        flaw_artifact: Option<FlawSpotterArtifact>,
    ) -> Result<Vec<Effect>, RpcError> {
        match self {
            Self::Study(runtime) => runtime
                .as_mut()
                .open_surface_pending(surface, sandbox_artifact, flaw_artifact)
                .map_err(map_dispatch_error),
            Self::Review(_) => Err(RpcError::Engine {
                message: "open_surface is only supported on study sessions".into(),
            }),
        }
    }

    async fn drain_effects(&mut self, effects: Vec<Effect>) -> Result<(), RuntimeError> {
        match self {
            Self::Study(runtime) => runtime.as_mut().drain_effects(effects).await,
            Self::Review(runtime) => runtime.as_mut().drain_effects(effects).await,
        }
    }

    fn has_pending_work(&self) -> bool {
        match self {
            Self::Study(runtime) => {
                let state = runtime.state();
                !state.paused
                    && state.phase != intersect_domain::TrackPhase::Completed
                    && (state.awaiting_tutor_turn
                        || state.pending_submission.is_some()
                        || state.awaiting_sandbox_check
                        || state.phase == intersect_domain::TrackPhase::CurriculumMapping)
            }
            Self::Review(runtime) => {
                let state = runtime.state();
                !state.paused
                    && !state.completed
                    && (state.awaiting_tutor_turn || state.pending_submission.is_some())
            }
        }
    }

    async fn recover(&mut self) -> Result<(), RuntimeError> {
        match self {
            Self::Study(runtime) => runtime.as_mut().recover().await,
            Self::Review(runtime) => runtime.as_mut().recover().await,
        }
    }
}

/// Ends a cascade. A failure is logged in full and shown to clients in plain words. It stays
/// shown after a command that leaves the failed step owed, such as a difficulty change.
fn finish_cascade(
    handle: &SessionHandle,
    runtime: &ActiveRuntime,
    failure: &mut Option<String>,
    what: &str,
    result: Result<(), RuntimeError>,
) {
    let shown = match result {
        Err(err) => {
            eprintln!(
                "intersect daemon: session {} {what} failed: {err}",
                handle.id
            );
            *failure = Some(learner_message(&err));
            failure.clone()
        }
        Ok(()) => failure.clone().filter(|_| runtime.has_pending_work()),
    };
    handle.settle(shown);
}

fn spawn_actor(
    mut runtime: ActiveRuntime,
    initial: InitialWork,
    handle: Arc<SessionHandle>,
    vault: VaultStore,
    mut commands: mpsc::UnboundedReceiver<ActorCommand>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut failure: Option<String> = None;
        match initial {
            InitialWork::Effects(effects) => {
                let result = runtime.drain_effects(effects).await;
                finish_cascade(&handle, &runtime, &mut failure, "cascade", result);
            }
            InitialWork::Recover => {
                let result = runtime.recover().await;
                finish_cascade(&handle, &runtime, &mut failure, "resume recovery", result);
            }
        }

        while let Some(command) = commands.recv().await {
            match command {
                ActorCommand::Dispatch { command, reply } => {
                    match runtime.dispatch_pending(*command) {
                        Ok(effects) => {
                            let result = DispatchCommandResult {
                                accepted: true,
                                view_seq: handle.view_seq(),
                            };
                            let _ = reply.send(Ok(result));
                            let result = runtime.drain_effects(effects).await;
                            finish_cascade(
                                &handle,
                                &runtime,
                                &mut failure,
                                "command cascade",
                                result,
                            );
                        }
                        Err(err) => {
                            let _ = reply.send(Err(map_dispatch_error(err)));
                            finish_cascade(&handle, &runtime, &mut failure, "command", Ok(()));
                        }
                    }
                }
                ActorCommand::OpenSurface {
                    surface,
                    sandbox_artifact,
                    flaw_artifact,
                    reply,
                } => {
                    match runtime.open_surface_pending(
                        *surface,
                        sandbox_artifact.map(|b| *b),
                        flaw_artifact.map(|b| *b),
                    ) {
                        Ok(effects) => {
                            let mut view = runtime.active_view().clone();
                            enrich_skill_map_misconceptions(&vault, &mut view);
                            let result = OpenSurfaceResult {
                                session_id: handle.id.clone(),
                                view_seq: handle.view_seq(),
                                view,
                            };
                            let _ = reply.send(Ok(result));
                            let result = runtime.drain_effects(effects).await;
                            finish_cascade(
                                &handle,
                                &runtime,
                                &mut failure,
                                "open_surface cascade",
                                result,
                            );
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            finish_cascade(&handle, &runtime, &mut failure, "command", Ok(()));
                        }
                    }
                }
                ActorCommand::Recover { retry } => {
                    if retry || runtime.has_pending_work() {
                        failure = None;
                        handle.set_busy(true);
                        let result = runtime.recover().await;
                        finish_cascade(&handle, &runtime, &mut failure, "resume recovery", result);
                    }
                }
                ActorCommand::Shutdown { reply } => {
                    let _ = reply.send(());
                    break;
                }
            }
        }
        // Dropping the runtime releases the session lock and this actor's worker handle.
        // The daemon owns the one BeliefWorker and drains it once on shutdown.
        drop(runtime);
    })
}

fn map_dispatch_error(err: RuntimeError) -> RpcError {
    match err {
        RuntimeError::Engine(err) => RpcError::Engine {
            message: err.to_string(),
        },
        RuntimeError::Domain(err) => RpcError::Engine {
            message: err.to_string(),
        },
        other => RpcError::Internal {
            message: other.to_string(),
        },
    }
}
