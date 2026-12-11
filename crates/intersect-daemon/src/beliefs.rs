//! Single-writer background worker for belief extraction.
//!
//! One tokio task owns every belief write: it calls the extractor, assigns deterministic ids,
//! upserts `beliefs/<id>.md` plus the index row, and applies `resolves`. Failures are logged to
//! stderr and never reach the learner. A crash loses queued jobs; verdict misconceptions stay in
//! the event log (decision 8).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use intersect_agents::{LlmProvider, MemoryBeliefExtractor};
use intersect_domain::{BeliefRecord, BeliefStatus, SessionId, SubskillId, TurnNumber};
use intersect_memory::{SqliteIndex, VaultStore, belief_id_for};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::runtime::study_language_for_subskill;

/// How long a normal exit waits for queued extractions (decision 8).
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) async fn flush_worker<M>(
    tx: &Mutex<Option<mpsc::UnboundedSender<M>>>,
    msg: impl FnOnce(oneshot::Sender<()>) -> M,
) {
    let tx = tx.lock().ok().and_then(|tx| tx.clone());
    let Some(tx) = tx else { return };
    let (ack, done) = oneshot::channel();
    if tx.send(msg(ack)).is_ok() {
        let _ = done.await;
    }
}

pub(crate) async fn shutdown_worker<M>(
    tx: &Mutex<Option<mpsc::UnboundedSender<M>>>,
    task: &Mutex<Option<JoinHandle<()>>>,
    timeout: Duration,
    label: &str,
) -> bool {
    let task = {
        if let Ok(mut tx) = tx.lock() {
            tx.take();
        }
        task.lock().ok().and_then(|mut task| task.take())
    };
    let Some(task) = task else {
        return true;
    };
    let abort = task.abort_handle();
    match tokio::time::timeout(timeout, task).await {
        Ok(_) => true,
        Err(_) => {
            abort.abort();
            eprintln!(
                "intersect: {label} did not finish within {}s; queued jobs dropped",
                timeout.as_secs()
            );
            false
        }
    }
}

type WorkerError = Box<dyn std::error::Error + Send + Sync>;

/// One extraction request, built from `Effect::ExtractBeliefs` plus the question answered.
#[derive(Debug, Clone)]
pub struct BeliefJob {
    pub session_id: SessionId,
    pub turn: TurnNumber,
    pub subskill_id: SubskillId,
    pub question: String,
    pub scratchpad: String,
    pub answer: String,
    pub misconceptions: Vec<String>,
}

enum Msg {
    Job(BeliefJob),
    UpsertDirect {
        subskill_id: SubskillId,
        proposition: String,
        reasoning_pattern: String,
        status: BeliefStatus,
        reply: oneshot::Sender<Result<BeliefRecord, String>>,
    },
    /// Acknowledged once every job queued before it has finished.
    Flush(oneshot::Sender<()>),
}

pub struct BeliefWorker {
    id: u64,
    tx: Mutex<Option<mpsc::UnboundedSender<Msg>>>,
    task: Mutex<Option<JoinHandle<()>>>,
    /// The extractor's `(model, effort)`, read before every job so a settings change reaches
    /// the next extraction.
    target: Arc<Mutex<(String, String)>>,
    /// Sessions a delete or start-over closed. Their results, queued or still in flight, are
    /// dropped instead of recreating beliefs for skills that were removed or reset.
    revoked: Arc<Mutex<BTreeSet<SessionId>>>,
}

/// Session ids are unique and never reused, so the set only ever grows by the few sessions a
/// learner deletes.
fn is_revoked(revoked: &Mutex<BTreeSet<SessionId>>, session_id: &SessionId) -> bool {
    revoked
        .lock()
        .map(|set| set.contains(session_id))
        .unwrap_or(false)
}

impl BeliefWorker {
    /// Spawns the worker task. Must run inside a tokio runtime.
    pub fn spawn(
        vault: VaultStore,
        index: SqliteIndex,
        provider: Arc<dyn LlmProvider>,
        model: String,
        effort: String,
    ) -> Self {
        Self::spawn_inner(vault, Some(index), provider, model, effort)
    }

    /// Spawns the worker task opening its SQLite connection lazily on first job, keeping a
    /// duplicate `SqliteIndex::open_or_rebuild` off the daemon boot path.
    pub fn spawn_lazy(
        vault: VaultStore,
        provider: Arc<dyn LlmProvider>,
        model: String,
        effort: String,
    ) -> Self {
        Self::spawn_inner(vault, None, provider, model, effort)
    }

    fn spawn_inner(
        vault: VaultStore,
        initial_index: Option<SqliteIndex>,
        provider: Arc<dyn LlmProvider>,
        model: String,
        effort: String,
    ) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
        let target = Arc::new(Mutex::new((model, effort)));
        let worker_target = Arc::clone(&target);
        let revoked = Arc::new(Mutex::new(BTreeSet::new()));
        let worker_revoked = Arc::clone(&revoked);
        let task = tokio::spawn(async move {
            let mut index_slot = initial_index;
            while let Some(msg) = rx.recv().await {
                match msg {
                    Msg::Job(job) => {
                        if is_revoked(&worker_revoked, &job.session_id) {
                            continue;
                        }
                        let index = match index_slot.as_mut() {
                            Some(idx) => idx,
                            None => match SqliteIndex::open_or_rebuild(&vault) {
                                Ok(idx) => index_slot.insert(idx),
                                Err(err) => {
                                    eprintln!("intersect: belief worker index open failed: {err}");
                                    continue;
                                }
                            },
                        };
                        let (model, effort) = worker_target
                            .lock()
                            .map(|target| target.clone())
                            .unwrap_or_default();
                        if let Err(err) = process(
                            &vault,
                            index,
                            provider.as_ref(),
                            &model,
                            &effort,
                            &job,
                            &worker_revoked,
                        )
                        .await
                        {
                            eprintln!(
                                "intersect: belief extraction for {} (turn {}) failed: {err}",
                                job.subskill_id,
                                job.turn.as_u32()
                            );
                        }
                    }
                    Msg::UpsertDirect {
                        subskill_id,
                        proposition,
                        reasoning_pattern,
                        status,
                        reply,
                    } => {
                        let res = match index_slot.as_mut() {
                            Some(idx) => Ok(idx),
                            None => SqliteIndex::open_or_rebuild(&vault)
                                .map(|idx| index_slot.insert(idx))
                                .map_err(|e| e.to_string()),
                        }
                        .and_then(|index| {
                            upsert_direct(
                                &vault,
                                index,
                                &subskill_id,
                                proposition,
                                reasoning_pattern,
                                status,
                            )
                            .map_err(|e| e.to_string())
                        });
                        let _ = reply.send(res);
                    }
                    Msg::Flush(ack) => {
                        let _ = ack.send(());
                    }
                }
            }
        });
        Self {
            id,
            tx: Mutex::new(Some(tx)),
            task: Mutex::new(Some(task)),
            target,
            revoked,
        }
    }

    /// Drops every queued and in-flight result from `sessions`. Called before a delete or
    /// start-over removes the skills those results are about.
    pub fn revoke_sessions(&self, sessions: impl IntoIterator<Item = SessionId>) {
        if let Ok(mut set) = self.revoked.lock() {
            set.extend(sessions);
        }
    }

    /// Stable identity of this worker. A daemon starts exactly one; every session shares it.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Switches the extractor's model and effort together.
    pub fn set_target(&self, model: String, effort: String) {
        if let Ok(mut target) = self.target.lock() {
            *target = (model, effort);
        }
    }

    pub fn submit(&self, job: BeliefJob) {
        let guard = self.tx.lock().ok();
        if let Some(tx) = guard.as_ref().and_then(|guard| guard.as_ref())
            && tx.send(Msg::Job(job)).is_err()
        {
            eprintln!("intersect: belief worker is gone; dropping an extraction job");
        }
    }

    /// Resolves once every job submitted before this call has finished.
    pub async fn flush(&self) {
        flush_worker(&self.tx, Msg::Flush).await;
    }

    /// Writes a belief directly through the single-writer worker so external callers (such as
    /// MCP `log_misconception`) never race background extractions.
    pub async fn record_belief(
        &self,
        subskill_id: SubskillId,
        proposition: String,
        reasoning_pattern: String,
        status: BeliefStatus,
    ) -> Result<BeliefRecord, String> {
        let tx = self
            .tx
            .lock()
            .ok()
            .and_then(|tx| tx.clone())
            .ok_or_else(|| "belief worker is shut down".to_owned())?;
        let (reply, done) = oneshot::channel();
        tx.send(Msg::UpsertDirect {
            subskill_id,
            proposition,
            reasoning_pattern,
            status,
            reply,
        })
        .map_err(|_| "belief worker is gone".to_owned())?;
        done.await
            .map_err(|_| "belief worker dropped reply".to_owned())?
    }

    /// Closes the queue and waits up to `timeout` for the worker to finish. Returns false when
    /// the wait timed out and the remaining jobs were abandoned.
    pub async fn shutdown(&self, timeout: Duration) -> bool {
        shutdown_worker(&self.tx, &self.task, timeout, "belief extraction").await
    }
}

async fn process(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    provider: &dyn LlmProvider,
    model: &str,
    effort: &str,
    job: &BeliefJob,
    revoked: &Mutex<BTreeSet<SessionId>>,
) -> Result<(), WorkerError> {
    // A skill deleted since the job was queued has nothing left to hold a belief about.
    if !vault.subskill_path(&job.subskill_id).exists() {
        return Ok(());
    }
    let existing: Vec<BeliefRecord> = vault
        .load_beliefs()?
        .into_iter()
        .filter(|b| b.subskills.contains(&job.subskill_id))
        .collect();
    let study_language = vault
        .load_dag()
        .ok()
        .map(|dag| study_language_for_subskill(&dag, &job.subskill_id))
        .unwrap_or_default();
    let extraction = MemoryBeliefExtractor::new(provider, model)
        .with_effort(effort)
        .with_study_language(study_language)
        .extract(
            &job.subskill_id,
            &job.question,
            &job.scratchpad,
            &job.answer,
            &job.misconceptions,
            &existing,
        )
        .await?;

    // The model call can outlast a delete or start-over: re-check before writing anything.
    if is_revoked(revoked, &job.session_id) || !vault.subskill_path(&job.subskill_id).exists() {
        return Ok(());
    }
    let now = Utc::now();
    for proposed in extraction.beliefs {
        persist_belief(
            vault,
            index,
            &existing,
            &job.subskill_id,
            proposed.proposition,
            proposed.reasoning_pattern,
            proposed.status,
            now,
        )?;
    }
    for id in extraction.resolves {
        let record = vault.set_belief_status(&id, BeliefStatus::Resolved, now)?;
        index.upsert_belief(&record)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn persist_belief(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    existing: &[BeliefRecord],
    subskill_id: &SubskillId,
    proposition: String,
    reasoning_pattern: String,
    status: BeliefStatus,
    now: DateTime<Utc>,
) -> Result<BeliefRecord, WorkerError> {
    let id = belief_id_for(subskill_id, &proposition);
    let mut subskills = existing
        .iter()
        .find(|b| b.id == id)
        .map(|b| b.subskills.clone())
        .unwrap_or_default();
    if !subskills.contains(subskill_id) {
        subskills.push(subskill_id.clone());
    }
    let record = BeliefRecord {
        id,
        subskills,
        proposition,
        reasoning_pattern,
        status,
        updated_at: now,
    };
    vault.upsert_belief(&record)?;
    index.upsert_belief(&record)?;
    Ok(record)
}

fn upsert_direct(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    subskill_id: &SubskillId,
    proposition: String,
    reasoning_pattern: String,
    status: BeliefStatus,
) -> Result<BeliefRecord, WorkerError> {
    let existing = vault.load_beliefs().unwrap_or_default();
    persist_belief(
        vault,
        index,
        &existing,
        subskill_id,
        proposition,
        reasoning_pattern,
        status,
        Utc::now(),
    )
}
