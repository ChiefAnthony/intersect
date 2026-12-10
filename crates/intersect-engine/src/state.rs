use std::collections::{BTreeMap, VecDeque};

use intersect_domain::{
    ActiveWorkspaceView, DifficultyBias, DomainEvent, EVENT_SCHEMA_VERSION, EventEnvelope,
    EventSeq, EvidenceRecord, ExcerptInterrogationArtifact, FinalExamItem, FlawSpotterArtifact,
    MasteryLevel, ReviewCredit, SandboxExerciseArtifact, SandboxRunResult, SchedulerConfig,
    SemanticSurface, SessionId, SessionStage, SourceId, SourceScope, SubskillId, TopicId,
    TrackPhase, TurnExchange, TurnMode, TurnNumber, UserSubmission, VerdictKind,
};

use crate::reducer::EngineError;

pub const MAX_EXCHANGE_WINDOW: usize = 6;

/// Block pacer projection (4-stage cycle). Inert (`block == 0`) until `StudyBlockStarted`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PacerState {
    pub block: u32,
    pub cold_recall_queue: VecDeque<SubskillId>,
    /// 1..=2 targets worked in FrontierClimb.
    pub frontier_targets: Vec<SubskillId>,
    pub frontier_turns_used: u8,
    pub synthesis_queue: VecDeque<Vec<SubskillId>>,
    pub turns_since_surprise: u8,
    /// Assessed FrontierClimb turns since the last FlawSpotter (or block start).
    pub turns_since_flaw_spotter: u8,
    /// Assessed FrontierClimb turns since the last SandboxExercise (or block start).
    pub turns_since_sandbox: u8,
    /// Assessed FrontierClimb turns since the last ExcerptInterrogation (or block start).
    pub turns_since_excerpt: u8,
    /// Cold-recall items that failed this block. They join the synthesis stage.
    pub cold_failures: Vec<SubskillId>,
    /// The head synthesis item already took a PrereqCheck detour, so it is a retry.
    pub synthesis_retry: bool,
    /// Per-skill `(level at first change, level now)` from this block's mastery updates.
    pub block_mastery: BTreeMap<SubskillId, (MasteryLevel, MasteryLevel)>,
    /// Skills refreshed by FIRe implicit credit this block, in first-seen order.
    pub implicit_refreshes: Vec<SubskillId>,
    /// Misconceptions named by verdicts this block, deduplicated in first-seen order.
    pub misconceptions: Vec<String>,
}

/// An in-flight stealth surprise review. The real target and mode never reach the header.
#[derive(Debug, Clone, PartialEq)]
pub struct SurpriseState {
    pub target: SubskillId,
    pub return_mode: TurnMode,
    /// The view the learner was looking at when the surprise began. A pass returns to it silently.
    pub resume_view: ActiveWorkspaceView,
}

/// A repair detour pushed after an upward-attribution failure. Stack depth is at most 2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairFrame {
    pub origin: SubskillId,
    pub repair: SubskillId,
    pub restore_level: MasteryLevel,
}

pub const MAX_REPAIR_DEPTH: usize = 2;

#[derive(Debug, Clone, PartialEq)]
pub struct SessionState {
    pub session_id: SessionId,
    pub topic_id: TopicId,
    pub topic_title: String,
    pub target_level: MasteryLevel,
    pub reveal_threshold: u8,
    pub scheduler: SchedulerConfig,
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
    /// The question the learner is answering, derived purely from committed events. Set from the
    /// shown view, cleared whenever an opener is owed.
    pub active_question: Option<String>,
    pub previous_study_view: Option<ActiveWorkspaceView>,
    pub pacer: PacerState,
    pub surprise: Option<SurpriseState>,
    pub repair_stack: Vec<RepairFrame>,
    pub pending_flaw_key: Option<FlawSpotterArtifact>,
    pub pending_sandbox_exercise: Option<SandboxExerciseArtifact>,
    pub pending_sandbox_result: Option<SandboxRunResult>,
    pub awaiting_sandbox_check: bool,
    /// Attached sources that ground curriculum mapping and excerpt interrogation.
    pub source_ids: Vec<SourceId>,
    /// Revision-pinned scopes the session learns inside. Empty for unsourced sessions.
    pub source_scopes: Vec<SourceScope>,
    /// Whether code-bearing authored surfaces (SandboxExercise, FlawSpotter) may be scheduled.
    /// False when every attached source is prose.
    pub allow_code_exercises: bool,
    /// The parent book container when this session targets a planned chapter topic.
    pub parent_topic: Option<TopicId>,
    /// The excerpt awaiting the learner's answer, including the hidden grading rubric.
    pub pending_excerpt: Option<ExcerptInterrogationArtifact>,
    /// Where a PrereqCheck turn returns to. Set while the mode is `PrereqCheck`.
    pub prereq_origin: Option<SubskillId>,
}

/// The question a view shows the learner, or `None` when the surface carries no question
/// (skill map, debrief) or an empty one.
pub(crate) fn extract_view_question(view: &ActiveWorkspaceView) -> Option<String> {
    let text = match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } => prompt_markdown,
        SemanticSurface::FlawSpotterSurface {
            prompt_question, ..
        } => prompt_question,
        SemanticSurface::SandboxExerciseSurface {
            exercise_prompt, ..
        } => exercise_prompt,
        SemanticSurface::ExcerptInterrogationSurface { question, .. } => question,
        SemanticSurface::TeachBackSurface {
            target_concept,
            evaluation_criteria,
        } => evaluation_criteria
            .first()
            .filter(|criterion| !criterion.trim().is_empty())
            .unwrap_or(target_concept),
        SemanticSurface::SkillMapSurface { .. } | SemanticSurface::SessionDebriefSurface { .. } => {
            return None;
        }
    };
    (!text.trim().is_empty()).then(|| text.clone())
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

        if matches!(first.event, DomainEvent::ReviewSessionStarted { .. }) {
            return Err(EngineError::Replay(
                "review_session_started begins a standalone review log, not a deep-study session"
                    .into(),
            ));
        }

        let DomainEvent::SessionStarted {
            session_id,
            topic_id,
            topic_title,
            target_level,
            reveal_threshold,
            ambiguous_intent,
            scheduler,
            source_ids,
            source_scopes,
            allow_code_exercises,
            parent_topic,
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
            scheduler: scheduler.clone(),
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
            active_question: extract_view_question(view),
            previous_study_view: None,
            pacer: PacerState::default(),
            surprise: None,
            repair_stack: Vec::new(),
            pending_flaw_key: None,
            pending_sandbox_exercise: None,
            pending_sandbox_result: None,
            awaiting_sandbox_check: false,
            source_ids: source_ids.clone(),
            source_scopes: source_scopes.clone(),
            allow_code_exercises: *allow_code_exercises,
            parent_topic: parent_topic.clone(),
            pending_excerpt: None,
            prereq_origin: None,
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
                self.active_question = None;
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
                self.prereq_origin = None;
                self.awaiting_tutor_turn = true;
                self.active_view = view.clone();
            }
            DomainEvent::LearnerSubmitted {
                turn, submission, ..
            } => {
                if let UserSubmission::SandboxExercise { submit_final, .. } = submission
                    && self.pending_sandbox_exercise.is_some()
                {
                    if *submit_final {
                        self.turn = *turn;
                    }
                    self.pending_submission = Some(submission.clone());
                    self.awaiting_sandbox_check = true;
                    self.awaiting_tutor_turn = false;
                } else {
                    self.turn = *turn;
                    self.pending_submission = Some(submission.clone());
                    self.awaiting_tutor_turn = true;
                }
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
                awaiting_opener,
            } => {
                // A surprise exchange is about the target, not the banner focus.
                let prev_subskill = self
                    .surprise
                    .as_ref()
                    .map(|s| s.target.clone())
                    .or_else(|| self.active_subskill.clone());
                let assessed_turn = self.pending_submission.is_some();
                if let Some(sub) = self.pending_submission.take() {
                    let (reasoning, answer) = sub.reasoning_and_answer();
                    if self.exchange_window.len() == MAX_EXCHANGE_WINDOW {
                        self.exchange_window.pop_front();
                    }
                    self.exchange_window.push_back(TurnExchange {
                        turn: *turn,
                        subskill_id: prev_subskill,
                        question: self.active_question.clone().unwrap_or_default(),
                        reasoning_scratchpad: reasoning,
                        final_answer: answer,
                        confidence_pct: sub.confidence_pct(),
                        verdict: output.verdict.as_ref().map(|v| v.verdict),
                        at: env.at,
                    });
                }
                let in_block = self.pacer.block > 0 && self.phase == TrackPhase::DeepStudySession;
                if in_block && let Some(verdict) = output.verdict.as_ref() {
                    for m in &verdict.detected_misconceptions {
                        if !self.pacer.misconceptions.contains(m) {
                            self.pacer.misconceptions.push(m.clone());
                        }
                    }
                }
                if in_block && assessed_turn {
                    self.tick_pacer(output.verdict.as_ref().map(|v| v.verdict), *next_mode);
                }
                let mode_before = self.turn_mode;
                if *next_mode == TurnMode::PrereqCheck {
                    if mode_before != TurnMode::PrereqCheck {
                        self.prereq_origin = self.active_subskill.clone();
                        if in_block && self.stage == SessionStage::CompressedSynthesis {
                            // The head synthesis item is re-asked once the detour ends.
                            self.pacer.synthesis_retry = true;
                        }
                    }
                } else {
                    self.prereq_origin = None;
                }
                self.turn = *turn;
                self.active_subskill = subskill_id.clone();
                self.phase = *next_phase;
                self.stage = *next_stage;
                self.turn_mode = *next_mode;
                self.failed_attempts = *failed_attempts;
                self.scaffolds_used_on_subskill = *scaffolds_used_on_subskill;
                self.recent_hint_turn = *recent_hint_turn;
                self.awaiting_tutor_turn = *awaiting_opener
                    || (*next_phase == TrackPhase::DeepStudySession
                        && output.question.trim().is_empty());
                self.active_view = view.clone();
                self.active_question = if *awaiting_opener {
                    None
                } else {
                    extract_view_question(view)
                };
                self.previous_study_view = None;
                self.pending_flaw_key = None;
                self.pending_sandbox_exercise = None;
                self.pending_sandbox_result = None;
                self.pending_excerpt = None;
                self.awaiting_sandbox_check = false;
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
            DomainEvent::MasteryUpdated {
                subskill_id,
                before_level,
                after_level,
                ..
            } => {
                // Durable mastery lives in vault/subskills/*.md; recorded here for crash reconciliation.
                if self.pacer.block > 0 {
                    self.pacer
                        .block_mastery
                        .entry(subskill_id.clone())
                        .and_modify(|(_, now)| *now = *after_level)
                        .or_insert((*before_level, *after_level));
                }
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
                self.active_subskill = items
                    .first()
                    .and_then(|i| i.target_subskills.first())
                    .cloned();
                self.active_view = view.clone();
                self.active_question = items.first().map(|i| i.prompt.clone());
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
            DomainEvent::FsrsUpdated {
                subskill_id,
                credit,
                ..
            } => {
                // Durable FSRS state lives in vault/subskills/*.md via ApplyFsrsUpdate.
                if self.pacer.block > 0
                    && matches!(credit, ReviewCredit::Implicit { .. })
                    && !self.pacer.implicit_refreshes.contains(subskill_id)
                {
                    self.pacer.implicit_refreshes.push(subskill_id.clone());
                }
            }
            DomainEvent::StudyBlockStarted {
                block,
                cold_recall_queue,
                frontier_targets,
                view,
            } => {
                self.pacer = PacerState {
                    block: *block,
                    cold_recall_queue: cold_recall_queue.iter().cloned().collect(),
                    frontier_targets: frontier_targets.clone(),
                    ..PacerState::default()
                };
                self.phase = TrackPhase::DeepStudySession;
                self.stage = view.header.stage;
                self.turn_mode = view.header.turn_mode;
                self.prereq_origin = None;
                self.active_subskill = cold_recall_queue
                    .first()
                    .or_else(|| frontier_targets.first())
                    .cloned();
                self.failed_attempts = 0;
                self.scaffolds_used_on_subskill = 0;
                self.held_devils_advocate = None;
                self.surprise = None;
                self.pending_flaw_key = None;
                self.pending_sandbox_exercise = None;
                self.pending_sandbox_result = None;
                self.pending_excerpt = None;
                self.awaiting_sandbox_check = false;
                self.awaiting_tutor_turn = true;
                self.active_view = view.clone();
                self.active_question = None;
            }
            DomainEvent::StageAdvanced {
                next_stage,
                synthesis_items,
                view,
            } => {
                self.stage = *next_stage;
                match next_stage {
                    SessionStage::FrontierClimb => {
                        self.pacer.cold_recall_queue.clear();
                        self.active_subskill = self.pacer.frontier_targets.first().cloned();
                    }
                    SessionStage::CompressedSynthesis => {
                        self.pacer.synthesis_queue = synthesis_items.iter().cloned().collect();
                        self.pacer.synthesis_retry = false;
                        if let Some(first) = synthesis_items.first().and_then(|g| g.first()) {
                            self.active_subskill = Some(first.clone());
                        }
                    }
                    SessionStage::ColdRecall | SessionStage::Debrief => {}
                }
                // A new stage starts on a fresh focus, and its opening question is owed.
                self.turn_mode = view.header.turn_mode;
                self.failed_attempts = 0;
                self.scaffolds_used_on_subskill = 0;
                self.held_devils_advocate = None;
                self.awaiting_tutor_turn = *next_stage != SessionStage::Debrief;
                self.active_view = view.clone();
                self.active_question = None;
            }
            DomainEvent::SurpriseReviewStarted {
                target,
                return_mode,
            } => {
                if self.surprise.is_some() {
                    return Err(EngineError::Replay(
                        "surprise_review_started while a surprise review is active".into(),
                    ));
                }
                // Stealth: active_view is untouched; only the engine-side mode changes.
                self.surprise = Some(SurpriseState {
                    target: target.clone(),
                    return_mode: *return_mode,
                    resume_view: self.active_view.clone(),
                });
                self.turn_mode = TurnMode::SurpriseReview;
                self.pacer.turns_since_surprise = 0;
                // The tutor owes the surprise question.
                self.awaiting_tutor_turn = true;
            }
            DomainEvent::SurpriseReviewResolved { target, .. } => {
                let Some(active) = self.surprise.take() else {
                    return Err(EngineError::Replay(
                        "surprise_review_resolved without an active surprise review".into(),
                    ));
                };
                if &active.target != target {
                    return Err(EngineError::Replay(format!(
                        "surprise_review_resolved target `{target}` does not match active `{}`",
                        active.target
                    )));
                }
                self.turn_mode = active.return_mode;
                self.pacer.turns_since_surprise = 0;
            }
            DomainEvent::SurpriseReviewDeferred { target } => {
                let Some(active) = self.surprise.take() else {
                    return Err(EngineError::Replay(
                        "surprise_review_deferred without an active surprise review".into(),
                    ));
                };
                if &active.target != target {
                    return Err(EngineError::Replay(format!(
                        "surprise_review_deferred target `{target}` does not match active `{}`",
                        active.target
                    )));
                }
                // No grade: the item stays due and a later review picks it up. Resetting the
                // cadence counter stops the deferral from immediately re-triggering a surprise.
                self.turn_mode = active.return_mode;
                self.pacer.turns_since_surprise = 0;
            }
            DomainEvent::RepairPushed {
                origin,
                repair,
                restore_level,
            } => {
                if self.repair_stack.len() >= MAX_REPAIR_DEPTH {
                    return Err(EngineError::Replay(format!(
                        "repair stack depth would exceed {MAX_REPAIR_DEPTH}"
                    )));
                }
                self.repair_stack.push(RepairFrame {
                    origin: origin.clone(),
                    repair: repair.clone(),
                    restore_level: *restore_level,
                });
            }
            DomainEvent::RepairPopped { origin } => match self.repair_stack.pop() {
                Some(frame) if &frame.origin == origin => {}
                Some(frame) => {
                    return Err(EngineError::Replay(format!(
                        "repair_popped origin `{origin}` does not match top frame `{}`",
                        frame.origin
                    )));
                }
                None => {
                    return Err(EngineError::Replay(
                        "repair_popped with an empty repair stack".into(),
                    ));
                }
            },
            DomainEvent::FlawSpotterPresented { artifact, view } => {
                self.pending_flaw_key = Some(artifact.clone());
                self.pacer.turns_since_flaw_spotter = 0;
                self.awaiting_tutor_turn = false;
                self.active_view = view.clone();
                self.active_question = Some(artifact.prompt_question.clone());
            }
            DomainEvent::ExcerptInterrogationPresented { artifact, view } => {
                self.pending_excerpt = Some(artifact.clone());
                self.pacer.turns_since_excerpt = 0;
                self.awaiting_tutor_turn = false;
                self.active_view = view.clone();
                self.active_question = Some(artifact.question.clone());
            }
            DomainEvent::SandboxExercisePresented { artifact, view } => {
                self.pending_sandbox_exercise = Some(artifact.clone());
                self.pending_sandbox_result = None;
                self.awaiting_sandbox_check = false;
                self.awaiting_tutor_turn = false;
                self.pacer.turns_since_sandbox = 0;
                self.active_view = view.clone();
                self.active_question = Some(artifact.exercise_prompt.clone());
            }
            DomainEvent::SandboxRunRecorded {
                result,
                submit_final,
                view,
            } => {
                self.awaiting_sandbox_check = false;
                self.active_view = view.clone();
                if *submit_final {
                    self.pending_sandbox_result = Some(result.clone());
                    self.awaiting_tutor_turn = true;
                } else {
                    self.pending_submission = None;
                    self.pending_sandbox_result = None;
                    self.awaiting_tutor_turn = false;
                }
            }
            DomainEvent::ExternalSurfaceOpened {
                sandbox_artifact,
                flaw_artifact,
                view,
                ..
            } => {
                self.pending_sandbox_exercise = sandbox_artifact.clone();
                self.pending_sandbox_result = None;
                self.awaiting_sandbox_check = false;
                self.pending_flaw_key = flaw_artifact.clone();
                self.pending_submission = None;
                self.awaiting_tutor_turn = false;
                self.active_view = view.clone();
                self.active_question = extract_view_question(view);
            }
            DomainEvent::BlockDebriefed { view, .. } => {
                self.stage = SessionStage::Debrief;
                self.awaiting_tutor_turn = false;
                self.active_view = view.clone();
            }
            DomainEvent::ReviewSessionStarted { .. }
            | DomainEvent::ReviewItemScored { .. }
            | DomainEvent::ReviewItemSkipped { .. }
            | DomainEvent::ReviewSessionCompleted { .. } => {
                return Err(EngineError::Replay(
                    "review events belong to a standalone review log, not a deep-study session"
                        .into(),
                ));
            }
        }

        self.last_seq = env.seq;
        Ok(())
    }

    /// Advance the block pacer after an assessed tutor turn. Runs before the commit's own fields
    /// are applied, so `self.turn_mode` and the repair stack still describe the turn just assessed.
    fn tick_pacer(&mut self, verdict: Option<VerdictKind>, next_mode: TurnMode) {
        if self.surprise.is_some() {
            return;
        }
        match self.stage {
            SessionStage::ColdRecall => {
                if let Some(item) = self.pacer.cold_recall_queue.pop_front()
                    && verdict != Some(VerdictKind::Correct)
                {
                    self.pacer.cold_failures.push(item);
                }
            }
            SessionStage::FrontierClimb => {
                self.pacer.frontier_turns_used = self.pacer.frontier_turns_used.saturating_add(1);
                self.pacer.turns_since_surprise = self.pacer.turns_since_surprise.saturating_add(1);
                self.pacer.turns_since_flaw_spotter =
                    self.pacer.turns_since_flaw_spotter.saturating_add(1);
                self.pacer.turns_since_sandbox = self.pacer.turns_since_sandbox.saturating_add(1);
                self.pacer.turns_since_excerpt = self.pacer.turns_since_excerpt.saturating_add(1);
            }
            SessionStage::CompressedSynthesis => {
                // PrereqCheck and repair turns are detours: the item they interrupt is re-asked.
                let detour = self.turn_mode == TurnMode::PrereqCheck
                    || !self.repair_stack.is_empty()
                    || next_mode == TurnMode::PrereqCheck;
                if !detour {
                    self.pacer.synthesis_queue.pop_front();
                    self.pacer.synthesis_retry = false;
                }
            }
            SessionStage::Debrief => {}
        }
    }
}
