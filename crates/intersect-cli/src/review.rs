//! Runtime for `intersect review [--quick]`: a standalone vault-wide review session with its own
//! `rev-<8hex>` id, session lock and event log, driven through the same effect loop as a study
//! session.

use std::collections::VecDeque;
use std::time::Duration;

use chrono::Utc;
use intersect_agents::AgentError;
use intersect_domain::{
    ActiveWorkspaceView, CaptureItem, Command, Effect, EventEnvelope, MasteryLevel, RuntimeEvent,
    SchedulerConfig, SessionId,
};
use intersect_engine::{
    EngineError, EngineInput, ReviewReduceOutput, ReviewSessionState, reduce_review,
};
use intersect_memory::VaultStore;
use uuid::Uuid;

use crate::core::{Core, IntoSharedProvider, TutorInvocation};
use crate::runtime::RuntimeError;

const MAX_EFFECT_STEPS: usize = 32;

pub struct ReviewRuntime {
    core: Core,
    lock: intersect_memory::SessionLock,
    state: ReviewSessionState,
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
        let session_id = SessionId::new(format!(
            "rev-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        ))?;
        let lock = vault.acquire_session_lock(&session_id)?;
        let dag = vault.load_dag()?;
        let out = reduce_review(
            None,
            &dag,
            EngineInput::Command(Command::StartReview {
                session_id: session_id.clone(),
                quick,
                scheduler: SchedulerConfig {
                    desired_retention: config.desired_retention,
                    ..Default::default()
                },
            }),
            Utc::now(),
        )?;

        let core = Core::open(vault, provider.into_shared(), config)?;
        core.vault.append_events(&lock, &out.events)?;
        let mut rt = Self {
            core,
            lock,
            state: out.state,
        };
        rt.core.index.upsert_events(&session_id, &out.events)?;
        rt.core.persist(&out.effects, MasteryLevel::INDEPENDENT)?;
        rt.drain_effects(out.effects).await?;
        Ok(rt)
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
        let dag = self.core.vault.load_dag()?;
        let out = reduce_review(
            Some(&self.state),
            &dag,
            EngineInput::Command(cmd),
            Utc::now(),
        )?;
        let effects = self.commit_output(out, "")?;
        self.drain_effects(effects).await?;
        Ok(self.state.active_view.clone())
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
        if !events.is_empty() {
            self.core.vault.append_events(&self.lock, events)?;
        }
        self.state = next_state;
        if !events.is_empty() {
            self.core
                .index
                .upsert_events(&self.state.session_id, events)?;
        }
        // A review has no track of its own, so the target level only matters for `MergeCurriculum`.
        self.core.persist(effects, MasteryLevel::INDEPENDENT)
    }

    async fn drain_effects(&mut self, initial: Vec<Effect>) -> Result<(), RuntimeError> {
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
        let answered_question = self.core.answered_question(&self.state.active_view);
        let generated = self
            .core
            .tutor_turn(
                &dag,
                &inv,
                &VecDeque::new(),
                self.state.pending_submission.as_ref(),
                None,
            )
            .await;

        let attempt = inv.attempt;
        let failure_reason = match generated {
            Ok(output) => {
                let asked = output.question.clone();
                match reduce_review(
                    Some(&self.state),
                    &dag,
                    EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                        output: Box::new(output),
                    }),
                    Utc::now(),
                ) {
                    Ok(out) => {
                        let rest = self.commit_output(out, &answered_question)?;
                        self.core.note_question(&asked);
                        return Ok(rest);
                    }
                    Err(EngineError::Validation(val_err)) => val_err.to_string(),
                    Err(err) => return Err(err.into()),
                }
            }
            Err(AgentError::Parse(reason)) => reason,
            Err(err) => return Err(err.into()),
        };

        let retry = reduce_review(
            Some(&self.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
                reason: failure_reason,
                attempt,
            }),
            Utc::now(),
        )?;
        self.commit_output(retry, &answered_question)
    }
}
