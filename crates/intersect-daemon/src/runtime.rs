use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use intersect_agents::{AgentError, CurriculumArchitect, ExerciseAuthor, GroundingPolicy};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, CaptureStatus, Command, DifficultyBias,
    DomainError, Effect, EventEnvelope, FlawSpotterArtifact, MappedCurriculum, MasteryLevel,
    ProposedSubskill, RuntimeEvent, SandboxExerciseArtifact, SandboxRunResult, SchedulerConfig,
    SessionId, SkillDag, SourceId, SourceKind, SourceScope, StudyLanguage, SubskillId, TopicId,
    TrackPhase, UserSubmission, validate_excerpt_artifact_structure, validate_flaw_artifact,
    validate_sandbox_artifact,
};
use intersect_engine::{
    EngineError, EngineInput, MAX_VALIDATION_RETRIES, ReduceOutput, SessionState, reduce,
    tutor_effect, validate_single_question_with_language,
};
use intersect_memory::{VaultError, VaultStore};
use thiserror::Error;
use uuid::Uuid;

use crate::core::{Core, IntoSharedProvider, TutorInvocation, ViewObserver};

/// Hard stop for one effect cascade, so a reducer bug cannot spin forever.
const MAX_EFFECT_STEPS: usize = 32;

/// Language of the topic that owns `subskill_id`. Falls back to English when the DAG does not
/// link the subskill to a topic yet.
fn study_language_for_subskill(dag: &SkillDag, subskill_id: &SubskillId) -> StudyLanguage {
    dag.subskills
        .get(subskill_id)
        .and_then(|sub| sub.topics.first())
        .and_then(|topic_id| dag.topics.get(topic_id))
        .map(|topic| topic.study_language)
        .unwrap_or_default()
}

/// The skill map a track already has, when it can be diagnosed as it stands. A track the
/// learner started over keeps its skills, so the next start needs no architect call; one whose
/// skill count is outside the architect's own 4 to 10 bound is mapped afresh.
fn existing_curriculum(dag: &SkillDag, topic_id: &TopicId) -> Option<MappedCurriculum> {
    let topic = dag.topics.get(topic_id)?;
    let skills = dag.topic_subskills(topic_id);
    if !(4..=10).contains(&skills.len()) {
        return None;
    }
    Some(MappedCurriculum {
        topic_id: topic_id.clone(),
        title: topic.title.clone(),
        subskills: skills
            .iter()
            .map(|skill| ProposedSubskill {
                id: skill.id.clone(),
                title: skill.title.clone(),
                prerequisites: skill.prerequisites.clone(),
                prerequisite_weights: skill.prerequisite_weights.clone(),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: skill.source_anchors.clone(),
            })
            .collect(),
        overview_markdown: topic.overview_markdown.clone(),
        sources: topic.sources.clone(),
        source_scopes: topic.source_scopes.clone(),
        parent_topic: topic.parent_topic.clone(),
    })
}

/// Everything the daemon must hand the engine to start a study track.
pub(crate) struct StartTrackInput {
    pub topic_prompt: String,
    pub topic_id: Option<TopicId>,
    pub target_level: Option<MasteryLevel>,
    pub ambiguous_intent: bool,
    pub allow_code_exercises: bool,
    pub source_ids: Vec<SourceId>,
    pub source_scopes: Vec<SourceScope>,
    pub parent_topic: Option<TopicId>,
}

#[derive(Debug, Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error(transparent)]
    Index(#[from] intersect_memory::index::IndexError),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error("closed-source grounding unavailable: {0}")]
    GroundingUnavailable(String),
    #[error("no active sessions found in vault")]
    NoSessionsFound,
    #[error("effect loop exceeded maximum steps")]
    EffectLoopLimit,
}

/// Code exercises are allowed unless every attached source is a prose book. An unsourced
/// session keeps them: the engine invents its own code scenarios.
pub(crate) fn derive_allow_code_exercises(
    vault: &VaultStore,
    source_ids: &[SourceId],
) -> Result<bool, RuntimeError> {
    for id in source_ids {
        if !matches!(
            vault.load_source(id)?.kind,
            SourceKind::Pdf | SourceKind::Markdown
        ) {
            return Ok(true);
        }
    }
    Ok(source_ids.is_empty())
}

pub struct SessionRuntime {
    core: Core,
    lock: intersect_memory::SessionLock,
    state: SessionState,
    view_observer: Option<ViewObserver>,
}

impl SessionRuntime {
    pub async fn start_track_with_model(
        vault: VaultStore,
        provider: impl IntoSharedProvider,
        topic_prompt: String,
        target_level: Option<MasteryLevel>,
        ambiguous_intent: bool,
        model_override: Option<String>,
    ) -> Result<Self, RuntimeError> {
        let mut config = vault.load_config()?;
        if let Some(model) = model_override {
            Core::override_models(&mut config, &model);
        }
        let core = Core::open(vault, provider.into_shared(), config)?;
        let allow_code_exercises = TopicId::from_title(&topic_prompt)
            .ok()
            .and_then(|id| {
                core.vault
                    .load_dag()
                    .ok()
                    .and_then(|dag| dag.topics.get(&id).cloned())
            })
            .filter(|topic| !topic.sources.is_empty())
            .and_then(|topic| derive_allow_code_exercises(&core.vault, &topic.sources).ok())
            .unwrap_or(true);
        let (mut rt, effects) = Self::start_track_pending(
            core,
            StartTrackInput {
                topic_prompt,
                topic_id: None,
                target_level,
                ambiguous_intent,
                allow_code_exercises,
                source_ids: Vec::new(),
                source_scopes: Vec::new(),
                parent_topic: None,
            },
        )?;
        rt.drain_effects(effects).await?;
        Ok(rt)
    }

    /// Accepts a new study session without running its effect cascade. The caller owns the
    /// returned effects, so a daemon actor can return early and drain them in its task.
    pub(crate) fn start_track_pending(
        core: Core,
        input: StartTrackInput,
    ) -> Result<(Self, Vec<Effect>), RuntimeError> {
        let StartTrackInput {
            topic_prompt,
            topic_id,
            target_level,
            ambiguous_intent,
            allow_code_exercises,
            source_ids,
            source_scopes,
            parent_topic,
        } = input;
        let session_id = SessionId::new(format!(
            "sess-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ))?;
        let lock = core.vault.acquire_session_lock(&session_id)?;
        let target = target_level.unwrap_or(core.config.default_target_level);
        let dag = core.vault.load_dag()?;
        let scheduler = SchedulerConfig {
            desired_retention: core.config.desired_retention,
            ..Default::default()
        };

        let out = reduce(
            None,
            &dag,
            EngineInput::Command(Command::StartTrack {
                session_id: session_id.clone(),
                topic_prompt,
                target_level: target,
                reveal_threshold: core.config.reveal_threshold,
                ambiguous_intent,
                allow_code_exercises,
                scheduler,
                source_ids,
                topic_id,
                source_scopes,
                parent_topic,
            }),
            Utc::now(),
        )?;

        core.vault.append_events(&lock, &out.events)?;
        let mut rt = Self {
            core,
            lock,
            state: out.state,
            view_observer: None,
        };
        rt.core.index.upsert_events(&session_id, &out.events)?;
        Ok((rt, out.effects))
    }

    pub async fn start_track(
        vault: VaultStore,
        provider: impl IntoSharedProvider,
        topic_prompt: String,
        target_level: Option<MasteryLevel>,
        ambiguous_intent: bool,
    ) -> Result<Self, RuntimeError> {
        Self::start_track_with_model(
            vault,
            provider,
            topic_prompt,
            target_level,
            ambiguous_intent,
            None,
        )
        .await
    }

    pub async fn resume_session_with_model(
        vault: VaultStore,
        provider: impl IntoSharedProvider,
        session_id: SessionId,
        model_override: Option<String>,
    ) -> Result<Self, RuntimeError> {
        let mut config = vault.load_config()?;
        if let Some(model) = model_override {
            Core::override_models(&mut config, &model);
        }
        let core = Core::open(vault, provider.into_shared(), config)?;
        let mut rt = Self::resume_pending(core, session_id)?;
        rt.recover().await?;
        Ok(rt)
    }

    /// Replays an existing study log without running resume recovery. The caller owns the
    /// returned runtime and can run [`Self::recover`] in its own task.
    pub(crate) fn resume_pending(core: Core, session_id: SessionId) -> Result<Self, RuntimeError> {
        let lock = core.vault.acquire_session_lock(&session_id)?;
        let events = core.vault.load_session_events(&session_id)?;
        let state = SessionState::replay(&events)?;
        Ok(Self {
            core,
            lock,
            state,
            view_observer: None,
        })
    }

    /// Auto-resumes a paused session and reruns any step an earlier crash left owed.
    pub(crate) async fn recover(&mut self) -> Result<(), RuntimeError> {
        if self.state.paused {
            self.dispatch(Command::ResumeSession).await?;
        }
        self.retry_pending().await
    }

    /// Sets the view observer notified after every committed reduce step.
    pub(crate) fn set_view_observer(&mut self, observer: ViewObserver) {
        self.view_observer = Some(observer);
    }

    pub async fn resume_session(
        vault: VaultStore,
        provider: impl IntoSharedProvider,
        session_id: SessionId,
    ) -> Result<Self, RuntimeError> {
        Self::resume_session_with_model(vault, provider, session_id, None).await
    }

    /// Re-derives and runs any step owed by the session (curriculum, tutor turn or final exam)
    /// that an earlier crash or failed agent call left unfinished. A no-op when nothing is owed.
    /// Used on resume and by a learner whose retries ran out mid-session.
    pub async fn retry_pending(&mut self) -> Result<(), RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let recovery = self.pending_recovery_effects(&dag);
        if !recovery.is_empty() {
            self.drain_effects(recovery).await?;
        }
        Ok(())
    }

    pub fn find_latest_session(
        vault: &VaultStore,
        topic_filter: Option<&TopicId>,
    ) -> Result<SessionId, RuntimeError> {
        let ids = vault.list_session_ids()?;
        let mut candidates: Vec<(chrono::DateTime<Utc>, SessionId)> = Vec::new();
        for sid in ids {
            let events = vault.load_session_events(&sid)?;
            // Standalone review logs fail replay here and are skipped.
            if let Ok(state) = SessionState::replay(&events) {
                if state.phase == TrackPhase::Completed {
                    continue;
                }
                if let Some(filter) = topic_filter
                    && &state.topic_id != filter
                {
                    continue;
                }
                let ts = events.last().map(|e| e.at).unwrap_or_else(Utc::now);
                candidates.push((ts, sid));
            }
        }
        candidates.sort_by_key(|(ts, _)| *ts);
        candidates
            .pop()
            .map(|(_, id)| id)
            .ok_or(RuntimeError::NoSessionsFound)
    }

    pub fn set_model_override(&mut self, model: String) {
        self.core.set_model_override(model);
    }

    pub fn session_id(&self) -> &SessionId {
        &self.state.session_id
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn active_view(&self) -> &ActiveWorkspaceView {
        &self.state.active_view
    }

    pub fn vault(&self) -> &VaultStore {
        &self.core.vault
    }

    /// Captures still waiting to be mapped, for the block debrief.
    pub fn pending_captures(&self) -> Result<Vec<CaptureItem>, RuntimeError> {
        self.core.pending_captures()
    }

    /// Marks a capture `Mapped` to this session's topic and refreshes its index row.
    pub fn mark_capture_mapped(&mut self, id: &CaptureId) -> Result<(), RuntimeError> {
        let mut capture = self.core.vault.load_capture(id)?;
        capture.status = CaptureStatus::Mapped {
            topic_id: self.state.topic_id.clone(),
        };
        self.core.vault.save_capture(&capture)?;
        self.core.index.upsert_capture(&capture)?;
        Ok(())
    }

    /// Waits until every belief extraction queued so far has been written. Tests call this
    /// before reading `beliefs/`; the CLI never needs it mid-session.
    pub async fn flush_beliefs(&self) {
        self.core.flush_beliefs().await;
    }

    /// Normal-exit drain: waits up to `timeout` for queued belief extractions (decision 8).
    /// Returns false when the wait timed out and queued jobs were dropped.
    pub async fn shutdown_with_timeout(&mut self, timeout: Duration) -> bool {
        self.core.shutdown(timeout).await
    }

    /// [`Self::shutdown_with_timeout`] with the 10 s default.
    pub async fn shutdown(&mut self) -> bool {
        self.core.shutdown_default().await
    }

    fn pending_recovery_effects(&self, dag: &SkillDag) -> Vec<Effect> {
        if self.state.paused || self.state.phase == TrackPhase::Completed {
            return Vec::new();
        }
        if self.state.awaiting_sandbox_check {
            if let (
                Some(artifact),
                Some(UserSubmission::SandboxExercise {
                    submitted_artifact,
                    submit_final,
                    ..
                }),
            ) = (
                self.state.pending_sandbox_exercise.clone(),
                self.state.pending_submission.as_ref(),
            ) {
                return vec![Effect::RunSandboxCheck {
                    artifact,
                    submitted_artifact: submitted_artifact.clone(),
                    submit_final: *submit_final,
                }];
            }
            return Vec::new();
        }
        let owes_tutor = self.state.awaiting_tutor_turn || self.state.pending_submission.is_some();
        match self.state.phase {
            TrackPhase::CurriculumMapping => vec![Effect::GenerateCurriculum {
                topic_id: self.state.topic_id.clone(),
                topic_prompt: self.state.topic_title.clone(),
                target_level: self.state.target_level,
                source_ids: self.state.source_ids.clone(),
                source_scopes: self.state.source_scopes.clone(),
                parent_topic: self.state.parent_topic.clone(),
            }],
            TrackPhase::Diagnostic | TrackPhase::FinalAssessment if owes_tutor => {
                vec![tutor_effect(&self.state, None, 0)]
            }
            TrackPhase::DeepStudySession => {
                if dag.all_topic_subskills_mastered(&self.state.topic_id) {
                    vec![Effect::GenerateFinalExam {
                        topic_id: self.state.topic_id.clone(),
                        subskills: self.state.topic_subskills.clone(),
                    }]
                } else if owes_tutor {
                    // Stage, surprise target, synthesis item and repair frames all come from
                    // state, so a resumed block asks exactly what the live reducer asked.
                    vec![tutor_effect(&self.state, None, 0)]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    pub async fn dispatch(&mut self, cmd: Command) -> Result<ActiveWorkspaceView, RuntimeError> {
        let effects = self.dispatch_pending(cmd)?;
        self.drain_effects(effects).await?;
        Ok(self.state.active_view.clone())
    }

    /// Reduces and commits `cmd`, returning the effects still to run. A daemon actor replies
    /// to the client after this acceptance step and drains the returned effects in its task.
    pub(crate) fn dispatch_pending(&mut self, cmd: Command) -> Result<Vec<Effect>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let out = reduce(
            Some(&self.state),
            &dag,
            EngineInput::Command(cmd),
            Utc::now(),
        )?;
        self.commit_step(out.state, &out.events, &out.effects)?;
        Ok(out.effects)
    }

    /// Opens an external semantic surface (e.g. from MCP `open_surface`) on this study session.
    pub(crate) fn open_surface_pending(
        &mut self,
        surface: intersect_domain::SemanticSurface,
        sandbox_artifact: Option<SandboxExerciseArtifact>,
        flaw_artifact: Option<FlawSpotterArtifact>,
    ) -> Result<Vec<Effect>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let out = reduce(
            Some(&self.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::ExternalSurfaceRequested {
                surface: Box::new(surface),
                sandbox_artifact: sandbox_artifact.map(Box::new),
                flaw_artifact: flaw_artifact.map(Box::new),
            }),
            Utc::now(),
        )?;
        self.commit_step(out.state, &out.events, &out.effects)?;
        Ok(out.effects)
    }

    fn commit_step(
        &mut self,
        next_state: SessionState,
        events: &[EventEnvelope],
        effects: &[Effect],
    ) -> Result<(), RuntimeError> {
        self.state = next_state;
        self.core.commit_events(
            &self.lock,
            &self.state.session_id,
            events,
            effects,
            self.state.target_level,
        )?;
        self.notify_view();
        Ok(())
    }

    fn notify_view(&self) {
        if let Some(observer) = &self.view_observer {
            observer(&self.state.active_view, self.state.last_seq.as_u64());
        }
    }

    /// Commits a reducer output and returns the effects still to run. Belief extractions are
    /// handed to the worker here, with the question the learner answered.
    fn commit_output(
        &mut self,
        out: ReduceOutput,
        answered_question: &str,
    ) -> Result<Vec<Effect>, RuntimeError> {
        self.commit_step(out.state, &out.events, &out.effects)?;
        Ok(self
            .core
            .dispatch_extractions(out.effects, answered_question))
    }

    pub(crate) async fn drain_effects(&mut self, initial: Vec<Effect>) -> Result<(), RuntimeError> {
        let mut queue: VecDeque<Effect> = initial.into();
        let mut steps = 0usize;

        while let Some(effect) = queue.pop_front() {
            steps += 1;
            if steps > MAX_EFFECT_STEPS {
                return Err(RuntimeError::EffectLoopLimit);
            }

            match effect {
                // Surface updates are already in the committed state; vault mutations were
                // applied by `commit_step`.
                Effect::UpdateUiSurface { .. } | Effect::PersistVaultMutation { .. } => {}
                Effect::ExtractBeliefs { .. } => {
                    // Normally intercepted at commit time. This arm covers an extraction that
                    // reaches the queue some other way.
                    let question = self.state.active_question.clone().unwrap_or_default();
                    let rest = self.core.dispatch_extractions(vec![effect], &question);
                    queue.extend(rest);
                }
                Effect::GenerateCurriculum {
                    topic_id,
                    topic_prompt,
                    target_level,
                    source_ids,
                    source_scopes,
                    parent_topic,
                } => {
                    let dag = self.core.vault.load_dag()?;
                    if self.core.vault.skill_map_kept(&topic_id)
                        && let Some(curriculum) = existing_curriculum(&dag, &topic_id)
                    {
                        self.core.vault.clear_skill_map_kept(&topic_id)?;
                        let out = reduce(
                            Some(&self.state),
                            &dag,
                            EngineInput::Runtime(RuntimeEvent::CurriculumMapped { curriculum }),
                            Utc::now(),
                        )?;
                        let rest = self.commit_output(out, "")?;
                        queue.extend(rest);
                        continue;
                    }
                    let scopes = self.core.effective_source_scopes(
                        &dag,
                        Some(&topic_id),
                        &source_ids,
                        &source_scopes,
                    )?;
                    let mut linked_sources = source_ids.clone();
                    for scope in &scopes {
                        if !linked_sources.contains(&scope.source_id) {
                            linked_sources.push(scope.source_id.clone());
                        }
                    }
                    let study_language = self
                        .core
                        .config
                        .study_language
                        .or_else(|| dag.topics.get(&topic_id).map(|topic| topic.study_language))
                        .or_else(|| {
                            linked_sources.iter().find_map(|source_id| {
                                self.core
                                    .vault
                                    .load_source(source_id)
                                    .ok()
                                    .map(|source| source.detected_language)
                            })
                        })
                        .unwrap_or_default();
                    let architect_model = self.core.models().architect;
                    let architect_effort = self.core.efforts().architect;
                    let architect =
                        CurriculumArchitect::new(self.core.provider.as_ref(), &architect_model)
                            .with_effort(&architect_effort)
                            .with_study_language(study_language);
                    let state = &self.state;
                    let architect = &architect;
                    let dag = &dag;
                    let topic_id_ref = &topic_id;
                    let topic_prompt_ref = &topic_prompt;
                    let out = if scopes.is_empty() {
                        retry_bounded(|feedback| async move {
                            let curriculum = architect
                                .map_curriculum(
                                    topic_id_ref,
                                    topic_prompt_ref,
                                    target_level,
                                    feedback.as_deref(),
                                )
                                .await?;
                            Ok(reduce(
                                Some(state),
                                dag,
                                EngineInput::Runtime(RuntimeEvent::CurriculumMapped { curriculum }),
                                Utc::now(),
                            )?)
                        })
                        .await?
                    } else {
                        let query_vector = self
                            .core
                            .retrieval_plan()
                            .embed_for_grounding(dag, &[], &topic_prompt)
                            .await
                            .query;
                        let chunks = self.core.retrieve_topic_curriculum_chunks(
                            &scopes,
                            &topic_prompt,
                            query_vector.as_deref(),
                            16,
                        )?;
                        let scopes = &scopes;
                        let chunks = &chunks;
                        let linked_sources = &linked_sources;
                        let parent_topic = &parent_topic;
                        retry_bounded(|feedback| async move {
                            let mut curriculum = architect
                                .map_curriculum_with_sources(
                                    topic_id_ref,
                                    topic_prompt_ref,
                                    target_level,
                                    chunks,
                                    feedback.as_deref(),
                                )
                                .await?;
                            curriculum.sources = linked_sources.clone();
                            curriculum.source_scopes = scopes.clone();
                            curriculum.parent_topic = parent_topic.clone();
                            Ok(reduce(
                                Some(state),
                                dag,
                                EngineInput::Runtime(RuntimeEvent::CurriculumMapped { curriculum }),
                                Utc::now(),
                            )?)
                        })
                        .await?
                    };
                    let rest = self.commit_output(out, "")?;
                    if let Ok(mut topic) = self.core.vault.load_topic(&topic_id) {
                        topic.study_language = study_language;
                        self.core.vault.save_topic(&topic)?;
                        self.core.index.upsert_topic(&topic)?;
                    }
                    for source_id in &linked_sources {
                        self.core.vault.link_source_topic(source_id, &topic_id)?;
                        let record = self.core.vault.load_source(source_id)?;
                        self.core.index.upsert_source_record(&record)?;
                    }
                    queue.extend(rest);
                }
                Effect::GenerateFinalExam {
                    topic_id,
                    subskills,
                } => {
                    let dag = self.core.vault.load_dag()?;
                    let scopes = self.core.effective_source_scopes(
                        &dag,
                        Some(&topic_id),
                        &self.state.source_ids,
                        &self.state.source_scopes,
                    )?;
                    let query = format!("{} {}", self.state.topic_title, topic_id);
                    let study_language = self
                        .core
                        .config
                        .study_language
                        .or_else(|| dag.topics.get(&topic_id).map(|topic| topic.study_language))
                        .or_else(|| {
                            self.state.source_ids.iter().find_map(|source_id| {
                                self.core
                                    .vault
                                    .load_source(source_id)
                                    .ok()
                                    .map(|source| source.detected_language)
                            })
                        })
                        .unwrap_or_default();
                    let architect_model = self.core.models().architect;
                    let architect_effort = self.core.efforts().architect;
                    let architect =
                        CurriculumArchitect::new(self.core.provider.as_ref(), &architect_model)
                            .with_effort(&architect_effort)
                            .with_study_language(study_language);
                    let state = &self.state;
                    let architect = &architect;
                    let dag = &dag;
                    let out = if scopes.is_empty() {
                        let topic_id = &topic_id;
                        let subskills = &subskills;
                        retry_bounded(|_feedback| async move {
                            let plan = architect.generate_final_exam(topic_id, subskills).await?;
                            Ok(reduce(
                                Some(state),
                                dag,
                                EngineInput::Runtime(RuntimeEvent::FinalExamGenerated { plan }),
                                Utc::now(),
                            )?)
                        })
                        .await?
                    } else {
                        let budget = (subskills.len() * 2).max(12);
                        let vectors = self
                            .core
                            .retrieval_plan()
                            .embed_for_grounding(dag, &subskills, &query)
                            .await;
                        let passages = self.core.resolve_closed_source_passages(
                            dag, &subskills, &scopes, &query, &vectors, budget,
                        )?;
                        let grounding = GroundingPolicy::ClosedSource {
                            passages: &passages,
                        };
                        let topic_id = &topic_id;
                        let subskills = &subskills;
                        retry_bounded(|_feedback| async move {
                            let plan = architect
                                .generate_final_exam_with_grounding(topic_id, subskills, grounding)
                                .await?;
                            Ok(reduce(
                                Some(state),
                                dag,
                                EngineInput::Runtime(RuntimeEvent::FinalExamGenerated { plan }),
                                Utc::now(),
                            )?)
                        })
                        .await?
                    };
                    let rest = self.commit_output(out, "")?;
                    queue.extend(rest);
                }
                Effect::AuthorArtifact {
                    subskill_id,
                    difficulty,
                } => {
                    // The committed view says "Preparing an exercise...". If authoring fails, a
                    // fresh tutor opener replaces it so the session never stalls on a transition.
                    if let Some(rest) = self.author_artifact(&subskill_id, difficulty).await? {
                        queue.extend(rest);
                    } else {
                        queue.push_back(tutor_effect(&self.state, None, 0));
                    }
                }
                Effect::AuthorSandboxExercise {
                    subskill_id,
                    difficulty,
                } => {
                    if let Some(rest) = self
                        .author_sandbox_exercise(&subskill_id, difficulty)
                        .await?
                    {
                        queue.extend(rest);
                    } else {
                        queue.push_back(tutor_effect(&self.state, None, 0));
                    }
                }
                Effect::AuthorExcerptInterrogation {
                    subskill_id,
                    source_ids,
                    source_scopes,
                    difficulty,
                } => {
                    if let Some(rest) = self
                        .author_excerpt_interrogation(
                            &subskill_id,
                            &source_ids,
                            &source_scopes,
                            difficulty,
                        )
                        .await?
                    {
                        queue.extend(rest);
                    } else {
                        queue.push_back(tutor_effect(&self.state, None, 0));
                    }
                }
                Effect::RunSandboxCheck {
                    artifact,
                    submitted_artifact,
                    submit_final,
                } => {
                    let rest = self
                        .run_sandbox_check(artifact, submitted_artifact, submit_final)
                        .await?;
                    queue.extend(rest);
                }
                invoke @ Effect::InvokeTutorAgent { .. } => {
                    let Ok(inv) = TutorInvocation::from_effect(invoke) else {
                        continue;
                    };
                    let rest = self.invoke_tutor(inv).await?;
                    queue.extend(rest);
                }
            }
        }

        Ok(())
    }

    /// Runs one tutor turn and commits it. A reply that is not parseable JSON is retried
    /// exactly like one that fails structural validation; both go through `TutorValidationFailed`.
    async fn invoke_tutor(&mut self, inv: TutorInvocation) -> Result<Vec<Effect>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let state = &self.state;
        let scopes = self.core.effective_source_scopes(
            &dag,
            Some(&state.topic_id),
            &state.source_ids,
            &state.source_scopes,
        )?;
        let targets = Self::tutor_targets(&inv, state);
        // Retrieval must describe the turn's target. Only a grading turn may use the question the
        // learner is answering; an opener or focus change must never inherit the old question.
        let target_query = || {
            targets
                .iter()
                .filter_map(|target| dag.subskills.get(target))
                .map(|subskill| format!("{} {}", subskill.title, subskill.notes_markdown))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let query = if state.pending_submission.is_some() {
            let answering = state.active_question.clone().unwrap_or_default();
            if answering.trim().is_empty() {
                target_query()
            } else {
                answering
            }
        } else {
            target_query()
        };
        let passages = if scopes.is_empty() {
            None
        } else {
            let budget = targets.len().max(5);
            let vectors = self
                .core
                .retrieval_plan()
                .embed_for_grounding(&dag, &targets, &query)
                .await;
            Some(self.core.resolve_closed_source_passages(
                &dag, &targets, &scopes, &query, &vectors, budget,
            )?)
        };
        let grounding = match &passages {
            Some(passages) => GroundingPolicy::ClosedSource { passages },
            None => GroundingPolicy::Unsourced,
        };
        let (out, answered_question) = self
            .core
            .run_tutor_step(
                &inv,
                &state.exchange_window,
                state.pending_submission.as_ref(),
                state.pending_flaw_key.as_ref(),
                state.pending_sandbox_result.as_ref(),
                state.pending_excerpt.as_ref(),
                state.active_question.as_deref(),
                grounding,
                |dag, input| reduce(Some(state), dag, input, Utc::now()),
            )
            .await?;
        let rest = self.commit_output(out, &answered_question)?;
        Ok(rest)
    }

    /// The full target set for one tutor turn: the lead skill, any next diagnostic target, every
    /// synthesis target, and the active final-exam item's targets, deduplicated in first-seen order.
    fn tutor_targets(inv: &TutorInvocation, state: &SessionState) -> Vec<SubskillId> {
        let mut targets: Vec<SubskillId> = Vec::new();
        if let Some(subskill_id) = &inv.subskill_id
            && !targets.contains(subskill_id)
        {
            targets.push(subskill_id.clone());
        }
        if let Some(next_subskill) = &inv.next_subskill
            && !targets.contains(next_subskill)
        {
            targets.push(next_subskill.clone());
        }
        for target in &inv.synthesis_targets {
            if !targets.contains(target) {
                targets.push(target.clone());
            }
        }
        if inv.phase == TrackPhase::FinalAssessment
            && let Some(item) = state.final_exam_items.get(state.final_exam_index)
        {
            for target in &item.target_subskills {
                if !targets.contains(target) {
                    targets.push(target.clone());
                }
            }
        }
        targets
    }

    /// Authors and presents a FlawSpotter artifact. Returns the effects of the commit, or
    /// `None` when authoring failed (logged, not fatal).
    async fn author_artifact(
        &mut self,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
    ) -> Result<Option<Vec<Effect>>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let scopes = self.core.effective_source_scopes(
            &dag,
            Some(&self.state.topic_id),
            &self.state.source_ids,
            &self.state.source_scopes,
        )?;
        let passages = if scopes.is_empty() {
            None
        } else {
            let query = dag
                .subskills
                .get(subskill_id)
                .map(|sub| format!("{} {}", sub.title, sub.notes_markdown))
                .unwrap_or_else(|| subskill_id.to_string());
            let vectors = self
                .core
                .retrieval_plan()
                .embed_for_grounding(&dag, std::slice::from_ref(subskill_id), &query)
                .await;
            Some(self.core.resolve_closed_source_passages(
                &dag,
                std::slice::from_ref(subskill_id),
                &scopes,
                &query,
                &vectors,
                5,
            )?)
        };
        let grounding = match &passages {
            Some(passages) => GroundingPolicy::ClosedSource { passages },
            None => GroundingPolicy::Unsourced,
        };
        let author_model = self.core.models().author;
        let author_effort = self.core.efforts().author;
        let author = ExerciseAuthor::new(self.core.provider.as_ref(), &author_model)
            .with_effort(&author_effort)
            .with_study_language(study_language_for_subskill(&dag, subskill_id));
        let mut last_error: Option<String> = None;
        let mut authored: Option<FlawSpotterArtifact> = None;
        for _ in 0..=MAX_VALIDATION_RETRIES {
            match author
                .author_flaw_spotter_with_grounding_and_feedback(
                    &dag,
                    subskill_id,
                    difficulty,
                    grounding,
                    last_error.as_deref(),
                )
                .await
            {
                Ok(artifact) => match validate_flaw_artifact(&artifact) {
                    Ok(()) => {
                        authored = Some(artifact);
                        break;
                    }
                    Err(reason) => last_error = Some(reason),
                },
                Err(AgentError::Parse(reason)) => last_error = Some(reason),
                Err(err) => {
                    last_error = Some(err.to_string());
                    break;
                }
            }
        }
        let Some(artifact) = authored else {
            let reason = last_error.unwrap_or_default();
            eprintln!("intersect: FlawSpotter authoring for {subskill_id} failed: {reason}");
            return Ok(None);
        };
        match reduce(
            Some(&self.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::ArtifactAuthored { artifact }),
            Utc::now(),
        ) {
            Ok(out) => {
                let rest = self.commit_output(out, "")?;
                Ok(Some(rest))
            }
            Err(err) => {
                eprintln!("intersect: FlawSpotter artifact for {subskill_id} rejected: {err}");
                Ok(None)
            }
        }
    }

    /// Authors, reference-verifies, and presents a `SandboxExerciseArtifact`. Best-effort:
    /// returns `None` when authoring or self-verification fails.
    async fn author_sandbox_exercise(
        &mut self,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
    ) -> Result<Option<Vec<Effect>>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let scopes = self.core.effective_source_scopes(
            &dag,
            Some(&self.state.topic_id),
            &self.state.source_ids,
            &self.state.source_scopes,
        )?;
        let passages = if scopes.is_empty() {
            None
        } else {
            let query = dag
                .subskills
                .get(subskill_id)
                .map(|sub| format!("{} {}", sub.title, sub.notes_markdown))
                .unwrap_or_else(|| subskill_id.to_string());
            let vectors = self
                .core
                .retrieval_plan()
                .embed_for_grounding(&dag, std::slice::from_ref(subskill_id), &query)
                .await;
            Some(self.core.resolve_closed_source_passages(
                &dag,
                std::slice::from_ref(subskill_id),
                &scopes,
                &query,
                &vectors,
                5,
            )?)
        };
        let grounding = match &passages {
            Some(passages) => GroundingPolicy::ClosedSource { passages },
            None => GroundingPolicy::Unsourced,
        };
        let evaluators = Arc::clone(&self.core.evaluators);
        let limits = self.core.execution_limits();
        let provider = Arc::clone(&self.core.provider);
        let model = self.core.models().author;
        let effort = self.core.efforts().author;

        let mut last_error: Option<String> = None;
        let mut authored: Option<SandboxExerciseArtifact> = None;
        for _ in 0..=MAX_VALIDATION_RETRIES {
            let author = ExerciseAuthor::new(provider.as_ref(), &model)
                .with_effort(&effort)
                .with_study_language(study_language_for_subskill(&dag, subskill_id));
            match author
                .author_sandbox_exercise_with_grounding_and_feedback(
                    &dag,
                    subskill_id,
                    difficulty,
                    grounding,
                    last_error.as_deref(),
                )
                .await
            {
                Ok(artifact) => {
                    if let Err(reason) = validate_sandbox_artifact(&artifact) {
                        last_error = Some(reason);
                        continue;
                    }
                    match evaluators
                        .evaluate(&artifact, &artifact.reference_solution, &limits)
                        .await
                    {
                        Ok(run) if run.passed => {
                            authored = Some(artifact);
                            break;
                        }
                        Ok(run) => {
                            last_error = Some(format!(
                                "reference_solution failed test_code: {}",
                                run.summary
                            ));
                        }
                        Err(err) => {
                            last_error = Some(format!("reference_solution check errored: {err}"));
                        }
                    }
                }
                Err(AgentError::Parse(reason)) => last_error = Some(reason),
                Err(err) => {
                    last_error = Some(err.to_string());
                    break;
                }
            }
        }

        let Some(artifact) = authored else {
            let reason = last_error.unwrap_or_default();
            eprintln!("intersect: SandboxExercise authoring for {subskill_id} failed: {reason}");
            return Ok(None);
        };
        match reduce(
            Some(&self.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::SandboxExerciseAuthored { artifact }),
            Utc::now(),
        ) {
            Ok(out) => {
                let rest = self.commit_output(out, "")?;
                Ok(Some(rest))
            }
            Err(err) => {
                eprintln!("intersect: SandboxExercise artifact for {subskill_id} rejected: {err}");
                Ok(None)
            }
        }
    }

    /// Authors, validates, and presents an `ExcerptInterrogationArtifact` stamped from a
    /// retrieved source chunk. Best-effort: returns `None` when retrieval or authoring fails.
    async fn author_excerpt_interrogation(
        &mut self,
        subskill_id: &SubskillId,
        source_ids: &[SourceId],
        source_scopes: &[SourceScope],
        difficulty: DifficultyBias,
    ) -> Result<Option<Vec<Effect>>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let mut explicit_ids = source_ids.to_vec();
        for source_id in &self.state.source_ids {
            if !explicit_ids.contains(source_id) {
                explicit_ids.push(source_id.clone());
            }
        }
        let mut explicit_scopes = source_scopes.to_vec();
        for scope in &self.state.source_scopes {
            if !explicit_scopes.contains(scope) {
                explicit_scopes.push(scope.clone());
            }
        }
        let scopes = self.core.effective_source_scopes(
            &dag,
            Some(&self.state.topic_id),
            &explicit_ids,
            &explicit_scopes,
        )?;
        if scopes.is_empty() {
            eprintln!(
                "intersect: no source scopes available for ExcerptInterrogation on {subskill_id}"
            );
            return Ok(None);
        }
        let candidates = self.core.retrieve_scoped_curriculum_chunks(&scopes, 6)?;

        let provider = Arc::clone(&self.core.provider);
        let model = self.core.models().author;
        let effort = self.core.efforts().author;
        let topic_id = self.state.topic_id.clone();
        let mut last_error: Option<String> = None;
        let mut authored = None;
        for _ in 0..=MAX_VALIDATION_RETRIES {
            let author = ExerciseAuthor::new(provider.as_ref(), &model)
                .with_effort(&effort)
                .with_study_language(study_language_for_subskill(&dag, subskill_id));
            match author
                .author_excerpt_interrogation_with_feedback(
                    &topic_id,
                    subskill_id,
                    difficulty,
                    &candidates,
                    last_error.as_deref(),
                )
                .await
            {
                Ok(artifact) => {
                    if let Err(reason) = validate_excerpt_artifact_structure(&artifact) {
                        last_error = Some(reason);
                        continue;
                    }
                    if let Err(reason) = validate_single_question_with_language(
                        &artifact.question,
                        study_language_for_subskill(&dag, subskill_id),
                    ) {
                        last_error = Some(reason.to_string());
                        continue;
                    }
                    authored = Some(artifact);
                    break;
                }
                Err(AgentError::Parse(reason)) => last_error = Some(reason),
                Err(err) => {
                    last_error = Some(err.to_string());
                    break;
                }
            }
        }

        let Some(artifact) = authored else {
            let reason = last_error.unwrap_or_default();
            eprintln!(
                "intersect: ExcerptInterrogation authoring for {subskill_id} failed: {reason}"
            );
            return Ok(None);
        };
        match reduce(
            Some(&self.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::ExcerptInterrogationAuthored { artifact }),
            Utc::now(),
        ) {
            Ok(out) => {
                let rest = self.commit_output(out, "")?;
                Ok(Some(rest))
            }
            Err(err) => {
                eprintln!(
                    "intersect: ExcerptInterrogation artifact for {subskill_id} rejected: {err}"
                );
                Ok(None)
            }
        }
    }

    async fn run_sandbox_check(
        &mut self,
        artifact: SandboxExerciseArtifact,
        submitted_artifact: String,
        submit_final: bool,
    ) -> Result<Vec<Effect>, RuntimeError> {
        let evaluators = Arc::clone(&self.core.evaluators);
        let limits = self.core.execution_limits();
        let result = match evaluators
            .evaluate(&artifact, &submitted_artifact, &limits)
            .await
        {
            Ok(res) => res,
            Err(err) => SandboxRunResult {
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                stdout: String::new(),
                stderr: err.to_string(),
                summary: format!("FAIL: evaluator error: {err}"),
            },
        };
        let dag = self.core.vault.load_dag()?;
        let out = reduce(
            Some(&self.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::SandboxCheckCompleted {
                result,
                submit_final,
            }),
            Utc::now(),
        )?;
        self.commit_output(out, "")
    }
}

/// Runs `attempt` up to `MAX_VALIDATION_RETRIES + 1` times, retrying on unparseable agent
/// output or a domain-rule rejection. The previous error is passed back as feedback.
async fn retry_bounded<F, Fut>(mut attempt: F) -> Result<ReduceOutput, RuntimeError>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<ReduceOutput, RuntimeError>>,
{
    let mut feedback = None;
    for tries in 0..=MAX_VALIDATION_RETRIES {
        match attempt(feedback.take()).await {
            Err(
                err @ (RuntimeError::Agent(AgentError::Parse(_))
                | RuntimeError::Engine(
                    EngineError::Domain(_) | EngineError::InvalidFinalExam(_),
                )),
            ) if tries < MAX_VALIDATION_RETRIES => feedback = Some(err.to_string()),
            result => return result,
        }
    }
    unreachable!("the final attempt always returns")
}
