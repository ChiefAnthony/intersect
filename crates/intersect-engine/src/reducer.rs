use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use intersect_domain::{
    ActiveWorkspaceView, Command, DebriefSummary, DifficultyDirection, DomainError, DomainEvent,
    EVENT_SCHEMA_VERSION, Effect, EventEnvelope, EventSeq, MasteryLevel, RuntimeEvent,
    SemanticSurface, SessionStage, SkillDag, SkillMapEdge, SkillMapNode, Subskill, SubskillId,
    TopicId, TrackPhase, TurnMode, VaultMutation, VerdictKind, WorkspaceHeader,
};
use thiserror::Error;

use crate::mastery::{demote_subskill, evaluate_mastery_step};
use crate::state::SessionState;
use crate::validation::{
    ValidationError, validate_single_question, validate_suspected_prereq, validate_turn_fields,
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
    InvalidPhaseForCommand { command: &'static str, phase: TrackPhase },
    #[error("session is paused; resume before submitting answers")]
    SessionPaused,
    #[error("command `{command}` is not allowed while a tutor turn is owed for the last submission")]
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

struct EventBuilder {
    next_seq: EventSeq,
    now: DateTime<Utc>,
    events: Vec<EventEnvelope>,
}

impl EventBuilder {
    fn new(last_seq: EventSeq, now: DateTime<Utc>) -> Self {
        Self {
            next_seq: last_seq.next(),
            now,
            events: Vec::new(),
        }
    }

    fn push(&mut self, event: DomainEvent) -> EventSeq {
        let seq = self.next_seq;
        self.events.push(EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq,
            at: self.now,
            event,
        });
        self.next_seq = self.next_seq.next();
        seq
    }
}

fn header_from(state: &SessionState) -> WorkspaceHeader {
    WorkspaceHeader {
        topic_id: Some(state.topic_id.clone()),
        phase: state.phase,
        stage: state.stage,
        visible_focus: state.active_subskill.clone(),
        turn_mode: state.turn_mode,
        difficulty: state.difficulty,
        paused: state.paused,
    }
}

fn build_skill_map_view(
    state: &SessionState,
    dag: &SkillDag,
    proposed_focus: Option<SubskillId>,
    placement_review: bool,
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
                retrievability: if s.fsrs.stability > 0.0 { 1.0 } else { 0.0 },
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
                    prompt_markdown: format!("Mapping prerequisite curriculum for \"{}\"...", topic_prompt),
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

            let mut eb = EventBuilder::new(EventSeq::ZERO, now);
            eb.push(DomainEvent::SessionStarted {
                session_id,
                topic_id: topic_id.clone(),
                topic_title: topic_prompt.clone(),
                target_level,
                reveal_threshold: reveal_threshold.clamp(2, 3),
                initial_prompt: topic_prompt.clone(),
                ambiguous_intent,
                scheduler: Default::default(),
                view: view.clone(),
            });

            let state = SessionState::replay(&eb.events)?;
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
                events: eb.events,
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
    let mut eb = EventBuilder::new(state.last_seq, now);
    let mut next_state = state.clone();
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
            let view = ActiveWorkspaceView {
                header,
                surface: SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: "Starting placement diagnostic (no hints or teaching).".into(),
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: true,
                },
            };

            eb.push(DomainEvent::CurriculumMapped {
                topic_id: curriculum.topic_id.clone(),
                subskill_ids,
                initial_frontier,
                diagnostic_target_turns,
                active_subskill: first_subskill.clone(),
                view: view.clone(),
            });

            effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::MergeCurriculum(curriculum),
            });
            effects.push(Effect::UpdateUiSurface { view });
            effects.push(Effect::InvokeTutorAgent {
                topic_id: state.topic_id.clone(),
                subskill_id: Some(first_subskill),
                phase: TrackPhase::Diagnostic,
                turn_mode: TurnMode::Normal,
                difficulty: state.difficulty,
                failed_attempts: 0,
                reveal_threshold: state.reveal_threshold,
                scaffolds_used: 0,
                validation_feedback: None,
                attempt: 0,
            });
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
            let view = ActiveWorkspaceView {
                header,
                surface: SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: format!("Entering deep study on `{}`...", focus),
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: false,
                },
            };

            eb.push(DomainEvent::PlacementConfirmed {
                focus_subskill: focus.clone(),
                overridden: override_focus.is_some(),
                next_phase: TrackPhase::DeepStudySession,
                next_mode,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
            effects.push(Effect::InvokeTutorAgent {
                topic_id: state.topic_id.clone(),
                subskill_id: Some(focus),
                phase: TrackPhase::DeepStudySession,
                turn_mode: next_mode,
                difficulty: state.difficulty,
                failed_attempts: 0,
                reveal_threshold: state.reveal_threshold,
                scaffolds_used: 0,
                validation_feedback: None,
                attempt: 0,
            });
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
            if state.pending_submission.is_some() {
                return Err(EngineError::TutorTurnPending {
                    command: "override_focus",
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
            let next_mode = initial_mode_for_subskill(
                effective_dag.subskills.get(&subskill_id),
                state.target_level,
            );
            let mut header = header_from(state);
            header.phase = TrackPhase::DeepStudySession;
            header.visible_focus = Some(subskill_id.clone());
            header.turn_mode = next_mode;
            let view = ActiveWorkspaceView {
                header,
                surface: SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: format!("Shifting focus to `{}`...", subskill_id),
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: false,
                },
            };
            eb.push(DomainEvent::PlacementConfirmed {
                focus_subskill: subskill_id.clone(),
                overridden: true,
                next_phase: TrackPhase::DeepStudySession,
                next_mode,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
            effects.push(Effect::InvokeTutorAgent {
                topic_id: state.topic_id.clone(),
                subskill_id: Some(subskill_id),
                phase: TrackPhase::DeepStudySession,
                turn_mode: next_mode,
                difficulty: state.difficulty,
                failed_attempts: 0,
                reveal_threshold: state.reveal_threshold,
                scaffolds_used: 0,
                validation_feedback: None,
                attempt: 0,
            });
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

            if state.pending_submission.is_some() {
                return Err(EngineError::TutorTurnPending {
                    command: "submit_answer",
                });
            }

            let next_turn = state.turn.next();
            eb.push(DomainEvent::LearnerSubmitted {
                turn: next_turn,
                subskill_id: state.active_subskill.clone(),
                submission,
            });
            effects.push(Effect::InvokeTutorAgent {
                topic_id: state.topic_id.clone(),
                subskill_id: state.active_subskill.clone(),
                phase: state.phase,
                turn_mode: state.turn_mode,
                difficulty: state.difficulty,
                failed_attempts: state.failed_attempts,
                reveal_threshold: state.reveal_threshold,
                scaffolds_used: state.scaffolds_used_on_subskill,
                validation_feedback: None,
                attempt: 0,
            });
        }

        EngineInput::Runtime(RuntimeEvent::TutorValidationFailed { reason, attempt }) => {
            if attempt >= MAX_VALIDATION_RETRIES {
                return Err(EngineError::ValidationRetriesExhausted { attempts: attempt, reason });
            }
            effects.push(Effect::InvokeTutorAgent {
                topic_id: state.topic_id.clone(),
                subskill_id: state.active_subskill.clone(),
                phase: state.phase,
                turn_mode: state.turn_mode,
                difficulty: state.difficulty,
                failed_attempts: state.failed_attempts,
                reveal_threshold: state.reveal_threshold,
                scaffolds_used: state.scaffolds_used_on_subskill,
                validation_feedback: Some(reason),
                attempt: attempt.saturating_add(1),
            });
        }

        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated { mut output }) => {
            validate_turn_fields(
                &mut output,
                state.phase,
                state.turn_mode,
                state.failed_attempts,
                state.reveal_threshold,
                state.scaffolds_used_on_subskill,
                state.pending_submission.is_some(),
            )?;

            if let (Some(verdict), Some(sub_id)) =
                (output.verdict.as_mut(), state.active_subskill.as_ref())
            {
                validate_suspected_prereq(verdict, dag, sub_id);
            }

            match state.phase {
                TrackPhase::Diagnostic => {
                    handle_diagnostic_turn(state, dag, *output, &mut eb, &mut effects)?;
                }
                TrackPhase::DeepStudySession => {
                    handle_deep_study_turn(state, dag, *output, now, &mut eb, &mut effects)?;
                }
                TrackPhase::FinalAssessment => {
                    handle_final_assessment_turn(state, dag, *output, &mut eb, &mut effects)?;
                }
                _ => {
                    return Err(EngineError::InvalidPhaseForCommand {
                        command: "tutor_turn_generated",
                        phase: state.phase,
                    });
                }
            }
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
            let view = ActiveWorkspaceView {
                header,
                surface: SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: first_prompt,
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: true,
                },
            };

            eb.push(DomainEvent::FinalAssessmentQueued {
                items: plan.items,
                next_phase: TrackPhase::FinalAssessment,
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
            let sub_id = state
                .active_subskill
                .clone()
                .ok_or_else(|| EngineError::Replay("no active subskill for just_tell_me".into()))?;
            eb.push(DomainEvent::JustTellMeInvoked {
                subskill_id: sub_id.clone(),
                next_mode: TurnMode::JustTellMe,
            });
            effects.push(Effect::InvokeTutorAgent {
                topic_id: state.topic_id.clone(),
                subskill_id: Some(sub_id),
                phase: TrackPhase::DeepStudySession,
                turn_mode: TurnMode::JustTellMe,
                difficulty: state.difficulty,
                failed_attempts: state.failed_attempts,
                reveal_threshold: state.reveal_threshold,
                scaffolds_used: state.scaffolds_used_on_subskill,
                validation_feedback: None,
                attempt: 0,
            });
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

        // Placeholders until the deep-study pacer reducer (slice S4) lands.
        EngineInput::Command(Command::StartNextBlock) => {
            return Err(EngineError::InvalidPhaseForCommand {
                command: "start_next_block",
                phase: state.phase,
            });
        }
        EngineInput::Command(Command::EndBlock) => {
            return Err(EngineError::InvalidPhaseForCommand {
                command: "end_block",
                phase: state.phase,
            });
        }
        // Standalone review sessions run through `reduce_review`.
        EngineInput::Command(Command::StartReview { .. }) => {
            return Err(EngineError::InvalidPhaseForCommand {
                command: "start_review",
                phase: state.phase,
            });
        }
        EngineInput::Runtime(RuntimeEvent::ArtifactAuthored { .. }) => {
            return Err(EngineError::InvalidPhaseForCommand {
                command: "artifact_authored",
                phase: state.phase,
            });
        }
    }

    for env in &eb.events {
        next_state.apply_event(env)?;
    }

    Ok(ReduceOutput {
        state: next_state,
        events: eb.events,
        effects,
    })
}

fn handle_diagnostic_turn(
    state: &SessionState,
    dag: &SkillDag,
    output: intersect_domain::TutorTurnOutput,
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
        let view = ActiveWorkspaceView {
            header,
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: output.question.clone(),
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: true,
            },
        };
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
        build_skill_map_view(&temp_state, &seeded_dag, proposed, true)
    } else {
        let mut header = header_from(state);
        header.phase = TrackPhase::Diagnostic;
        header.visible_focus = next_subskill.clone();
        ActiveWorkspaceView {
            header,
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: output.question.clone(),
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: true,
            },
        }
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

fn handle_deep_study_turn(
    state: &SessionState,
    dag: &SkillDag,
    output: intersect_domain::TutorTurnOutput,
    now: DateTime<Utc>,
    eb: &mut EventBuilder,
    effects: &mut Vec<Effect>,
) -> Result<(), EngineError> {
    let current_sub_id = state
        .active_subskill
        .clone()
        .ok_or_else(|| EngineError::Replay("deep study requires an active subskill".into()))?;

    // JustTellMe produces one direct explanation and immediately locks ForcedRetest.
    if state.turn_mode == TurnMode::JustTellMe {
        let next_turn = state.turn.next();
        let mut header = header_from(state);
        header.turn_mode = TurnMode::ForcedRetest;
        let view = ActiveWorkspaceView {
            header,
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: output.question.clone(),
                scaffold_card: None,
                explanation_card: output.explanation_markdown.clone(),
                timer_seconds: None,
                hint_locked: true,
            },
        };
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: next_turn,
            subskill_id: Some(current_sub_id),
            output: Box::new(output),
            next_phase: TrackPhase::DeepStudySession,
            next_stage: state.stage,
            next_mode: TurnMode::ForcedRetest,
            failed_attempts: state.failed_attempts,
            scaffolds_used_on_subskill: state.scaffolds_used_on_subskill,
            recent_hint_turn: Some(next_turn),
            view: view.clone(),
        });
        effects.push(Effect::UpdateUiSurface { view });
        return Ok(());
    }

    let mut next_subskill = current_sub_id.clone();
    let mut next_mode = state.turn_mode;
    let mut next_failed = state.failed_attempts;
    let mut next_scaffolds = state.scaffolds_used_on_subskill;
    let mut next_hint_turn = state.recent_hint_turn;

    if output
        .scaffold_markdown
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
    {
        next_scaffolds = next_scaffolds.saturating_add(1);
        next_hint_turn = Some(state.turn);
        // After the single allowed micro-scaffold, switch to Socratic probing.
        if next_mode == TurnMode::MicroScaffold {
            next_mode = TurnMode::Normal;
        }
    }

    // Evaluate verdict when responding to a learner submission.
    let mut updated_dag = dag.clone();
    if let (Some(verdict), Some(submission), Some(subskill)) = (
        output.verdict.as_ref(),
        state.pending_submission.as_ref(),
        dag.subskills.get(&current_sub_id),
    ) {
        let outcome = evaluate_mastery_step(
            subskill,
            verdict,
            state.turn_mode,
            state.turn,
            submission.confidence_pct(),
            state.failed_attempts,
            state.recent_hint_turn,
            state.held_devils_advocate.as_ref(),
            now,
        );

        next_failed = outcome.failed_attempts;
        next_mode = outcome.next_mode;

        if let Some(held) = outcome.hold_devils_advocate {
            eb.push(DomainEvent::DevilsAdvocateHeld {
                subskill_id: current_sub_id.clone(),
                held_evidence: held,
                next_mode: TurnMode::DevilsAdvocate,
            });
        }

        if let Some(passed) = outcome.devils_advocate_resolved {
            eb.push(DomainEvent::DevilsAdvocateResolved {
                subskill_id: current_sub_id.clone(),
                passed,
                failed_attempts: next_failed,
                next_mode,
            });
        }

        if outcome.after_level != outcome.before_level
            || outcome.evidence_added.is_some()
            || outcome.evidence_cleared
        {
            let seq = eb.push(DomainEvent::MasteryUpdated {
                subskill_id: current_sub_id.clone(),
                before_level: outcome.before_level,
                after_level: outcome.after_level,
                evidence_added: outcome.evidence_added.clone(),
                evidence_cleared: outcome.evidence_cleared,
            });
            effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyMasteryUpdate {
                    session_id: state.session_id.clone(),
                    seq,
                    subskill_id: current_sub_id.clone(),
                    before_level: outcome.before_level,
                    after_level: outcome.after_level,
                    evidence_added: outcome.evidence_added.clone(),
                    evidence_cleared: outcome.evidence_cleared,
                },
            });

            if let Some(mut_sub) = updated_dag.subskills.get_mut(&current_sub_id) {
                mut_sub.mastery_level = outcome.after_level;
                if outcome.evidence_cleared {
                    mut_sub.evidence_at_current_level.clear();
                } else if let Some(ev) = outcome.evidence_added {
                    mut_sub.evidence_at_current_level.push(ev);
                }
            }
        }

        // Route targeted prerequisite check if nominated by verdict.
        if let Some(prereq_id) = outcome.prereq_check_target {
            next_subskill = prereq_id;
            next_mode = TurnMode::PrereqCheck;
            next_failed = 0;
            next_scaffolds = 0;
        } else if updated_dag.all_topic_subskills_mastered(&state.topic_id) {
            // Trigger integrative Final Assessment automatically once all subskills meet target.
            let mut header = header_from(state);
            header.visible_focus = Some(current_sub_id.clone());
            header.turn_mode = TurnMode::Normal;
            let view = ActiveWorkspaceView {
                header,
                surface: SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: "All subskills reached target mastery. Preparing integrative final assessment...".into(),
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: true,
                },
            };
            eb.push(DomainEvent::TutorTurnCommitted {
                turn: state.turn,
                subskill_id: Some(current_sub_id),
                output: Box::new(output),
                next_phase: TrackPhase::DeepStudySession,
                next_stage: state.stage,
                next_mode: TurnMode::Normal,
                failed_attempts: 0,
                scaffolds_used_on_subskill: 0,
                recent_hint_turn: next_hint_turn,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
            effects.push(Effect::GenerateFinalExam {
                topic_id: state.topic_id.clone(),
                subskills: state.topic_subskills.clone(),
            });
            return Ok(());
        } else if updated_dag
            .subskills
            .get(&current_sub_id)
            .is_some_and(|s| s.mastery_level >= s.target_level)
        {
            // Advance focus to the next frontier subskill.
            if let Some(next_frontier) = updated_dag.knowledge_frontier(&state.topic_id).into_iter().next() {
                next_subskill = next_frontier;
                next_mode = initial_mode_for_subskill(
                    updated_dag.subskills.get(&next_subskill),
                    state.target_level,
                );
                next_failed = 0;
                next_scaffolds = 0;
            }
        }
    }

    let mut header = header_from(state);
    header.visible_focus = Some(next_subskill.clone());
    header.turn_mode = next_mode;
    let surface = match &output.surface {
        SemanticSurface::PromptAndReasonSurface { timer_seconds, .. } => {
            SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: output.question.clone(),
                scaffold_card: output.scaffold_markdown.clone(),
                explanation_card: output.explanation_markdown.clone(),
                timer_seconds: *timer_seconds,
                hint_locked: matches!(
                    next_mode,
                    TurnMode::DevilsAdvocate | TurnMode::ForcedRetest | TurnMode::EdgeCaseProbe
                ),
            }
        }
        other => other.clone(),
    };
    let view = ActiveWorkspaceView { header, surface };

    eb.push(DomainEvent::TutorTurnCommitted {
        turn: state.turn,
        subskill_id: Some(next_subskill),
        output: Box::new(output),
        next_phase: TrackPhase::DeepStudySession,
        next_stage: state.stage,
        next_mode,
        failed_attempts: next_failed,
        scaffolds_used_on_subskill: next_scaffolds,
        recent_hint_turn: next_hint_turn,
        view: view.clone(),
    });
    effects.push(Effect::UpdateUiSurface { view });
    Ok(())
}

fn handle_final_assessment_turn(
    state: &SessionState,
    dag: &SkillDag,
    output: intersect_domain::TutorTurnOutput,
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
        let view = ActiveWorkspaceView {
            header,
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: output.question.clone(),
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: true,
            },
        };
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
        header.visible_focus = Some(repair_focus.clone());
        header.turn_mode = TurnMode::Normal;
        let view = ActiveWorkspaceView {
            header,
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: format!(
                    "Final assessment missed {}. Returning to deep study to repair `{}`.",
                    all_missed
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                    repair_focus
                ),
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: false,
            },
        };
        eb.push(DomainEvent::TutorTurnCommitted {
            turn: state.turn,
            subskill_id: Some(repair_focus.clone()),
            output: Box::new(output),
            next_phase: TrackPhase::DeepStudySession,
            next_stage: SessionStage::FrontierClimb,
            next_mode: TurnMode::Normal,
            failed_attempts: 0,
            scaffolds_used_on_subskill: 0,
            recent_hint_turn: state.recent_hint_turn,
            view: view.clone(),
        });
        effects.push(Effect::UpdateUiSurface { view });
        effects.push(Effect::InvokeTutorAgent {
            topic_id: state.topic_id.clone(),
            subskill_id: Some(repair_focus),
            phase: TrackPhase::DeepStudySession,
            turn_mode: TurnMode::Normal,
            difficulty: state.difficulty,
            failed_attempts: 0,
            reveal_threshold: state.reveal_threshold,
            scaffolds_used: 0,
            validation_feedback: None,
            attempt: 0,
        });
    }

    Ok(())
}
