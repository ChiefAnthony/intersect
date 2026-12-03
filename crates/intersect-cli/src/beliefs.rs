//! Single-writer background worker for belief extraction.
//!
//! One tokio task owns every belief write: it calls the extractor, assigns deterministic ids,
//! upserts `beliefs/<id>.md` plus the index row, and applies `resolves`. Failures are logged to
//! stderr and never reach the learner. A crash loses queued jobs; verdict misconceptions stay in
//! the event log (decision 8).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use intersect_agents::{LlmProvider, MemoryBeliefExtractor};
use intersect_domain::{BeliefRecord, BeliefStatus, SessionId, SubskillId, TurnNumber};
use intersect_memory::{SqliteIndex, VaultStore, belief_id_for};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// How long a normal exit waits for queued extractions (decision 8).
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// Acknowledged once every job queued before it has finished.
    Flush(oneshot::Sender<()>),
}

pub struct BeliefWorker {
    tx: Option<mpsc::UnboundedSender<Msg>>,
    task: Option<JoinHandle<()>>,
    model: Arc<Mutex<String>>,
}

impl BeliefWorker {
    /// Spawns the worker task. Must run inside a tokio runtime.
    pub fn spawn(
        vault: VaultStore,
        index: SqliteIndex,
        provider: Arc<dyn LlmProvider>,
        model: String,
    ) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
        let model = Arc::new(Mutex::new(model));
        let worker_model = Arc::clone(&model);
        let task = tokio::spawn(async move {
            let mut index = index;
            while let Some(msg) = rx.recv().await {
                match msg {
                    Msg::Job(job) => {
                        let model = worker_model.lock().map(|m| m.clone()).unwrap_or_default();
                        if let Err(err) =
                            process(&vault, &mut index, provider.as_ref(), &model, &job).await
                        {
                            eprintln!(
                                "intersect: belief extraction for {} (turn {}) failed: {err}",
                                job.subskill_id,
                                job.turn.as_u32()
                            );
                        }
                    }
                    Msg::Flush(ack) => {
                        let _ = ack.send(());
                    }
                }
            }
        });
        Self {
            tx: Some(tx),
            task: Some(task),
            model,
        }
    }

    pub fn set_model(&self, model: String) {
        if let Ok(mut m) = self.model.lock() {
            *m = model;
        }
    }

    pub fn submit(&self, job: BeliefJob) {
        if let Some(tx) = &self.tx
            && tx.send(Msg::Job(job)).is_err()
        {
            eprintln!("intersect: belief worker is gone; dropping an extraction job");
        }
    }

    /// Resolves once every job submitted before this call has finished.
    pub async fn flush(&self) {
        let Some(tx) = &self.tx else { return };
        let (ack, done) = oneshot::channel();
        if tx.send(Msg::Flush(ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// Closes the queue and waits up to `timeout` for the worker to finish. Returns false when
    /// the wait timed out and the remaining jobs were abandoned.
    pub async fn shutdown(&mut self, timeout: Duration) -> bool {
        self.tx = None;
        let Some(task) = self.task.take() else {
            return true;
        };
        let abort = task.abort_handle();
        match tokio::time::timeout(timeout, task).await {
            Ok(_) => true,
            Err(_) => {
                abort.abort();
                eprintln!(
                    "intersect: belief extraction did not finish within {}s; queued jobs dropped",
                    timeout.as_secs()
                );
                false
            }
        }
    }
}

async fn process(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    provider: &dyn LlmProvider,
    model: &str,
    job: &BeliefJob,
) -> Result<(), WorkerError> {
    let existing: Vec<BeliefRecord> = vault
        .load_beliefs()?
        .into_iter()
        .filter(|b| b.subskills.contains(&job.subskill_id))
        .collect();
    let extraction = MemoryBeliefExtractor::new(provider, model)
        .extract(
            &job.subskill_id,
            &job.question,
            &job.scratchpad,
            &job.answer,
            &job.misconceptions,
            &existing,
        )
        .await?;

    let now = Utc::now();
    for proposed in extraction.beliefs {
        let id = belief_id_for(&job.subskill_id, &proposed.proposition);
        let mut subskills = existing
            .iter()
            .find(|b| b.id == id)
            .map(|b| b.subskills.clone())
            .unwrap_or_default();
        if !subskills.contains(&job.subskill_id) {
            subskills.push(job.subskill_id.clone());
        }
        let record = BeliefRecord {
            id,
            subskills,
            proposition: proposed.proposition,
            reasoning_pattern: proposed.reasoning_pattern,
            status: proposed.status,
            updated_at: now,
        };
        vault.upsert_belief(&record)?;
        index.upsert_belief(&record)?;
    }
    for id in extraction.resolves {
        vault.set_belief_status(&id, BeliefStatus::Resolved, now)?;
        if let Some(record) = vault.load_beliefs()?.into_iter().find(|b| b.id == id) {
            index.upsert_belief(&record)?;
        }
    }
    Ok(())
}
