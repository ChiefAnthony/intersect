//! Runtime for `intersect review [--quick]`: a standalone vault-wide review session with its own
//! `rev-<8hex>` id, session lock and event log, driven through the same effect loop as a study
//! session.

use std::collections::VecDeque;
use std::time::Duration;

use chrono::Utc;
use intersect_agents::GroundingPolicy;
use intersect_domain::{
    ActiveWorkspaceView, CaptureItem, Command, Effect, EventEnvelope, MasteryLevel, RuntimeEvent,
    SchedulerConfig, SessionId, SourceId, SourceScope, SubskillId,
};
use intersect_engine::{EngineInput, ReviewReduceOutput, ReviewSessionState, reduce_review};
use intersect_memory::VaultStore;
use uuid::Uuid;

use crate::core::{Core, IntoSharedProvider, TutorInvocation, ViewObserver};
use crate::runtime::RuntimeError;

const MAX_EFFECT_STEPS: usize = 32;

pub struct ReviewRuntime {
    core: Core,
    lock: intersect_memory::SessionLock,
    state: ReviewSessionState,
    view_observer: Option<ViewObserver>,
}

impl ReviewRuntime {
    /// Starts a review over everything due in the vault. Nothing due completes immediately.
    pub async fn start(
        vault: VaultStore,
        provider: impl IntoSharedProvider,
        quick: bool,
        model_override: Option<String>,
    ) -> Result<Self, RuntimeError> {
        let mut config = vault.load_config()?;
        if let Some(model) = model_override {
            Core::override_models(&mut config, &model);
        }
        let core = Core::open(vault, provider.into_shared(), config)?;
        let (mut rt, effects) = Self::start_pending(core, quick)?;
        rt.drain_effects(effects).await?;
        Ok(rt)
    }

    /// Accepts a review session without running its effect cascade.
    pub(crate) fn start_pending(
        core: Core,
        quick: bool,
    ) -> Result<(Self, Vec<Effect>), RuntimeError> {
        let session_id =
            SessionId::new(format!("rev-{}", &Uuid::new_v4().simple().to_string()[..8]))?;
        let lock = core.vault.acquire_session_lock(&session_id)?;
        let dag = core.vault.load_dag()?;
        let out = reduce_review(
            None,
            &dag,
            EngineInput::Command(Command::StartReview {
                session_id: session_id.clone(),
                quick,
                scheduler: SchedulerConfig {
                    desired_retention: core.config.desired_retention,
                    ..Default::default()
                },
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
        rt.core.persist(&out.effects, MasteryLevel::INDEPENDENT)?;
        Ok((rt, out.effects))
    }

    /// Reopens an existing review log, replays it, and recovers any owed tutor turn.
    /// Mirrors `SessionRuntime::resume_session_with_model`.
    pub async fn resume_with_model(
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

    /// Replays an existing review log without running resume recovery.
    pub(crate) fn resume_pending(core: Core, session_id: SessionId) -> Result<Self, RuntimeError> {
        let lock = core.vault.acquire_session_lock(&session_id)?;
        let events = core.vault.load_session_events(&session_id)?;
        let state = ReviewSessionState::replay(&events)?;
        Ok(Self {
            core,
            lock,
            state,
            view_observer: None,
        })
    }

    /// Auto-resumes a paused review and reruns any owed tutor turn.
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

    pub async fn resume(
        vault: VaultStore,
        provider: impl IntoSharedProvider,
        session_id: SessionId,
    ) -> Result<Self, RuntimeError> {
        Self::resume_with_model(vault, provider, session_id, None).await
    }

    pub fn session_id(&self) -> &SessionId {
        &self.state.session_id
    }

    pub fn state(&self) -> &ReviewSessionState {
        &self.state
    }

    pub fn active_view(&self) -> &ActiveWorkspaceView {
        &self.state.active_view
    }

    pub fn vault(&self) -> &VaultStore {
        &self.core.vault
    }

    pub fn is_complete(&self) -> bool {
        self.state.completed
    }

    pub fn pending_captures(&self) -> Result<Vec<CaptureItem>, RuntimeError> {
        self.core.pending_captures()
    }

    pub async fn dispatch(&mut self, cmd: Command) -> Result<ActiveWorkspaceView, RuntimeError> {
        let effects = self.dispatch_pending(cmd)?;
        self.drain_effects(effects).await?;
        Ok(self.state.active_view.clone())
    }

    /// Reduces and commits `cmd`, returning the effects still to run.
    pub(crate) fn dispatch_pending(&mut self, cmd: Command) -> Result<Vec<Effect>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let out = reduce_review(
            Some(&self.state),
            &dag,
            EngineInput::Command(cmd),
            Utc::now(),
        )?;
        self.commit_output(out, "")
    }

    /// Re-asks the tutor for a turn a failed provider call left owed. A no-op otherwise.
    pub async fn retry_pending(&mut self) -> Result<(), RuntimeError> {
        if self.state.paused
            || self.state.completed
            || !(self.state.awaiting_tutor_turn || self.state.pending_submission.is_some())
        {
            return Ok(());
        }
        // The reducer builds the tutor effect for the active target; asking it to retry
        // yields the same effect with the failure noted as feedback.
        let dag = self.core.vault.load_dag()?;
        let out = reduce_review(
            Some(&self.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
                reason: "the previous tutor call did not complete".into(),
                attempt: 0,
            }),
            Utc::now(),
        )?;
        let effects = self.commit_output(out, "")?;
        self.drain_effects(effects).await
    }

    pub async fn flush_beliefs(&self) {
        self.core.flush_beliefs().await;
    }

    pub async fn shutdown_with_timeout(&mut self, timeout: Duration) -> bool {
        self.core.shutdown(timeout).await
    }

    pub async fn shutdown(&mut self) -> bool {
        self.core.shutdown_default().await
    }

    fn commit_output(
        &mut self,
        out: ReviewReduceOutput,
        answered_question: &str,
    ) -> Result<Vec<Effect>, RuntimeError> {
        self.commit_step(out.state, &out.events, &out.effects)?;
        Ok(self
            .core
            .dispatch_extractions(out.effects, answered_question))
    }

    fn commit_step(
        &mut self,
        next_state: ReviewSessionState,
        events: &[EventEnvelope],
        effects: &[Effect],
    ) -> Result<(), RuntimeError> {
        self.state = next_state;
        // A review has no track of its own, so the target level only matters for `MergeCurriculum`.
        self.core.commit_events(
            &self.lock,
            &self.state.session_id,
            events,
            effects,
            MasteryLevel::INDEPENDENT,
        )?;
        self.notify_view();
        Ok(())
    }

    fn notify_view(&self) {
        if let Some(observer) = &self.view_observer {
            observer(&self.state.active_view, self.state.last_seq.as_u64());
        }
    }

    pub(crate) async fn drain_effects(&mut self, initial: Vec<Effect>) -> Result<(), RuntimeError> {
        let mut queue: VecDeque<Effect> = initial.into();
        let mut steps = 0usize;
        while let Some(effect) = queue.pop_front() {
            steps += 1;
            if steps > MAX_EFFECT_STEPS {
                return Err(RuntimeError::EffectLoopLimit);
            }
            // Surface updates and vault mutations are handled when a step is committed.
            // Curriculum, final exam and artifact work do not occur in a review.
            if let invoke @ Effect::InvokeTutorAgent { .. } = effect
                && let Ok(inv) = TutorInvocation::from_effect(invoke)
            {
                let rest = self.invoke_tutor(inv).await?;
                queue.extend(rest);
            }
        }
        Ok(())
    }

    async fn invoke_tutor(&mut self, inv: TutorInvocation) -> Result<Vec<Effect>, RuntimeError> {
        let dag = self.core.vault.load_dag()?;
        let state = &self.state;
        let target = inv
            .subskill_id
            .clone()
            .or_else(|| state.active_subskill().cloned());
        let mut explicit_ids: Vec<SourceId> = Vec::new();
        let mut explicit_scopes: Vec<SourceScope> = Vec::new();
        if let Some(subskill_id) = &target
            && let Some(subskill) = dag.subskills.get(subskill_id)
        {
            for topic_id in &subskill.topics {
                if let Some(topic) = dag.topics.get(topic_id) {
                    for source_id in &topic.sources {
                        if !explicit_ids.contains(source_id) {
                            explicit_ids.push(source_id.clone());
                        }
                    }
                    for scope in &topic.source_scopes {
                        if !explicit_scopes.contains(scope) {
                            explicit_scopes.push(scope.clone());
                        }
                    }
                }
            }
            for anchor in &subskill.source_anchors {
                if !explicit_ids.contains(&anchor.source_id) {
                    explicit_ids.push(anchor.source_id.clone());
                }
            }
        }
        let scopes =
            self.core
                .effective_source_scopes(&dag, None, &explicit_ids, &explicit_scopes)?;
        let targets: Vec<SubskillId> = target.iter().cloned().collect();
        // Only a grading turn may retrieve with the answered question. Openers describe the target.
        let mut query = if state.pending_submission.is_some() {
            state.active_question.clone().unwrap_or_default()
        } else {
            String::new()
        };
        if query.trim().is_empty()
            && let Some(subskill_id) = &target
            && let Some(subskill) = dag.subskills.get(subskill_id)
        {
            query = format!("{} {}", subskill.title, subskill.notes_markdown);
        }
        let passages = if scopes.is_empty() || targets.is_empty() {
            None
        } else {
            let vectors = self
                .core
                .retrieval_plan()
                .embed_for_grounding(&dag, &targets, &query)
                .await;
            Some(
                self.core
                    .resolve_closed_source_passages(&dag, &targets, &scopes, &query, &vectors, 5)?,
            )
        };
        let grounding = match &passages {
            Some(passages) => GroundingPolicy::ClosedSource { passages },
            None => GroundingPolicy::Unsourced,
        };
        let empty = VecDeque::new();
        let (out, answered_question) = self
            .core
            .run_tutor_step(
                &inv,
                &empty,
                state.pending_submission.as_ref(),
                None,
                None,
                None,
                state.active_question.as_deref(),
                grounding,
                |dag, input| reduce_review(Some(state), dag, input, Utc::now()),
            )
            .await?;
        let rest = self.commit_output(out, &answered_question)?;
        Ok(rest)
    }
}
