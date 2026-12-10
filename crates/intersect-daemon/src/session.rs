//! Daemon session manager: one actor per active session, shared services, and the safe
//! projection the transports serve.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use intersect_agents::{AgentError, LlmProvider};
use intersect_domain::{
    ActiveWorkspaceView, BeliefStatus, CaptureItem, CaptureStatus, Command, Effect,
    FlawSpotterArtifact, SandboxExerciseArtifact, SchedulerConfig, SemanticSurface, SessionId,
    TopicId,
};
use intersect_engine::{fsrs::retrievability, pacer::is_due, review_queue};
use intersect_memory::index::IndexError;
use intersect_memory::{
    SqliteIndex, VaultConfig, VaultError, VaultStore, VaultWatcher, WatcherHandle, new_capture_id,
};
use intersect_protocol::{
    AttachSessionParams, CreateCaptureParams, CreateCaptureResult, DetachSessionResult,
    DispatchCommandParams, DispatchCommandResult, FrontierSubskillSummary,
    GetKnowledgeFrontierParams, GetKnowledgeFrontierResult, HelloParams, HelloResult,
    IngestSourceParams, IngestSourceResult, InspectWorkspaceParams, InspectWorkspaceResult,
    ListCapturesResult, ListSessionsResult, ListSourcesResult, ListTopicsResult,
    LogMisconceptionParams, LogMisconceptionResult, OpenSurfaceParams, OpenSurfaceResult,
    PROTOCOL_VERSION, ResumeSessionParams, RpcError, SessionAccepted, SessionKind,
    SessionStatusParams, SessionSummary, StartReviewParams, StartTrackParams,
    StartTrackWithSourcesParams, TopicFrontierSummary, TopicSummary, ViewUpdatedParams,
};
use thiserror::Error;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::beliefs::{BeliefWorker, DRAIN_TIMEOUT};
use crate::core::{Core, ViewObserver};
use crate::ingestion::{IngestionError, SourceIngestionWorker};
use crate::lock::{VaultDaemonLock, VaultLockError};
use crate::review::ReviewRuntime;
use crate::runtime::{RuntimeError, SessionRuntime};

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
        let worker_index = SqliteIndex::open_or_rebuild(&vault)?;
        let beliefs = Arc::new(BeliefWorker::spawn(
            vault.clone(),
            worker_index,
            Arc::clone(&options.provider),
            config.models.extractor.clone(),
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
                provider: options.provider,
                beliefs,
                ingestion,
                mock: options.mock,
                watcher: Mutex::new(watcher),
                sessions: Mutex::new(HashMap::new()),
                bindings: Mutex::new(HashMap::new()),
                next_conn: AtomicU64::new(1),
                socket_path: options.socket_path,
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

    pub fn list_sessions(&self) -> Result<ListSessionsResult, RpcError> {
        self.inner.list_sessions()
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
        self.start_track_with_sources(StartTrackWithSourcesParams {
            base: params,
            source_ids: Vec::new(),
        })
    }

    pub fn start_track_with_sources(
        &self,
        params: StartTrackWithSourcesParams,
    ) -> Result<SessionAccepted, RpcError> {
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

    pub fn resume_session(&self, params: ResumeSessionParams) -> Result<SessionAccepted, RpcError> {
        let handle = self.daemon.inner.spawn_resume(params)?;
        let accepted = SessionAccepted {
            session_id: handle.id.clone(),
            view_seq: handle.view_seq(),
        };
        self.bind(handle.id.clone());
        Ok(accepted)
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
    View(ViewUpdatedParams),
    Status(SessionStatusParams),
}

struct DaemonInner {
    vault: VaultStore,
    config: VaultConfig,
    provider: Arc<dyn LlmProvider>,
    beliefs: Arc<BeliefWorker>,
    ingestion: Arc<SourceIngestionWorker>,
    mock: bool,
    watcher: Mutex<Option<WatcherHandle>>,
    sessions: Mutex<HashMap<SessionId, Arc<SessionHandle>>>,
    bindings: Mutex<HashMap<u64, SessionId>>,
    next_conn: AtomicU64,
    socket_path: PathBuf,
}

impl DaemonInner {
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

    fn list_topics(&self) -> Result<ListTopicsResult, RpcError> {
        let dag = self.vault.load_dag().map_err(|err| RpcError::Internal {
            message: err.to_string(),
        })?;
        let topics = dag
            .topics
            .values()
            .map(|topic| TopicSummary {
                topic_id: topic.id.clone(),
                title: topic.title.clone(),
                target_level: topic.target_level,
                subskill_count: topic.subskills.len(),
            })
            .collect();
        Ok(ListTopicsResult { topics })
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
                let active_misconceptions = beliefs
                    .iter()
                    .filter(|b| {
                        b.status == BeliefStatus::ActiveMisconception
                            && b.subskills.contains(&sub.id)
                    })
                    .map(|b| b.proposition.clone())
                    .collect();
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
        let (view, view_seq, busy) = {
            let shared = handle.shared.lock().map_err(|_| RpcError::Internal {
                message: "session snapshot is poisoned".into(),
            })?;
            (shared.view.clone(), shared.view_seq, shared.busy)
        };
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
        let (view, view_seq, busy) = {
            let shared = handle.shared.lock().map_err(|_| RpcError::Internal {
                message: "session snapshot is poisoned".into(),
            })?;
            (shared.view.clone(), shared.view_seq, shared.busy)
        };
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

    fn spawn_study(
        &self,
        params: StartTrackWithSourcesParams,
    ) -> Result<Arc<SessionHandle>, RpcError> {
        for source_id in &params.source_ids {
            self.vault
                .load_source(source_id)
                .map_err(|_| RpcError::NotFound {
                    what: format!("source {source_id}"),
                })?;
        }
        let (topic_prompt, capture_id) = match (params.base.topic, params.base.capture_id) {
            (Some(topic), _) => (topic, None),
            (None, Some(capture_id)) => {
                let capture =
                    self.vault
                        .load_capture(&capture_id)
                        .map_err(|_| RpcError::NotFound {
                            what: format!("capture {capture_id}"),
                        })?;
                (capture.concept, Some(capture_id))
            }
            (None, None) => {
                return Err(RpcError::InvalidParams {
                    message: "start_track requires `topic` or `capture_id`".into(),
                });
            }
        };
        let core = self.core_for_actor()?;
        let (mut runtime, effects) = SessionRuntime::start_track_pending(
            core,
            topic_prompt,
            params.base.target_level,
            params.base.ambiguous,
            params.source_ids,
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
        let shared = Arc::new(Mutex::new(SharedState {
            view: runtime.active_view().clone(),
            view_seq: runtime.last_seq(),
            busy: true,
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
        runtime.set_view_observer(make_observer(Arc::clone(&handle)));
        // Bracket the cascade before the actor task can finish it.
        handle.set_busy(true);
        let task = spawn_actor(runtime, initial, Arc::clone(&handle), rx);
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
        ))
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
            shared.last_activity_at = Utc::now();
            shared.view_seq
        };
        self.send_status(true, view_seq);
        true
    }

    fn set_busy(&self, busy: bool) {
        let view_seq = {
            let Ok(mut shared) = self.shared.lock() else {
                return;
            };
            shared.busy = busy;
            if busy {
                shared.last_activity_at = Utc::now();
            }
            shared.view_seq
        };
        self.send_status(busy, view_seq);
    }

    fn send_status(&self, busy: bool, view_seq: u64) {
        let _ = self
            .broadcast
            .send(SessionEvent::Status(SessionStatusParams {
                session_id: self.id.clone(),
                busy,
                view_seq,
            }));
    }
}

fn make_observer(handle: Arc<SessionHandle>) -> ViewObserver {
    Arc::new(move |view: &ActiveWorkspaceView, view_seq: u64| {
        let params = {
            let Ok(mut shared) = handle.shared.lock() else {
                return;
            };
            if shared.view == *view {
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
                view: view.clone(),
                header_only,
            }
        };
        let _ = handle.broadcast.send(SessionEvent::View(params));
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

    async fn recover(&mut self) -> Result<(), RuntimeError> {
        match self {
            Self::Study(runtime) => runtime.as_mut().recover().await,
            Self::Review(runtime) => runtime.as_mut().recover().await,
        }
    }
}

fn spawn_actor(
    mut runtime: ActiveRuntime,
    initial: InitialWork,
    handle: Arc<SessionHandle>,
    mut commands: mpsc::UnboundedReceiver<ActorCommand>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        match initial {
            InitialWork::Effects(effects) => {
                if let Err(err) = runtime.drain_effects(effects).await {
                    eprintln!(
                        "intersect daemon: session {} cascade failed: {err}",
                        handle.id
                    );
                }
            }
            InitialWork::Recover => {
                if let Err(err) = runtime.recover().await {
                    eprintln!(
                        "intersect daemon: session {} resume recovery failed: {err}",
                        handle.id
                    );
                }
            }
        }
        handle.set_busy(false);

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
                            if let Err(err) = runtime.drain_effects(effects).await {
                                eprintln!(
                                    "intersect daemon: session {} command cascade failed: {err}",
                                    handle.id
                                );
                            }
                        }
                        Err(err) => {
                            let _ = reply.send(Err(map_dispatch_error(err)));
                        }
                    }
                    handle.set_busy(false);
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
                            let result = OpenSurfaceResult {
                                session_id: handle.id.clone(),
                                view_seq: handle.view_seq(),
                                view: runtime.active_view().clone(),
                            };
                            let _ = reply.send(Ok(result));
                            if let Err(err) = runtime.drain_effects(effects).await {
                                eprintln!(
                                    "intersect daemon: session {} open_surface cascade failed: {err}",
                                    handle.id
                                );
                            }
                        }
                        Err(err) => {
                            let _ = reply.send(Err(err));
                        }
                    }
                    handle.set_busy(false);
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
