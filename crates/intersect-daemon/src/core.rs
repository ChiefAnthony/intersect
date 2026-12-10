//! State shared by the deep-study and review runtimes: the vault, the index, the shared
//! provider, the belief worker, and the effect handlers that do not depend on a reducer.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use intersect_agents::{
    EmbedderRegistry, GroundingPolicy, LiveSocraticTutor, LlmProvider, TutorPromptParams,
};
use intersect_domain::{
    ActiveWorkspaceView, CaptureItem, CaptureStatus, DifficultyBias, Effect,
    ExcerptInterrogationArtifact, FlawSpotterArtifact, HASH_EMBEDDING_DIMS, MasteryLevel,
    SandboxRunResult, SemanticSurface, SessionStage, SourceChunk, SourceId, SubskillId, TopicId,
    TrackPhase, TurnExchange, TurnMode, UserSubmission, VaultMutation, hash_embed,
};
use intersect_exec::{EvaluatorRegistry, ExecutionLimits};
use intersect_memory::{SqliteIndex, VaultConfig, VaultStore};

use crate::beliefs::{BeliefJob, BeliefWorker, DRAIN_TIMEOUT};
use crate::runtime::RuntimeError;

/// Notified after every committed reduce step with the projected view and its durable event seq.
pub type ViewObserver = Arc<dyn Fn(&ActiveWorkspaceView, u64) + Send + Sync>;

/// Anything a runtime can run on. `Box<dyn LlmProvider>` and `Box<ConcreteProvider>` keep
/// working next to the `Arc<dyn LlmProvider>` that `ProviderRegistry::build_shared_client` returns.
pub trait IntoSharedProvider {
    fn into_shared(self) -> Arc<dyn LlmProvider>;
}

impl IntoSharedProvider for Arc<dyn LlmProvider> {
    fn into_shared(self) -> Arc<dyn LlmProvider> {
        self
    }
}

impl IntoSharedProvider for Box<dyn LlmProvider> {
    fn into_shared(self) -> Arc<dyn LlmProvider> {
        Arc::from(self)
    }
}

impl<T: LlmProvider + 'static> IntoSharedProvider for Box<T> {
    fn into_shared(self) -> Arc<dyn LlmProvider> {
        Arc::new(*self)
    }
}

impl<T: LlmProvider + 'static> IntoSharedProvider for Arc<T> {
    fn into_shared(self) -> Arc<dyn LlmProvider> {
        self
    }
}

/// The embedder half of a retrieval query, owned so it can be awaited without borrowing `Core`.
pub(crate) struct RetrievalPlan {
    embedder: Option<Arc<dyn intersect_agents::Embedder>>,
}

impl RetrievalPlan {
    /// Embeds the query. `None` lets the caller fall back to hash or FTS retrieval.
    pub(crate) async fn query_vector(mut self, query: &str) -> Option<Vec<f32>> {
        let embedder = self.embedder.take()?;
        let mut vectors = embedder.embed_batch(&[query]).await.ok()?;
        vectors.pop()
    }
}

/// The fields of `Effect::InvokeTutorAgent`, unpacked.
#[derive(Debug, Clone)]
pub(crate) struct TutorInvocation {
    pub topic_id: TopicId,
    pub subskill_id: Option<SubskillId>,
    pub phase: TrackPhase,
    pub turn_mode: TurnMode,
    pub stage: SessionStage,
    pub synthesis_targets: Vec<SubskillId>,
    pub difficulty: DifficultyBias,
    pub failed_attempts: u8,
    pub reveal_threshold: u8,
    pub scaffolds_used: u8,
    pub validation_feedback: Option<String>,
    pub attempt: u8,
}

impl TutorInvocation {
    pub(crate) fn from_effect(effect: Effect) -> Result<Self, Box<Effect>> {
        match effect {
            Effect::InvokeTutorAgent {
                topic_id,
                subskill_id,
                phase,
                turn_mode,
                stage,
                synthesis_targets,
                difficulty,
                failed_attempts,
                reveal_threshold,
                scaffolds_used,
                validation_feedback,
                attempt,
            } => Ok(Self {
                topic_id,
                subskill_id,
                phase,
                turn_mode,
                stage,
                synthesis_targets,
                difficulty,
                failed_attempts,
                reveal_threshold,
                scaffolds_used,
                validation_feedback,
                attempt,
            }),
            other => Err(Box::new(other)),
        }
    }
}

pub(crate) struct Core {
    pub vault: VaultStore,
    pub index: SqliteIndex,
    pub config: VaultConfig,
    pub provider: Arc<dyn LlmProvider>,
    pub beliefs: Arc<BeliefWorker>,
    pub evaluators: Arc<EvaluatorRegistry>,
    /// Whether the daemon runs the deterministic mock provider, which enables offline hashing.
    pub mock: bool,
    /// The question the learner is currently answering, when the runtime saw the tutor ask it.
    last_question: Option<String>,
}

impl Core {
    /// Opens the index and spawns a private belief worker. The CLI's standalone runtimes use
    /// this; the daemon session manager uses [`Self::from_shared`] with its one shared worker.
    pub(crate) fn open(
        vault: VaultStore,
        provider: Arc<dyn LlmProvider>,
        config: VaultConfig,
    ) -> Result<Self, RuntimeError> {
        let index = SqliteIndex::open_or_rebuild(&vault)?;
        let worker_index = SqliteIndex::open_or_rebuild(&vault)?;
        let beliefs = Arc::new(BeliefWorker::spawn(
            vault.clone(),
            worker_index,
            Arc::clone(&provider),
            config.models.extractor.clone(),
        ));
        Ok(Self::from_shared(
            vault, index, provider, config, beliefs, false,
        ))
    }

    /// Builds a context around services already owned by a daemon.
    pub(crate) fn from_shared(
        vault: VaultStore,
        index: SqliteIndex,
        provider: Arc<dyn LlmProvider>,
        config: VaultConfig,
        beliefs: Arc<BeliefWorker>,
        mock: bool,
    ) -> Self {
        Self {
            vault,
            index,
            config,
            provider,
            beliefs,
            evaluators: Arc::new(EvaluatorRegistry::default_local()),
            mock,
            last_question: None,
        }
    }

    /// Sandbox execution limits with the vault root denied to child processes.
    pub(crate) fn execution_limits(&self) -> ExecutionLimits {
        ExecutionLimits {
            denied_read_paths: vec![self.vault.root().to_path_buf()],
            ..ExecutionLimits::default()
        }
    }

    /// Applies one model to every role.
    pub(crate) fn override_models(config: &mut VaultConfig, model: &str) {
        config.models.tutor = model.to_owned();
        config.models.architect = model.to_owned();
        config.models.extractor = model.to_owned();
        config.models.ingestion = model.to_owned();
        config.models.author = model.to_owned();
    }

    pub(crate) fn set_model_override(&mut self, model: String) {
        Self::override_models(&mut self.config, &model);
        self.beliefs.set_model(model);
    }

    /// Applies the vault mutations among `effects`, then refreshes the index rows they touch.
    pub(crate) fn persist(
        &mut self,
        effects: &[Effect],
        target_level: MasteryLevel,
    ) -> Result<(), RuntimeError> {
        for eff in effects {
            let Effect::PersistVaultMutation { mutation } = eff else {
                continue;
            };
            if let Some(conflict) = self.vault.apply_vault_mutation(mutation, target_level)? {
                eprintln!(
                    "intersect: vault changed under a session, kept the vault value: {conflict:?}"
                );
            }
            match mutation {
                VaultMutation::MergeCurriculum(curr) => {
                    let topic = self.vault.load_topic(&curr.topic_id)?;
                    self.index.upsert_topic(&topic)?;
                    for s in &curr.subskills {
                        let sub = self.vault.load_subskill(&s.id)?;
                        self.index.upsert_subskill(&sub)?;
                    }
                }
                // Re-upserting keeps the `fsrs_due` column behind `due_subskills` fresh.
                VaultMutation::ApplyMasteryUpdate { subskill_id, .. }
                | VaultMutation::ApplyFsrsUpdate { subskill_id, .. } => {
                    let sub = self.vault.load_subskill(subskill_id)?;
                    self.index.upsert_subskill(&sub)?;
                }
                VaultMutation::WriteSessionDebrief { session_id, .. } => {
                    let path = self.vault.session_debrief_path(session_id);
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        self.index.upsert_session_debrief(session_id, &content)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// The question text behind the view the learner is looking at.
    fn view_question(view: &ActiveWorkspaceView) -> String {
        match &view.surface {
            SemanticSurface::PromptAndReasonSurface {
                prompt_markdown, ..
            } => prompt_markdown.clone(),
            SemanticSurface::FlawSpotterSurface {
                prompt_question, ..
            } => prompt_question.clone(),
            SemanticSurface::SandboxExerciseSurface {
                exercise_prompt, ..
            } => exercise_prompt.clone(),
            SemanticSurface::ExcerptInterrogationSurface { question, .. } => question.clone(),
            _ => String::new(),
        }
    }

    /// The embedder and index metadata needed to turn a retrieval query into a vector.
    /// Kept separate from [`Self::retrieve_source_chunks`] so no `&Core` lives across an await:
    /// `SqliteIndex` is `Send` but not `Sync`.
    pub(crate) fn retrieval_plan(&self) -> RetrievalPlan {
        match EmbedderRegistry::resolve(&self.config, self.mock, None) {
            Ok(embedder) => RetrievalPlan {
                embedder: Some(embedder),
            },
            Err(_) => RetrievalPlan { embedder: None },
        }
    }

    /// Retrieves grounding chunks across `source_ids`, preferring vector search and falling
    /// back to FTS and then per-source listing. Guarantees one chunk per attached source when
    /// that source has any chunk at all.
    pub(crate) fn retrieve_source_chunks(
        &self,
        query: &str,
        query_vector: Option<Vec<f32>>,
        source_ids: &[SourceId],
        limit: usize,
    ) -> Vec<SourceChunk> {
        if source_ids.is_empty() || limit == 0 {
            return Vec::new();
        }
        let index_model = self.index.embedding_model().ok().flatten();
        let index_dims = self
            .index
            .embedding_dims()
            .ok()
            .flatten()
            .unwrap_or(HASH_EMBEDDING_DIMS);
        let query_vector = query_vector.unwrap_or_else(|| {
            if index_model.as_deref() == Some("hash-v1") {
                hash_embed(query, index_dims)
            } else {
                Vec::new()
            }
        });

        let mut hits: Vec<SourceChunk> = Vec::new();
        if !query_vector.is_empty()
            && let Ok(found) = self
                .index
                .search_source_chunks_vec(&query_vector, source_ids, limit)
        {
            hits = found.into_iter().map(|(chunk, _)| chunk).collect();
        }
        if hits.is_empty()
            && let Ok(found) = self
                .index
                .search_source_chunks_fts(query, source_ids, limit)
        {
            hits = found;
        }

        let mut seen: Vec<(SourceId, u32)> = Vec::new();
        hits.retain(|chunk| {
            let key = (chunk.source_id.clone(), chunk.chunk_index);
            if seen.contains(&key) {
                false
            } else {
                seen.push(key);
                true
            }
        });
        for source_id in source_ids {
            if !seen.iter().any(|(id, _)| id == source_id)
                && let Ok(mut chunks) = self.index.list_source_chunks(source_id, 1)
                && let Some(chunk) = chunks.pop()
            {
                seen.push((chunk.source_id.clone(), chunk.chunk_index));
                hits.push(chunk);
            }
        }
        hits.truncate(limit);
        hits
    }

    /// The question the pending submission answers. Prefers what the tutor last asked, which
    /// differs from the banner during a stealth surprise review.
    pub(crate) fn answered_question(&self, view: &ActiveWorkspaceView) -> String {
        self.last_question
            .clone()
            .unwrap_or_else(|| Self::view_question(view))
    }

    pub(crate) fn note_question(&mut self, question: &str) {
        self.last_question = Some(question.to_owned());
    }

    pub(crate) fn note_view_question(&mut self, view: &ActiveWorkspaceView) {
        let question = Self::view_question(view);
        if !question.is_empty() {
            self.last_question = Some(question);
        } else {
            self.last_question = None;
        }
    }

    /// Persists appended events to the session log, SQLite index, and vault mutations.
    pub(crate) fn commit_events(
        &mut self,
        lock: &intersect_memory::SessionLock,
        session_id: &intersect_domain::SessionId,
        events: &[intersect_domain::EventEnvelope],
        effects: &[Effect],
        target_level: MasteryLevel,
    ) -> Result<(), RuntimeError> {
        if !events.is_empty() {
            self.vault.append_events(lock, events)?;
            self.index.upsert_events(session_id, events)?;
        }
        self.persist(effects, target_level)
    }

    /// Runs one tutor turn and reduces either the generated reply or a parse/validation failure.
    ///
    /// The returned future clones the provider, model, and vault before awaiting, so it never
    /// holds `&Core`. That keeps the future `Send` even though `SqliteIndex` is not `Sync`, and
    /// lets a daemon actor own its runtime inside a tokio task.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_tutor_step<'a, O, F>(
        &self,
        inv: &'a TutorInvocation,
        window: &'a VecDeque<TurnExchange>,
        submission: Option<&'a UserSubmission>,
        flaw_key: Option<&'a FlawSpotterArtifact>,
        sandbox_result: Option<&'a SandboxRunResult>,
        excerpt_context: Option<&'a ExcerptInterrogationArtifact>,
        active_view: &'a ActiveWorkspaceView,
        mut step: F,
    ) -> impl std::future::Future<Output = Result<(O, String), RuntimeError>> + Send + 'a
    where
        O: Send + 'a,
        F: FnMut(
                &intersect_domain::SkillDag,
                intersect_engine::EngineInput,
            ) -> Result<O, intersect_engine::EngineError>
            + Send
            + 'a,
    {
        let provider = Arc::clone(&self.provider);
        let model = self.config.models.tutor.clone();
        let vault = self.vault.clone();
        let answered_question = self.answered_question(active_view);

        async move {
            let dag = vault.load_dag()?;
            let beliefs = vault.load_beliefs().unwrap_or_default();
            // The answer key only goes out while a FlawSpotter submission is being graded.
            let flaw_key =
                flaw_key.filter(|_| matches!(submission, Some(UserSubmission::FlawSpotter { .. })));
            let sandbox_result = sandbox_result.filter(|_| {
                matches!(
                    submission,
                    Some(UserSubmission::SandboxExercise {
                        submit_final: true,
                        ..
                    })
                )
            });
            let generated = LiveSocraticTutor::new(provider.as_ref(), &model)
                .next_turn(
                    &dag,
                    &beliefs,
                    window,
                    &TutorPromptParams {
                        topic_id: &inv.topic_id,
                        subskill_id: inv.subskill_id.as_ref(),
                        phase: inv.phase,
                        turn_mode: inv.turn_mode,
                        difficulty: inv.difficulty,
                        failed_attempts: inv.failed_attempts,
                        reveal_threshold: inv.reveal_threshold,
                        scaffolds_used: inv.scaffolds_used,
                        latest_submission: submission,
                        validation_feedback: inv.validation_feedback.as_deref(),
                        stage: inv.stage,
                        synthesis_targets: &inv.synthesis_targets,
                        flaw_key,
                        sandbox_result,
                        excerpt_context,
                        grounding: GroundingPolicy::Unsourced,
                    },
                )
                .await;

            let failure_reason = match generated {
                Ok(output) => match step(
                    &dag,
                    intersect_engine::EngineInput::Runtime(
                        intersect_domain::RuntimeEvent::TutorTurnGenerated {
                            output: Box::new(output),
                        },
                    ),
                ) {
                    Ok(out) => return Ok((out, answered_question)),
                    Err(intersect_engine::EngineError::Validation(val_err)) => val_err.to_string(),
                    Err(err) => return Err(err.into()),
                },
                Err(intersect_agents::AgentError::Parse(reason)) => reason,
                Err(err) => return Err(err.into()),
            };

            let retry_out = step(
                &dag,
                intersect_engine::EngineInput::Runtime(
                    intersect_domain::RuntimeEvent::TutorValidationFailed {
                        reason: failure_reason,
                        attempt: inv.attempt,
                    },
                ),
            )?;
            Ok((retry_out, answered_question))
        }
    }

    /// Hands every `ExtractBeliefs` among `effects` to the belief worker and returns the rest.
    pub(crate) fn dispatch_extractions(&self, effects: Vec<Effect>, question: &str) -> Vec<Effect> {
        let mut rest = Vec::with_capacity(effects.len());
        for effect in effects {
            match effect {
                Effect::ExtractBeliefs {
                    session_id,
                    turn,
                    subskill_id,
                    scratchpad,
                    answer,
                    misconceptions,
                } => self.beliefs.submit(BeliefJob {
                    session_id,
                    turn,
                    subskill_id,
                    question: question.to_owned(),
                    scratchpad,
                    answer,
                    misconceptions,
                }),
                other => rest.push(other),
            }
        }
        rest
    }

    pub(crate) fn pending_captures(&self) -> Result<Vec<CaptureItem>, RuntimeError> {
        Ok(self
            .vault
            .list_captures()?
            .into_iter()
            .filter(|c| c.status == CaptureStatus::Pending)
            .collect())
    }

    pub(crate) async fn flush_beliefs(&self) {
        self.beliefs.flush().await;
    }

    pub(crate) async fn shutdown(&mut self, timeout: Duration) -> bool {
        self.beliefs.shutdown(timeout).await
    }

    pub(crate) async fn shutdown_default(&mut self) -> bool {
        self.shutdown(DRAIN_TIMEOUT).await
    }
}
