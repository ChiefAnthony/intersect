use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use intersect_domain::{
    ActiveWorkspaceView, AssessmentVerdict, CheckKind, Command, DebriefSummary,
    DifficultyDirection, DomainError, DomainEvent, EVENT_SCHEMA_VERSION, Effect, EventEnvelope,
    EventSeq, EvidenceRecord, FsrsRating, MasteryLevel, RuntimeEvent, SemanticSurface,
    SessionStage, SkillDag, SkillMapEdge, SkillMapNode, Subskill, SubskillId, TopicId, TrackPhase,
    TurnMode, TurnNumber, TutorTurnOutput, UserSubmission, VaultMutation, VerdictKind,
    WorkspaceHeader, validate_flaw_artifact,
};
use thiserror::Error;

use crate::fsrs::retrievability;
use crate::mastery::{
    MasteryOutcome, demote_subskill, evaluate_mastery_step, evaluate_single_turn, is_unprompted,
    within_hint_window,
};
use crate::pacer::{self, tutor_effect};
use crate::scheduling::{nominate_weak_prereq, rating_for, schedule_outcome};
use crate::state::{MAX_REPAIR_DEPTH, SessionState};
use crate::validation::{
    ValidationError, validate_single_question, validate_suspected_prereq,
    validate_turn_fields_in_stage,
};

pub const MAX_VALIDATION_RETRIES: u8 = 2;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum EngineError {
    #[error(transparent)]
    Domain(#[from] DomainError),
    #[error(transparent)]
    Validation(#[from] ValidationError),
    #[error("session state required for this command")]
    MissingSessionState,
    #[error("session already initialized")]
    SessionAlreadyStarted,
    #[error("command `{command}` is not allowed in phase {phase:?}")]
    InvalidPhaseForCommand {
        command: &'static str,
        phase: TrackPhase,
    },
    #[error("command `{command}` is not allowed in stage {stage:?}")]
    InvalidStageForCommand {
        command: &'static str,
        stage: SessionStage,
    },
    #[error("command `{command}` is not available right now")]
    CommandUnavailable { command: &'static str },
    #[error("session is paused; resume before submitting answers")]
    SessionPaused,
    #[error(
        "command `{command}` is not allowed while a tutor turn is owed for the last submission"
    )]
    TutorTurnPending { command: &'static str },
    #[error("focus is locked: complete the forced retest before changing focus")]
    ForcedRetestLocked,
    #[error("subskill `{0}` not found in active topic")]
    UnknownSubskill(SubskillId),
    #[error("unsupported event schema version {0}")]
    UnsupportedSchemaVersion(u16),
    #[error("non-contiguous event sequence: expected {expected}, got {actual}")]
    NonContiguousSeq {
        expected: EventSeq,
        actual: EventSeq,
    },
    #[error("replay error: {0}")]
    Replay(String),
    #[error("tutor response failed structural validation after {attempts} retries: {reason}")]
    ValidationRetriesExhausted { attempts: u8, reason: String },
    #[error("final exam plan invalid: {0}")]
    InvalidFinalExam(String),
    #[error("flaw spotter artifact invalid: {0}")]
    InvalidArtifact(String),
    #[error("no frontier skill or due review is left to start a study block")]
    NoStudyTargets,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EngineInput {
    Command(Command),
    Runtime(RuntimeEvent),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReduceOutput {
    pub state: SessionState,
    pub events: Vec<EventEnvelope>,
    pub effects: Vec<Effect>,
}

/// Collects the events of one reduce call and projects each onto a scratch copy of the state, so
/// handlers read the state they are building (pacer queues after the tick, stack after a push).
struct EventBuilder {
    next_seq: EventSeq,
    now: DateTime<Utc>,
    events: Vec<EventEnvelope>,
    state: SessionState,
    error: Option<EngineError>,
}

impl EventBuilder {
    fn new(state: &SessionState, now: DateTime<Utc>) -> Self {
        Self {
            next_seq: state.last_seq.next(),
            now,
            events: Vec::new(),
            state: state.clone(),
            error: None,
        }
    }

    fn push(&mut self, event: DomainEvent) -> EventSeq {
        let seq = self.next_seq;
        let env = EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq,
            at: self.now,
            event,
        };
        if self.error.is_none()
            && let Err(err) = self.state.apply_event(&env)
        {
            self.error = Some(err);
        }
        self.events.push(env);
        self.next_seq = self.next_seq.next();
        seq
    }

    fn finish(self) -> Result<(SessionState, Vec<EventEnvelope>), EngineError> {
        match self.error {
            Some(err) => Err(err),
            None => Ok((self.state, self.events)),
        }
    }
}

/// Header for the state's current view. While a surprise review runs, the real mode stays hidden:
/// the focus is still the banner focus and the mode reads `Normal`.
fn header_from(state: &SessionState) -> WorkspaceHeader {
    WorkspaceHeader {
        topic_id: Some(state.topic_id.clone()),
        phase: state.phase,
        stage: state.stage,
        visible_focus: state.active_subskill.clone(),
        turn_mode: if state.surprise.is_some() {
            TurnMode::Normal
        } else {
            state.turn_mode
        },
        difficulty: state.difficulty,
        paused: state.paused,
    }
}

fn build_skill_map_view(
    state: &SessionState,
    dag: &SkillDag,
    proposed_focus: Option<SubskillId>,
    placement_review: bool,
    now: DateTime<Utc>,
) -> ActiveWorkspaceView {
    let frontier = dag.knowledge_frontier(&state.topic_id);
    let topic_nodes = dag.topic_subskills(&state.topic_id);
    let nodes: Vec<SkillMapNode> = topic_nodes
        .iter()
        .map(|s| {
            let level = state
                .diagnostic_estimates
                .get(&s.id)
                .copied()
                .filter(|_| placement_review && s.mastery_level == MasteryLevel::UNSEEN)
                .unwrap_or(s.mastery_level);
            SkillMapNode {
                id: s.id.clone(),
                title: s.title.clone(),
                mastery_level: level,
                target_level: s.target_level,
                retrievability: retrievability(&s.fsrs, now),
                on_frontier: frontier.contains(&s.id),
                active_misconceptions: Vec::new(),
            }
        })
        .collect();

    let mut edges = Vec::new();
    for sub in topic_nodes {
        for prereq in &sub.prerequisites {
            let weight = sub
                .prerequisite_weights
                .get(prereq)
                .map(|w| w.as_f32())
                .unwrap_or(0.5);
            edges.push(SkillMapEdge {
                from: prereq.clone(),
                to: sub.id.clone(),
                weight,
            });
        }
    }

    ActiveWorkspaceView {
        header: header_from(state),
        surface: SemanticSurface::SkillMapSurface {
            nodes,
            edges,
            proposed_focus,
            placement_review,
        },
    }
}

fn dag_with_diagnostic_estimates(
    dag: &SkillDag,
    estimates: &BTreeMap<SubskillId, MasteryLevel>,
) -> SkillDag {
    let mut seeded = dag.clone();
    for (sub_id, est) in estimates {
        if let Some(sub) = seeded.subskills.get_mut(sub_id)
            && sub.mastery_level == MasteryLevel::UNSEEN
            && *est > MasteryLevel::UNSEEN
        {
            sub.mastery_level = *est;
        }
    }
    seeded
}

fn emit_diagnostic_placement_updates(
    state: &SessionState,
    dag: &SkillDag,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) -> SkillDag {
    let mut seeded = dag.clone();
    for (sub_id, &est) in &state.diagnostic_estimates {
        if est == MasteryLevel::UNSEEN {
            continue;
        }
        if let Some(sub) = seeded.subskills.get_mut(sub_id)
            && sub.mastery_level == MasteryLevel::UNSEEN
        {
            let before = sub.mastery_level;
            sub.mastery_level = est;
            let seq = eb.push(DomainEvent::MasteryUpdated {
                subskill_id: sub_id.clone(),
                before_level: before,
                after_level: est,
                evidence_added: None,
                evidence_cleared: false,
            });
            effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyMasteryUpdate {
                    session_id: state.session_id.clone(),
                    seq,
                    subskill_id: sub_id.clone(),
                    before_level: before,
                    after_level: est,
                    evidence_added: None,
                    evidence_cleared: false,
                },
            });
        }
    }
    seeded
}

fn initial_mode_for_subskill(subskill: Option<&Subskill>, target_level: MasteryLevel) -> TurnMode {
    match subskill {
        Some(s) if s.mastery_level <= MasteryLevel::NOVICE => TurnMode::MicroScaffold,
        Some(s)
            if s.mastery_level == MasteryLevel::INDEPENDENT
                && target_level == MasteryLevel::CAN_TEACH =>
        {
            TurnMode::EdgeCaseProbe
        }
        _ => TurnMode::Normal,
    }
}

fn prompt_view(header: WorkspaceHeader, text: String, hint_locked: bool) -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header,
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: text,
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked,
        },
    }
}

pub fn reduce(
    current: Option<&SessionState>,
    dag: &SkillDag,
    input: EngineInput,
    now: DateTime<Utc>,
) -> Result<ReduceOutput, EngineError> {
    match input {
        EngineInput::Command(Command::StartTrack {
            session_id,
            topic_prompt,
            target_level,
            reveal_threshold,
            ambiguous_intent,
            scheduler,
        }) => {
            if current.is_some() {
                return Err(EngineError::SessionAlreadyStarted);
            }
            let topic_id = TopicId::from_title(&topic_prompt)?;
            let phase = if ambiguous_intent {
                TrackPhase::IntentGuard
            } else {
                TrackPhase::CurriculumMapping
            };
            let surface = if ambiguous_intent {
                SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: format!(
                        "Do you want a quick direct answer about \"{}\", or a full mastery track?",
                        topic_prompt
                    ),
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: true,
                }
            } else {
                SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: format!(
                        "Mapping prerequisite curriculum for \"{}\"...",
                        topic_prompt
                    ),
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: true,
                }
            };
            let view = ActiveWorkspaceView {
                header: WorkspaceHeader {
                    topic_id: Some(topic_id.clone()),
                    phase,
                    stage: SessionStage::FrontierClimb,
                    visible_focus: None,
                    turn_mode: TurnMode::Normal,
                    difficulty: Default::default(),
                    paused: false,
                },
                surface,
            };

            let events = vec![EventEnvelope {
                schema_version: EVENT_SCHEMA_VERSION,
                seq: EventSeq::ZERO.next(),
                at: now,
                event: DomainEvent::SessionStarted {
                    session_id,
                    topic_id: topic_id.clone(),
                    topic_title: topic_prompt.clone(),
                    target_level,
                    reveal_threshold: reveal_threshold.clamp(2, 3),
                    initial_prompt: topic_prompt.clone(),
                    ambiguous_intent,
                    scheduler,
                    view: view.clone(),
                },
            }];

            let state = SessionState::replay(&events)?;
            let mut effects = vec![Effect::UpdateUiSurface { view }];
            if !ambiguous_intent {
                effects.push(Effect::GenerateCurriculum {
                    topic_id,
                    topic_prompt,
                    target_level,
                });
            }
            Ok(ReduceOutput {
                state,
                events,
                effects,
            })
        }
        other => {
            let state = current.ok_or(EngineError::MissingSessionState)?;
            reduce_active(state, dag, other, now)
        }
    }
}

fn reduce_active(
    state: &SessionState,
    dag: &SkillDag,
    input: EngineInput,
    now: DateTime<Utc>,
) -> Result<ReduceOutput, EngineError> {
    let mut eb = EventBuilder::new(state, now);
    let mut effects = Vec::new();

    match input {
        EngineInput::Command(Command::StartTrack { .. }) => {
            return Err(EngineError::SessionAlreadyStarted);
        }

        EngineInput::Command(Command::ConfirmIntent { mastery_track }) => {
            if state.phase != TrackPhase::IntentGuard {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "confirm_intent",
                    phase: state.phase,
                });
            }
            let (next_phase, surface) = if mastery_track {
                (
                    TrackPhase::CurriculumMapping,
                    SemanticSurface::PromptAndReasonSurface {
                        prompt_markdown: format!(
                            "Mapping prerequisite curriculum for \"{}\"...",
                            state.topic_title
                        ),
                        scaffold_card: None,
                        explanation_card: None,
                        timer_seconds: None,
                        hint_locked: true,
                    },
                )
            } else {
                (
                    TrackPhase::Completed,
                    SemanticSurface::SessionDebriefSurface {
                        debrief: DebriefSummary {
                            frontier_gains: Vec::new(),
                            implicit_fire_refreshes: Vec::new(),
                            newly_recorded_misconceptions: Vec::new(),
                            summary_markdown: "Exited before mastery track initialization (quick answer selected).".into(),
                        },
                        track_completed: true,
                    },
                )
            };
            let mut header = header_from(state);
            header.phase = next_phase;
            let view = ActiveWorkspaceView { header, surface };
            eb.push(DomainEvent::IntentResolved {
                chosen_mastery_track: mastery_track,
                next_phase,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
            if mastery_track {
                effects.push(Effect::GenerateCurriculum {
                    topic_id: state.topic_id.clone(),
                    topic_prompt: state.topic_title.clone(),
                    target_level: state.target_level,
                });
            }
        }

        EngineInput::Runtime(RuntimeEvent::CurriculumMapped { mut curriculum }) => {
            if state.phase != TrackPhase::CurriculumMapping {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "curriculum_mapped",
                    phase: state.phase,
                });
            }
            curriculum.topic_id = state.topic_id.clone();
            if !(4..=10).contains(&curriculum.subskills.len()) {
                return Err(DomainError::InvalidCurriculumSize(curriculum.subskills.len()).into());
            }

            // Reject duplicate slugs within the architect's response.
            let mut seen = BTreeSet::new();
            let mut proposed_edges: BTreeMap<SubskillId, Vec<SubskillId>> = BTreeMap::new();
            for sub in &curriculum.subskills {
                if !seen.insert(sub.id.clone()) {
                    return Err(DomainError::DuplicateSubskill(sub.id.to_string()).into());
                }
                proposed_edges.insert(sub.id.clone(), sub.prerequisites.clone());
            }

            // Validate acyclicity across the entire vault DAG union.
            dag.validate_acyclic_union(&proposed_edges)?;

            let subskill_ids: Vec<SubskillId> =
                curriculum.subskills.iter().map(|s| s.id.clone()).collect();
            let initial_frontier: Vec<SubskillId> = curriculum
                .subskills
                .iter()
                .filter(|s| s.prerequisites.is_empty())
                .map(|s| s.id.clone())
                .collect();
            let first_subskill = initial_frontier
                .first()
                .cloned()
                .unwrap_or_else(|| subskill_ids[0].clone());
            let diagnostic_target_turns = curriculum.subskills.len().clamp(3, 5) as u8;

            let mut header = header_from(state);
            header.phase = TrackPhase::Diagnostic;
            header.visible_focus = Some(first_subskill.clone());
            let view = prompt_view(
                header,
                "Starting placement diagnostic (no hints or teaching).".into(),
                true,
            );

            eb.push(DomainEvent::CurriculumMapped {
                topic_id: curriculum.topic_id.clone(),
                subskill_ids,
                initial_frontier,
                diagnostic_target_turns,
                active_subskill: first_subskill,
                view: view.clone(),
            });

            effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::MergeCurriculum(curriculum),
            });
            effects.push(Effect::UpdateUiSurface { view });
            effects.push(tutor_effect(&eb.state, None, 0));
        }

        EngineInput::Command(Command::ConfirmPlacement { override_focus }) => {
            if state.phase != TrackPhase::PlacementReview {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "confirm_placement",
                    phase: state.phase,
                });
            }
            let seeded_dag = emit_diagnostic_placement_updates(state, dag, &mut eb, &mut effects);
            let focus = match override_focus {
                Some(ref chosen) => {
                    if !state.topic_subskills.contains(chosen)
                        && !seeded_dag.subskills.contains_key(chosen)
                    {
                        return Err(EngineError::UnknownSubskill(chosen.clone()));
                    }
                    chosen.clone()
                }
                None => seeded_dag
                    .knowledge_frontier(&state.topic_id)
                    .into_iter()
                    .next()
                    .or_else(|| state.topic_subskills.first().cloned())
                    .ok_or_else(|| EngineError::Replay("topic has no subskills".into()))?,
            };
            let next_mode =
                initial_mode_for_subskill(seeded_dag.subskills.get(&focus), state.target_level);
            let mut header = header_from(state);
            header.phase = TrackPhase::DeepStudySession;
            header.visible_focus = Some(focus.clone());
            header.turn_mode = next_mode;
            let view = prompt_view(
                header,
                format!("Entering deep study on `{}`...", focus),
                false,
            );

            eb.push(DomainEvent::PlacementConfirmed {
                focus_subskill: focus.clone(),
                overridden: override_focus.is_some(),
                next_phase: TrackPhase::DeepStudySession,
                next_mode,
                view,
            });
            start_block(&mut eb, &mut effects, &seeded_dag, Some(&focus), now)?;
        }

        EngineInput::Command(Command::OverrideFocus { subskill_id }) => {
            if !matches!(
                state.phase,
                TrackPhase::PlacementReview | TrackPhase::DeepStudySession
            ) {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "override_focus",
                    phase: state.phase,
                });
            }
            if state.turn_mode == TurnMode::ForcedRetest {
                return Err(EngineError::ForcedRetestLocked);
            }
            if state.pending_submission.is_some() || state.awaiting_tutor_turn {
                return Err(EngineError::TutorTurnPending {
                    command: "override_focus",
                });
            }
            if state.surprise.is_some() {
                return Err(EngineError::CommandUnavailable {
                    command: "override_focus",
                });
            }
            if state.phase == TrackPhase::DeepStudySession
                && state.stage != SessionStage::FrontierClimb
            {
                return Err(EngineError::InvalidStageForCommand {
                    command: "override_focus",
                    stage: state.stage,
                });
            }
            let effective_dag = if state.phase == TrackPhase::PlacementReview {
                emit_diagnostic_placement_updates(state, dag, &mut eb, &mut effects)
            } else {
                dag.clone()
            };
            if !state.topic_subskills.contains(&subskill_id)
                && !effective_dag.subskills.contains_key(&subskill_id)
            {
                return Err(EngineError::UnknownSubskill(subskill_id));
            }
            // Moving focus abandons any repair detour in flight.
            for frame in state.repair_stack.iter().rev() {
                eb.push(DomainEvent::RepairPopped {
                    origin: frame.origin.clone(),
                });
            }
            let next_mode = initial_mode_for_subskill(
                effective_dag.subskills.get(&subskill_id),
                state.target_level,
            );
            let mut header = header_from(state);
            header.phase = TrackPhase::DeepStudySession;
            header.visible_focus = Some(subskill_id.clone());
            header.turn_mode = next_mode;
            let view = prompt_view(
                header,
                format!("Shifting focus to `{}`...", subskill_id),
                false,
            );
            eb.push(DomainEvent::PlacementConfirmed {
                focus_subskill: subskill_id.clone(),
                overridden: true,
                next_phase: TrackPhase::DeepStudySession,
                next_mode,
                view: view.clone(),
            });
            if state.phase == TrackPhase::PlacementReview {
                start_block(
                    &mut eb,
                    &mut effects,
                    &effective_dag,
                    Some(&subskill_id),
                    now,
                )?;
            } else {
                effects.push(Effect::UpdateUiSurface { view });
                effects.push(tutor_effect(&eb.state, None, 0));
            }
        }

        EngineInput::Command(Command::SubmitAnswer { submission }) => {
            if state.paused {
                return Err(EngineError::SessionPaused);
            }
            if !matches!(
                state.phase,
                TrackPhase::Diagnostic | TrackPhase::DeepStudySession | TrackPhase::FinalAssessment
            ) {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "submit_answer",
                    phase: state.phase,
                });
            }
            if state.phase == TrackPhase::DeepStudySession && state.stage == SessionStage::Debrief {
                return Err(EngineError::InvalidStageForCommand {
                    command: "submit_answer",
                    stage: state.stage,
                });
            }

            if state.pending_submission.is_some() || state.awaiting_tutor_turn {
                return Err(EngineError::TutorTurnPending {
                    command: "submit_answer",
                });
            }

            let next_turn = state.turn.next();
            eb.push(DomainEvent::LearnerSubmitted {
                turn: next_turn,
                subskill_id: pacer::tutor_context(state).subskill_id,
                submission,
            });
            effects.push(tutor_effect(&eb.state, None, 0));
        }

        EngineInput::Runtime(RuntimeEvent::TutorValidationFailed { reason, attempt }) => {
            if attempt >= MAX_VALIDATION_RETRIES {
                return Err(EngineError::ValidationRetriesExhausted {
                    attempts: attempt,
                    reason,
                });
            }
            effects.push(tutor_effect(state, Some(reason), attempt.saturating_add(1)));
        }

        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated { mut output }) => {
            let validation_stage = if state.repair_stack.is_empty() {
                state.stage
            } else {
                SessionStage::FrontierClimb
            };
            validate_turn_fields_in_stage(
                &mut output,
                state.phase,
                validation_stage,
                state.turn_mode,
                state.failed_attempts,
                state.reveal_threshold,
                state.scaffolds_used_on_subskill,
                state.pending_submission.is_some(),
            )?;

            // Deep-study handlers validate the nominated prerequisite against the skill they assess.
            if state.phase != TrackPhase::DeepStudySession
                && let (Some(verdict), Some(sub_id)) =
                    (output.verdict.as_mut(), state.active_subskill.as_ref())
            {
                validate_suspected_prereq(verdict, dag, sub_id);
            }

            gate_flaw_spotter_verdict(state, &mut output);
            let belief_job = belief_extraction_effect(state, &output);

            match state.phase {
                TrackPhase::Diagnostic => {
                    handle_diagnostic_turn(state, dag, *output, now, &mut eb, &mut effects)?;
                }
                TrackPhase::DeepStudySession => {
                    let mut cx = TurnCx {
                        state,
                        now,
                        eb: &mut eb,
                        effects: &mut effects,
                        work: dag.clone(),
                    };
                    handle_deep_study_turn(&mut cx, *output)?;
                }
                TrackPhase::FinalAssessment => {
                    handle_final_assessment_turn(state, dag, *output, now, &mut eb, &mut effects)?;
                }
                _ => {
                    return Err(EngineError::InvalidPhaseForCommand {
                        command: "tutor_turn_generated",
                        phase: state.phase,
                    });
                }
            }
            effects.extend(belief_job);
        }

        EngineInput::Runtime(RuntimeEvent::FinalExamGenerated { plan }) => {
            if state.phase != TrackPhase::DeepStudySession {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "final_exam_generated",
                    phase: state.phase,
                });
            }
            let covered: BTreeSet<&SubskillId> = plan
                .items
                .iter()
                .flat_map(|i| i.target_subskills.iter())
                .collect();
            for req in &state.topic_subskills {
                if !covered.contains(req) {
                    return Err(EngineError::InvalidFinalExam(format!(
                        "missing item covering subskill `{}`",
                        req
                    )));
                }
            }
            if !plan.items.iter().any(|i| i.integrative) {
                return Err(EngineError::InvalidFinalExam(
                    "final exam must include at least one multi-subskill integrative item".into(),
                ));
            }
            for item in &plan.items {
                if let Some(bad) = item
                    .target_subskills
                    .iter()
                    .find(|t| !state.topic_subskills.contains(t))
                {
                    return Err(EngineError::InvalidFinalExam(format!(
                        "item targets unknown subskill `{bad}`"
                    )));
                }
                if item.integrative && item.target_subskills.len() < 2 {
                    return Err(EngineError::InvalidFinalExam(
                        "integrative item must target at least two subskills".into(),
                    ));
                }
                validate_single_question(&item.prompt)
                    .map_err(|e| EngineError::InvalidFinalExam(format!("item prompt: {e}")))?;
            }

            let first_prompt = plan.items[0].prompt.clone();
            let first_sub = plan.items[0].target_subskills.first().cloned();
            let mut header = header_from(state);
            header.phase = TrackPhase::FinalAssessment;
            header.visible_focus = first_sub;
            header.turn_mode = TurnMode::Normal;
            let view = prompt_view(header, first_prompt, true);

            eb.push(DomainEvent::FinalAssessmentQueued {
                items: plan.items,
                next_phase: TrackPhase::FinalAssessment,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Runtime(RuntimeEvent::ArtifactAuthored { artifact }) => {
            // The artifact only makes sense as a follow-up to a committed FrontierClimb turn.
            if state.phase != TrackPhase::DeepStudySession
                || state.stage != SessionStage::FrontierClimb
                || state.surprise.is_some()
                || state.pending_submission.is_some()
                || state.awaiting_tutor_turn
            {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "artifact_authored",
                    phase: state.phase,
                });
            }
            validate_flaw_artifact(&artifact).map_err(EngineError::InvalidArtifact)?;
            let view = ActiveWorkspaceView {
                header: header_from(state),
                surface: SemanticSurface::FlawSpotterSurface {
                    numbered_artifact: artifact.numbered_artifact.clone(),
                    language_or_domain: artifact.language_or_domain.clone(),
                    prompt_question: artifact.prompt_question.clone(),
                },
            };
            // The answer key travels in the event only. The view never carries it.
            eb.push(DomainEvent::FlawSpotterPresented {
                artifact,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Command(Command::ShowProgress) => {
            let proposed = dag.knowledge_frontier(&state.topic_id).into_iter().next();
            let view = build_skill_map_view(
                state,
                dag,
                proposed,
                state.phase == TrackPhase::PlacementReview,
                now,
            );
            eb.push(DomainEvent::ProgressViewed { view: view.clone() });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Command(Command::ReturnToStudy) => {
            let restored = state
                .previous_study_view
                .clone()
                .unwrap_or_else(|| state.active_view.clone());
            eb.push(DomainEvent::ReturnedToStudy {
                view: restored.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view: restored });
        }

        EngineInput::Command(Command::SetDifficulty { direction }) => {
            let difficulty = match direction {
                DifficultyDirection::Harder => state.difficulty.harder(),
                DifficultyDirection::Easier => state.difficulty.easier(),
            };
            eb.push(DomainEvent::DifficultyChanged { difficulty });
        }

        EngineInput::Command(Command::JustTellMe) => {
            if state.paused {
                return Err(EngineError::SessionPaused);
            }
            if state.phase != TrackPhase::DeepStudySession {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "just_tell_me",
                    phase: state.phase,
                });
            }
            if state.surprise.is_some() {
                return Err(EngineError::CommandUnavailable {
                    command: "just_tell_me",
                });
            }
            if state.stage != SessionStage::FrontierClimb {
                return Err(EngineError::InvalidStageForCommand {
                    command: "just_tell_me",
                    stage: state.stage,
                });
            }
            let sub_id = state
                .active_subskill
                .clone()
                .ok_or_else(|| EngineError::Replay("no active subskill for just_tell_me".into()))?;
            eb.push(DomainEvent::JustTellMeInvoked {
                subskill_id: sub_id,
                next_mode: TurnMode::JustTellMe,
            });
            effects.push(tutor_effect(&eb.state, None, 0));
        }

        EngineInput::Command(Command::PauseSession) => {
            let mut view = state.active_view.clone();
            view.header.paused = true;
            eb.push(DomainEvent::SessionPaused { view: view.clone() });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Command(Command::ResumeSession) => {
            let mut view = state.active_view.clone();
            view.header.paused = false;
            eb.push(DomainEvent::SessionResumed { view: view.clone() });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Command(Command::StartNextBlock) => {
            require_debrief(state, "start_next_block")?;
            if state.paused {
                return Err(EngineError::SessionPaused);
            }
            start_block(&mut eb, &mut effects, dag, None, now)?;
        }

        EngineInput::Command(Command::EndBlock) => {
            require_debrief(state, "end_block")?;
            let mut view = state.active_view.clone();
            view.header.paused = true;
            eb.push(DomainEvent::SessionPaused { view: view.clone() });
            effects.push(Effect::UpdateUiSurface { view });
        }

        // Standalone review sessions run through `reduce_review`.
        EngineInput::Command(Command::StartReview { .. }) => {
            return Err(EngineError::InvalidPhaseForCommand {
                command: "start_review",
                phase: state.phase,
            });
        }
    }

    let (next_state, events) = eb.finish()?;
    Ok(ReduceOutput {
        state: next_state,
        events,
        effects,
    })
}

fn require_debrief(state: &SessionState, command: &'static str) -> Result<(), EngineError> {
    if state.phase != TrackPhase::DeepStudySession {
        return Err(EngineError::InvalidPhaseForCommand {
            command,
            phase: state.phase,
        });
    }
    if state.stage != SessionStage::Debrief || state.pacer.block == 0 {
        return Err(EngineError::InvalidStageForCommand {
            command,
            stage: state.stage,
        });
    }
    Ok(())
}

/// Opens block `previous + 1`: builds the cold-recall queue and frontier targets, announces the
/// block, and asks the tutor for its first question. `dag` already holds placement estimates.
fn start_block(
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
    dag: &SkillDag,
    placement_focus: Option<&SubskillId>,
    now: DateTime<Utc>,
) -> Result<(), EngineError> {
    let cfg = eb.state.scheduler.clone();
    let topic = eb.state.topic_id.clone();
    let cold_queue = pacer::cold_recall_queue(dag, &topic, now, &cfg);
    let targets = pacer::frontier_targets(dag, &topic, placement_focus);
    let stage = pacer::initial_stage(&cold_queue);
    let focus = cold_queue
        .first()
        .or(targets.first())
        .cloned()
        .ok_or(EngineError::NoStudyTargets)?;
    let turn_mode = if stage == SessionStage::FrontierClimb {
        initial_mode_for_subskill(dag.subskills.get(&focus), eb.state.target_level)
    } else {
        TurnMode::Normal
    };
    let block = eb.state.pacer.block.saturating_add(1);

    let mut header = header_from(&eb.state);
    header.phase = TrackPhase::DeepStudySession;
    header.stage = stage;
    header.visible_focus = Some(focus.clone());
    header.turn_mode = turn_mode;
    header.paused = false;
    let intro = match stage {
        SessionStage::ColdRecall => format!(
            "Block {block}: cold recall first. Answer from memory, no hints ({} item(s)).",
            cold_queue.len()
        ),
        _ => format!("Block {block}: frontier climb on `{focus}`."),
    };
    let view = prompt_view(header, intro, stage == SessionStage::ColdRecall);
    eb.push(DomainEvent::StudyBlockStarted {
        block,
        cold_recall_queue: cold_queue,
        frontier_targets: targets,
        view: view.clone(),
    });
    effects.push(Effect::UpdateUiSurface { view });
    effects.push(tutor_effect(&eb.state, None, 0));
    Ok(())
}

/// A FlawSpotter submission that touches no flaw span is wrong whatever the tutor says. The check
/// kind is always flaw detection. The tutor still grades the explanation when a span matched.
fn gate_flaw_spotter_verdict(state: &SessionState, output: &mut TutorTurnOutput) {
    let (Some(key), Some(UserSubmission::FlawSpotter { selected_spans, .. }), Some(verdict)) = (
        state.pending_flaw_key.as_ref(),
        state.pending_submission.as_ref(),
        output.verdict.as_mut(),
    ) else {
        return;
    };
    verdict.check_kind = CheckKind::FlawDetection;
    if !pacer::flaw_spans_overlap(selected_spans, &key.flaw_spans) {
        verdict.verdict = VerdictKind::Incorrect;
    }
}

/// `ExtractBeliefs` for an assessed turn with something to extract from.
fn belief_extraction_effect(state: &SessionState, output: &TutorTurnOutput) -> Option<Effect> {
    let submission = state.pending_submission.as_ref()?;
    let verdict = output.verdict.as_ref()?;
    let subskill_id = pacer::tutor_context(state).subskill_id?;
    let (scratchpad, answer) = submission.reasoning_and_answer();
    if scratchpad.trim().is_empty() && answer.trim().is_empty() {
        return None;
    }
    Some(Effect::ExtractBeliefs {
        session_id: state.session_id.clone(),
        turn: state.turn,
        subskill_id,
        scratchpad,
        answer,
        misconceptions: verdict.detected_misconceptions.clone(),
    })
}

/// Records one explicit FSRS review (and its FIRe fan-out) outside the deep-study pacer.
/// Diagnostic and final-exam answers are unassisted recalls, so they must seed and refresh FSRS:
/// otherwise a skill placed at or passed to target keeps stability 0 and never enters review.
fn record_fsrs_review(
    state: &SessionState,
    dag: &SkillDag,
    id: &SubskillId,
    rating: FsrsRating,
    now: DateTime<Utc>,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) {
    for update in schedule_outcome(dag, id, rating, now, &state.scheduler) {
        let seq = eb.push(DomainEvent::FsrsUpdated {
            subskill_id: update.subskill_id.clone(),
            credit: update.credit.clone(),
            before: update.before.clone(),
            after: update.after.clone(),
        });
        effects.push(Effect::PersistVaultMutation {
            mutation: VaultMutation::ApplyFsrsUpdate {
                session_id: state.session_id.clone(),
                seq,
                subskill_id: update.subskill_id,
                before: update.before,
                after: update.after,
            },
        });
    }
}

fn handle_diagnostic_turn(
    state: &SessionState,
    dag: &SkillDag,
    output: TutorTurnOutput,
    now: DateTime<Utc>,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) -> Result<(), EngineError> {
    let sub_id = state
        .active_subskill
        .clone()
        .or_else(|| state.topic_subskills.first().cloned())
        .ok_or_else(|| EngineError::Replay("diagnostic requires an active subskill".into()))?;

    // Opening diagnostic question (before any learner submission).
    if state.pending_submission.is_none() && state.diagnostic_completed_turns == 0 {
        let mut header = header_from(state);
        header.phase = TrackPhase::Diagnostic;
        header.visible_focus = Some(sub_id.clone());
        let view = prompt_view(header, output.question.clone(), true);
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: state.turn,
            subskill_id: Some(sub_id),
            output: Box::new(output),
            next_phase: TrackPhase::Diagnostic,
            next_stage: SessionStage::FrontierClimb,
            next_mode: TurnMode::Normal,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: None,
            view: view.clone(),
        });
        effects.push(Effect::UpdateUiSurface { view });
        return Ok(());
    }

    let mut estimates = state.diagnostic_estimates.clone();
    let conf = state
        .pending_submission
        .as_ref()
        .map(|s| s.confidence_pct().as_u8())
        .unwrap_or(0);
    let est = match output.verdict.as_ref().map(|v| v.verdict) {
        Some(VerdictKind::Correct) if conf >= 80 => MasteryLevel::INDEPENDENT,
        Some(VerdictKind::Correct) => MasteryLevel::DEVELOPING,
        Some(VerdictKind::Partial) => MasteryLevel::NOVICE,
        _ => MasteryLevel::UNSEEN,
    };
    estimates.insert(sub_id.clone(), est);
    // Only an answer that shows some memory seeds FSRS; an unknown skill has nothing to schedule.
    if est > MasteryLevel::UNSEEN
        && let (Some(verdict), Some(submission)) =
            (output.verdict.as_ref(), state.pending_submission.as_ref())
    {
        let rating = rating_for(verdict.verdict, submission.confidence_pct(), true, false);
        record_fsrs_review(state, dag, &sub_id, rating, now, eb, effects);
    }

    let completed = state.diagnostic_completed_turns.saturating_add(1);
    let done = completed >= state.diagnostic_target_turns;
    let next_phase = if done {
        TrackPhase::PlacementReview
    } else {
        TrackPhase::Diagnostic
    };

    let next_subskill = if !done && !state.topic_subskills.is_empty() {
        Some(state.topic_subskills[(completed as usize) % state.topic_subskills.len()].clone())
    } else {
        Some(sub_id.clone())
    };

    let view = if done {
        let mut temp_state = state.clone();
        temp_state.phase = TrackPhase::PlacementReview;
        temp_state.diagnostic_estimates = estimates.clone();
        let seeded_dag = dag_with_diagnostic_estimates(dag, &estimates);
        let proposed = seeded_dag
            .knowledge_frontier(&state.topic_id)
            .into_iter()
            .next()
            .or_else(|| state.topic_subskills.first().cloned());
        build_skill_map_view(&temp_state, &seeded_dag, proposed, true, now)
    } else {
        let mut header = header_from(state);
        header.phase = TrackPhase::Diagnostic;
        header.visible_focus = next_subskill.clone();
        prompt_view(header, output.question.clone(), true)
    };

    eb.push(DomainEvent::DiagnosticTurnRecorded {
        turn: state.turn,
        subskill_id: sub_id,
        completed_diagnostic_turns: completed,
        estimates,
        next_phase,
        view: view.clone(),
    });
    eb.push(DomainEvent::TutorTurnCommitted {
        turn: state.turn,
        subskill_id: next_subskill,
        output: Box::new(output),
        next_phase,
        next_stage: SessionStage::FrontierClimb,
        next_mode: TurnMode::Normal,
        failed_attempts: 0,
        scaffolds_used_on_subskill: 0,
        recent_hint_turn: None,
        view: view.clone(),
    });
    effects.push(Effect::UpdateUiSurface { view });
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Deep study
// ---------------------------------------------------------------------------------------------

/// Working context for one deep-study tutor turn. `work` is a copy of the vault DAG that every
/// mastery and FSRS update is applied to, so later logic in the same reduce sees them.
struct TurnCx<'a> {
    state: &'a SessionState,
    now: DateTime<Utc>,
    eb: &'a mut EventBuilder,
    effects: &'a mut Vec<Effect>,
    work: SkillDag,
}

/// What the committed view shows.
enum CommitSurface {
    /// The tutor's own question and cards.
    Tutor,
    /// A transition notice. The commit carries no question; the tutor owes an opener.
    Transition(String),
    /// A notice that keeps the tutor's question in the event (final exam hand-off).
    Notice(String),
    /// Return to a view the learner already saw (silent surprise return).
    Resume(SemanticSurface),
}

struct CommitPlan {
    subskill: SubskillId,
    visible_focus: SubskillId,
    next_mode: TurnMode,
    next_stage: SessionStage,
    failed_attempts: u8,
    scaffolds_used: u8,
    hint_turn: Option<TurnNumber>,
    surface: CommitSurface,
}

impl TurnCx<'_> {
    fn mastery(
        &mut self,
        id: &SubskillId,
        before: MasteryLevel,
        after: MasteryLevel,
        evidence_added: Option<EvidenceRecord>,
        evidence_cleared: bool,
    ) {
        let seq = self.eb.push(DomainEvent::MasteryUpdated {
            subskill_id: id.clone(),
            before_level: before,
            after_level: after,
            evidence_added: evidence_added.clone(),
            evidence_cleared,
        });
        self.effects.push(Effect::PersistVaultMutation {
            mutation: VaultMutation::ApplyMasteryUpdate {
                session_id: self.state.session_id.clone(),
                seq,
                subskill_id: id.clone(),
                before_level: before,
                after_level: after,
                evidence_added: evidence_added.clone(),
                evidence_cleared,
            },
        });
        if let Some(sub) = self.work.subskills.get_mut(id) {
            sub.mastery_level = after;
            if evidence_cleared {
                sub.evidence_at_current_level.clear();
            } else if let Some(ev) = evidence_added {
                sub.evidence_at_current_level.push(ev);
            }
        }
    }

    /// Records a mastery step's level and evidence change when it has one.
    fn apply_outcome(&mut self, id: &SubskillId, outcome: &MasteryOutcome) {
        if outcome.after_level != outcome.before_level
            || outcome.evidence_added.is_some()
            || outcome.evidence_cleared
        {
            self.mastery(
                id,
                outcome.before_level,
                outcome.after_level,
                outcome.evidence_added.clone(),
                outcome.evidence_cleared,
            );
        }
    }

    /// One explicit review plus its FIRe fan-out. Empty when the skill was already reviewed today.
    fn fsrs(&mut self, id: &SubskillId, rating: FsrsRating) {
        let cfg = self.state.scheduler.clone();
        for update in schedule_outcome(&self.work, id, rating, self.now, &cfg) {
            let seq = self.eb.push(DomainEvent::FsrsUpdated {
                subskill_id: update.subskill_id.clone(),
                credit: update.credit.clone(),
                before: update.before.clone(),
                after: update.after.clone(),
            });
            self.effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyFsrsUpdate {
                    session_id: self.state.session_id.clone(),
                    seq,
                    subskill_id: update.subskill_id.clone(),
                    before: update.before,
                    after: update.after.clone(),
                },
            });
            if let Some(sub) = self.work.subskills.get_mut(&update.subskill_id) {
                sub.fsrs = update.after;
            }
        }
    }

    /// Demotes `id` one level, recording the change when something moved.
    fn demote(&mut self, id: &SubskillId) -> Option<MasteryLevel> {
        let sub = self.work.subskills.get(id)?;
        let (before, after, cleared) = demote_subskill(sub);
        if before != after || !sub.evidence_at_current_level.is_empty() {
            self.mastery(id, before, after, None, cleared);
        }
        Some(before)
    }

    fn commit(&mut self, turn: TurnNumber, mut output: TutorTurnOutput, plan: CommitPlan) {
        let mut header = header_from(&self.eb.state);
        header.phase = TrackPhase::DeepStudySession;
        header.stage = plan.next_stage;
        header.visible_focus = Some(plan.visible_focus);
        header.turn_mode = if self.eb.state.surprise.is_some() {
            TurnMode::Normal
        } else {
            plan.next_mode
        };
        let hint_locked = matches!(
            plan.next_mode,
            TurnMode::DevilsAdvocate | TurnMode::ForcedRetest | TurnMode::EdgeCaseProbe
        ) || matches!(
            plan.next_stage,
            SessionStage::ColdRecall | SessionStage::CompressedSynthesis
        );
        let surface = match plan.surface {
            CommitSurface::Tutor => match &output.surface {
                SemanticSurface::PromptAndReasonSurface { timer_seconds, .. } => {
                    SemanticSurface::PromptAndReasonSurface {
                        prompt_markdown: output.question.clone(),
                        scaffold_card: output.scaffold_markdown.clone(),
                        explanation_card: output.explanation_markdown.clone(),
                        timer_seconds: *timer_seconds,
                        hint_locked,
                    }
                }
                other => other.clone(),
            },
            CommitSurface::Transition(text) => {
                let surface = SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: text,
                    scaffold_card: output.scaffold_markdown.clone(),
                    explanation_card: output.explanation_markdown.clone(),
                    timer_seconds: None,
                    hint_locked: true,
                };
                output.question.clear();
                surface
            }
            CommitSurface::Notice(text) => SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: text,
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: true,
            },
            CommitSurface::Resume(surface) => surface,
        };
        let view = ActiveWorkspaceView { header, surface };
        self.eb.push(DomainEvent::TutorTurnCommitted {
            turn,
            subskill_id: Some(plan.subskill),
            output: Box::new(output),
            next_phase: TrackPhase::DeepStudySession,
            next_stage: plan.next_stage,
            next_mode: plan.next_mode,
            failed_attempts: plan.failed_attempts,
            scaffolds_used_on_subskill: plan.scaffolds_used,
            recent_hint_turn: plan.hint_turn,
            view: view.clone(),
        });
        self.effects.push(Effect::UpdateUiSurface { view });
    }

    /// Asks the tutor for whatever the (projected) state now owes.
    fn ask_tutor(&mut self) {
        self.effects.push(tutor_effect(&self.eb.state, None, 0));
    }
}

/// Scaffold bookkeeping shared by every turn: a scaffold in the output uses up the one allowed
/// scaffold and opens the hint window. The single MicroScaffold then hands over to Socratic probing.
fn scaffold_state(
    state: &SessionState,
    output: &TutorTurnOutput,
) -> (u8, Option<TurnNumber>, TurnMode) {
    let mut scaffolds = state.scaffolds_used_on_subskill;
    let mut hint_turn = state.recent_hint_turn;
    let mut mode = state.turn_mode;
    if output
        .scaffold_markdown
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        scaffolds = scaffolds.saturating_add(1);
        hint_turn = Some(state.turn);
        if mode == TurnMode::MicroScaffold {
            mode = TurnMode::Normal;
        }
    }
    (scaffolds, hint_turn, mode)
}

fn handle_deep_study_turn(cx: &mut TurnCx<'_>, output: TutorTurnOutput) -> Result<(), EngineError> {
    let state = cx.state;
    if state.stage == SessionStage::Debrief {
        return Err(EngineError::InvalidStageForCommand {
            command: "tutor_turn_generated",
            stage: state.stage,
        });
    }
    if state.surprise.is_some() {
        return if state.pending_submission.is_none() {
            surprise_question(cx, output)
        } else {
            surprise_verdict(cx, output)
        };
    }

    let current = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("deep study requires an active subskill".into()))?;

    // JustTellMe produces one direct explanation and immediately locks ForcedRetest.
    if state.turn_mode == TurnMode::JustTellMe {
        let next_turn = state.turn.next();
        cx.commit(
            next_turn,
            output,
            CommitPlan {
                subskill: current.clone(),
                visible_focus: current,
                next_mode: TurnMode::ForcedRetest,
                next_stage: state.stage,
                failed_attempts: state.failed_attempts,
                scaffolds_used: state.scaffolds_used_on_subskill,
                hint_turn: Some(next_turn),
                surface: CommitSurface::Tutor,
            },
        );
        return Ok(());
    }

    if state.pending_submission.is_none() {
        return plain_commit(cx, output, current);
    }

    // PrereqCheck and repair turns are detours that run the frontier rules in any stage.
    let detour = state.turn_mode == TurnMode::PrereqCheck || !state.repair_stack.is_empty();
    match state.stage {
        SessionStage::ColdRecall if !detour => cold_turn(cx, output, current),
        SessionStage::CompressedSynthesis if !detour => synthesis_turn(cx, output, current),
        _ => frontier_turn(cx, output, current),
    }
}

/// A tutor turn with no submission to assess: an opening question, or a follow-up.
fn plain_commit(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    current: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let (scaffolds, hint_turn, next_mode) = scaffold_state(state, &output);
    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: current.clone(),
            visible_focus: current,
            next_mode,
            next_stage: state.stage,
            failed_attempts: state.failed_attempts,
            scaffolds_used: scaffolds,
            hint_turn,
            surface: CommitSurface::Tutor,
        },
    );
    Ok(())
}

fn verdict_and_confidence(
    state: &SessionState,
    output: &TutorTurnOutput,
) -> Result<(AssessmentVerdict, intersect_domain::ConfidencePct), EngineError> {
    let verdict = output
        .verdict
        .clone()
        .ok_or(EngineError::Validation(ValidationError::MissingVerdict))?;
    let submission = state
        .pending_submission
        .as_ref()
        .ok_or(EngineError::Validation(ValidationError::MissingVerdict))?;
    Ok((verdict, submission.confidence_pct()))
}

// ---- cold recall ----------------------------------------------------------------------------

/// One hint-locked assessment per cold item. A failure demotes the skill and records Again; the
/// block carries on and the skill is folded into synthesis. Nothing interrupts the block.
fn cold_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    item: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let (verdict, confidence) = verdict_and_confidence(state, &output)?;

    if cx.work.subskills.contains_key(&item) {
        if verdict.verdict == VerdictKind::Correct {
            // Hint-locked, so the answer is unprompted and never assisted.
            let rating = rating_for(VerdictKind::Correct, confidence, true, false);
            cx.fsrs(&item, rating);
        } else {
            cx.demote(&item);
            cx.fsrs(&item, FsrsRating::Again);
        }
    }

    let next_item = state
        .pacer
        .cold_recall_queue
        .iter()
        .find(|q| **q != item)
        .cloned();
    if let Some(next) = next_item {
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: next.clone(),
                visible_focus: next.clone(),
                next_mode: TurnMode::Normal,
                next_stage: SessionStage::ColdRecall,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Transition(format!("Cold recall: `{next}`.")),
            },
        );
        cx.ask_tutor();
        return Ok(());
    }

    // The queue is spent: move on to the frontier, or straight to synthesis with no targets.
    let first_target = state.pacer.frontier_targets.first().cloned();
    let anchor = first_target.clone().unwrap_or_else(|| item.clone());
    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: anchor.clone(),
            visible_focus: anchor,
            next_mode: TurnMode::Normal,
            next_stage: SessionStage::ColdRecall,
            failed_attempts: 0,
            scaffolds_used: 0,
            hint_turn: state.recent_hint_turn,
            surface: CommitSurface::Transition("Cold recall done.".into()),
        },
    );
    match first_target {
        Some(first) => {
            let mode = initial_mode_for_subskill(cx.work.subskills.get(&first), state.target_level);
            let mut header = header_from(&cx.eb.state);
            header.stage = SessionStage::FrontierClimb;
            header.visible_focus = Some(first.clone());
            header.turn_mode = mode;
            let view = prompt_view(header, format!("Frontier climb on `{first}`."), false);
            cx.eb.push(DomainEvent::StageAdvanced {
                next_stage: SessionStage::FrontierClimb,
                synthesis_items: Vec::new(),
                view: view.clone(),
            });
            cx.effects.push(Effect::UpdateUiSurface { view });
            cx.ask_tutor();
        }
        None => begin_synthesis(cx, None),
    }
    Ok(())
}

// ---- frontier climb (also PrereqCheck and repair detours) ----------------------------------

fn frontier_turn(
    cx: &mut TurnCx<'_>,
    mut output: TutorTurnOutput,
    focus: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let Some(subskill) = cx.work.subskills.get(&focus).cloned() else {
        return plain_commit(cx, output, focus);
    };
    let prereq_turn = state.turn_mode == TurnMode::PrereqCheck;
    if !prereq_turn && let Some(verdict) = output.verdict.as_mut() {
        validate_suspected_prereq(verdict, &cx.work, &focus);
    }
    let (verdict, confidence) = verdict_and_confidence(state, &output)?;
    let passed = verdict.verdict == VerdictKind::Correct;

    // Both branches below decide the next mode and failed-attempt count from their own outcome.
    let (mut next_scaffolds, next_hint_turn, _) = scaffold_state(state, &output);
    let mut next_mode: TurnMode;
    let mut next_failed: u8;
    let mut next_subskill = focus.clone();
    let mut transition: Option<String> = None;
    let mut spawned: Option<SubskillId> = None;
    let mut returned_origin: Option<SubskillId> = None;
    let mut push_repair: Option<(SubskillId, MasteryLevel)> = None;
    let mut pop_origin: Option<SubskillId> = None;
    let mut failed_prereq_check = false;

    if prereq_turn {
        let outcome = evaluate_single_turn(
            &subskill,
            &verdict,
            TurnMode::PrereqCheck,
            state.turn,
            confidence,
            state.failed_attempts,
            state.recent_hint_turn,
            cx.now,
        );
        cx.apply_outcome(&focus, &outcome);
        next_failed = outcome.failed_attempts;
        next_mode = TurnMode::Normal;
        if passed {
            cx.fsrs(&focus, FsrsRating::Good);
            returned_origin = state.prereq_origin.clone();
        } else {
            cx.fsrs(&focus, FsrsRating::Again);
            failed_prereq_check = true;
            if let Some(origin) = state.prereq_origin.clone() {
                if state.repair_stack.len() < MAX_REPAIR_DEPTH {
                    push_repair = Some((origin, outcome.before_level));
                } else {
                    // The stack is full: the demotion stands but no frame is pushed, and focus
                    // stays with the skill the detour started from.
                    returned_origin = Some(origin);
                }
            }
        }
    } else {
        let outcome = evaluate_mastery_step(
            &subskill,
            &verdict,
            state.turn_mode,
            state.turn,
            confidence,
            state.failed_attempts,
            state.recent_hint_turn,
            state.held_devils_advocate.as_ref(),
            cx.now,
        );
        next_failed = outcome.failed_attempts;
        next_mode = outcome.next_mode;

        if let Some(held) = outcome.hold_devils_advocate.clone() {
            cx.eb.push(DomainEvent::DevilsAdvocateHeld {
                subskill_id: focus.clone(),
                held_evidence: held,
                next_mode: TurnMode::DevilsAdvocate,
            });
        }
        if let Some(resolved) = outcome.devils_advocate_resolved {
            cx.eb.push(DomainEvent::DevilsAdvocateResolved {
                subskill_id: focus.clone(),
                passed: resolved,
                failed_attempts: next_failed,
                next_mode,
            });
        }
        cx.apply_outcome(&focus, &outcome);

        // A held Devil's Advocate defers the rating until the confirmation turn resolves it.
        if outcome.hold_devils_advocate.is_none() {
            let assisted = matches!(
                state.turn_mode,
                TurnMode::MicroScaffold | TurnMode::JustTellMe
            ) || output
                .scaffold_markdown
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || state.scaffolds_used_on_subskill > 0
                || within_hint_window(state.recent_hint_turn, state.turn);
            let unprompted = if outcome.devils_advocate_resolved == Some(true) {
                state
                    .held_devils_advocate
                    .as_ref()
                    .is_none_or(|held| held.unprompted)
            } else {
                is_unprompted(state.turn_mode, state.recent_hint_turn, state.turn)
            };
            let rating = rating_for(verdict.verdict, confidence, unprompted, assisted);
            cx.fsrs(&focus, rating);
        }

        if let Some(prereq) = outcome.prereq_check_target {
            next_mode = TurnMode::PrereqCheck;
            next_failed = 0;
            next_scaffolds = 0;
            transition = Some(format!("Checking a prerequisite: `{prereq}`."));
            next_subskill = prereq.clone();
            spawned = Some(prereq);
        }
    }

    // All topic skills at target takes priority over every pacer transition.
    if spawned.is_none()
        && !failed_prereq_check
        && cx.work.all_topic_subskills_mastered(&state.topic_id)
    {
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: focus.clone(),
                visible_focus: focus,
                next_mode: TurnMode::Normal,
                next_stage: state.stage,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: next_hint_turn,
                surface: CommitSurface::Notice(
                    "All subskills reached target mastery. Preparing integrative final assessment..."
                        .into(),
                ),
            },
        );
        cx.effects.push(Effect::GenerateFinalExam {
            topic_id: state.topic_id.clone(),
            subskills: state.topic_subskills.clone(),
        });
        return Ok(());
    }

    let paced = state.pacer.block > 0;
    let mode_for_origin = |origin: &SubskillId| {
        if state.stage == SessionStage::CompressedSynthesis {
            TurnMode::Normal
        } else {
            initial_mode_for_subskill(cx.work.subskills.get(origin), state.target_level)
        }
    };
    if let Some(origin) = returned_origin.clone() {
        next_mode = mode_for_origin(&origin);
        next_failed = 0;
        next_scaffolds = 0;
        transition = Some(format!("Back to `{origin}`."));
        next_subskill = origin;
    } else if spawned.is_none() && !prereq_turn {
        let level_after = cx
            .work
            .subskills
            .get(&focus)
            .map_or(MasteryLevel::UNSEEN, |s| s.mastery_level);
        let regained = state
            .repair_stack
            .last()
            .filter(|f| f.repair == focus && level_after >= f.restore_level);
        if let Some(frame) = regained {
            let origin = frame.origin.clone();
            next_mode = mode_for_origin(&origin);
            next_failed = 0;
            next_scaffolds = 0;
            transition = Some(format!("Repair complete. Back to `{origin}`."));
            next_subskill = origin.clone();
            pop_origin = Some(origin);
        } else if state.stage == SessionStage::FrontierClimb && pacer::at_target(&cx.work, &focus) {
            let next_focus = if paced {
                state
                    .pacer
                    .frontier_targets
                    .iter()
                    .find(|t| **t != focus && !pacer::at_target(&cx.work, t))
                    .cloned()
            } else {
                cx.work
                    .knowledge_frontier(&state.topic_id)
                    .into_iter()
                    .next()
            };
            if let Some(next_focus) = next_focus {
                next_mode = initial_mode_for_subskill(
                    cx.work.subskills.get(&next_focus),
                    state.target_level,
                );
                next_failed = 0;
                next_scaffolds = 0;
                transition = Some(format!("Moving on to `{next_focus}`."));
                next_subskill = next_focus;
            }
        }
    }

    let stack_after = state.repair_stack.len() - usize::from(pop_origin.is_some())
        + usize::from(push_repair.is_some());
    let settled = paced
        && state.stage == SessionStage::FrontierClimb
        && spawned.is_none()
        && !failed_prereq_check
        && stack_after == 0
        && matches!(
            next_mode,
            TurnMode::Normal
                | TurnMode::MicroScaffold
                | TurnMode::EdgeCaseProbe
                | TurnMode::TeachBack
        );
    let budget_spent =
        state.pacer.frontier_turns_used.saturating_add(1) >= state.scheduler.frontier_turn_budget;
    let targets_done = !state.pacer.frontier_targets.is_empty()
        && state
            .pacer
            .frontier_targets
            .iter()
            .all(|t| pacer::at_target(&cx.work, t));
    let end_climb = settled && (budget_spent || targets_done);
    let worked = returned_origin
        .or_else(|| pop_origin.clone())
        .unwrap_or(focus.clone());

    let surface = if end_climb {
        CommitSurface::Transition("Frontier climb done. Time to connect the pieces.".into())
    } else if let Some(text) = transition.clone() {
        CommitSurface::Transition(text)
    } else {
        CommitSurface::Tutor
    };
    let owes_opener = end_climb || transition.is_some();
    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: next_subskill.clone(),
            visible_focus: next_subskill.clone(),
            next_mode,
            next_stage: state.stage,
            failed_attempts: next_failed,
            scaffolds_used: next_scaffolds,
            hint_turn: next_hint_turn,
            surface,
        },
    );
    if let Some(origin) = pop_origin {
        cx.eb.push(DomainEvent::RepairPopped { origin });
    }
    if let Some((origin, restore_level)) = push_repair {
        cx.eb.push(DomainEvent::RepairPushed {
            origin,
            repair: focus.clone(),
            restore_level,
        });
    }

    if end_climb {
        begin_synthesis(cx, Some(worked));
    } else if owes_opener {
        cx.ask_tutor();
    } else if settled && next_mode == TurnMode::Normal {
        // A plain continuation: the one place a surprise review or a FlawSpotter can slot in.
        if !start_surprise_review(cx, &next_subskill) {
            schedule_flaw_spotter(cx, &next_subskill);
        }
    }
    Ok(())
}

/// Starts a stealth surprise review when the interval has elapsed and a candidate exists.
/// The view stays put; only the tutor is told the real target and mode.
fn start_surprise_review(cx: &mut TurnCx<'_>, focus: &SubskillId) -> bool {
    let cfg = &cx.state.scheduler;
    let topic = &cx.state.topic_id;
    let pacer_state = &cx.eb.state.pacer;
    let interval = pacer::surprise_interval(pacer::due_count(&cx.work, topic, cx.now, cfg), cfg);
    if cx.eb.state.surprise.is_some() || pacer_state.turns_since_surprise < interval {
        return false;
    }
    let Some(target) = pacer::surprise_candidate(
        &cx.work,
        topic,
        &pacer_state.frontier_targets,
        Some(focus),
        cx.now,
    ) else {
        return false;
    };
    let return_mode = cx.eb.state.turn_mode;
    cx.eb.push(DomainEvent::SurpriseReviewStarted {
        target,
        return_mode,
    });
    cx.ask_tutor();
    true
}

fn schedule_flaw_spotter(cx: &mut TurnCx<'_>, focus: &SubskillId) {
    let level = cx
        .work
        .subskills
        .get(focus)
        .map_or(MasteryLevel::UNSEEN, |s| s.mastery_level);
    if pacer::flaw_spotter_due(level, cx.eb.state.pacer.turns_since_flaw_spotter) {
        cx.effects.push(Effect::AuthorArtifact {
            subskill_id: focus.clone(),
            difficulty: cx.state.difficulty,
        });
    }
}

// ---- surprise review ------------------------------------------------------------------------

/// The tutor's surprise question. It is shown under the unchanged banner.
fn surprise_question(cx: &mut TurnCx<'_>, output: TutorTurnOutput) -> Result<(), EngineError> {
    let state = cx.state;
    let banner = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("surprise review requires a banner focus".into()))?;
    cx.commit(
        state.turn,
        output,
        CommitPlan {
            subskill: banner.clone(),
            visible_focus: banner,
            next_mode: TurnMode::SurpriseReview,
            next_stage: state.stage,
            failed_attempts: state.failed_attempts,
            scaffolds_used: state.scaffolds_used_on_subskill,
            hint_turn: state.recent_hint_turn,
            surface: CommitSurface::Tutor,
        },
    );
    Ok(())
}

/// Grades the surprise answer. A pass is recorded and the learner silently returns to the
/// question they left. A fail demotes the target and moves focus and banner onto it as a repair.
fn surprise_verdict(cx: &mut TurnCx<'_>, output: TutorTurnOutput) -> Result<(), EngineError> {
    let state = cx.state;
    let surprise = state
        .surprise
        .clone()
        .ok_or_else(|| EngineError::Replay("surprise verdict without a surprise review".into()))?;
    let target = surprise.target.clone();
    let banner = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("surprise review requires a banner focus".into()))?;
    let (verdict, confidence) = verdict_and_confidence(state, &output)?;
    let passed = verdict.verdict == VerdictKind::Correct;

    let mut restore_level = None;
    if let Some(subskill) = cx.work.subskills.get(&target).cloned() {
        restore_level = Some(subskill.mastery_level);
        if passed {
            // Unprompted evidence at the target's current level, plus a Good review.
            let outcome = evaluate_single_turn(
                &subskill,
                &verdict,
                TurnMode::Normal,
                state.turn,
                confidence,
                0,
                None,
                cx.now,
            );
            cx.apply_outcome(&target, &outcome);
            cx.fsrs(&target, FsrsRating::Good);
        } else {
            cx.demote(&target);
            cx.fsrs(&target, FsrsRating::Again);
        }
    }

    let repair_level =
        restore_level.filter(|_| !passed && state.repair_stack.len() < MAX_REPAIR_DEPTH);
    if let Some(restore_level) = repair_level {
        // The banner moves to the target: the stealth ends.
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: target.clone(),
                visible_focus: target.clone(),
                next_mode: surprise.return_mode,
                next_stage: state.stage,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Tutor,
            },
        );
        cx.eb.push(DomainEvent::SurpriseReviewResolved {
            target: target.clone(),
            passed: false,
        });
        cx.eb.push(DomainEvent::RepairPushed {
            origin: banner,
            repair: target,
            restore_level,
        });
    } else {
        // Silent return to the view the learner left. A full repair stack also lands here: the
        // target is demoted but focus stays put.
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: banner.clone(),
                visible_focus: banner,
                next_mode: TurnMode::SurpriseReview,
                next_stage: state.stage,
                failed_attempts: state.failed_attempts,
                scaffolds_used: state.scaffolds_used_on_subskill,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Resume(surprise.resume_view.surface.clone()),
            },
        );
        cx.eb
            .push(DomainEvent::SurpriseReviewResolved { target, passed });
    }
    Ok(())
}

// ---- compressed synthesis -------------------------------------------------------------------

/// A synthesis answer is one assessment of a multi-skill item. A pass credits every member Good.
/// A fail records Again on the lead and routes through attribution over the other members.
fn synthesis_turn(
    cx: &mut TurnCx<'_>,
    output: TutorTurnOutput,
    current: SubskillId,
) -> Result<(), EngineError> {
    let state = cx.state;
    let Some(group) = state.pacer.synthesis_queue.front().cloned() else {
        return plain_commit(cx, output, current);
    };
    let Some(lead) = group.first().cloned() else {
        return plain_commit(cx, output, current);
    };
    let (verdict, _) = verdict_and_confidence(state, &output)?;
    let cfg = state.scheduler.clone();

    let mut spawn: Option<SubskillId> = None;
    if verdict.verdict == VerdictKind::Correct {
        for member in pacer::schedule_order(&cx.work, &group) {
            cx.fsrs(&member, FsrsRating::Good);
        }
    } else {
        cx.fsrs(&lead, FsrsRating::Again);
        // A re-asked item that fails again is not routed away a second time.
        if !state.pacer.synthesis_retry {
            let others: Vec<SubskillId> = group.iter().skip(1).cloned().collect();
            let prereqs = cx
                .work
                .subskills
                .get(&lead)
                .map(|s| s.prerequisites.clone())
                .unwrap_or_default();
            spawn = verdict
                .suspected_weak_prereq
                .clone()
                .filter(|s| {
                    *s != lead
                        && cx.work.subskills.contains_key(s)
                        && (others.contains(s) || prereqs.contains(s))
                })
                .or_else(|| {
                    let candidates = (!others.is_empty()).then_some(others.as_slice());
                    nominate_weak_prereq(&cx.work, &lead, candidates, cx.now, &cfg)
                });
        }
    }

    if let Some(prereq) = spawn {
        // The failed item stays at the head of the queue and is re-asked after the detour.
        cx.commit(
            state.turn,
            output,
            CommitPlan {
                subskill: prereq.clone(),
                visible_focus: prereq.clone(),
                next_mode: TurnMode::PrereqCheck,
                next_stage: state.stage,
                failed_attempts: 0,
                scaffolds_used: 0,
                hint_turn: state.recent_hint_turn,
                surface: CommitSurface::Transition(format!("Checking a prerequisite: `{prereq}`.")),
            },
        );
        cx.ask_tutor();
        return Ok(());
    }

    match state
        .pacer
        .synthesis_queue
        .get(1)
        .and_then(|g| g.first())
        .cloned()
    {
        Some(next_lead) => {
            cx.commit(
                state.turn,
                output,
                CommitPlan {
                    subskill: next_lead.clone(),
                    visible_focus: next_lead.clone(),
                    next_mode: TurnMode::Normal,
                    next_stage: state.stage,
                    failed_attempts: 0,
                    scaffolds_used: 0,
                    hint_turn: state.recent_hint_turn,
                    surface: CommitSurface::Transition(format!(
                        "Next synthesis item: `{next_lead}`."
                    )),
                },
            );
            cx.ask_tutor();
        }
        None => {
            cx.commit(
                state.turn,
                output,
                CommitPlan {
                    subskill: lead.clone(),
                    visible_focus: lead,
                    next_mode: TurnMode::Normal,
                    next_stage: state.stage,
                    failed_attempts: 0,
                    scaffolds_used: 0,
                    hint_turn: state.recent_hint_turn,
                    surface: CommitSurface::Transition("Synthesis done.".into()),
                },
            );
            end_block(cx);
        }
    }
    Ok(())
}

/// Builds the synthesis items for the block and advances to CompressedSynthesis, or debriefs at
/// once when there is nothing to synthesize.
fn begin_synthesis(cx: &mut TurnCx<'_>, worked: Option<SubskillId>) {
    let pacer_state = &cx.eb.state.pacer;
    let other_target = pacer_state
        .frontier_targets
        .iter()
        .find(|t| Some(*t) != worked.as_ref())
        .cloned();
    let groups = pacer::synthesis_groups(
        &cx.work,
        worked.as_ref(),
        other_target.as_ref(),
        &pacer_state.cold_failures,
        cx.now,
        &cx.state.scheduler,
    );
    let Some(lead) = groups.first().and_then(|g| g.first()).cloned() else {
        end_block(cx);
        return;
    };
    let mut header = header_from(&cx.eb.state);
    header.stage = SessionStage::CompressedSynthesis;
    header.visible_focus = Some(lead);
    header.turn_mode = TurnMode::Normal;
    let view = prompt_view(
        header,
        format!(
            "Synthesis: connect {} item(s) from this block.",
            groups.len()
        ),
        true,
    );
    cx.eb.push(DomainEvent::StageAdvanced {
        next_stage: SessionStage::CompressedSynthesis,
        synthesis_items: groups,
        view: view.clone(),
    });
    cx.effects.push(Effect::UpdateUiSurface { view });
    cx.ask_tutor();
}

/// Closes the block with its debrief. The learner then starts the next block or ends the session.
fn end_block(cx: &mut TurnCx<'_>) {
    let debrief = pacer::block_debrief(&cx.eb.state.pacer);
    let mut header = header_from(&cx.eb.state);
    header.stage = SessionStage::Debrief;
    header.visible_focus = None;
    header.turn_mode = TurnMode::Normal;
    let view = ActiveWorkspaceView {
        header,
        surface: SemanticSurface::SessionDebriefSurface {
            debrief: debrief.clone(),
            track_completed: false,
        },
    };
    cx.eb.push(DomainEvent::BlockDebriefed {
        debrief,
        view: view.clone(),
    });
    cx.effects.push(Effect::UpdateUiSurface { view });
}

// ---------------------------------------------------------------------------------------------
// Final assessment
// ---------------------------------------------------------------------------------------------

fn handle_final_assessment_turn(
    state: &SessionState,
    dag: &SkillDag,
    output: TutorTurnOutput,
    now: DateTime<Utc>,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) -> Result<(), EngineError> {
    let idx = state.final_exam_index;
    let item = state
        .final_exam_items
        .get(idx)
        .ok_or_else(|| EngineError::Replay("final exam index out of bounds".into()))?;
    let passed = output
        .verdict
        .as_ref()
        .is_some_and(|v| v.verdict == VerdictKind::Correct);
    let missed = if passed {
        Vec::new()
    } else {
        item.target_subskills.clone()
    };

    eb.push(DomainEvent::FinalAssessmentItemScored {
        item_index: idx,
        passed,
        missed_subskills: missed.clone(),
    });
    // Each exam item is an unassisted recall of every skill it targets.
    if let (Some(verdict), Some(submission)) =
        (output.verdict.as_ref(), state.pending_submission.as_ref())
    {
        let rating = rating_for(verdict.verdict, submission.confidence_pct(), true, false);
        let mut work = dag.clone();
        for target in pacer::schedule_order(&work, &item.target_subskills) {
            let before = eb.events.len();
            record_fsrs_review(state, &work, &target, rating, now, eb, effects);
            // Later targets in the same item must see the reviews just recorded.
            for env in &eb.events[before..] {
                if let DomainEvent::FsrsUpdated { subskill_id, after, .. } = &env.event
                    && let Some(sub) = work.subskills.get_mut(subskill_id)
                {
                    sub.fsrs = after.clone();
                }
            }
        }
    }

    let mut all_missed = state.final_exam_missed.clone();
    for s in missed {
        if !all_missed.contains(&s) {
            all_missed.push(s);
        }
    }

    let next_idx = idx.saturating_add(1);
    if let Some(next_item) = state.final_exam_items.get(next_idx) {
        let mut header = header_from(state);
        header.phase = TrackPhase::FinalAssessment;
        header.visible_focus = next_item.target_subskills.first().cloned();
        let view = prompt_view(header, output.question.clone(), true);
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: state.turn,
            subskill_id: next_item.target_subskills.first().cloned(),
            output: Box::new(output),
            next_phase: TrackPhase::FinalAssessment,
            next_stage: state.stage,
            next_mode: TurnMode::Normal,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: state.recent_hint_turn,
            view: view.clone(),
        });
        effects.push(Effect::UpdateUiSurface { view });
        return Ok(());
    }

    // Final exam completed: either pass track or demote only missed subskills.
    if all_missed.is_empty() {
        let debrief = DebriefSummary {
            frontier_gains: state
                .topic_subskills
                .iter()
                .map(|s| format!("{s}: target reached"))
                .collect(),
            implicit_fire_refreshes: Vec::new(),
            newly_recorded_misconceptions: Vec::new(),
            summary_markdown: format!(
                "Completed mastery track `{}` at target level {}.",
                state.topic_title,
                state.target_level.label()
            ),
        };
        let mut header = header_from(state);
        header.phase = TrackPhase::Completed;
        header.stage = SessionStage::Debrief;
        let view = ActiveWorkspaceView {
            header,
            surface: SemanticSurface::SessionDebriefSurface {
                debrief: debrief.clone(),
                track_completed: true,
            },
        };
        eb.push(DomainEvent::TrackCompleted {
            debrief: debrief.clone(),
            view: view.clone(),
        });
        effects.push(Effect::PersistVaultMutation {
            mutation: VaultMutation::WriteSessionDebrief {
                session_id: state.session_id.clone(),
                debrief,
            },
        });
        effects.push(Effect::UpdateUiSurface { view });
    } else {
        for missed_id in &all_missed {
            if let Some(sub) = dag.subskills.get(missed_id) {
                let (before, after, cleared) = demote_subskill(sub);
                let seq = eb.push(DomainEvent::MasteryUpdated {
                    subskill_id: missed_id.clone(),
                    before_level: before,
                    after_level: after,
                    evidence_added: None,
                    evidence_cleared: cleared,
                });
                effects.push(Effect::PersistVaultMutation {
                    mutation: VaultMutation::ApplyMasteryUpdate {
                        session_id: state.session_id.clone(),
                        seq,
                        subskill_id: missed_id.clone(),
                        before_level: before,
                        after_level: after,
                        evidence_added: None,
                        evidence_cleared: cleared,
                    },
                });
            }
        }
        let repair_focus = all_missed[0].clone();
        let mut header = header_from(state);
        header.phase = TrackPhase::DeepStudySession;
        header.stage = SessionStage::FrontierClimb;
        header.visible_focus = Some(repair_focus.clone());
        header.turn_mode = TurnMode::Normal;
        let view = prompt_view(
            header,
            format!(
                "Final assessment missed {}. Returning to deep study to repair `{}`.",
                all_missed
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", "),
                repair_focus
            ),
            false,
        );
        let mut commit_output = output;
        commit_output.question.clear();
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: state.turn,
            subskill_id: Some(repair_focus),
            output: Box::new(commit_output),
            next_phase: TrackPhase::DeepStudySession,
            next_stage: SessionStage::FrontierClimb,
            next_mode: TurnMode::Normal,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: state.recent_hint_turn,
            view: view.clone(),
        });
        if state.pacer.block > 0 {
            eb.push(DomainEvent::StudyBlockStarted {
                block: state.pacer.block.saturating_add(1),
                cold_recall_queue: Vec::new(),
                frontier_targets: all_missed,
                view: view.clone(),
            });
        }
        effects.push(Effect::UpdateUiSurface { view });
        effects.push(tutor_effect(&eb.state, None, 0));
    }

    Ok(())
}
