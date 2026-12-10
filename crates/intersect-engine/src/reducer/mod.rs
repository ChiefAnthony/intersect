use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use intersect_domain::{
    ActiveWorkspaceView, AssessmentVerdict, CheckKind, Command, DebriefSummary,
    DifficultyDirection, DomainError, DomainEvent, EVENT_SCHEMA_VERSION, Effect, EventEnvelope,
    EventSeq, EvidenceRecord, FsrsRating, MasteryLevel, RuntimeEvent, SemanticSurface,
    SessionStage, SkillDag, SkillMapEdge, SkillMapNode, SourceId, SourceScope, Subskill,
    SubskillId, TopicId, TrackPhase, TurnFeedback, TurnMode, TurnNumber, TutorTurnOutput,
    UserSubmission, VaultMutation, VerdictKind, WorkspaceHeader, is_topic_placed,
    validate_excerpt_artifact_structure, validate_flaw_artifact, validate_sandbox_artifact,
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
    ValidationError, validate_single_question_with_language, validate_suspected_prereq,
    validate_turn_fields_in_stage_with_language,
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
        last_feedback: None,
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
        last_feedback: None,
    }
}

/// Attaches every scoped source so excerpt cadence and source checks see the full target set.
fn merge_scoped_source_ids(mut source_ids: Vec<SourceId>, scopes: &[SourceScope]) -> Vec<SourceId> {
    for scope in scopes {
        if !source_ids.contains(&scope.source_id) {
            source_ids.push(scope.source_id.clone());
        }
    }
    source_ids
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
            allow_code_exercises,
            scheduler,
            source_ids,
            topic_id: explicit_topic_id,
            source_scopes,
            parent_topic,
        }) => {
            if current.is_some() {
                return Err(EngineError::SessionAlreadyStarted);
            }
            let topic_id = match explicit_topic_id {
                Some(topic_id) => topic_id,
                None => TopicId::from_title(&topic_prompt)?,
            };
            let source_ids = merge_scoped_source_ids(source_ids, &source_scopes);
            let placed_now = !ambiguous_intent
                && dag
                    .topics
                    .get(&topic_id)
                    .is_some_and(|topic| !topic.subskills.is_empty())
                && is_topic_placed(dag, &topic_id);
            let phase = if ambiguous_intent {
                TrackPhase::IntentGuard
            } else if placed_now {
                TrackPhase::DeepStudySession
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
            } else if placed_now {
                SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown: format!(
                        "Returning to placed topic \"{}\". Opening the next study block...",
                        topic_prompt
                    ),
                    scaffold_card: None,
                    explanation_card: None,
                    timer_seconds: None,
                    hint_locked: false,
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
                last_feedback: None,
            };

            let mut events = vec![EventEnvelope {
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
                    allow_code_exercises,
                    scheduler,
                    source_ids: source_ids.clone(),
                    source_scopes: source_scopes.clone(),
                    parent_topic: parent_topic.clone(),
                    topic_subskills: if placed_now {
                        dag.topic_subskills(&topic_id)
                            .iter()
                            .map(|subskill| subskill.id.clone())
                            .collect()
                    } else {
                        Vec::new()
                    },
                    view: view.clone(),
                },
            }];
            let mut effects = Vec::new();
            if placed_now {
                if dag.all_topic_subskills_mastered(&topic_id) {
                    effects.push(Effect::UpdateUiSurface { view });
                    effects.push(Effect::GenerateFinalExam {
                        topic_id: topic_id.clone(),
                        subskills: dag
                            .topic_subskills(&topic_id)
                            .iter()
                            .map(|subskill| subskill.id.clone())
                            .collect(),
                    });
                } else {
                    let base = SessionState::replay(&events)?;
                    let mut eb = EventBuilder::new(&base, now);
                    start_block(&mut eb, &mut effects, dag, None, now)?;
                    let (_, block_events) = eb.finish()?;
                    events.extend(block_events);
                }
            } else {
                effects.push(Effect::UpdateUiSurface { view });
                if !ambiguous_intent {
                    effects.push(Effect::GenerateCurriculum {
                        topic_id,
                        topic_prompt,
                        target_level,
                        source_ids,
                        source_scopes,
                        parent_topic,
                    });
                }
            }
            let state = SessionState::replay(&events)?;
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
    let study_language = dag
        .topics
        .get(&state.topic_id)
        .map(|topic| topic.study_language)
        .unwrap_or_default();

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
            let view = ActiveWorkspaceView {
                header,
                surface,
                last_feedback: None,
            };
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
                    source_ids: state.source_ids.clone(),
                    source_scopes: state.source_scopes.clone(),
                    parent_topic: state.parent_topic.clone(),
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
            effects.push(Effect::PersistVaultMutation {
                mutation: VaultMutation::MarkTopicPlaced {
                    topic_id: state.topic_id.clone(),
                },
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
            if state.pending_submission.is_some()
                || state.awaiting_tutor_turn
                || state.awaiting_sandbox_check
            {
                return Err(EngineError::TutorTurnPending {
                    command: "override_focus",
                });
            }
            if let Some(surprise) = &state.surprise {
                // Changing focus ends the stealth review without a grade. The target keeps its
                // FSRS schedule, so a later review picks it up instead of losing it.
                eb.push(DomainEvent::SurpriseReviewDeferred {
                    target: surprise.target.clone(),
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
                effects.push(Effect::PersistVaultMutation {
                    mutation: VaultMutation::MarkTopicPlaced {
                        topic_id: state.topic_id.clone(),
                    },
                });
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

            if state.pending_submission.is_some()
                || state.awaiting_tutor_turn
                || state.awaiting_sandbox_check
            {
                return Err(EngineError::TutorTurnPending {
                    command: "submit_answer",
                });
            }

            match (&submission, state.pending_sandbox_exercise.clone()) {
                (
                    UserSubmission::SandboxExercise {
                        submitted_artifact,
                        submit_final,
                        ..
                    },
                    Some(artifact),
                ) => {
                    let submitted = submitted_artifact.clone();
                    let is_final = *submit_final;
                    let turn = if is_final {
                        state.turn.next()
                    } else {
                        state.turn
                    };
                    eb.push(DomainEvent::LearnerSubmitted {
                        turn,
                        subskill_id: pacer::tutor_context(state).subskill_id,
                        submission,
                    });
                    effects.push(Effect::RunSandboxCheck {
                        artifact,
                        submitted_artifact: submitted,
                        submit_final: is_final,
                    });
                }
                _ => {
                    let next_turn = state.turn.next();
                    eb.push(DomainEvent::LearnerSubmitted {
                        turn: next_turn,
                        subskill_id: pacer::tutor_context(state).subskill_id,
                        submission,
                    });
                    effects.push(tutor_effect(&eb.state, None, 0));
                }
            }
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
            validate_turn_fields_in_stage_with_language(
                &mut output,
                state.phase,
                validation_stage,
                state.turn_mode,
                state.failed_attempts,
                state.reveal_threshold,
                state.scaffolds_used_on_subskill,
                state.pending_submission.is_some(),
                study_language,
            )?;

            // Deep-study handlers validate the nominated prerequisite against the skill they assess.
            if state.phase != TrackPhase::DeepStudySession
                && let (Some(verdict), Some(sub_id)) =
                    (output.verdict.as_mut(), state.active_subskill.as_ref())
            {
                validate_suspected_prereq(verdict, dag, sub_id);
            }

            gate_flaw_spotter_verdict(state, &mut output);
            gate_sandbox_verdict(state, &mut output);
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
                validate_single_question_with_language(&item.prompt, study_language)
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
                last_feedback: None,
            };
            // The answer key travels in the event only. The view never carries it.
            eb.push(DomainEvent::FlawSpotterPresented {
                artifact,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Runtime(RuntimeEvent::SandboxExerciseAuthored { artifact }) => {
            if state.phase != TrackPhase::DeepStudySession
                || state.stage != SessionStage::FrontierClimb
                || state.surprise.is_some()
                || state.pending_submission.is_some()
                || state.awaiting_sandbox_check
            {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "sandbox_exercise_authored",
                    phase: state.phase,
                });
            }
            validate_sandbox_artifact(&artifact).map_err(EngineError::InvalidArtifact)?;
            let view = ActiveWorkspaceView {
                header: header_from(state),
                surface: SemanticSurface::SandboxExerciseSurface {
                    starter_artifact: artifact.starter_artifact.clone(),
                    language: artifact.language.as_str().to_owned(),
                    exercise_prompt: artifact.exercise_prompt.clone(),
                    test_specs: artifact.test_specs.clone(),
                    last_runner_output: None,
                },
                last_feedback: None,
            };
            eb.push(DomainEvent::SandboxExercisePresented {
                artifact,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Runtime(RuntimeEvent::ExcerptInterrogationAuthored { artifact }) => {
            if state.phase != TrackPhase::DeepStudySession
                || state.stage != SessionStage::FrontierClimb
                || state.surprise.is_some()
                || state.pending_submission.is_some()
                || state.awaiting_sandbox_check
            {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "excerpt_interrogation_authored",
                    phase: state.phase,
                });
            }
            validate_excerpt_artifact_structure(&artifact).map_err(EngineError::InvalidArtifact)?;
            validate_single_question_with_language(&artifact.question, study_language)?;
            let view = ActiveWorkspaceView {
                header: header_from(state),
                surface: SemanticSurface::ExcerptInterrogationSurface {
                    source_id: artifact.source_id.clone(),
                    citation: artifact.citation.clone(),
                    excerpt_markdown: artifact.excerpt_markdown.clone(),
                    highlighted_anchor: artifact.highlighted_anchor.clone(),
                    question: artifact.question.clone(),
                },
                last_feedback: None,
            };
            // The rubric travels in the event only. The view never carries it.
            eb.push(DomainEvent::ExcerptInterrogationPresented {
                artifact,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
        }

        EngineInput::Runtime(RuntimeEvent::SandboxCheckCompleted {
            result,
            submit_final,
        }) => {
            if !state.awaiting_sandbox_check {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "sandbox_check_completed",
                    phase: state.phase,
                });
            }
            let artifact = state.pending_sandbox_exercise.as_ref().ok_or_else(|| {
                EngineError::InvalidArtifact(
                    "sandbox check completed without active exercise".into(),
                )
            })?;
            let submitted_code = match state.pending_submission.as_ref() {
                Some(UserSubmission::SandboxExercise {
                    submitted_artifact, ..
                }) => submitted_artifact.clone(),
                _ => {
                    return Err(EngineError::InvalidArtifact(
                        "sandbox check completed without sandbox submission".into(),
                    ));
                }
            };
            // Echoing the submitted code into `starter_artifact` lets unmodified UI clients
            // preserve the learner's edited code across `Run Tests` updates.
            let view = ActiveWorkspaceView {
                header: header_from(state),
                surface: SemanticSurface::SandboxExerciseSurface {
                    starter_artifact: submitted_code,
                    language: artifact.language.as_str().to_owned(),
                    exercise_prompt: artifact.exercise_prompt.clone(),
                    test_specs: artifact.test_specs.clone(),
                    last_runner_output: Some(result.summary.clone()),
                },
                last_feedback: None,
            };
            eb.push(DomainEvent::SandboxRunRecorded {
                result,
                submit_final,
                view: view.clone(),
            });
            effects.push(Effect::UpdateUiSurface { view });
            if submit_final {
                effects.push(tutor_effect(&eb.state, None, 0));
            }
        }

        EngineInput::Runtime(RuntimeEvent::ExternalSurfaceRequested {
            surface,
            sandbox_artifact,
            flaw_artifact,
        }) => {
            if state.paused {
                return Err(EngineError::SessionPaused);
            }
            if state.phase == TrackPhase::Completed {
                return Err(EngineError::InvalidPhaseForCommand {
                    command: "open_surface",
                    phase: state.phase,
                });
            }
            if state.pending_submission.is_some()
                || state.awaiting_tutor_turn
                || state.awaiting_sandbox_check
            {
                return Err(EngineError::TutorTurnPending {
                    command: "open_surface",
                });
            }
            let surface = *surface;
            let sandbox_artifact = sandbox_artifact.map(|b| *b);
            let flaw_artifact = flaw_artifact.map(|b| *b);
            if let Some(ref artifact) = sandbox_artifact {
                validate_sandbox_artifact(artifact).map_err(EngineError::InvalidArtifact)?;
            }
            if let Some(ref artifact) = flaw_artifact {
                validate_flaw_artifact(artifact).map_err(EngineError::InvalidArtifact)?;
            }
            let view = ActiveWorkspaceView {
                header: header_from(state),
                surface: surface.clone(),
                last_feedback: None,
            };
            eb.push(DomainEvent::ExternalSurfaceOpened {
                surface,
                sandbox_artifact,
                flaw_artifact,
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
            if state.stage != SessionStage::FrontierClimb {
                return Err(EngineError::InvalidStageForCommand {
                    command: "just_tell_me",
                    stage: state.stage,
                });
            }
            if state.surprise.is_some() {
                // The learner gets the same explanation turn; the hidden item is graded failed.
                deep_study::just_tell_me_during_surprise(state, dag, now, &mut eb, &mut effects)?;
            } else {
                let sub_id = state.active_subskill.clone().ok_or_else(|| {
                    EngineError::Replay("no active subskill for just_tell_me".into())
                })?;
                eb.push(DomainEvent::JustTellMeInvoked {
                    subskill_id: sub_id,
                    next_mode: TurnMode::JustTellMe,
                });
                effects.push(tutor_effect(&eb.state, None, 0));
            }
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
        verdict.explanation_of_gap =
            Some("The selected lines do not overlap the planted flaw.".into());
    }
}

/// A SandboxExercise submission whose deterministic runner failed cannot be graded Correct.
fn gate_sandbox_verdict(state: &SessionState, output: &mut TutorTurnOutput) {
    let (
        Some(result),
        Some(UserSubmission::SandboxExercise {
            submit_final: true, ..
        }),
        Some(verdict),
    ) = (
        state.pending_sandbox_result.as_ref(),
        state.pending_submission.as_ref(),
        output.verdict.as_mut(),
    )
    else {
        return;
    };
    verdict.check_kind = CheckKind::SandboxVerified;
    if !result.passed && verdict.verdict == VerdictKind::Correct {
        verdict.verdict = VerdictKind::Incorrect;
        verdict.explanation_of_gap = Some("The deterministic sandbox tests did not pass.".into());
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

mod deep_study;
mod diagnostic;
mod final_exam;

use deep_study::{TurnCx, handle_deep_study_turn};
use diagnostic::handle_diagnostic_turn;
use final_exam::handle_final_assessment_turn;
