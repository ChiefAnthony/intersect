use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, CodeSpan, Command, ConfidencePct, DomainEvent, Effect,
    EventEnvelope, ExcerptInterrogationArtifact, FlawSpotterArtifact, MappedCurriculum,
    MasteryLevel, ProposedSubskill, RuntimeEvent, SchedulerConfig, SemanticSurface, SessionId,
    SkillDag, SourceId, SourceScope, Subskill, SubskillId, Topic, TopicId, TutorTurnOutput,
    UserSubmission, VerdictKind,
};
use intersect_engine::{EngineError, EngineInput, SessionState, pacer, reduce};

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

fn sub(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn source(s: &str) -> SourceId {
    SourceId::new(s).unwrap()
}

fn topic() -> TopicId {
    TopicId::new("raft-consensus").unwrap()
}

fn artifact() -> ExcerptInterrogationArtifact {
    ExcerptInterrogationArtifact {
        source_id: source("src-raft"),
        chunk_index: 0,
        citation: "raft.md:1-2 (# Leader Election)".into(),
        excerpt_markdown: "A leader needs a majority\nof votes before committing.".into(),
        highlighted_anchor: "a majority of votes".into(),
        question: "Why does a leader need a majority of votes?".into(),
        grounding_rubric: "Mentions quorum intersection.".into(),
    }
}

fn flaw() -> FlawSpotterArtifact {
    FlawSpotterArtifact {
        numbered_artifact: "1: a\n2: b\n3: c".into(),
        language_or_domain: "rust".into(),
        prompt_question: "Which line is wrong?".into(),
        flaw_spans: vec![CodeSpan {
            start_line: 3,
            end_line: 3,
        }],
        answer_explanation: "line 3 is off by one".into(),
    }
}

fn tutor_reply(verdict: Option<AssessmentVerdict>, question: &str) -> TutorTurnOutput {
    TutorTurnOutput {
        verdict,
        scaffold_markdown: None,
        explanation_markdown: None,
        question: question.into(),
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: question.into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: false,
        },
    }
}

fn correct() -> AssessmentVerdict {
    AssessmentVerdict {
        verdict: VerdictKind::Correct,
        check_kind: CheckKind::Prediction,
        explanation_of_gap: None,
        suspected_weak_prereq: None,
        detected_misconceptions: vec![],
    }
}

fn setup(source_ids: Vec<SourceId>) -> (SkillDag, SessionState, Vec<EventEnvelope>) {
    setup_with_scopes(source_ids, Vec::new())
}

fn setup_with_scopes(
    source_ids: Vec<SourceId>,
    source_scopes: Vec<SourceScope>,
) -> (SkillDag, SessionState, Vec<EventEnvelope>) {
    setup_full(source_ids, source_scopes, true)
}

fn setup_full(
    source_ids: Vec<SourceId>,
    source_scopes: Vec<SourceScope>,
    allow_code_exercises: bool,
) -> (SkillDag, SessionState, Vec<EventEnvelope>) {
    let mut dag = SkillDag::new();
    let t = topic();
    let ids = [sub("raft-1"), sub("raft-2"), sub("raft-3"), sub("raft-4")];
    dag.topics.insert(
        t.clone(),
        Topic {
            id: t.clone(),
            title: "Raft Consensus".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: ids.to_vec(),
            parent_topic: None,
            overview_markdown: String::new(),
            sources: source_ids.clone(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
        },
    );
    for id in &ids {
        dag.subskills.insert(
            id.clone(),
            Subskill {
                id: id.clone(),
                title: id.as_str().to_owned(),
                topics: vec![t.clone()],
                mastery_level: MasteryLevel::GUIDED,
                target_level: MasteryLevel::INDEPENDENT,
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                fsrs: Default::default(),
                evidence_at_current_level: vec![],
                last_applied_events: BTreeMap::new(),
                notes_markdown: String::new(),
                source_anchors: Vec::new(),
            },
        );
    }

    let mut log = Vec::new();
    let out = reduce(
        None,
        &dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-excerpt01").unwrap(),
            topic_prompt: "Raft Consensus".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            // The seeded topic already carries Guided mastery, which now counts as placed.
            // Intent Guard is the remaining path that still maps and diagnoses.
            ambiguous_intent: true,
            allow_code_exercises,
            scheduler: SchedulerConfig::default(),
            source_ids: source_ids.clone(),
            topic_id: None,
            source_scopes: source_scopes.clone(),
            parent_topic: None,
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    let mut state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::ConfirmIntent {
            mastery_track: true,
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    let curriculum = MappedCurriculum {
        topic_id: t.clone(),
        title: "Raft Consensus".into(),
        subskills: ids
            .iter()
            .map(|id| ProposedSubskill {
                id: id.clone(),
                title: id.as_str().to_owned(),
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            })
            .collect(),
        overview_markdown: String::new(),
        sources: source_ids,
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::CurriculumMapped { curriculum }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(tutor_reply(None, "Diagnostic Q1?")),
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    for i in 0..4 {
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: UserSubmission::PromptAndReason {
                    reasoning_scratchpad: "thinking".into(),
                    final_answer: "idk".into(),
                    confidence_pct: ConfidencePct::new(20).unwrap(),
                },
            }),
            now(),
        )
        .unwrap();
        log.extend(out.events);
        state = out.state;

        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(tutor_reply(
                    Some(AssessmentVerdict {
                        verdict: VerdictKind::Incorrect,
                        check_kind: CheckKind::Prediction,
                        explanation_of_gap: None,
                        suspected_weak_prereq: None,
                        detected_misconceptions: vec![],
                    }),
                    &format!("Diagnostic Q{}?", i + 2),
                )),
            }),
            now(),
        )
        .unwrap();
        log.extend(out.events);
        state = out.state;
    }

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::ConfirmPlacement {
            override_focus: None,
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(tutor_reply(None, "Ready to practice Raft?")),
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    (dag, state, log)
}

/// Runs one assessed FrontierClimb turn and returns its effects.
fn assessed_turn(
    dag: &SkillDag,
    state: &mut SessionState,
    log: &mut Vec<EventEnvelope>,
) -> Vec<Effect> {
    let submission = if state.pending_flaw_key.is_some() {
        UserSubmission::FlawSpotter {
            selected_spans: vec![CodeSpan {
                start_line: 3,
                end_line: 3,
            }],
            explanation: "inclusive range is off by one".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        }
    } else {
        UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum".into(),
            final_answer: "a majority agrees".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        }
    };
    let out = reduce(
        Some(state),
        dag,
        EngineInput::Command(Command::SubmitAnswer { submission }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    *state = out.state;

    let out = reduce(
        Some(state),
        dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(tutor_reply(
                Some(correct()),
                "What does quorum intersection guarantee?",
            )),
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events.clone());
    *state = out.state;
    let effects = out.effects;

    // A FlawSpotter effect must be presented before the next submission, because the committed
    // view is a transition that owes the learner an authored card. Excerpts are left to the test
    // so it can assert the cadence reset itself.
    if effects
        .iter()
        .any(|effect| matches!(effect, Effect::AuthorArtifact { .. }))
    {
        let out = reduce(
            Some(state),
            dag,
            EngineInput::Runtime(RuntimeEvent::ArtifactAuthored { artifact: flaw() }),
            now(),
        )
        .unwrap();
        log.extend(out.events);
        *state = out.state;
    }
    effects
}

fn has_excerpt_effect(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::AuthorExcerptInterrogation { .. }))
}

fn has_flaw_effect(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::AuthorArtifact { .. }))
}

fn has_sandbox_effect(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::AuthorSandboxExercise { .. }))
}

#[test]
fn authored_surface_cooldown_is_symmetric_across_all_three_surfaces() {
    let guided = MasteryLevel::GUIDED;
    assert!(!pacer::excerpt_interrogation_due(true, guided, 10, 10, 0));
    assert!(!pacer::excerpt_interrogation_due(true, guided, 10, 0, 10));
    assert!(!pacer::flaw_spotter_due(true, guided, 10, 10, 0));
    assert!(!pacer::flaw_spotter_due(true, guided, 10, 0, 10));
    assert!(!pacer::sandbox_exercise_due(true, guided, 10, 10, 0));
    assert!(!pacer::sandbox_exercise_due(true, guided, 10, 0, 10));
    assert!(pacer::excerpt_interrogation_due(true, guided, 10, 2, 2));
    assert!(pacer::flaw_spotter_due(true, guided, 10, 2, 2));
    assert!(pacer::sandbox_exercise_due(true, guided, 10, 2, 2));
    assert!(!pacer::excerpt_interrogation_due(false, guided, 10, 10, 10));
    assert!(!pacer::excerpt_interrogation_due(
        true,
        MasteryLevel::NOVICE,
        10,
        10,
        10
    ));
    assert!(!pacer::excerpt_interrogation_due(true, guided, 2, 10, 10));
}

#[test]
fn sourced_sessions_schedule_excerpt_after_three_frontier_turns() {
    let (dag, mut state, mut log) = setup(vec![source("src-raft")]);
    assert_eq!(state.source_ids, vec![source("src-raft")]);

    let first = assessed_turn(&dag, &mut state, &mut log);
    assert!(!has_excerpt_effect(&first));
    let second = assessed_turn(&dag, &mut state, &mut log);
    assert!(!has_excerpt_effect(&second));
    let third = assessed_turn(&dag, &mut state, &mut log);
    assert!(
        has_excerpt_effect(&third),
        "third assessed frontier turn should schedule an excerpt interrogation"
    );
    assert!(third.iter().any(|effect| matches!(
        effect,
        Effect::AuthorExcerptInterrogation { source_ids, .. } if source_ids == &vec![source("src-raft")]
    )));
}

#[test]
fn prose_book_session_schedules_excerpt_but_never_code_exercises() {
    let (dag, mut state, mut log) = setup_full(vec![source("book")], Vec::new(), false);
    assert!(!state.allow_code_exercises);

    let mut saw_excerpt = false;
    for _ in 0..3 {
        let effects = assessed_turn(&dag, &mut state, &mut log);
        assert!(
            !has_flaw_effect(&effects),
            "a prose-only book must never schedule a FlawSpotter"
        );
        assert!(
            !has_sandbox_effect(&effects),
            "a prose-only book must never schedule a SandboxExercise"
        );
        saw_excerpt |= has_excerpt_effect(&effects);
    }
    assert!(
        saw_excerpt,
        "a prose-only book still schedules an excerpt interrogation"
    );
}

#[test]
fn sourced_scopes_reach_excerpt_effects_and_survive_replay() {
    let scope = SourceScope {
        source_id: source("src-raft"),
        source_content_hash: "hash-raft".into(),
        section_indices: vec![1],
        page_start: Some(3),
        page_end: Some(5),
    };
    let (dag, mut state, mut log) = setup_with_scopes(Vec::new(), vec![scope.clone()]);
    assert_eq!(state.source_ids, vec![source("src-raft")]);
    assert_eq!(state.source_scopes, vec![scope.clone()]);

    let mut scheduled_scopes = None;
    for _ in 0..3 {
        let effects = assessed_turn(&dag, &mut state, &mut log);
        if let Some(scopes) = effects.iter().find_map(|effect| match effect {
            Effect::AuthorExcerptInterrogation { source_scopes, .. } => Some(source_scopes.clone()),
            _ => None,
        }) {
            scheduled_scopes = Some(scopes);
        }
    }
    assert_eq!(scheduled_scopes, Some(vec![scope.clone()]));

    let replayed = SessionState::replay(&log).unwrap();
    assert_eq!(replayed.source_scopes, vec![scope]);
    assert_eq!(replayed.parent_topic, None);
}

#[test]
fn unsourced_sessions_never_schedule_excerpt_interrogation() {
    let (dag, mut state, mut log) = setup(Vec::new());
    let mut scheduled_excerpt = false;
    let mut scheduled_flaw = false;
    for _ in 0..6 {
        let effects = assessed_turn(&dag, &mut state, &mut log);
        scheduled_excerpt |= has_excerpt_effect(&effects);
        scheduled_flaw |= has_flaw_effect(&effects);
        if scheduled_flaw {
            break;
        }
    }
    assert!(!scheduled_excerpt);
    assert!(
        scheduled_flaw,
        "unsourced sessions must keep the M1-M5 FlawSpotter cadence"
    );
}

#[test]
fn presenting_an_excerpt_resets_the_interval_and_replays_identically() {
    let (dag, mut state, mut log) = setup(vec![source("src-raft")]);
    for _ in 0..3 {
        assessed_turn(&dag, &mut state, &mut log);
    }
    assert_eq!(state.pacer.turns_since_excerpt, 3);

    let artifact = artifact();
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::ExcerptInterrogationAuthored {
            artifact: artifact.clone(),
        }),
        now(),
    )
    .unwrap();
    assert!(out.events.iter().any(|envelope| matches!(
        &envelope.event,
        DomainEvent::ExcerptInterrogationPresented { artifact: presented, .. }
            if presented == &artifact
    )));
    assert!(
        out.effects
            .iter()
            .any(|effect| matches!(effect, Effect::UpdateUiSurface { .. }))
    );
    match &out.state.active_view.surface {
        SemanticSurface::ExcerptInterrogationSurface {
            citation,
            highlighted_anchor,
            question,
            ..
        } => {
            assert_eq!(citation, &artifact.citation);
            assert_eq!(highlighted_anchor, &artifact.highlighted_anchor);
            assert_eq!(question, &artifact.question);
        }
        other => panic!("expected ExcerptInterrogationSurface, got {other:?}"),
    }
    assert_eq!(out.state.pacer.turns_since_excerpt, 0);
    assert_eq!(out.state.pending_excerpt.as_ref(), Some(&artifact));
    let view_json = serde_json::to_string(&out.state.active_view).unwrap();
    assert!(!view_json.contains(&artifact.grounding_rubric));
    assert!(!view_json.contains("grounding_rubric"));

    log.extend(out.events);
    let replayed = SessionState::replay(&log).unwrap();
    assert_eq!(replayed, out.state);
    assert_eq!(replayed.pending_excerpt.as_ref(), Some(&artifact));
}

#[test]
fn excerpt_authoring_rejects_bad_anchors_and_multi_question_output() {
    let (dag, state, _log) = setup(vec![source("src-raft")]);

    let mut bad_anchor = artifact();
    bad_anchor.highlighted_anchor = "not in the excerpt".into();
    let err = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::ExcerptInterrogationAuthored {
            artifact: bad_anchor,
        }),
        now(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::InvalidArtifact(_)), "{err}");

    let mut multi_question = artifact();
    multi_question.question = "Why a majority? What breaks without it?".into();
    let err = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::ExcerptInterrogationAuthored {
            artifact: multi_question,
        }),
        now(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::Validation(_)), "{err}");

    let mut empty_rubric = artifact();
    empty_rubric.grounding_rubric.clear();
    let err = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::ExcerptInterrogationAuthored {
            artifact: empty_rubric,
        }),
        now(),
    )
    .unwrap_err();
    assert!(matches!(err, EngineError::InvalidArtifact(_)), "{err}");
}
