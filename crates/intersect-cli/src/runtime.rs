use std::collections::VecDeque;
use std::fs;
use std::future::Future;

use chrono::Utc;
use intersect_agents::{
    AgentError, CurriculumArchitect, LiveSocraticTutor, LlmProvider, TutorPromptParams,
};
use intersect_domain::{
    ActiveWorkspaceView, Command, DomainError, Effect, EventEnvelope, MasteryLevel, RuntimeEvent,
    SchedulerConfig, SessionId, SkillDag, TopicId, TrackPhase, VaultMutation,
};
use intersect_engine::{
    EngineError, EngineInput, MAX_VALIDATION_RETRIES, ReduceOutput, SessionState, reduce,
};
use intersect_memory::{SqliteIndex, VaultConfig, VaultError, VaultStore};
use thiserror::Error;
use uuid::Uuid;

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
    #[error("no active sessions found in vault")]
    NoSessionsFound,
    #[error("effect loop exceeded maximum steps")]
    EffectLoopLimit,
}

pub struct SessionRuntime {
    vault: VaultStore,
    index: SqliteIndex,
    config: VaultConfig,
    provider: Box<dyn LlmProvider>,
    lock: intersect_memory::SessionLock,
    state: SessionState,
}

impl SessionRuntime {
    pub async fn start_track_with_model(
        vault: VaultStore,
        provider: Box<dyn LlmProvider>,
        topic_prompt: String,
        target_level: Option<MasteryLevel>,
        ambiguous_intent: bool,
        model_override: Option<String>,
    ) -> Result<Self, RuntimeError> {
        let mut config = vault.load_config()?;
        if let Some(model) = model_override {
            config.models.tutor = model.clone();
            config.models.architect = model;
        }
        let index = SqliteIndex::open_or_rebuild(&vault)?;
        let session_id = SessionId::new(format!(
            "sess-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ))?;
        let lock = vault.acquire_session_lock(&session_id)?;
        let target = target_level.unwrap_or(config.default_target_level);
        let dag = vault.load_dag()?;

        let out = reduce(
            None,
            &dag,
            EngineInput::Command(Command::StartTrack {
                session_id: session_id.clone(),
                topic_prompt,
                target_level: target,
                reveal_threshold: config.reveal_threshold,
                ambiguous_intent,
                scheduler: SchedulerConfig {
                    desired_retention: config.desired_retention,
                    ..Default::default()
                },
            }),
            Utc::now(),
        )?;

        vault.append_events(&lock, &out.events)?;
        let mut rt = Self {
            vault,
            index,
            config,
            provider,
            lock,
            state: out.state,
        };
        rt.index.upsert_events(&session_id, &out.events)?;
        rt.drain_effects(out.effects).await?;
        Ok(rt)
    }

    pub async fn start_track(
        vault: VaultStore,
        provider: Box<dyn LlmProvider>,
        topic_prompt: String,
        target_level: Option<MasteryLevel>,
        ambiguous_intent: bool,
    ) -> Result<Self, RuntimeError> {
        Self::start_track_with_model(vault, provider, topic_prompt, target_level, ambiguous_intent, None).await
    }

    pub async fn resume_session_with_model(
        vault: VaultStore,
        provider: Box<dyn LlmProvider>,
        session_id: SessionId,
        model_override: Option<String>,
    ) -> Result<Self, RuntimeError> {
        let mut config = vault.load_config()?;
        if let Some(model) = model_override {
            config.models.tutor = model.clone();
            config.models.architect = model;
        }
        let index = SqliteIndex::open_or_rebuild(&vault)?;
        let lock = vault.acquire_session_lock(&session_id)?;
        let events = vault.load_session_events(&session_id)?;
        let state = SessionState::replay(&events)?;

        let mut rt = Self {
            vault,
            index,
            config,
            provider,
            lock,
            state,
        };
        if rt.state.paused {
            rt.dispatch(Command::ResumeSession).await?;
        }
        rt.retry_pending().await?;
        Ok(rt)
    }

    pub async fn resume_session(
        vault: VaultStore,
        provider: Box<dyn LlmProvider>,
        session_id: SessionId,
    ) -> Result<Self, RuntimeError> {
        Self::resume_session_with_model(vault, provider, session_id, None).await
    }

    /// Re-derives and runs any step owed by the session (curriculum, tutor turn or final exam)
    /// that an earlier crash or failed agent call left unfinished. A no-op when nothing is owed.
    /// Used on resume and by a learner whose retries ran out mid-session.
    pub async fn retry_pending(&mut self) -> Result<(), RuntimeError> {
        let dag = self.vault.load_dag()?;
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
        self.config.models.tutor = model.clone();
        self.config.models.architect = model;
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
        &self.vault
    }

    fn pending_recovery_effects(&self, dag: &SkillDag) -> Vec<Effect> {
        if self.state.paused || self.state.phase == TrackPhase::Completed {
            return Vec::new();
        }
        match self.state.phase {
            TrackPhase::CurriculumMapping => vec![Effect::GenerateCurriculum {
                topic_id: self.state.topic_id.clone(),
                topic_prompt: self.state.topic_title.clone(),
                target_level: self.state.target_level,
            }],
            TrackPhase::Diagnostic | TrackPhase::FinalAssessment => {
                if self.state.awaiting_tutor_turn || self.state.pending_submission.is_some() {
                    vec![self.tutor_effect_from_state(None, 0)]
                } else {
                    Vec::new()
                }
            }
            TrackPhase::DeepStudySession => {
                if dag.all_topic_subskills_mastered(&self.state.topic_id) {
                    vec![Effect::GenerateFinalExam {
                        topic_id: self.state.topic_id.clone(),
                        subskills: self.state.topic_subskills.clone(),
                    }]
                } else if self.state.awaiting_tutor_turn || self.state.pending_submission.is_some()
                {
                    vec![self.tutor_effect_from_state(None, 0)]
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        }
    }

    fn tutor_effect_from_state(&self, validation_feedback: Option<String>, attempt: u8) -> Effect {
        intersect_engine::tutor_effect(&self.state, validation_feedback, attempt)
    }

    pub async fn dispatch(
        &mut self,
        cmd: Command,
    ) -> Result<ActiveWorkspaceView, RuntimeError> {
        let dag = self.vault.load_dag()?;
        let out = reduce(Some(&self.state), &dag, EngineInput::Command(cmd), Utc::now())?;
        self.commit_step(out.state, &out.events, &out.effects)?;
        self.drain_effects(out.effects).await?;
        Ok(self.state.active_view.clone())
    }

    fn commit_step(
        &mut self,
        next_state: SessionState,
        events: &[EventEnvelope],
        effects: &[Effect],
    ) -> Result<(), RuntimeError> {
        // Strict commit order: append and fsync events.jsonl FIRST, then apply idempotent
        // Markdown mutations and incremental SQLite upserts.
        if !events.is_empty() {
            self.vault.append_events(&self.lock, events)?;
        }
        self.state = next_state;
        if !events.is_empty() {
            self.index.upsert_events(&self.state.session_id, events)?;
        }

        for eff in effects {
            if let Effect::PersistVaultMutation { mutation } = eff {
                self.vault
                    .apply_vault_mutation(mutation, self.state.target_level)?;
                match mutation {
                    VaultMutation::MergeCurriculum(curr) => {
                        let topic = self.vault.load_topic(&curr.topic_id)?;
                        self.index.upsert_topic(&topic)?;
                        for s in &curr.subskills {
                            let sub = self.vault.load_subskill(&s.id)?;
                            self.index.upsert_subskill(&sub)?;
                        }
                    }
                    VaultMutation::ApplyMasteryUpdate { subskill_id, .. } => {
                        let sub = self.vault.load_subskill(subskill_id)?;
                        self.index.upsert_subskill(&sub)?;
                    }
                    // Placeholder until the CLI slice (S6) re-indexes after FSRS updates.
                    VaultMutation::ApplyFsrsUpdate { .. } => {}
                    VaultMutation::WriteSessionDebrief { session_id, .. } => {
                        let path = self.vault.session_debrief_path(session_id);
                        if let Ok(content) = fs::read_to_string(&path) {
                            self.index.upsert_session_debrief(session_id, &content)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn drain_effects(&mut self, initial: Vec<Effect>) -> Result<(), RuntimeError> {
        let mut queue: VecDeque<Effect> = initial.into();
        let mut steps = 0usize;

        while let Some(effect) = queue.pop_front() {
            steps += 1;
            if steps > 32 {
                return Err(RuntimeError::EffectLoopLimit);
            }

            match effect {
                Effect::UpdateUiSurface { .. } | Effect::PersistVaultMutation { .. } => {}
                // Placeholders until the CLI slice (S6) wires the extractor and author agents.
                Effect::ExtractBeliefs { .. } | Effect::AuthorArtifact { .. } => {}
                Effect::GenerateCurriculum {
                    topic_id,
                    topic_prompt,
                    target_level,
                } => {
                    let architect =
                        CurriculumArchitect::new(self.provider.as_ref(), &self.config.models.architect);
                    let dag = self.vault.load_dag()?;
                    let state = &self.state;
                    let (dag, topic_id, topic_prompt, architect) = (&dag, &topic_id, &topic_prompt, &architect);
                    let out = retry_bounded(|feedback| async move {
                        let curriculum = architect
                            .map_curriculum(topic_id, topic_prompt, target_level, feedback.as_deref())
                            .await?;
                        Ok(reduce(
                            Some(state),
                            dag,
                            EngineInput::Runtime(RuntimeEvent::CurriculumMapped { curriculum }),
                            Utc::now(),
                        )?)
                    })
                    .await?;
                    self.commit_step(out.state, &out.events, &out.effects)?;
                    queue.extend(out.effects);
                }
                Effect::GenerateFinalExam {
                    topic_id,
                    subskills,
                } => {
                    let architect =
                        CurriculumArchitect::new(self.provider.as_ref(), &self.config.models.architect);
                    let dag = self.vault.load_dag()?;
                    let state = &self.state;
                    let out = retry_bounded(|_feedback| async {
                        let plan = architect.generate_final_exam(&topic_id, &subskills).await?;
                        Ok(reduce(
                            Some(state),
                            &dag,
                            EngineInput::Runtime(RuntimeEvent::FinalExamGenerated { plan }),
                            Utc::now(),
                        )?)
                    })
                    .await?;
                    self.commit_step(out.state, &out.events, &out.effects)?;
                    queue.extend(out.effects);
                }
                Effect::InvokeTutorAgent {
                    topic_id,
                    subskill_id,
                    phase,
                    turn_mode,
                    difficulty,
                    failed_attempts,
                    reveal_threshold,
                    scaffolds_used,
                    validation_feedback,
                    attempt,
                    // Stage and synthesis wiring into the tutor prompt belongs to the CLI/prompt slice.
                    ..
                } => {
                    let dag = self.vault.load_dag()?;
                    let beliefs = self.vault.load_beliefs()?;
                    let tutor =
                        LiveSocraticTutor::new(self.provider.as_ref(), &self.config.models.tutor);
                    let generated = tutor
                        .next_turn(
                            &dag,
                            &beliefs,
                            &self.state.exchange_window,
                            &TutorPromptParams {
                                topic_id: &topic_id,
                                subskill_id: subskill_id.as_ref(),
                                phase,
                                turn_mode,
                                difficulty,
                                failed_attempts,
                                reveal_threshold,
                                scaffolds_used,
                                latest_submission: self.state.pending_submission.as_ref(),
                                validation_feedback: validation_feedback.as_deref(),
                            },
                        )
                        .await;

                    // A reply that is not parseable JSON is retried exactly like one that fails
                    // structural validation; both go through TutorValidationFailed.
                    let failure_reason = match generated {
                        Ok(output) => match reduce(
                            Some(&self.state),
                            &dag,
                            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                                output: Box::new(output),
                            }),
                            Utc::now(),
                        ) {
                            Ok(out) => {
                                self.commit_step(out.state, &out.events, &out.effects)?;
                                queue.extend(out.effects);
                                None
                            }
                            Err(EngineError::Validation(val_err)) => Some(val_err.to_string()),
                            Err(err) => return Err(err.into()),
                        },
                        Err(AgentError::Parse(reason)) => Some(reason),
                        Err(err) => return Err(err.into()),
                    };

                    if let Some(reason) = failure_reason {
                        let retry_out = reduce(
                            Some(&self.state),
                            &dag,
                            EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
                                reason,
                                attempt,
                            }),
                            Utc::now(),
                        )?;
                        self.commit_step(retry_out.state, &retry_out.events, &retry_out.effects)?;
                        queue.extend(retry_out.effects);
                    }
                }
            }
        }

        Ok(())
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
                | RuntimeError::Engine(EngineError::Domain(_) | EngineError::InvalidFinalExam(_))),
            ) if tries < MAX_VALIDATION_RETRIES => feedback = Some(err.to_string()),
            result => return result,
        }
    }
    unreachable!("the final attempt always returns")
}
