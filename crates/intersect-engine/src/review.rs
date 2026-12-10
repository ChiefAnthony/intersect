//! Standalone vault-wide review session (`intersect review [--quick]`).
//!
//! A pure state machine with its own event log. It shares `scheduling.rs` with
//! the deep-study reducer, so FSRS ratings, FIRe fan-out and the same-day rule
//! behave identically in both.
//!
//! A tutor exchange has two shapes. An opening turn has no pending submission
//! and carries only a question. A grading turn follows a submission and carries
//! the verdict. After grading, the engine decides the next target (the next due
//! item, or a PrereqCheck on a weak prerequisite) and asks the tutor for an
//! opening question about it, so the tutor never writes a question for a target
//! the engine has not chosen yet.

use std::collections::{BTreeSet, VecDeque};

use chrono::{DateTime, Utc};
use intersect_domain::{
    ActiveWorkspaceView, Command, DebriefSummary, DifficultyBias, DomainEvent,
    EVENT_SCHEMA_VERSION, Effect, EventEnvelope, EventSeq, FsrsRating, ReviewCredit, RuntimeEvent,
    SchedulerConfig, SemanticSurface, SessionId, SessionStage, SkillDag, SubskillId, TopicId,
    TrackPhase, TurnMode, TurnNumber, TutorTurnOutput, UserSubmission, VaultMutation,
    WorkspaceHeader,
};

use crate::fsrs::retrievability;
use crate::mastery::demote_subskill;
use crate::reducer::{EngineError, EngineInput, MAX_VALIDATION_RETRIES};
use crate::scheduling::{FsrsUpdate, nominate_weak_prereq, rating_for, schedule_outcome};
use crate::validation::{
    ValidationError, validate_suspected_prereq, validate_turn_fields_in_stage_with_language,
};

pub const QUICK_REVIEW_CAP: usize = 5;
pub const FULL_REVIEW_CAP: usize = 20;
/// The reveal threshold is a prompt hint only. Review never reveals answers.
const REVIEW_REVEAL_THRESHOLD: u8 = 3;

/// A weak-prerequisite detour after a failed review item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrereqCheck {
    pub origin: SubskillId,
    pub prereq: SubskillId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewItemResult {
    pub subskill_id: SubskillId,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewSessionState {
    pub session_id: SessionId,
    pub quick: bool,
    pub scheduler: SchedulerConfig,
    /// Items not yet started. The item under review is `current`.
    pub queue: VecDeque<SubskillId>,
    pub current: Option<SubskillId>,
    pub prereq_check: Option<PrereqCheck>,
    pub results: Vec<ReviewItemResult>,
    pub turn: TurnNumber,
    pub turn_mode: TurnMode,
    pub pending_submission: Option<UserSubmission>,
    pub awaiting_tutor_turn: bool,
    pub paused: bool,
    pub completed: bool,
    pub last_seq: EventSeq,
    pub active_view: ActiveWorkspaceView,
    /// The question the learner is answering, derived purely from committed events.
    pub active_question: Option<String>,
    /// Ancestors refreshed by FIRe, in first-seen order, for the debrief.
    pub implicit_refreshes: Vec<SubskillId>,
    /// Misconceptions named by assessed verdicts, in first-seen order.
    pub misconceptions: Vec<String>,
    /// Skills whose FSRS state this session already updated, explicitly or by FIRe.
    pub fsrs_touched: BTreeSet<SubskillId>,
    /// Queued items skipped because they were already in `fsrs_touched`.
    pub skipped: Vec<SubskillId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewReduceOutput {
    pub state: ReviewSessionState,
    pub events: Vec<EventEnvelope>,
    pub effects: Vec<Effect>,
}

impl ReviewSessionState {
    /// The subskill the learner is being asked about right now.
    pub fn active_subskill(&self) -> Option<&SubskillId> {
        self.prereq_check
            .as_ref()
            .map(|p| &p.prereq)
            .or(self.current.as_ref())
    }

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
        let DomainEvent::ReviewSessionStarted {
            session_id,
            quick,
            queue,
            scheduler,
            view,
        } = &first.event
        else {
            return Err(EngineError::Replay(
                "first event in a review log must be review_session_started".into(),
            ));
        };

        let mut queue: VecDeque<SubskillId> = queue.iter().cloned().collect();
        let current = queue.pop_front();
        let mut state = Self {
            session_id: session_id.clone(),
            quick: *quick,
            scheduler: scheduler.clone(),
            awaiting_tutor_turn: current.is_some(),
            queue,
            current,
            prereq_check: None,
            results: Vec::new(),
            turn: TurnNumber::ZERO,
            turn_mode: TurnMode::Normal,
            pending_submission: None,
            paused: false,
            completed: false,
            last_seq: first.seq,
            active_view: view.clone(),
            active_question: None,
            implicit_refreshes: Vec::new(),
            fsrs_touched: BTreeSet::new(),
            skipped: Vec::new(),
            misconceptions: Vec::new(),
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
            DomainEvent::ReviewSessionStarted { .. } => {
                return Err(EngineError::Replay(
                    "review_session_started may only appear as event seq 1".into(),
                ));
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
                next_mode,
                view,
                ..
            } => {
                let assessed = self.pending_submission.take().is_some();
                if assessed && let Some(verdict) = &output.verdict {
                    for m in &verdict.detected_misconceptions {
                        if !self.misconceptions.contains(m) {
                            self.misconceptions.push(m.clone());
                        }
                    }
                }
                let target = subskill_id.clone().ok_or_else(|| {
                    EngineError::Replay("review turns must name a subskill".into())
                })?;
                if *next_mode == TurnMode::PrereqCheck {
                    let origin = self.current.clone().ok_or_else(|| {
                        EngineError::Replay("prereq check without a reviewed item".into())
                    })?;
                    self.prereq_check = Some(PrereqCheck {
                        origin,
                        prereq: target,
                    });
                } else {
                    self.prereq_check = None;
                    if self.current.as_ref() != Some(&target) {
                        match self.queue.pop_front() {
                            Some(next) if next == target => self.current = Some(next),
                            _ => {
                                return Err(EngineError::Replay(format!(
                                    "review turn targets `{target}`, which is not the next queued item"
                                )));
                            }
                        }
                    }
                }
                self.turn = *turn;
                self.turn_mode = *next_mode;
                // A graded turn owes the opening question for the next target.
                self.awaiting_tutor_turn = assessed;
                self.active_view = view.clone();
                self.active_question = if assessed {
                    None
                } else {
                    Some(output.question.clone())
                };
            }
            DomainEvent::FsrsUpdated {
                subskill_id,
                credit,
                ..
            } => {
                self.fsrs_touched.insert(subskill_id.clone());
                if matches!(credit, ReviewCredit::Implicit { .. })
                    && !self.implicit_refreshes.contains(subskill_id)
                {
                    self.implicit_refreshes.push(subskill_id.clone());
                }
            }
            DomainEvent::ReviewItemSkipped { subskill_id } => {
                if self.queue.front() != Some(subskill_id) {
                    return Err(EngineError::Replay(format!(
                        "skipped `{subskill_id}` is not the next queued item"
                    )));
                }
                self.queue.pop_front();
                self.skipped.push(subskill_id.clone());
            }
            DomainEvent::MasteryUpdated { .. } => {
                // Durable state lives in the vault via the matching mutations.
            }
            DomainEvent::ReviewItemScored {
                subskill_id,
                passed,
            } => {
                self.results.push(ReviewItemResult {
                    subskill_id: subskill_id.clone(),
                    passed: *passed,
                });
            }
            DomainEvent::SessionPaused { view } => {
                self.paused = true;
                self.active_view = view.clone();
            }
            DomainEvent::SessionResumed { view } => {
                self.paused = false;
                self.active_view = view.clone();
            }
            DomainEvent::ReviewSessionCompleted { view, .. } => {
                self.completed = true;
                self.awaiting_tutor_turn = false;
                self.pending_submission = None;
                self.prereq_check = None;
                self.turn_mode = TurnMode::Normal;
                self.active_view = view.clone();
                self.active_question = None;
            }
            _ => {
                return Err(EngineError::Replay(
                    "event does not belong in a standalone review log".into(),
                ));
            }
        }

        self.last_seq = env.seq;
        Ok(())
    }
}

/// Due items across the vault: `stability > 0` and `due <= now` (a missing
/// `due` counts as due). Lowest retrievability first, then id. Subskills with
/// no topic are skipped because the tutor needs a topic to work in.
pub fn review_queue(dag: &SkillDag, quick: bool, now: DateTime<Utc>) -> Vec<SubskillId> {
    let cap = if quick {
        QUICK_REVIEW_CAP
    } else {
        FULL_REVIEW_CAP
    };
    let mut due: Vec<(f64, &SubskillId)> = dag
        .subskills
        .values()
        .filter(|s| {
            s.fsrs.stability > 0.0 && s.fsrs.due.is_none_or(|d| d <= now) && !s.topics.is_empty()
        })
        .map(|s| (retrievability(&s.fsrs, now), &s.id))
        .collect();
    due.sort_by(|(ra, ia), (rb, ib)| ra.total_cmp(rb).then_with(|| ia.cmp(ib)));
    due.into_iter()
        .take(cap)
        .map(|(_, id)| id.clone())
        .collect()
}

pub fn reduce_review(
    current: Option<&ReviewSessionState>,
    dag: &SkillDag,
    input: EngineInput,
    now: DateTime<Utc>,
) -> Result<ReviewReduceOutput, EngineError> {
    match input {
        EngineInput::Command(Command::StartReview {
            session_id,
            quick,
            scheduler,
        }) => {
            if current.is_some() {
                return Err(EngineError::SessionAlreadyStarted);
            }
            start_review(dag, session_id, quick, scheduler, now)
        }
        other => {
            let state = current.ok_or(EngineError::MissingSessionState)?;
            reduce_active(state, dag, other, now)
        }
    }
}

struct Emitter {
    state: ReviewSessionState,
    now: DateTime<Utc>,
    events: Vec<EventEnvelope>,
    effects: Vec<Effect>,
}

impl Emitter {
    fn new(state: ReviewSessionState, now: DateTime<Utc>) -> Self {
        Self {
            state,
            now,
            events: Vec::new(),
            effects: Vec::new(),
        }
    }

    /// Append an event and fold it into the working state.
    fn emit(&mut self, event: DomainEvent) -> Result<EventSeq, EngineError> {
        let env = EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: self.state.last_seq.next(),
            at: self.now,
            event,
        };
        self.state.apply_event(&env)?;
        let seq = env.seq;
        self.events.push(env);
        Ok(seq)
    }

    fn finish(self) -> ReviewReduceOutput {
        ReviewReduceOutput {
            state: self.state,
            events: self.events,
            effects: self.effects,
        }
    }

    fn emit_fsrs(&mut self, updates: Vec<FsrsUpdate>) -> Result<(), EngineError> {
        for u in updates {
            let seq = self.emit(DomainEvent::FsrsUpdated {
                subskill_id: u.subskill_id.clone(),
                credit: u.credit,
                before: u.before.clone(),
                after: u.after.clone(),
            })?;
            self.effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyFsrsUpdate {
                    session_id: self.state.session_id.clone(),
                    seq,
                    subskill_id: u.subskill_id,
                    before: u.before,
                    after: u.after,
                },
            });
        }
        Ok(())
    }
}

fn topic_of(dag: &SkillDag, id: &SubskillId) -> Option<TopicId> {
    dag.subskills.get(id)?.topics.first().cloned()
}

fn title_of(dag: &SkillDag, id: &SubskillId) -> String {
    dag.subskills
        .get(id)
        .map_or_else(|| id.to_string(), |s| s.title.clone())
}

fn header(
    dag: &SkillDag,
    focus: Option<&SubskillId>,
    mode: TurnMode,
    paused: bool,
) -> WorkspaceHeader {
    WorkspaceHeader {
        topic_id: focus.and_then(|id| topic_of(dag, id)),
        phase: TrackPhase::Review,
        stage: SessionStage::ColdRecall,
        visible_focus: focus.cloned(),
        turn_mode: mode,
        difficulty: DifficultyBias::Standard,
        paused,
    }
}

fn prompt_view(
    dag: &SkillDag,
    focus: &SubskillId,
    mode: TurnMode,
    paused: bool,
    prompt: String,
    explanation: Option<String>,
    timer_seconds: Option<u32>,
) -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: header(dag, Some(focus), mode, paused),
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: prompt,
            scaffold_card: None,
            explanation_card: explanation,
            timer_seconds,
            hint_locked: true,
        },
        last_feedback: None,
    }
}

fn debrief_view(debrief: DebriefSummary, paused: bool) -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: None,
            phase: TrackPhase::Completed,
            stage: SessionStage::Debrief,
            visible_focus: None,
            turn_mode: TurnMode::Normal,
            difficulty: DifficultyBias::Standard,
            paused,
        },
        surface: SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed: false,
        },
        last_feedback: None,
    }
}

fn build_debrief(state: &ReviewSessionState) -> DebriefSummary {
    let total = state.results.len();
    let passed = state.results.iter().filter(|r| r.passed).count();
    if total == 0 {
        return nothing_due_debrief();
    }
    let summary_markdown = format!(
        "Reviewed {total} skill(s): {passed} passed, {} failed. {} prerequisite(s) refreshed by FIRe.",
        total - passed,
        state.implicit_refreshes.len()
    );
    DebriefSummary {
        frontier_gains: state
            .results
            .iter()
            .map(|r| {
                format!(
                    "{}: {}",
                    r.subskill_id,
                    if r.passed { "passed" } else { "failed" }
                )
            })
            .collect(),
        implicit_fire_refreshes: state.implicit_refreshes.clone(),
        newly_recorded_misconceptions: state.misconceptions.clone(),
        summary_markdown,
    }
}

fn tutor_effect(
    state: &ReviewSessionState,
    dag: &SkillDag,
    validation_feedback: Option<String>,
    attempt: u8,
) -> Result<Effect, EngineError> {
    let subskill = state
        .active_subskill()
        .ok_or_else(|| EngineError::Replay("review has no active subskill".into()))?;
    let topic_id =
        topic_of(dag, subskill).ok_or_else(|| EngineError::UnknownSubskill(subskill.clone()))?;
    Ok(Effect::InvokeTutorAgent {
        topic_id,
        subskill_id: Some(subskill.clone()),
        phase: TrackPhase::Review,
        turn_mode: state.turn_mode,
        difficulty: DifficultyBias::Standard,
        failed_attempts: 0,
        reveal_threshold: REVIEW_REVEAL_THRESHOLD,
        scaffolds_used: 0,
        validation_feedback,
        attempt,
        stage: SessionStage::ColdRecall,
        synthesis_targets: Vec::new(),
        next_subskill: None,
    })
}

/// The next queued item worth asking. Items this session already updated are skipped with an
/// event: the one-review-per-day rule would discard a second answer, and FIRe has refreshed them.
fn next_queued(em: &mut Emitter) -> Result<Option<SubskillId>, EngineError> {
    while let Some(front) = em.state.queue.front().cloned() {
        if !em.state.fsrs_touched.contains(&front) {
            return Ok(Some(front));
        }
        em.emit(DomainEvent::ReviewItemSkipped { subskill_id: front })?;
    }
    Ok(None)
}

fn start_review(
    dag: &SkillDag,
    session_id: SessionId,
    quick: bool,
    scheduler: SchedulerConfig,
    now: DateTime<Utc>,
) -> Result<ReviewReduceOutput, EngineError> {
    let queue = review_queue(dag, quick, now);
    let nothing_due = queue.is_empty();
    let view = match queue.first() {
        Some(first) => prompt_view(
            dag,
            first,
            TurnMode::Normal,
            false,
            format!("Reviewing: {}", title_of(dag, first)),
            None,
            None,
        ),
        None => debrief_view(nothing_due_debrief(), false),
    };

    let first_env = EventEnvelope {
        schema_version: EVENT_SCHEMA_VERSION,
        seq: EventSeq::new(1),
        at: now,
        event: DomainEvent::ReviewSessionStarted {
            session_id,
            quick,
            queue,
            scheduler,
            view: view.clone(),
        },
    };
    let state = ReviewSessionState::replay(std::slice::from_ref(&first_env))?;
    let mut em = Emitter::new(state, now);
    em.events.push(first_env);
    em.effects.push(Effect::UpdateUiSurface { view });

    if nothing_due {
        complete(&mut em)?;
    } else {
        em.effects.push(tutor_effect(&em.state, dag, None, 0)?);
    }
    Ok(em.finish())
}

fn nothing_due_debrief() -> DebriefSummary {
    DebriefSummary {
        frontier_gains: Vec::new(),
        implicit_fire_refreshes: Vec::new(),
        newly_recorded_misconceptions: Vec::new(),
        summary_markdown: "Nothing is due for review right now.".into(),
    }
}

fn complete(em: &mut Emitter) -> Result<(), EngineError> {
    let debrief = build_debrief(&em.state);
    let view = debrief_view(debrief.clone(), em.state.paused);
    em.emit(DomainEvent::ReviewSessionCompleted {
        debrief: debrief.clone(),
        view: view.clone(),
    })?;
    if !em.state.results.is_empty() {
        em.effects.push(Effect::PersistVaultMutation {
            mutation: VaultMutation::WriteSessionDebrief {
                session_id: em.state.session_id.clone(),
                debrief,
            },
        });
    }
    em.effects.push(Effect::UpdateUiSurface { view });
    Ok(())
}

fn command_name(input: &EngineInput) -> &'static str {
    match input {
        EngineInput::Command(Command::StartTrack { .. }) => "start_track",
        EngineInput::Command(Command::StartReview { .. }) => "start_review",
        EngineInput::Command(Command::SubmitAnswer { .. }) => "submit_answer",
        EngineInput::Command(Command::PauseSession) => "pause_session",
        EngineInput::Command(Command::ResumeSession) => "resume_session",
        EngineInput::Command(_) => "command",
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated { .. }) => "tutor_turn_generated",
        EngineInput::Runtime(RuntimeEvent::TutorValidationFailed { .. }) => {
            "tutor_validation_failed"
        }
        EngineInput::Runtime(_) => "runtime_event",
    }
}

fn reduce_active(
    state: &ReviewSessionState,
    dag: &SkillDag,
    input: EngineInput,
    now: DateTime<Utc>,
) -> Result<ReviewReduceOutput, EngineError> {
    let name = command_name(&input);
    if state.completed {
        return Err(EngineError::InvalidPhaseForCommand {
            command: name,
            phase: TrackPhase::Completed,
        });
    }
    let mut em = Emitter::new(state.clone(), now);

    match input {
        EngineInput::Command(Command::SubmitAnswer { submission }) => {
            if state.paused {
                return Err(EngineError::SessionPaused);
            }
            if state.pending_submission.is_some() || state.awaiting_tutor_turn {
                return Err(EngineError::TutorTurnPending {
                    command: "submit_answer",
                });
            }
            let subskill = state
                .active_subskill()
                .cloned()
                .ok_or_else(|| EngineError::Replay("review has no active subskill".into()))?;
            em.emit(DomainEvent::LearnerSubmitted {
                turn: state.turn.next(),
                subskill_id: Some(subskill),
                submission,
            })?;
            let effect = tutor_effect(&em.state, dag, None, 0)?;
            em.effects.push(effect);
        }
        EngineInput::Command(Command::PauseSession) => {
            let mut view = state.active_view.clone();
            view.header.paused = true;
            em.emit(DomainEvent::SessionPaused { view: view.clone() })?;
            em.effects.push(Effect::UpdateUiSurface { view });
        }
        EngineInput::Command(Command::ResumeSession) => {
            let mut view = state.active_view.clone();
            view.header.paused = false;
            em.emit(DomainEvent::SessionResumed { view: view.clone() })?;
            em.effects.push(Effect::UpdateUiSurface { view });
        }
        EngineInput::Runtime(RuntimeEvent::TutorValidationFailed { reason, attempt }) => {
            if attempt >= MAX_VALIDATION_RETRIES {
                return Err(EngineError::ValidationRetriesExhausted {
                    attempts: attempt,
                    reason,
                });
            }
            let effect = tutor_effect(state, dag, Some(reason), attempt.saturating_add(1))?;
            em.effects.push(effect);
        }
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated { output }) => {
            handle_tutor_turn(state, dag, *output, now, &mut em)?;
        }
        _ => {
            return Err(EngineError::InvalidPhaseForCommand {
                command: name,
                phase: TrackPhase::Review,
            });
        }
    }
    Ok(em.finish())
}

fn handle_tutor_turn(
    state: &ReviewSessionState,
    dag: &SkillDag,
    mut output: TutorTurnOutput,
    now: DateTime<Utc>,
    em: &mut Emitter,
) -> Result<(), EngineError> {
    if !state.awaiting_tutor_turn {
        return Err(EngineError::InvalidPhaseForCommand {
            command: "tutor_turn_generated",
            phase: TrackPhase::Review,
        });
    }
    let active = state
        .active_subskill()
        .cloned()
        .ok_or_else(|| EngineError::Replay("review has no active subskill".into()))?;

    validate_turn_fields_in_stage_with_language(
        &mut output,
        TrackPhase::Review,
        SessionStage::ColdRecall,
        state.turn_mode,
        0,
        REVIEW_REVEAL_THRESHOLD,
        0,
        state.pending_submission.is_some(),
        topic_of(dag, &active)
            .and_then(|topic_id| dag.topics.get(&topic_id))
            .map(|topic| topic.study_language)
            .unwrap_or_default(),
    )?;

    let Some(submission) = state.pending_submission.clone() else {
        output.verdict = None;
        let timer = match &output.surface {
            SemanticSurface::PromptAndReasonSurface { timer_seconds, .. } => *timer_seconds,
            _ => None,
        };
        let view = prompt_view(
            dag,
            &active,
            state.turn_mode,
            state.paused,
            output.question.clone(),
            None,
            timer,
        );
        commit_turn(em, state, active, state.turn_mode, output, view.clone())?;
        em.effects.push(Effect::UpdateUiSurface { view });
        return Ok(());
    };

    // Graded turn.
    let in_prereq_check = state.prereq_check.is_some();
    if !in_prereq_check && let Some(verdict) = output.verdict.as_mut() {
        validate_suspected_prereq(verdict, dag, &active);
    }
    let verdict = output
        .verdict
        .clone()
        .ok_or(ValidationError::MissingVerdict)?;
    let cfg = &state.scheduler;
    let base = rating_for(verdict.verdict, submission.confidence_pct(), true, false);
    let recalled = base != FsrsRating::Again;

    let next_target: Option<(SubskillId, TurnMode)>;
    if let Some(check) = &state.prereq_check {
        // A pass gives the prerequisite Good (never Easy). A fail demotes it by one.
        let rating = match base {
            FsrsRating::Easy => FsrsRating::Good,
            other => other,
        };
        em.emit_fsrs(schedule_outcome(dag, &check.prereq, rating, now, cfg))?;
        if !recalled && let Some(sub) = dag.subskills.get(&check.prereq) {
            let (before_level, after_level, evidence_cleared) = demote_subskill(sub);
            let seq = em.emit(DomainEvent::MasteryUpdated {
                subskill_id: check.prereq.clone(),
                before_level,
                after_level,
                evidence_added: None,
                evidence_cleared,
            })?;
            em.effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyMasteryUpdate {
                    session_id: state.session_id.clone(),
                    seq,
                    subskill_id: check.prereq.clone(),
                    before_level,
                    after_level,
                    evidence_added: None,
                    evidence_cleared,
                },
            });
        }
        next_target = next_queued(em)?.map(|id| (id, TurnMode::Normal));
    } else {
        em.emit_fsrs(schedule_outcome(dag, &active, base, now, cfg))?;
        em.emit(DomainEvent::ReviewItemScored {
            subskill_id: active.clone(),
            passed: recalled,
        })?;
        // The reviewed skill is never demoted (decision 16). Attribute upward instead.
        let prereq = if recalled {
            None
        } else {
            verdict
                .suspected_weak_prereq
                .clone()
                .or_else(|| nominate_weak_prereq(dag, &active, None, now, cfg))
                .filter(|p| topic_of(dag, p).is_some())
        };
        next_target = match prereq {
            Some(p) => Some((p, TurnMode::PrereqCheck)),
            None => next_queued(em)?.map(|id| (id, TurnMode::Normal)),
        };
    }

    let (scratchpad, answer) = submission.reasoning_and_answer();
    if !scratchpad.trim().is_empty() || !answer.trim().is_empty() {
        em.effects.push(Effect::ExtractBeliefs {
            session_id: state.session_id.clone(),
            turn: state.turn,
            subskill_id: active.clone(),
            scratchpad,
            answer,
            misconceptions: verdict.detected_misconceptions.clone(),
        });
    }

    let explanation = output.explanation_markdown.clone();
    match next_target {
        Some((target, mode)) => {
            let view = prompt_view(
                dag,
                &target,
                mode,
                state.paused,
                format!("Next up: {}", title_of(dag, &target)),
                explanation,
                None,
            );
            commit_turn(em, state, target, mode, output, view.clone())?;
            em.effects.push(Effect::UpdateUiSurface { view });
            let effect = tutor_effect(&em.state, dag, None, 0)?;
            em.effects.push(effect);
        }
        None => {
            // Stay on the reviewed item so replay does not advance the queue.
            let stay = state.current.clone().unwrap_or(active);
            let view = prompt_view(
                dag,
                &stay,
                TurnMode::Normal,
                state.paused,
                "Review complete.".into(),
                explanation,
                None,
            );
            commit_turn(em, state, stay, TurnMode::Normal, output, view)?;
            complete(em)?;
        }
    }
    Ok(())
}

fn commit_turn(
    em: &mut Emitter,
    state: &ReviewSessionState,
    subskill: SubskillId,
    mode: TurnMode,
    output: TutorTurnOutput,
    view: ActiveWorkspaceView,
) -> Result<(), EngineError> {
    em.emit(DomainEvent::TutorTurnCommitted {
        turn: state.turn,
        subskill_id: Some(subskill),
        output: Box::new(output),
        next_phase: TrackPhase::Review,
        next_stage: SessionStage::ColdRecall,
        next_mode: mode,
        failed_attempts: 0,
        scaffolds_used_on_subskill: 0,
        recent_hint_turn: None,
        view,
        awaiting_opener: false,
    })?;
    Ok(())
}
