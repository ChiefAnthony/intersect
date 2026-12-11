//! State shared by the deep-study and review runtimes: the vault, the index, the shared
//! provider, the belief worker, and the effect handlers that do not depend on a reducer.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use intersect_agents::{
    EmbedderRegistry, GroundingPolicy, LiveSocraticTutor, LlmProvider, TutorPromptParams,
};
use intersect_domain::{
    ActiveWorkspaceView, DifficultyBias, Effect, ExcerptInterrogationArtifact, FlawSpotterArtifact,
    HASH_EMBEDDING_DIMS, MasteryLevel, SandboxRunResult, SessionStage, SkillDag, SourceChunk,
    SourceChunkRef, SourceId, SourceScope, SubskillId, TopicId, TrackPhase, TurnExchange, TurnMode,
    UserSubmission, VaultMutation, hash_embed,
};
use intersect_exec::{EvaluatorRegistry, ExecutionLimits};
use intersect_memory::index::IndexError;
use intersect_memory::{RoleEfforts, RoleModels, SqliteIndex, VaultConfig, VaultStore};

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

/// Pre-embedded vectors for one closed-source retrieval pass: the primary turn query plus
/// per-target vectors for any subskill whose retrieval text differs from the primary query.
#[derive(Default)]
pub(crate) struct RetrievalVectors {
    pub query: Option<Vec<f32>>,
    pub targets: std::collections::BTreeMap<SubskillId, Vec<f32>>,
}

/// The embedder half of a retrieval query, owned so it can be awaited without borrowing `Core`.
pub(crate) struct RetrievalPlan {
    embedder: Option<Arc<dyn intersect_agents::Embedder>>,
}

impl RetrievalPlan {
    /// Embeds the primary query and every distinct target subskill query in one batch call so
    /// focus changes and multi-target turns never search a target with a stale question vector.
    pub(crate) async fn embed_for_grounding(
        mut self,
        dag: &SkillDag,
        targets: &[SubskillId],
        query: &str,
    ) -> RetrievalVectors {
        let Some(embedder) = self.embedder.take() else {
            return RetrievalVectors::default();
        };
        let mut texts: Vec<String> = Vec::with_capacity(1 + targets.len());
        let has_query = !query.trim().is_empty();
        if has_query {
            texts.push(query.to_owned());
        }
        let mut target_slots: Vec<(SubskillId, usize)> = Vec::new();
        for target in targets {
            let text = dag
                .subskills
                .get(target)
                .map(|sub| format!("{} {}", sub.title, sub.notes_markdown))
                .unwrap_or_else(|| target.as_str().to_owned());
            if has_query && text == query {
                target_slots.push((target.clone(), 0));
            } else if !text.trim().is_empty() {
                let idx = texts.len();
                texts.push(text);
                target_slots.push((target.clone(), idx));
            }
        }
        if texts.is_empty() {
            return RetrievalVectors::default();
        }
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let Ok(vectors) = embedder.embed_batch(&refs).await else {
            return RetrievalVectors::default();
        };
        let mut out = RetrievalVectors::default();
        if has_query && let Some(vec) = vectors.first() {
            out.query = Some(vec.clone());
        }
        for (target, idx) in target_slots {
            if let Some(vec) = vectors.get(idx) {
                out.targets.insert(target, vec.clone());
            }
        }
        out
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
    pub next_subskill: Option<SubskillId>,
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
                next_subskill,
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
                next_subskill,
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

/// Merges explicit scopes, topic scopes, and whole-source scopes for every attached source,
/// fills empty revision hashes from `index`, and verifies every scope against `index`.
pub(crate) fn merge_and_pin_source_scopes(
    index: &SqliteIndex,
    dag: &SkillDag,
    topic_id: Option<&TopicId>,
    explicit_ids: &[SourceId],
    explicit_scopes: &[SourceScope],
) -> Result<Vec<SourceScope>, IndexError> {
    let mut scopes: Vec<SourceScope> = Vec::new();
    for scope in explicit_scopes {
        if !scopes.contains(scope) {
            scopes.push(scope.clone());
        }
    }

    let mut source_ids: Vec<SourceId> = explicit_ids.to_vec();
    if let Some(topic_id) = topic_id
        && let Some(topic) = dag.topics.get(topic_id)
    {
        for scope in &topic.source_scopes {
            if !scopes.contains(scope) {
                scopes.push(scope.clone());
            }
        }
        source_ids.extend(topic.sources.iter().cloned());
    }

    let revision = |source_id: &SourceId| -> Result<String, IndexError> {
        match index.source_content_hash(source_id)? {
            Some(hash) if !hash.is_empty() => Ok(hash),
            _ => Err(IndexError::SourceMissing(source_id.clone())),
        }
    };

    for source_id in source_ids {
        if !scopes.iter().any(|scope| scope.source_id == source_id) {
            scopes.push(SourceScope {
                source_content_hash: revision(&source_id)?,
                source_id,
                section_indices: Vec::new(),
                page_start: None,
                page_end: None,
            });
        }
    }

    for scope in &mut scopes {
        if scope.source_content_hash.is_empty() {
            scope.source_content_hash = revision(&scope.source_id)?;
        }
    }

    index.verify_source_scopes(&scopes)?;
    Ok(scopes)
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
    /// Daemon-owned per-role models. When set, [`Self::models`] reads these instead of
    /// `config.models`, so a settings change reaches an open session on its next LLM call.
    live_models: Option<Arc<RwLock<RoleModels>>>,
    live_efforts: Option<Arc<RwLock<RoleEfforts>>>,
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
            config.efforts.extractor.clone(),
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
            live_models: None,
            live_efforts: None,
        }
    }

    pub(crate) fn with_live_models(mut self, models: Arc<RwLock<RoleModels>>) -> Self {
        self.live_models = Some(models);
        self
    }

    pub(crate) fn with_live_efforts(mut self, efforts: Arc<RwLock<RoleEfforts>>) -> Self {
        self.live_efforts = Some(efforts);
        self
    }

    /// The per-role reasoning efforts to use for the next LLM call.
    pub(crate) fn efforts(&self) -> RoleEfforts {
        match &self.live_efforts {
            Some(live) => live
                .read()
                .map(|efforts| efforts.clone())
                .unwrap_or_else(|poisoned| poisoned.into_inner().clone()),
            None => self.config.efforts.clone(),
        }
    }

    /// The per-role models to use for the next LLM call.
    pub(crate) fn models(&self) -> RoleModels {
        match &self.live_models {
            Some(live) => live
                .read()
                .map(|models| models.clone())
                .unwrap_or_else(|poisoned| poisoned.into_inner().clone()),
            None => self.config.models.clone(),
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

    /// Applies the vault mutations among `effects`, then refreshes all touched index rows in
    /// one batched SQLite transaction.
    pub(crate) fn persist(
        &mut self,
        effects: &[Effect],
        target_level: MasteryLevel,
    ) -> Result<(), RuntimeError> {
        let mut touched_topics: Vec<TopicId> = Vec::new();
        let mut touched_subskills: Vec<SubskillId> = Vec::new();
        let mut debriefs: Vec<(intersect_domain::SessionId, String)> = Vec::new();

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
                    if !touched_topics.contains(&curr.topic_id) {
                        touched_topics.push(curr.topic_id.clone());
                    }
                    for s in &curr.subskills {
                        if !touched_subskills.contains(&s.id) {
                            touched_subskills.push(s.id.clone());
                        }
                    }
                }
                // Re-upserting keeps the `fsrs_due` column behind `due_subskills` fresh.
                VaultMutation::ApplyMasteryUpdate { subskill_id, .. }
                | VaultMutation::ApplyFsrsUpdate { subskill_id, .. } => {
                    if !touched_subskills.contains(subskill_id) {
                        touched_subskills.push(subskill_id.clone());
                    }
                }
                VaultMutation::WriteSessionDebrief { session_id, .. } => {
                    let path = self.vault.session_debrief_path(session_id);
                    if let Ok(content) = std::fs::read_to_string(&path) {
                        debriefs.push((session_id.clone(), content));
                    }
                }
                VaultMutation::MarkTopicPlaced { topic_id } => {
                    if !touched_topics.contains(topic_id) {
                        touched_topics.push(topic_id.clone());
                    }
                }
            }
        }

        if !touched_topics.is_empty() || !touched_subskills.is_empty() || !debriefs.is_empty() {
            let mut topics = Vec::with_capacity(touched_topics.len());
            for id in &touched_topics {
                topics.push(self.vault.load_topic(id)?);
            }
            let mut subskills = Vec::with_capacity(touched_subskills.len());
            for id in &touched_subskills {
                subskills.push(self.vault.load_subskill(id)?);
            }
            self.index.upsert_batch(&topics, &subskills, &debriefs)?;
        }
        Ok(())
    }

    /// Resolves the revision-pinned scopes a session should learn inside.
    ///
    /// Explicit scopes and the topic's scopes come first. Every attached source without a scope
    /// gets a whole-source scope stamped from the index. Any unscoped source or empty revision
    /// hash is filled from the index, and the whole set is verified before use.
    pub(crate) fn effective_source_scopes(
        &self,
        dag: &SkillDag,
        topic_id: Option<&TopicId>,
        explicit_ids: &[SourceId],
        explicit_scopes: &[SourceScope],
    ) -> Result<Vec<SourceScope>, RuntimeError> {
        merge_and_pin_source_scopes(&self.index, dag, topic_id, explicit_ids, explicit_scopes)
            .map_err(|error| {
                RuntimeError::GroundingUnavailable(format!(
                    "source scopes are no longer usable: {error}"
                ))
            })
    }

    /// The embedder that turns a retrieval query into a vector. Kept separate from the resolver
    /// so no `&Core` lives across the embedder await: `SqliteIndex` is `Send` but not `Sync`.
    pub(crate) fn retrieval_plan(&self) -> RetrievalPlan {
        match EmbedderRegistry::resolve(&self.config, self.mock, None) {
            Ok(embedder) => RetrievalPlan {
                embedder: Some(embedder),
            },
            Err(_) => RetrievalPlan { embedder: None },
        }
    }

    /// Resolves at least one verified passage for every target subskill, strictly inside
    /// `scopes`, then fills the remaining budget from scoped search on `query`.
    pub(crate) fn resolve_closed_source_passages(
        &self,
        dag: &SkillDag,
        targets: &[SubskillId],
        scopes: &[SourceScope],
        query: &str,
        vectors: &RetrievalVectors,
        budget: usize,
    ) -> Result<Vec<SourceChunk>, RuntimeError> {
        if scopes.is_empty() {
            return Err(RuntimeError::GroundingUnavailable(
                "closed-source grounding requires at least one source scope".into(),
            ));
        }
        self.index.verify_source_scopes(scopes).map_err(|error| {
            RuntimeError::GroundingUnavailable(format!(
                "source scopes are no longer usable: {error}"
            ))
        })?;

        let needs_anchor_keys = targets.iter().any(|target| {
            dag.subskills
                .get(target)
                .is_some_and(|subskill| !subskill.source_anchors.is_empty())
        });
        let allowed_keys: HashSet<(SourceId, u32)> = if needs_anchor_keys {
            self.index.list_scoped_chunk_keys(scopes).map_err(|error| {
                RuntimeError::GroundingUnavailable(format!(
                    "cannot read scoped source chunks: {error}"
                ))
            })?
        } else {
            HashSet::new()
        };

        let max_passages = budget.max(targets.len());
        let mut reserved: Vec<SourceChunk> = Vec::new();
        let mut extras: Vec<SourceChunk> = Vec::new();
        let mut seen: HashSet<(SourceId, u32)> = HashSet::new();

        for target in targets {
            let mut candidates: Vec<SourceChunk> = Vec::new();
            if let Some(subskill) = dag.subskills.get(target) {
                let matching_anchors: Vec<SourceChunkRef> = subskill
                    .source_anchors
                    .iter()
                    .filter(|anchor| {
                        allowed_keys.contains(&(anchor.source_id.clone(), anchor.chunk_index))
                    })
                    .cloned()
                    .collect();
                if !matching_anchors.is_empty() {
                    candidates = self.index.load_verified_chunks(&matching_anchors).map_err(
                        |error| {
                            RuntimeError::GroundingUnavailable(format!(
                                "a verified anchor for subskill `{target}` is unavailable: {error}"
                            ))
                        },
                    )?;
                }
                if candidates.is_empty() {
                    let target_query = format!("{} {}", subskill.title, subskill.notes_markdown);
                    let vec_ref = vectors.targets.get(target).map(Vec::as_slice);
                    candidates = self.scoped_retrieval(scopes, &target_query, vec_ref, 8)?;
                }
            } else {
                let vec_ref = vectors.targets.get(target).map(Vec::as_slice);
                candidates = self.scoped_retrieval(scopes, target.as_str(), vec_ref, 8)?;
            }

            if candidates.is_empty() {
                return Err(RuntimeError::GroundingUnavailable(format!(
                    "no verified source passage covers target subskill `{target}` in the active scopes"
                )));
            }

            let mut target_reserved = false;
            for chunk in candidates {
                let key = (chunk.source_id.clone(), chunk.chunk_index);
                if !seen.insert(key) {
                    continue;
                }
                if target_reserved {
                    extras.push(chunk);
                } else {
                    reserved.push(chunk);
                    target_reserved = true;
                }
            }
        }

        let mut passages = reserved;
        for chunk in extras {
            if passages.len() >= max_passages {
                break;
            }
            passages.push(chunk);
        }

        if passages.len() < max_passages {
            let remaining = max_passages - passages.len();
            let query = if query.trim().is_empty() {
                targets
                    .iter()
                    .map(|target| target.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            } else {
                query.to_owned()
            };
            for chunk in
                self.scoped_retrieval(scopes, &query, vectors.query.as_deref(), remaining)?
            {
                let key = (chunk.source_id.clone(), chunk.chunk_index);
                if seen.insert(key) {
                    passages.push(chunk);
                }
            }
        }

        passages.truncate(max_passages);
        if passages.is_empty() {
            return Err(RuntimeError::GroundingUnavailable(
                "no verified source passages are available inside the active scopes".into(),
            ));
        }
        Ok(passages)
    }

    /// Retrieves curriculum excerpts evenly across the active scopes.
    pub(crate) fn retrieve_scoped_curriculum_chunks(
        &self,
        scopes: &[SourceScope],
        limit: usize,
    ) -> Result<Vec<SourceChunk>, RuntimeError> {
        if scopes.is_empty() {
            return Err(RuntimeError::GroundingUnavailable(
                "closed-source curriculum mapping requires at least one source scope".into(),
            ));
        }
        let chunks = self
            .index
            .list_scoped_chunks(scopes, limit)
            .map_err(|error| {
                RuntimeError::GroundingUnavailable(format!(
                    "cannot read scoped curriculum chunks: {error}"
                ))
            })?;
        if chunks.is_empty() {
            return Err(RuntimeError::GroundingUnavailable(
                "the active source scopes contain no indexed chunks; re-ingest the source".into(),
            ));
        }
        Ok(chunks)
    }

    /// Retrieves curriculum excerpts for a topic. When every scope is a whole source, rank
    /// chunks by relevance to the topic so a notes folder yields the notes that match. Section-
    /// and page-scoped sessions keep even sampling, where the scope itself is the topic.
    pub(crate) fn retrieve_topic_curriculum_chunks(
        &self,
        scopes: &[SourceScope],
        query: &str,
        query_vector: Option<&[f32]>,
        limit: usize,
    ) -> Result<Vec<SourceChunk>, RuntimeError> {
        let whole_source = !scopes.is_empty()
            && scopes.iter().all(|scope| {
                scope.section_indices.is_empty()
                    && scope.page_start.is_none()
                    && scope.page_end.is_none()
            });
        let chunks = if whole_source {
            self.scoped_retrieval(scopes, query, query_vector, limit)?
        } else {
            self.retrieve_scoped_curriculum_chunks(scopes, limit)?
        };
        if chunks.is_empty() {
            return Err(RuntimeError::GroundingUnavailable(
                "the active source scopes contain no indexed chunks; re-ingest the source".into(),
            ));
        }
        Ok(chunks)
    }

    /// Scoped vector -> FTS -> deterministic list fallback. Never escapes the scopes.
    fn scoped_retrieval(
        &self,
        scopes: &[SourceScope],
        query: &str,
        query_vector: Option<&[f32]>,
        limit: usize,
    ) -> Result<Vec<SourceChunk>, RuntimeError> {
        if limit == 0 || scopes.is_empty() {
            return Ok(Vec::new());
        }
        let model = self.index.embedding_model().ok().flatten();
        let dims = self
            .index
            .embedding_dims()
            .ok()
            .flatten()
            .unwrap_or(HASH_EMBEDDING_DIMS);
        let use_hash = model.as_deref() == Some("hash-v1") || (model.is_none() && self.mock);
        let query_vector = match query_vector {
            Some(vector) if !vector.is_empty() => Some(vector.to_vec()),
            Some(_) => None,
            None if use_hash => Some(hash_embed(query, dims)),
            None => None,
        };

        let mut hits = match &query_vector {
            Some(vector) => self
                .index
                .search_source_chunks_vec_scoped(scopes, vector, limit)
                .unwrap_or_default(),
            None => Vec::new(),
        };
        if hits.is_empty() {
            hits = self
                .index
                .search_source_chunks_fts_scoped(scopes, query, limit)
                .unwrap_or_default();
        }
        if hits.is_empty() {
            hits = self
                .index
                .list_scoped_chunks(scopes, limit)
                .map_err(|error| {
                    RuntimeError::GroundingUnavailable(format!(
                        "cannot read scoped source chunks: {error}"
                    ))
                })?;
        }
        Ok(hits)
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
        dag: &'a intersect_domain::SkillDag,
        inv: &'a TutorInvocation,
        window: &'a VecDeque<TurnExchange>,
        submission: Option<&'a UserSubmission>,
        flaw_key: Option<&'a FlawSpotterArtifact>,
        sandbox_result: Option<&'a SandboxRunResult>,
        excerpt_context: Option<&'a ExcerptInterrogationArtifact>,
        active_question: Option<&'a str>,
        grounding: GroundingPolicy<'a>,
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
        let model = self.models().tutor;
        let effort = self.efforts().tutor;
        let vault = self.vault.clone();
        let answered_question = active_question.unwrap_or_default().to_owned();

        async move {
            let beliefs = vault.load_beliefs_arc().unwrap_or_default();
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
            let study_language = dag
                .topics
                .get(&inv.topic_id)
                .map(|topic| topic.study_language)
                .unwrap_or_default();
            let generated = LiveSocraticTutor::new(provider.as_ref(), &model)
                .with_effort(&effort)
                .with_study_language(study_language)
                .next_turn(
                    dag,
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
                        current_question: active_question,
                        next_subskill: inv.next_subskill.as_ref(),
                        grounding,
                    },
                )
                .await;

            let failure_reason = match generated {
                Ok(output) => match step(
                    dag,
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
                dag,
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

#[cfg(test)]
mod grounding_tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::sync::Arc;

    use chrono::Utc;
    use intersect_agents::MockLlmProvider;
    use intersect_domain::{
        FsrsState, MasteryLevel, SkillDag, SourceChunkRef, SourceId, SourceKind, SourceRecord,
        SourceScope, Subskill, SubskillId,
    };
    use intersect_memory::{VaultConfig, VaultStore, chunk_source_path};

    use super::Core;

    #[tokio::test]
    async fn multi_target_resolution_reserves_one_passage_per_subskill() {
        let dir = tempfile::tempdir().unwrap();
        let vault = VaultStore::open(dir.path()).unwrap();
        let mut config = VaultConfig::default();
        config.embeddings.provider = "hash".into();
        config.embeddings.model = "hash".into();
        config.embeddings.dimensions = intersect_domain::HASH_EMBEDDING_DIMS;
        vault.save_config(&config).unwrap();

        let path = dir.path().join("book.md");
        fs::write(
            &path,
            "# Alpha\n\nAlpha body about quorums.\n\n# Beta\n\nBeta body about replication.\n\n# Gamma\n\nGamma body about safety.\n",
        )
        .unwrap();
        let canonical = fs::canonicalize(&path).unwrap();
        let source_id = SourceId::new("multi-source").unwrap();
        let chunked = chunk_source_path(&source_id, &canonical).unwrap();
        vault
            .save_source(&SourceRecord {
                id: source_id.clone(),
                title: chunked.title.clone(),
                kind: SourceKind::Markdown,
                origin_path: canonical.to_string_lossy().into_owned(),
                content_hash: chunked.content_hash.clone(),
                ingested_at: Utc::now(),
                chunk_count: chunked.chunks.len(),
                topics: Vec::new(),
                summary_markdown: chunked.outline_markdown.clone(),
                detected_language: Default::default(),
            })
            .unwrap();

        let core = Core::open(vault, Arc::new(MockLlmProvider::new()), config).unwrap();
        let scopes = vec![SourceScope {
            source_id: source_id.clone(),
            source_content_hash: chunked.content_hash.clone(),
            section_indices: Vec::new(),
            page_start: None,
            page_end: None,
        }];

        let mut dag = SkillDag::new();
        let mut targets = Vec::new();
        for (index, chunk) in chunked.chunks.iter().enumerate() {
            let id = SubskillId::new(format!("target-{index}")).unwrap();
            dag.subskills.insert(
                id.clone(),
                Subskill {
                    id: id.clone(),
                    title: chunk
                        .heading
                        .clone()
                        .unwrap_or_else(|| format!("Target {index}")),
                    topics: Vec::new(),
                    mastery_level: MasteryLevel::UNSEEN,
                    target_level: MasteryLevel::INDEPENDENT,
                    prerequisites: Vec::new(),
                    prerequisite_weights: BTreeMap::new(),
                    fsrs: FsrsState::default(),
                    evidence_at_current_level: Vec::new(),
                    last_applied_events: BTreeMap::new(),
                    notes_markdown: String::new(),
                    source_anchors: vec![SourceChunkRef {
                        source_id: source_id.clone(),
                        chunk_index: chunk.chunk_index,
                        citation: chunk.citation.clone(),
                        content_hash: chunk.content_hash.clone(),
                    }],
                },
            );
            targets.push(id);
        }

        let passages = core
            .resolve_closed_source_passages(
                &dag,
                &targets,
                &scopes,
                "synthesis query",
                &super::RetrievalVectors::default(),
                3,
            )
            .unwrap();
        assert_eq!(passages.len(), 3);
        let mut indices: Vec<u32> = passages.iter().map(|chunk| chunk.chunk_index).collect();
        indices.sort_unstable();
        assert_eq!(indices, vec![0, 1, 2]);
    }
}
