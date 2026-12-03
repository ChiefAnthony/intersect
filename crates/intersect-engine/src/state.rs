use std::collections::{BTreeMap, VecDeque};

use intersect_domain::{
    ActiveWorkspaceView, DifficultyBias, DomainEvent, EVENT_SCHEMA_VERSION, EventEnvelope,
    EventSeq, EvidenceRecord, FinalExamItem, MasteryLevel, SessionId, SessionStage, SubskillId,
    TopicId, TrackPhase, TurnExchange, TurnMode, TurnNumber, UserSubmission,
};

use crate::reducer::EngineError;

pub const MAX_EXCHANGE_WINDOW: usize = 6;

#[derive(Debug, Clone, PartialEq)]
pub struct SessionState {
    pub session_id: SessionId,
    pub topic_id: TopicId,
    pub topic_title: String,
    pub target_level: MasteryLevel,
    pub reveal_threshold: u8,
    pub phase: TrackPhase,
    pub stage: SessionStage,
    pub turn_mode: TurnMode,
    pub active_subskill: Option<SubskillId>,
    pub topic_subskills: Vec<SubskillId>,
    pub difficulty: DifficultyBias,
    pub turn: TurnNumber,
    pub failed_attempts: u8,
    pub scaffolds_used_on_subskill: u8,
    pub recent_hint_turn: Option<TurnNumber>,
    pub held_devils_advocate: Option<EvidenceRecord>,
    pub diagnostic_target_turns: u8,
    pub diagnostic_completed_turns: u8,
    pub diagnostic_estimates: BTreeMap<SubskillId, MasteryLevel>,
    pub final_exam_items: Vec<FinalExamItem>,
    pub final_exam_index: usize,
    pub final_exam_missed: Vec<SubskillId>,
    pub exchange_window: VecDeque<TurnExchange>,
    pub pending_submission: Option<UserSubmission>,
    pub awaiting_tutor_turn: bool,
    pub paused: bool,
    pub last_seq: EventSeq,
    pub active_view: ActiveWorkspaceView,
    pub previous_study_view: Option<ActiveWorkspaceView>,
}

impl SessionState {
    pub fn replay(events: &[EventEnvelope]) -> Result<Self, EngineError> {
        let first = events
            .first()
            .ok_or_else(|| EngineError::Replay("cannot replay empty event log".into()))?;
        if first.schema_version != EVENT_SCHEMA_VERSION {
            return Err(EngineError::UnsupportedSchemaVersion(first.schema_version));
        }
        if first.seq != EventSeq::new(1) {
            return Err(EngineError::NonContiguousSeq {
                expected: EventSeq::new(1),
                actual: first.seq,
            });
        }

        let DomainEvent::SessionStarted {
            session_id,
            topic_id,
            topic_title,
            target_level,
            reveal_threshold,
            ambiguous_intent,
            view,
            ..
        } = &first.event
        else {
            return Err(EngineError::Replay(
                "first event in session log must be session_started".into(),
            ));
        };

        let mut state = Self {
            session_id: session_id.clone(),
            topic_id: topic_id.clone(),
            topic_title: topic_title.clone(),
            target_level: *target_level,
            reveal_threshold: *reveal_threshold,
            phase: if *ambiguous_intent {
                TrackPhase::IntentGuard
            } else {
                TrackPhase::CurriculumMapping
            },
            stage: SessionStage::FrontierClimb,
            turn_mode: TurnMode::Normal,
            active_subskill: None,
            topic_subskills: Vec::new(),
            difficulty: DifficultyBias::Standard,
            turn: TurnNumber::ZERO,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: None,
            held_devils_advocate: None,
            diagnostic_target_turns: 3,
            diagnostic_completed_turns: 0,
            diagnostic_estimates: BTreeMap::new(),
            final_exam_items: Vec::new(),
            final_exam_index: 0,
            final_exam_missed: Vec::new(),
            exchange_window: VecDeque::with_capacity(MAX_EXCHANGE_WINDOW),
            pending_submission: None,
            awaiting_tutor_turn: false,
            paused: false,
            last_seq: first.seq,
            active_view: view.clone(),
            previous_study_view: None,
        };

        for env in &events[1..] {
            state.apply_event(env)?;
        }
        Ok(state)
    }

    pub fn apply_event(&mut self, env: &EventEnvelope) -> Result<(), EngineError> {
        if env.schema_version != EVENT_SCHEMA_VERSION {
            return Err(EngineError::UnsupportedSchemaVersion(env.schema_version));
        }
        let expected = self.last_seq.next();
        if env.seq != expected {
            return Err(EngineError::NonContiguousSeq {
                expected,
                actual: env.seq,
            });
        }

        match &env.event {
            DomainEvent::SessionStarted { .. } => {
                return Err(EngineError::Replay(
                    "session_started may only appear as event seq 1".into(),
                ));
            }
            DomainEvent::IntentResolved {
                next_phase, view, ..
            } => {
                self.phase = *next_phase;
                self.active_view = view.clone();
            }
            DomainEvent::CurriculumMapped {
                subskill_ids,
                diagnostic_target_turns,
                active_subskill,
                view,
                ..
            } => {
                self.topic_subskills = subskill_ids.clone();
                self.diagnostic_target_turns = *diagnostic_target_turns;
                self.diagnostic_completed_turns = 0;
                self.diagnostic_estimates.clear();
                self.active_subskill = Some(active_subskill.clone());
                self.phase = TrackPhase::Diagnostic;
                self.turn_mode = TurnMode::Normal;
                self.awaiting_tutor_turn = true;
                self.active_view = view.clone();
            }
            DomainEvent::DiagnosticTurnRecorded {
                turn,
                completed_diagnostic_turns,
                estimates,
                next_phase,
                view,
                ..
            } => {
                self.turn = *turn;
                self.diagnostic_completed_turns = *completed_diagnostic_turns;
                self.diagnostic_estimates = estimates.clone();
                self.phase = *next_phase;
                if *next_phase == TrackPhase::Diagnostic && !self.topic_subskills.is_empty() {
                    let idx = (*completed_diagnostic_turns as usize) % self.topic_subskills.len();
                    self.active_subskill = Some(self.topic_subskills[idx].clone());
                }
                self.active_view = view.clone();
            }
            DomainEvent::PlacementConfirmed {
                focus_subskill,
                next_phase,
                next_mode,
                view,
                ..
            } => {
                self.active_subskill = Some(focus_subskill.clone());
                self.phase = *next_phase;
                self.turn_mode = *next_mode;
                self.failed_attempts = 0;
                self.scaffolds_used_on_subskill = 0;
                self.held_devils_advocate = None;
                self.awaiting_tutor_turn = true;
                self.active_view = view.clone();
            }
            DomainEvent::LearnerSubmitted {
                turn, submission, ..
            } => {
                self.turn = *turn;
                self.pending_submission = Some(submission.clone());
                self.awaiting_tutor_turn = true;
            }
            DomainEvent::TutorTurnCommitted {
                turn,
                subskill_id,
                output,
                next_phase,
                next_stage,
                next_mode,
                failed_attempts,
                scaffolds_used_on_subskill,
                recent_hint_turn,
                view,
            } => {
                let prev_subskill = self.active_subskill.clone();
                if let Some(sub) = self.pending_submission.take() {
                    let (reasoning, answer) = sub.reasoning_and_answer();
                    if self.exchange_window.len() == MAX_EXCHANGE_WINDOW {
                        self.exchange_window.pop_front();
                    }
                    self.exchange_window.push_back(TurnExchange {
                        turn: *turn,
                        subskill_id: prev_subskill,
                        question: output.question.clone(),
                        reasoning_scratchpad: reasoning,
                        final_answer: answer,
                        confidence_pct: sub.confidence_pct(),
                        verdict: output.verdict.as_ref().map(|v| v.verdict),
                        at: env.at,
                    });
                }
                self.turn = *turn;
                self.active_subskill = subskill_id.clone();
                self.phase = *next_phase;
                self.stage = *next_stage;
                self.turn_mode = *next_mode;
                self.failed_attempts = *failed_attempts;
                self.scaffolds_used_on_subskill = *scaffolds_used_on_subskill;
                self.recent_hint_turn = *recent_hint_turn;
                self.awaiting_tutor_turn = false;
                self.active_view = view.clone();
                self.previous_study_view = None;
            }
            DomainEvent::DevilsAdvocateHeld {
                held_evidence,
                next_mode,
                ..
            } => {
                self.held_devils_advocate = Some(held_evidence.clone());
                self.turn_mode = *next_mode;
            }
            DomainEvent::DevilsAdvocateResolved {
                failed_attempts,
                next_mode,
                ..
            } => {
                self.held_devils_advocate = None;
                self.failed_attempts = *failed_attempts;
                self.turn_mode = *next_mode;
            }
            DomainEvent::MasteryUpdated { .. } => {
                // Durable mastery lives in vault/subskills/*.md; recorded here for crash reconciliation.
            }
            DomainEvent::ProgressViewed { view } => {
                if self.previous_study_view.is_none() {
                    self.previous_study_view = Some(self.active_view.clone());
                }
                self.active_view = view.clone();
            }
            DomainEvent::ReturnedToStudy { view } => {
                self.previous_study_view = None;
                self.active_view = view.clone();
            }
            DomainEvent::DifficultyChanged { difficulty } => {
                self.difficulty = *difficulty;
                self.active_view.header.difficulty = *difficulty;
            }
            DomainEvent::JustTellMeInvoked { next_mode, .. } => {
                self.held_devils_advocate = None;
                self.turn_mode = *next_mode;
                self.awaiting_tutor_turn = true;
                self.active_view.header.turn_mode = *next_mode;
            }
            DomainEvent::SessionPaused { view } => {
                self.paused = true;
                self.active_view = view.clone();
            }
            DomainEvent::SessionResumed { view } => {
                self.paused = false;
                self.active_view = view.clone();
            }
            DomainEvent::FinalAssessmentQueued {
                items,
                next_phase,
                view,
            } => {
                self.final_exam_items = items.clone();
                self.final_exam_index = 0;
                self.final_exam_missed.clear();
                self.phase = *next_phase;
                self.turn_mode = TurnMode::Normal;
                self.active_subskill = items.first().and_then(|i| i.target_subskills.first()).cloned();
                self.active_view = view.clone();
            }
            DomainEvent::FinalAssessmentItemScored {
                item_index,
                passed,
                missed_subskills,
            } => {
                self.final_exam_index = item_index.saturating_add(1);
                if !passed {
                    for s in missed_subskills {
                        if !self.final_exam_missed.contains(s) {
                            self.final_exam_missed.push(s.clone());
                        }
                    }
                }
                if let Some(next_item) = self.final_exam_items.get(self.final_exam_index) {
                    self.active_subskill = next_item.target_subskills.first().cloned();
                }
            }
            DomainEvent::TrackCompleted { view, .. } => {
                self.phase = TrackPhase::Completed;
                self.stage = SessionStage::Debrief;
                self.active_view = view.clone();
            }
        }

        self.last_seq = env.seq;
        Ok(())
    }
}
