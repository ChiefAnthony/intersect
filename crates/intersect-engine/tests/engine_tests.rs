use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, Command, ConfidencePct, DifficultyDirection, Effect,
    EventEnvelope, FinalExamItem, FinalExamPlan, FsrsState, MappedCurriculum, MasteryLevel,
    PrerequisiteWeight, ProposedSubskill, RuntimeEvent, SemanticSurface, SessionId, SkillDag,
    Subskill, SubskillId, Topic, TopicId, TrackPhase, TurnMode, TutorTurnOutput, UserSubmission,
    VerdictKind,
};
use intersect_engine::{
    EngineError, EngineInput, MAX_VALIDATION_RETRIES, SessionState, ValidationError, reduce,
    validate_single_question, validate_turn_fields,
};
use proptest::prelude::*;

fn fixed_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

fn prompt_surface(q: &str) -> SemanticSurface {
    SemanticSurface::PromptAndReasonSurface {
        prompt_markdown: q.to_owned(),
        scaffold_card: None,
        explanation_card: None,
        timer_seconds: None,
        hint_locked: false,
    }
}

fn opener(question: &str) -> TutorTurnOutput {
    TutorTurnOutput {
        verdict: None,
        scaffold_markdown: None,
        explanation_markdown: None,
        question: question.into(),
        surface: prompt_surface(question),
    }
}

fn sample_curriculum() -> MappedCurriculum {
    let w = PrerequisiteWeight::new(0.7).unwrap();
    MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft Consensus".into(),
        subskills: vec![
            ProposedSubskill {
                id: SubskillId::new("terms-and-clocks").unwrap(),
                title: "Terms and Logical Clocks".into(),
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
            ProposedSubskill {
                id: SubskillId::new("leader-election").unwrap(),
                title: "Leader Election".into(),
                prerequisites: vec![SubskillId::new("terms-and-clocks").unwrap()],
                prerequisite_weights: BTreeMap::from([(
                    SubskillId::new("terms-and-clocks").unwrap(),
                    w,
                )]),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
            ProposedSubskill {
                id: SubskillId::new("log-replication").unwrap(),
                title: "Log Replication".into(),
                prerequisites: vec![SubskillId::new("leader-election").unwrap()],
                prerequisite_weights: BTreeMap::from([(
                    SubskillId::new("leader-election").unwrap(),
                    w,
                )]),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
            ProposedSubskill {
                id: SubskillId::new("safety-commit-rule").unwrap(),
                title: "Safety Commit Rule".into(),
                prerequisites: vec![SubskillId::new("log-replication").unwrap()],
                prerequisite_weights: BTreeMap::from([(
                    SubskillId::new("log-replication").unwrap(),
                    w,
                )]),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
        ],
        overview_markdown: "Raft consensus overview".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

fn dag_from_curriculum(curr: &MappedCurriculum, target: MasteryLevel) -> SkillDag {
    let mut dag = SkillDag::new();
    dag.topics.insert(
        curr.topic_id.clone(),
        Topic {
            id: curr.topic_id.clone(),
            title: curr.title.clone(),
            target_level: target,
            subskills: curr.subskills.iter().map(|s| s.id.clone()).collect(),
            parent_topic: None,
            overview_markdown: curr.overview_markdown.clone(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
        },
    );
    for p in &curr.subskills {
        dag.subskills.insert(
            p.id.clone(),
            Subskill {
                id: p.id.clone(),
                title: p.title.clone(),
                topics: vec![curr.topic_id.clone()],
                mastery_level: MasteryLevel::UNSEEN,
                target_level: target,
                prerequisites: p.prerequisites.clone(),
                prerequisite_weights: p.prerequisite_weights.clone(),
                fsrs: FsrsState::default(),
                evidence_at_current_level: Vec::new(),
                last_applied_events: BTreeMap::new(),
                notes_markdown: p.initial_notes.clone(),
                source_anchors: Vec::new(),
            },
        );
    }
    dag
}

fn apply_mutations(dag: &mut SkillDag, effects: &[Effect]) {
    for eff in effects {
        if let Effect::PersistVaultMutation {
            mutation:
                intersect_domain::VaultMutation::ApplyMasteryUpdate {
                    subskill_id,
                    after_level,
                    evidence_added,
                    evidence_cleared,
                    ..
                },
        } = eff
            && let Some(sub) = dag.subskills.get_mut(subskill_id)
        {
            sub.mastery_level = *after_level;
            if *evidence_cleared {
                sub.evidence_at_current_level.clear();
            } else if let Some(ev) = evidence_added {
                sub.evidence_at_current_level.push(ev.clone());
            }
        }
        if let Effect::PersistVaultMutation {
            mutation:
                intersect_domain::VaultMutation::ApplyFsrsUpdate {
                    subskill_id, after, ..
                },
        } = eff
            && let Some(sub) = dag.subskills.get_mut(subskill_id)
        {
            sub.fsrs = after.clone();
        }
    }
}

fn submission(answer: &str, confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "thinking through invariants".into(),
        final_answer: answer.to_owned(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

fn bootstrap_deep_study(target: MasteryLevel) -> (SessionState, SkillDag, Vec<EventEnvelope>) {
    let now = fixed_time();
    let curr = sample_curriculum();
    let mut dag = SkillDag::new();
    let mut log = Vec::new();

    let out = reduce(
        None,
        &dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-1").unwrap(),
            topic_prompt: "Raft Consensus".into(),
            target_level: target,
            reveal_threshold: 2,
            ambiguous_intent: false,
            allow_code_exercises: true,
            scheduler: Default::default(),
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        now,
    )
    .unwrap();
    log.extend(out.events);
    let mut state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::CurriculumMapped {
            curriculum: curr.clone(),
        }),
        now,
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;
    dag = dag_from_curriculum(&curr, target);

    // Opening diagnostic prompt.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: None,
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "What does a Raft term number represent?".into(),
                surface: prompt_surface("What does a Raft term number represent?"),
            }),
        }),
        now,
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    // Complete 4 diagnostic turns (clamped to 4 for 4 subskills).
    for _ in 0..state.diagnostic_target_turns {
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission("not sure", 30),
            }),
            now,
        )
        .unwrap();
        log.extend(out.events);
        state = out.state;

        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(TutorTurnOutput {
                    verdict: Some(AssessmentVerdict {
                        verdict: VerdictKind::Incorrect,
                        check_kind: CheckKind::Prediction,
                        explanation_of_gap: Some("should be stripped in diagnostic".into()),
                        suspected_weak_prereq: None,
                        detected_misconceptions: vec![],
                    }),
                    scaffold_markdown: None,
                    explanation_markdown: None,
                    question: "Next diagnostic question?".into(),
                    surface: prompt_surface("Next diagnostic question?"),
                }),
            }),
            now,
        )
        .unwrap();
        log.extend(out.events);
        state = out.state;
    }

    assert_eq!(state.phase, TrackPhase::PlacementReview);

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::ConfirmPlacement {
            override_focus: None,
        }),
        now,
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;
    assert_eq!(state.phase, TrackPhase::DeepStudySession);

    // Opening deep-study question: the learner may only answer once it has been shown.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: None,
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Why does a candidate bump its term?".into(),
                surface: prompt_surface("Why does a candidate bump its term?"),
            }),
        }),
        now,
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;
    assert!(!state.awaiting_tutor_turn);
    (state, dag, log)
}

#[test]
fn single_question_validator_handles_imperatives_code_and_rejects_multi_questions() {
    // Imperative with zero `?` passes.
    assert!(
        validate_single_question("Explain why a candidate increments its term before voting.")
            .is_ok()
    );

    // Rust `?` operator and SQL `?` placeholders inside code spans pass.
    assert!(
        validate_single_question(
            "What happens when `let x = foo()?;` runs inside a function returning `Option<T>`?"
        )
        .is_ok()
    );
    assert!(validate_single_question(
        "Given ```sql\nSELECT * FROM t WHERE a = ? AND b = ?;\n```, why does this query avoid injection?"
    )
    .is_ok());
    assert!(
        validate_single_question(
            "When the log prints \"stale term?\", what state does the follower enter?"
        )
        .is_ok()
    );

    // Multiple questions fail.
    assert!(matches!(
        validate_single_question("What is a term? And why does Raft use quorums?"),
        Err(ValidationError::MultipleQuestions(2))
    ));

    // Multi-part numbered list fails.
    assert!(matches!(
        validate_single_question("Answer both:\n1. Explain terms.\n2. Explain elections."),
        Err(ValidationError::MultiPartList)
    ));
}

#[test]
fn intent_guard_handles_quick_answer_exit_and_mastery_track_entry() {
    let now = fixed_time();
    let dag = SkillDag::new();

    let started = reduce(
        None,
        &dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-intent").unwrap(),
            topic_prompt: "Raft".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            ambiguous_intent: true,
            allow_code_exercises: true,
            scheduler: Default::default(),
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        now,
    )
    .unwrap();
    assert_eq!(started.state.phase, TrackPhase::IntentGuard);

    let quick = reduce(
        Some(&started.state),
        &dag,
        EngineInput::Command(Command::ConfirmIntent {
            mastery_track: false,
        }),
        now,
    )
    .unwrap();
    assert_eq!(quick.state.phase, TrackPhase::Completed);

    let mastery = reduce(
        Some(&started.state),
        &dag,
        EngineInput::Command(Command::ConfirmIntent {
            mastery_track: true,
        }),
        now,
    )
    .unwrap();
    assert_eq!(mastery.state.phase, TrackPhase::CurriculumMapping);
    assert!(
        mastery
            .effects
            .iter()
            .any(|e| matches!(e, Effect::GenerateCurriculum { .. }))
    );
}

#[test]
fn micro_scaffold_foothold_is_capped_at_seven_hundred_chars() {
    let mut within = TutorTurnOutput {
        verdict: None,
        scaffold_markdown: Some("a".repeat(700)),
        explanation_markdown: None,
        question: "What breaks first?".into(),
        surface: prompt_surface("What breaks first?"),
    };
    assert!(
        validate_turn_fields(
            &mut within,
            TrackPhase::DeepStudySession,
            TurnMode::MicroScaffold,
            0,
            2,
            0,
            false
        )
        .is_ok()
    );

    let mut too_long = TutorTurnOutput {
        verdict: None,
        scaffold_markdown: Some("a".repeat(701)),
        explanation_markdown: None,
        question: "What breaks first?".into(),
        surface: prompt_surface("What breaks first?"),
    };
    assert_eq!(
        validate_turn_fields(
            &mut too_long,
            TrackPhase::DeepStudySession,
            TurnMode::MicroScaffold,
            0,
            2,
            0,
            false
        ),
        Err(ValidationError::ScaffoldTooLong { len: 701, max: 700 })
    );
}

#[test]
fn diagnostic_blocks_scaffolds_explanations_and_strips_gap_feedback() {
    let mut output = TutorTurnOutput {
        verdict: Some(AssessmentVerdict {
            verdict: VerdictKind::Incorrect,
            check_kind: CheckKind::Prediction,
            explanation_of_gap: Some("Raft uses monotonic terms".into()),
            suspected_weak_prereq: None,
            detected_misconceptions: vec![],
        }),
        scaffold_markdown: Some("Here is a hint".into()),
        explanation_markdown: None,
        question: "What happens on a stale term?".into(),
        surface: prompt_surface("What happens on a stale term?"),
    };

    assert!(matches!(
        validate_turn_fields(
            &mut output,
            TrackPhase::Diagnostic,
            TurnMode::Normal,
            0,
            2,
            0,
            false
        ),
        Err(ValidationError::ScaffoldNotAllowed { .. })
    ));

    output.scaffold_markdown = None;
    output.explanation_markdown = Some("Direct answer".into());
    assert!(matches!(
        validate_turn_fields(
            &mut output,
            TrackPhase::Diagnostic,
            TurnMode::Normal,
            0,
            2,
            0,
            false
        ),
        Err(ValidationError::ExplanationNotAllowed { .. })
    ));

    output.explanation_markdown = None;
    assert!(
        validate_turn_fields(
            &mut output,
            TrackPhase::Diagnostic,
            TurnMode::Normal,
            0,
            2,
            0,
            false
        )
        .is_ok()
    );
    assert_eq!(output.verdict.unwrap().explanation_of_gap, None);
}

#[test]
fn field_allow_list_blocks_premature_explanation_and_retries_bounded() {
    let (state, dag, _) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
    let now = fixed_time();

    let mut bad = TutorTurnOutput {
        verdict: None,
        scaffold_markdown: None,
        explanation_markdown: Some("Premature full answer".into()),
        question: "What is a term?".into(),
        surface: prompt_surface("What is a term?"),
    };
    assert!(matches!(
        validate_turn_fields(
            &mut bad,
            TrackPhase::DeepStudySession,
            TurnMode::Normal,
            1,
            2,
            0,
            false
        ),
        Err(ValidationError::ExplanationNotAllowed { .. })
    ));

    // At threshold (failed_attempts == reveal_threshold), explanation_markdown is permitted.
    assert!(
        validate_turn_fields(
            &mut bad,
            TrackPhase::DeepStudySession,
            TurnMode::Normal,
            2,
            2,
            0,
            false
        )
        .is_ok()
    );

    // Retry bound: attempt 1 retries, attempt 2 exhausts.
    let retry = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
            reason: "multiple questions".into(),
            attempt: 1,
        }),
        now,
    )
    .unwrap();
    assert!(matches!(
        retry.effects.first(),
        Some(Effect::InvokeTutorAgent { attempt: 2, .. })
    ));

    let exhausted = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
            reason: "multiple questions".into(),
            attempt: MAX_VALIDATION_RETRIES,
        }),
        now,
    );
    assert!(matches!(
        exhausted,
        Err(EngineError::ValidationRetriesExhausted { .. })
    ));
}

#[test]
fn just_tell_me_locks_forced_retest_across_pause_and_resume() {
    let (mut state, dag, mut log) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
    let now = fixed_time();

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::JustTellMe),
        now,
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::JustTellMe);

    // Tutor supplies direct explanation + fresh-angle retest prompt.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: None,
                scaffold_markdown: None,
                explanation_markdown: Some("Terms act as logical clocks detecting stale leaders.".into()),
                question: "Suppose leader A has term 3 and receives AppendEntries from term 5; what must A do?".into(),
                surface: prompt_surface("Suppose leader A has term 3 and receives AppendEntries from term 5; what must A do?"),
            }),
        }),
        now,
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::ForcedRetest);

    // Pause, replay from event log, and resume: ForcedRetest must remain locked.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::PauseSession),
        now,
    )
    .unwrap();
    log.extend(out.events);
    let replayed = SessionState::replay(&log).unwrap();
    assert!(replayed.paused);
    assert_eq!(replayed.turn_mode, TurnMode::ForcedRetest);

    // Submitting while paused is rejected.
    assert!(matches!(
        reduce(
            Some(&replayed),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission("step down", 80),
            }),
            now,
        ),
        Err(EngineError::SessionPaused)
    ));

    let resumed = reduce(
        Some(&replayed),
        &dag,
        EngineInput::Command(Command::ResumeSession),
        now,
    )
    .unwrap();
    assert!(!resumed.state.paused);
    assert_eq!(resumed.state.turn_mode, TurnMode::ForcedRetest);
}

#[test]
fn low_confidence_devils_advocate_pass_and_fail_and_level5_promotion_gates() {
    let (mut state, mut dag, _) = bootstrap_deep_study(MasteryLevel::CAN_TEACH);
    let now = fixed_time();
    let focus = state.active_subskill.clone().unwrap();

    // Put active subskill directly at Level 4 to test low-confidence Devil's Advocate + Level 5 gates.
    dag.subskills.get_mut(&focus).unwrap().mastery_level = MasteryLevel::INDEPENDENT;
    state.turn_mode = TurnMode::EdgeCaseProbe;

    // 1) Correct EdgeCase with LOW confidence (35%) -> must hold credit and enter DevilsAdvocate.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("stale term forces step-down", 35),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::EdgeCase,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Could the old leader ignore the higher term if its log is longer?"
                    .into(),
                surface: prompt_surface(
                    "Could the old leader ignore the higher term if its log is longer?",
                ),
            }),
        }),
        now,
    )
    .unwrap();
    apply_mutations(&mut dag, &out.effects);
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(dag.subskills[&focus].evidence_at_current_level.is_empty());
    assert!(state.awaiting_tutor_turn, "a new mode owes its opener");
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::InvokeTutorAgent {
            turn_mode: TurnMode::DevilsAdvocate,
            ..
        }
    )));

    // The engine discarded the old-mode question, so the opener must arrive before answering.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(opener("Defend that claim against a partitioned leader?")),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    assert!(!state.awaiting_tutor_turn);

    // 2) Fail Devil's Advocate -> held credit dropped, failed_attempts incremented.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("actually maybe it keeps leading", 40),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Incorrect,
                    check_kind: CheckKind::EdgeCase,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec!["longer log overrides higher term".into()],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Re-evaluate what rule governs RPC term comparison in Raft.".into(),
                surface: prompt_surface("Re-evaluate"),
            }),
        }),
        now,
    )
    .unwrap();
    apply_mutations(&mut dag, &out.effects);
    state = out.state;
    assert_eq!(state.failed_attempts, 1);
    assert!(state.held_devils_advocate.is_none());
    assert!(dag.subskills[&focus].evidence_at_current_level.is_empty());

    // 3) Low-confidence EdgeCase followed by PASSING Devil's Advocate -> commits EdgeCase credit.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("higher term always forces follower", 40),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::EdgeCase,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Defend that against a partitioned leader?".into(),
                surface: prompt_surface("Defend that?"),
            }),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(state.awaiting_tutor_turn);
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(opener("Defend that against a partitioned leader?")),
        }),
        now,
    )
    .unwrap();
    state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("rule applies to all RPCs unconditionally", 85),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::EdgeCase,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Now teach terms and logical clocks to a peer.".into(),
                surface: prompt_surface("Teach terms"),
            }),
        }),
        now,
    )
    .unwrap();
    apply_mutations(&mut dag, &out.effects);
    state = out.state;
    assert_eq!(dag.subskills[&focus].evidence_at_current_level.len(), 1);
    assert_eq!(
        dag.subskills[&focus].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert_eq!(state.turn_mode, TurnMode::EdgeCaseProbe);
    assert!(state.awaiting_tutor_turn);
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::InvokeTutorAgent {
            turn_mode: TurnMode::EdgeCaseProbe,
            ..
        }
    )));
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(opener(
                "Identify the nastiest boundary condition in that rule.",
            )),
        }),
        now,
    )
    .unwrap();
    state = out.state;

    // 4) Second EdgeCase alone is NOT enough for Level 5 (needs TeachBack too).
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("another edge case", 90),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::EdgeCase,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Teach it clearly.".into(),
                surface: prompt_surface("Teach it"),
            }),
        }),
        now,
    )
    .unwrap();
    apply_mutations(&mut dag, &out.effects);
    state = out.state;
    assert_eq!(
        dag.subskills[&focus].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert_eq!(state.turn_mode, TurnMode::TeachBack);
    assert!(state.awaiting_tutor_turn);
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::InvokeTutorAgent {
            turn_mode: TurnMode::TeachBack,
            ..
        }
    )));
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(opener("Teach that rule to a peer from scratch.")),
        }),
        now,
    )
    .unwrap();
    state = out.state;

    // 5) Passing TeachBack promotes Level 4 -> Level 5 and clears evidence_at_current_level.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("clear teach-back explanation", 90),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::TeachBack,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Great, moving on.".into(),
                surface: prompt_surface("Moving on"),
            }),
        }),
        now,
    )
    .unwrap();
    apply_mutations(&mut dag, &out.effects);
    assert_eq!(dag.subskills[&focus].mastery_level, MasteryLevel::CAN_TEACH);
    assert!(dag.subskills[&focus].evidence_at_current_level.is_empty());
}

#[test]
fn turn_exchange_pairs_the_shown_question_with_its_answer_not_the_next_one() {
    let (state, dag, _) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
    let now = fixed_time();
    let shown = state
        .active_question
        .clone()
        .expect("the deep-study opener is the active question");
    assert_eq!(shown, "Why does a candidate bump its term?");

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("because it observes a higher term", 85),
        }),
        now,
    )
    .unwrap();
    let out = reduce(
        Some(&out.state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::CausalExplanation,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Follow-up question Q2?".into(),
                surface: prompt_surface("Follow-up question Q2?"),
            }),
        }),
        now,
    )
    .unwrap();

    let exchange = out.state.exchange_window.back().expect("one exchange");
    assert_eq!(exchange.question, shown, "Q1 must pair with A1");
    assert_eq!(exchange.final_answer, "because it observes a higher term");
    assert_ne!(exchange.question, "Follow-up question Q2?");
    assert_eq!(
        out.state.active_question.as_deref(),
        Some("Follow-up question Q2?"),
        "the next turn grades against Q2"
    );
}

fn shown_prompt(state: &SessionState) -> Option<String> {
    match &state.active_view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } => Some(prompt_markdown.clone()),
        _ => None,
    }
}

#[test]
fn final_assessment_displays_every_item_prompt_verbatim() {
    let (mut state, mut dag, _) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
    let now = fixed_time();
    for sub in dag.subskills.values_mut() {
        sub.mastery_level = MasteryLevel::INDEPENDENT;
    }
    let items: Vec<FinalExamItem> = state
        .topic_subskills
        .iter()
        .enumerate()
        .map(|(i, s)| FinalExamItem {
            target_subskills: vec![s.clone()],
            prompt: format!("Exam item {i} on {s}?"),
            integrative: false,
        })
        .chain(std::iter::once(FinalExamItem {
            target_subskills: vec![
                SubskillId::new("leader-election").unwrap(),
                SubskillId::new("log-replication").unwrap(),
            ],
            prompt: "Integrative final item?".into(),
            integrative: true,
        }))
        .collect();

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::FinalExamGenerated {
            plan: FinalExamPlan {
                items: items.clone(),
            },
        }),
        now,
    )
    .unwrap();
    state = out.state;

    for item in &items {
        assert_eq!(shown_prompt(&state).as_deref(), Some(item.prompt.as_str()));
        assert_eq!(state.active_question.as_deref(), Some(item.prompt.as_str()));
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission("exam answer", 85),
            }),
            now,
        )
        .unwrap();
        let out = reduce(
            Some(&out.state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(TutorTurnOutput {
                    verdict: Some(AssessmentVerdict {
                        verdict: VerdictKind::Correct,
                        check_kind: CheckKind::TransferApplication,
                        explanation_of_gap: None,
                        suspected_weak_prereq: None,
                        detected_misconceptions: vec![],
                    }),
                    scaffold_markdown: None,
                    explanation_markdown: None,
                    question: "Not an exam prompt -- ignore me.".into(),
                    surface: prompt_surface("Not an exam prompt -- ignore me."),
                }),
            }),
            now,
        )
        .unwrap();
        state = out.state;
    }
    assert_eq!(state.phase, TrackPhase::Completed);
}

#[test]
fn final_assessment_failure_demotes_only_missed_subskills() {
    let (mut state, mut dag, _) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
    let now = fixed_time();

    for sub in dag.subskills.values_mut() {
        sub.mastery_level = MasteryLevel::INDEPENDENT;
    }

    let items: Vec<FinalExamItem> = state
        .topic_subskills
        .iter()
        .map(|s| FinalExamItem {
            target_subskills: vec![s.clone()],
            prompt: format!("Verify {}", s),
            integrative: false,
        })
        .chain(std::iter::once(FinalExamItem {
            target_subskills: vec![
                SubskillId::new("leader-election").unwrap(),
                SubskillId::new("log-replication").unwrap(),
            ],
            prompt: "Integrative Raft scenario.".into(),
            integrative: true,
        }))
        .collect();

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::FinalExamGenerated {
            plan: FinalExamPlan { items },
        }),
        now,
    )
    .unwrap();
    state = out.state;
    assert_eq!(state.phase, TrackPhase::FinalAssessment);

    // Pass all items except item 1 (leader-election).
    for idx in 0..state.final_exam_items.len() {
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission("exam answer", 85),
            }),
            now,
        )
        .unwrap();
        state = out.state;

        let verdict_kind = if idx == 1 {
            VerdictKind::Incorrect
        } else {
            VerdictKind::Correct
        };
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(TutorTurnOutput {
                    verdict: Some(AssessmentVerdict {
                        verdict: verdict_kind,
                        check_kind: CheckKind::TransferApplication,
                        explanation_of_gap: None,
                        suspected_weak_prereq: None,
                        detected_misconceptions: vec![],
                    }),
                    scaffold_markdown: None,
                    explanation_markdown: None,
                    question: "Proceeding to next item.".into(),
                    surface: prompt_surface("Proceeding"),
                }),
            }),
            now,
        )
        .unwrap();
        apply_mutations(&mut dag, &out.effects);
        state = out.state;
    }

    assert_eq!(state.phase, TrackPhase::DeepStudySession);
    assert_eq!(
        dag.subskills[&SubskillId::new("leader-election").unwrap()].mastery_level,
        MasteryLevel::DEVELOPING
    );
    assert_eq!(
        dag.subskills[&SubskillId::new("terms-and-clocks").unwrap()].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    // Every exam answer is an unassisted recall of its targets, so each one is scheduled.
    for id in &state.topic_subskills {
        let fsrs = &dag.subskills[id].fsrs;
        assert!(
            fsrs.stability > 0.0,
            "`{id}` was examined but never scheduled"
        );
        assert_eq!(fsrs.last_reviewed, Some(now));
    }
}

#[test]
fn diagnostic_confirm_persists_estimates_and_moves_focus_off_mastered_roots() {
    let now = fixed_time();
    let curr = sample_curriculum();
    let mut dag = SkillDag::new();

    let out = reduce(
        None,
        &dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-diag").unwrap(),
            topic_prompt: "Raft Consensus".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            ambiguous_intent: false,
            allow_code_exercises: true,
            scheduler: Default::default(),
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        now,
    )
    .unwrap();
    let mut state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::CurriculumMapped {
            curriculum: curr.clone(),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    dag = dag_from_curriculum(&curr, MasteryLevel::INDEPENDENT);

    // Opening diagnostic question.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: None,
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Explain Raft terms.".into(),
                surface: prompt_surface("Explain Raft terms."),
            }),
        }),
        now,
    )
    .unwrap();
    state = out.state;

    // Answer root (`terms-and-clocks`) correctly with high confidence (85%),
    // and the remaining 3 subskills with Partial (Level 1) / Incorrect (Level 0).
    for idx in 0..state.diagnostic_target_turns {
        let (ans, conf, vkind) = if idx == 0 {
            ("monotonic logical clock", 85, VerdictKind::Correct)
        } else if idx == 1 {
            ("partially know election", 50, VerdictKind::Partial)
        } else {
            ("not sure", 20, VerdictKind::Incorrect)
        };
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission(ans, conf),
            }),
            now,
        )
        .unwrap();
        state = out.state;

        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(TutorTurnOutput {
                    verdict: Some(AssessmentVerdict {
                        verdict: vkind,
                        check_kind: CheckKind::Prediction,
                        explanation_of_gap: None,
                        suspected_weak_prereq: None,
                        detected_misconceptions: vec![],
                    }),
                    scaffold_markdown: None,
                    explanation_markdown: None,
                    question: "Next diagnostic probe?".into(),
                    surface: prompt_surface("Next diagnostic probe?"),
                }),
            }),
            now,
        )
        .unwrap();
        apply_mutations(&mut dag, &out.effects);
        state = out.state;
    }

    assert_eq!(state.phase, TrackPhase::PlacementReview);
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::ConfirmPlacement {
            override_focus: None,
        }),
        now,
    )
    .unwrap();
    apply_mutations(&mut dag, &out.effects);
    state = out.state;

    // Root was seeded to Level 4 (Independent), leader-election to Level 1 (Novice),
    // and focus moved off the mastered root directly to `leader-election`.
    assert_eq!(
        dag.subskills[&SubskillId::new("terms-and-clocks").unwrap()].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert_eq!(
        dag.subskills[&SubskillId::new("leader-election").unwrap()].mastery_level,
        MasteryLevel::NOVICE
    );
    assert_eq!(
        state.active_subskill,
        Some(SubskillId::new("leader-election").unwrap())
    );

    // Diagnostic answers that show memory seed FSRS, so a placed-out skill still enters review.
    // An Incorrect answer leaves nothing to schedule.
    let stability = |id: &str| dag.subskills[&SubskillId::new(id).unwrap()].fsrs.stability;
    assert!(
        stability("terms-and-clocks") > 0.0,
        "placed-out root must be scheduled"
    );
    assert!(
        stability("leader-election") > 0.0,
        "partial recall must be scheduled"
    );
    assert_eq!(stability("log-replication"), 0.0);
    assert_eq!(stability("safety-commit-rule"), 0.0);
}

#[test]
fn forced_retest_ignores_suspected_prereq_and_just_tell_me_clears_devils_advocate() {
    let (mut state, dag, _) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
    let now = fixed_time();

    // Move focus to leader-election (which has prerequisite terms-and-clocks).
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::OverrideFocus {
            subskill_id: SubskillId::new("leader-election").unwrap(),
        }),
        now,
    )
    .unwrap();
    state = out.state;

    // The refocused question must be shown before the learner can answer it.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: None,
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Why must a leader win a majority?".into(),
                surface: prompt_surface("Why must a leader win a majority?"),
            }),
        }),
        now,
    )
    .unwrap();
    state = out.state;

    // Trigger low-confidence correct answer -> enters DevilsAdvocate with held credit.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("majority quorum", 30),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::Prediction,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Defend your quorum claim?".into(),
                surface: prompt_surface("Defend your quorum claim?"),
            }),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(state.held_devils_advocate.is_some());

    // Invoking JustTellMe during DevilsAdvocate must clear held_devils_advocate!
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::JustTellMe),
        now,
    )
    .unwrap();
    state = out.state;
    assert!(state.held_devils_advocate.is_none());
    assert_eq!(state.turn_mode, TurnMode::JustTellMe);

    // Direct explanation locks ForcedRetest.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: None,
                scaffold_markdown: None,
                explanation_markdown: Some(
                    "Majority intersection guarantees single leader.".into(),
                ),
                question: "Apply majority intersection to a 5-node cluster.".into(),
                surface: prompt_surface("Apply majority intersection to a 5-node cluster."),
            }),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::ForcedRetest);

    // Wrong answer during ForcedRetest that nominates a prerequisite must stay in ForcedRetest
    // on leader-election instead of routing away to PrereqCheck.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("2 nodes suffice", 70),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: Some(AssessmentVerdict {
                    verdict: VerdictKind::Incorrect,
                    check_kind: CheckKind::Prediction,
                    explanation_of_gap: None,
                    suspected_weak_prereq: Some(SubskillId::new("terms-and-clocks").unwrap()),
                    detected_misconceptions: vec![],
                }),
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Try again: how many nodes form a majority of 5?".into(),
                surface: prompt_surface("Try again: how many nodes form a majority of 5?"),
            }),
        }),
        now,
    )
    .unwrap();
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::ForcedRetest);
    assert_eq!(
        state.active_subskill,
        Some(SubskillId::new("leader-election").unwrap())
    );
}

/// How the (fake) tutor answers the learner. The output is always structurally legitimate for the
/// state it is delivered in (scaffold/explanation only where allowed, verdict only when a
/// submission is pending), so any engine error on delivery is a real failure.
#[derive(Debug, Clone)]
struct ReplySpec {
    verdict: VerdictKind,
    check_kind: CheckKind,
    weak_prereq: Option<usize>,
    scaffold: bool,
    explanation: bool,
    question_variant: u8,
}

#[derive(Debug, Clone)]
enum PropAction {
    ShowProgress,
    ReturnToStudy,
    Harder,
    Easier,
    Pause,
    Resume,
    JustTellMe,
    OverrideFocus(usize),
    /// Always illegal once deep study has begun: exercises `InvalidPhaseForCommand`.
    ConfirmPlacement,
    Submit {
        kind: u8,
        confidence: u8,
        /// `None` leaves the tutor turn owed so later steps hit `TutorTurnPending`.
        reply: Option<ReplySpec>,
    },
    /// Delivers the owed tutor turn, if any.
    Reply(ReplySpec),
    /// M2 block controls: legal only in the Debrief stage.
    StartNextBlock,
    EndBlock,
    ValidationFailed(u8),
}

fn reply_strategy() -> impl Strategy<Value = ReplySpec> {
    (
        prop_oneof![
            5 => Just(VerdictKind::Correct),
            1 => Just(VerdictKind::Partial),
            1 => Just(VerdictKind::Vague),
            3 => Just(VerdictKind::Incorrect),
        ],
        prop_oneof![
            4 => Just(CheckKind::Prediction),
            1 => Just(CheckKind::CausalExplanation),
            1 => Just(CheckKind::EdgeCase),
            1 => Just(CheckKind::TeachBack),
        ],
        prop::option::of(0usize..4),
        any::<bool>(),
        any::<bool>(),
        0u8..8,
    )
        .prop_map(
            |(verdict, check_kind, weak_prereq, scaffold, explanation, question_variant)| {
                ReplySpec {
                    verdict,
                    check_kind,
                    weak_prereq,
                    scaffold,
                    explanation,
                    question_variant,
                }
            },
        )
}

fn action_strategy() -> impl Strategy<Value = PropAction> {
    let confidence = prop_oneof![3 => Just(85u8), 2 => 0u8..=49, 2 => 50u8..=100];
    prop_oneof![
        1 => Just(PropAction::ShowProgress),
        1 => Just(PropAction::ReturnToStudy),
        1 => Just(PropAction::Harder),
        1 => Just(PropAction::Easier),
        1 => Just(PropAction::Pause),
        2 => Just(PropAction::Resume),
        1 => Just(PropAction::JustTellMe),
        1 => (0usize..4).prop_map(PropAction::OverrideFocus),
        1 => Just(PropAction::ConfirmPlacement),
        2 => Just(PropAction::StartNextBlock),
        1 => Just(PropAction::EndBlock),
        10 => (0u8..4, confidence, prop::option::weighted(0.8, reply_strategy()))
            .prop_map(|(kind, confidence, reply)| PropAction::Submit { kind, confidence, reply }),
        4 => reply_strategy().prop_map(PropAction::Reply),
        1 => (0..=MAX_VALIDATION_RETRIES).prop_map(PropAction::ValidationFailed),
    ]
}

fn varied_submission(kind: u8, confidence: u8) -> UserSubmission {
    let confidence_pct = ConfidencePct::new(confidence).unwrap();
    match kind {
        0 => UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum intersection".into(),
            final_answer: "committed entries survive elections".into(),
            confidence_pct,
        },
        1 => UserSubmission::TeachBack {
            structured_explanation: "a term is a logical clock".into(),
            confidence_pct,
        },
        2 => UserSubmission::SandboxExercise {
            submitted_artifact: "fn commit() {}".into(),
            submit_final: true,
            confidence_pct,
        },
        _ => UserSubmission::PromptAndReason {
            reasoning_scratchpad: String::new(),
            final_answer: "idk".into(),
            confidence_pct,
        },
    }
}

fn exam_plan_for(state: &SessionState) -> FinalExamPlan {
    let mut items: Vec<FinalExamItem> = state
        .topic_subskills
        .iter()
        .map(|s| FinalExamItem {
            target_subskills: vec![s.clone()],
            prompt: format!("Without notes, explain {s}."),
            integrative: false,
        })
        .collect();
    items.push(FinalExamItem {
        target_subskills: state.topic_subskills.clone(),
        prompt: "Trace a failure that crosses every subskill.".into(),
        integrative: true,
    });
    FinalExamPlan { items }
}

#[derive(Default)]
struct Totals {
    accepted: usize,
    rejected: BTreeMap<&'static str, usize>,
    not_applicable: usize,
    events: BTreeMap<String, usize>,
}

/// Live session driven through the pure reducer, mirroring what `SessionRuntime` does: effects
/// that mutate the vault are applied to the in-memory DAG, and an owed final exam is delivered.
struct Harness {
    state: SessionState,
    dag: SkillDag,
    log: Vec<EventEnvelope>,
    accepted: usize,
    rejected: BTreeMap<&'static str, usize>,
    not_applicable: usize,
}

impl Harness {
    fn new() -> Self {
        let (state, dag, log) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
        Self {
            state,
            dag,
            log,
            accepted: 0,
            rejected: BTreeMap::new(),
            not_applicable: 0,
        }
    }

    fn feed(&mut self, input: EngineInput) -> Result<(), EngineError> {
        let out = reduce(Some(&self.state), &self.dag, input, fixed_time())?;
        apply_mutations(&mut self.dag, &out.effects);
        self.log.extend(out.events);
        self.state = out.state;
        if out
            .effects
            .iter()
            .any(|e| matches!(e, Effect::GenerateFinalExam { .. }))
        {
            let plan = exam_plan_for(&self.state);
            let out = reduce(
                Some(&self.state),
                &self.dag,
                EngineInput::Runtime(RuntimeEvent::FinalExamGenerated { plan }),
                fixed_time(),
            )
            .expect("engine-requested final exam plan must be accepted");
            self.log.extend(out.events);
            self.state = out.state;
        }
        Ok(())
    }

    fn tutor_output(&self, spec: &ReplySpec) -> TutorTurnOutput {
        let st = &self.state;
        // M2: surprise reviews and ColdRecall/Synthesis assessments (other than a PrereqCheck)
        // are single hint-locked turns that allow neither a scaffold nor an explanation.
        use intersect_domain::SessionStage;
        let hint_locked = st.turn_mode == TurnMode::SurpriseReview
            || (matches!(
                st.stage,
                SessionStage::ColdRecall | SessionStage::CompressedSynthesis
            ) && st.turn_mode != TurnMode::PrereqCheck);
        let deep = st.phase == TrackPhase::DeepStudySession && !hint_locked;
        let verdict = (st.pending_submission.is_some() && st.turn_mode != TurnMode::JustTellMe)
            .then(|| AssessmentVerdict {
                verdict: spec.verdict,
                check_kind: spec.check_kind,
                explanation_of_gap: None,
                suspected_weak_prereq: spec
                    .weak_prereq
                    .and_then(|i| st.topic_subskills.get(i).cloned()),
                detected_misconceptions: vec![],
            });
        let scaffold = (spec.scaffold
            && deep
            && st.turn_mode == TurnMode::MicroScaffold
            && st.scaffolds_used_on_subskill == 0)
            .then(|| "Foothold: focus on the single invariant.".to_owned());
        let explanation = (spec.explanation
            && deep
            && (st.turn_mode == TurnMode::JustTellMe || st.failed_attempts >= st.reveal_threshold))
            .then(|| "Direct explanation of the invariant.".to_owned());
        let question = format!(
            "Variant {}: why does the invariant hold under failure?",
            spec.question_variant
        );
        TutorTurnOutput {
            verdict,
            scaffold_markdown: scaffold.clone(),
            explanation_markdown: explanation.clone(),
            question: question.clone(),
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: question,
                scaffold_card: scaffold,
                explanation_card: explanation,
                timer_seconds: None,
                hint_locked: false,
            },
        }
    }

    fn deliver_reply(&mut self, spec: &ReplySpec) -> Result<(), String> {
        let output = self.tutor_output(spec);
        self.feed(EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(output),
        }))
        .map_err(|e| format!("legitimate tutor turn was rejected: {e}"))?;
        self.accepted += 1;
        Ok(())
    }

    /// Runs one command. Only the engine's documented rejections are tolerated, and each is
    /// cross-checked against the state that should have caused it.
    fn command(&mut self, cmd: Command) -> Result<bool, String> {
        let before = self.state.clone();
        let owed = before.pending_submission.is_some() || before.awaiting_tutor_turn;
        let name = match &cmd {
            Command::SubmitAnswer { .. } => "submit_answer",
            Command::OverrideFocus { .. } => "override_focus",
            Command::JustTellMe => "just_tell_me",
            Command::ConfirmPlacement { .. } => "confirm_placement",
            _ => "other",
        };
        match self.feed(EngineInput::Command(cmd)) {
            Ok(()) => {
                self.accepted += 1;
                match name {
                    "submit_answer" => {
                        if before.paused || owed {
                            return Err("submit accepted while paused or tutor owed".into());
                        }
                    }
                    "override_focus" => {
                        if owed || before.turn_mode == TurnMode::ForcedRetest {
                            return Err("override_focus accepted while locked or owed".into());
                        }
                    }
                    "just_tell_me" => {
                        if before.paused {
                            return Err("just_tell_me accepted while paused".into());
                        }
                    }
                    "confirm_placement" => {
                        return Err("confirm_placement accepted outside placement review".into());
                    }
                    _ => {}
                }
                Ok(true)
            }
            Err(EngineError::TutorTurnPending { .. }) => {
                if !owed {
                    return Err("TutorTurnPending although no tutor turn is owed".into());
                }
                *self.rejected.entry("tutor_turn_pending").or_default() += 1;
                Ok(false)
            }
            Err(EngineError::SessionPaused) => {
                if !before.paused {
                    return Err("SessionPaused although session is not paused".into());
                }
                *self.rejected.entry("session_paused").or_default() += 1;
                Ok(false)
            }
            Err(EngineError::ForcedRetestLocked) => {
                if before.turn_mode != TurnMode::ForcedRetest {
                    return Err("ForcedRetestLocked outside ForcedRetest".into());
                }
                *self.rejected.entry("forced_retest_locked").or_default() += 1;
                Ok(false)
            }
            Err(EngineError::InvalidPhaseForCommand { phase, .. }) => {
                if phase != before.phase {
                    return Err("InvalidPhaseForCommand reports the wrong phase".into());
                }
                *self.rejected.entry("invalid_phase").or_default() += 1;
                Ok(false)
            }
            Err(EngineError::InvalidStageForCommand { stage, .. }) => {
                if stage != before.stage {
                    return Err("InvalidStageForCommand reports the wrong stage".into());
                }
                *self.rejected.entry("invalid_stage").or_default() += 1;
                Ok(false)
            }
            Err(other) => Err(format!("unexpected engine error for `{name}`: {other}")),
        }
    }

    fn step(&mut self, action: &PropAction) -> Result<(), String> {
        let subskill = |i: &usize, st: &SessionState| {
            st.topic_subskills[*i % st.topic_subskills.len()].clone()
        };
        match action {
            PropAction::ShowProgress => self.command(Command::ShowProgress).map(drop),
            PropAction::ReturnToStudy => self.command(Command::ReturnToStudy).map(drop),
            PropAction::Harder => self
                .command(Command::SetDifficulty {
                    direction: DifficultyDirection::Harder,
                })
                .map(drop),
            PropAction::Easier => self
                .command(Command::SetDifficulty {
                    direction: DifficultyDirection::Easier,
                })
                .map(drop),
            PropAction::Pause => self.command(Command::PauseSession).map(drop),
            PropAction::Resume => self.command(Command::ResumeSession).map(drop),
            PropAction::JustTellMe => self.command(Command::JustTellMe).map(drop),
            PropAction::OverrideFocus(i) => {
                let subskill_id = subskill(i, &self.state);
                self.command(Command::OverrideFocus { subskill_id })
                    .map(drop)
            }
            PropAction::ConfirmPlacement => self
                .command(Command::ConfirmPlacement {
                    override_focus: None,
                })
                .map(drop),
            PropAction::StartNextBlock => self.command(Command::StartNextBlock).map(drop),
            PropAction::EndBlock => self.command(Command::EndBlock).map(drop),
            PropAction::Submit {
                kind,
                confidence,
                reply,
            } => {
                let accepted = self.command(Command::SubmitAnswer {
                    submission: varied_submission(*kind, *confidence),
                })?;
                if let (true, Some(spec)) = (accepted, reply) {
                    self.deliver_reply(spec)?;
                }
                Ok(())
            }
            PropAction::Reply(spec) => {
                if self.state.awaiting_tutor_turn {
                    self.deliver_reply(spec)
                } else {
                    self.not_applicable += 1;
                    Ok(())
                }
            }
            PropAction::ValidationFailed(attempt) => {
                let result = self.feed(EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
                    reason: "two questions".into(),
                    attempt: *attempt,
                }));
                match (result, *attempt >= MAX_VALIDATION_RETRIES) {
                    (Ok(()), false) => self.accepted += 1,
                    (Err(EngineError::ValidationRetriesExhausted { attempts, .. }), true)
                        if attempts == *attempt =>
                    {
                        *self.rejected.entry("retries_exhausted").or_default() += 1;
                    }
                    (other, _) => {
                        return Err(format!(
                            "validation-failed attempt {attempt}: unexpected result {other:?}"
                        ));
                    }
                }
                Ok(())
            }
        }
    }
}

const CASES: u32 = 64;
/// Every case must accept at least one step, and the run as a whole must average this many
/// (observed ~30 of ~42), so a generator the engine mostly rejects cannot pass vacuously. Single
/// cases can legitimately be thin (e.g. paused from the first action).
const MIN_ACCEPTED_PER_CASE: usize = 1;
const MIN_ACCEPTED_AVG: usize = 15;

#[test]
fn replay_from_json_matches_live_state_for_mixed_command_and_runtime_sequences() {
    let totals = std::sync::Mutex::new(Totals::default());
    let config = ProptestConfig {
        cases: CASES,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    let mut runner = proptest::test_runner::TestRunner::new(config);
    let strategy = prop::collection::vec(action_strategy(), 25..60);

    runner
        .run(&strategy, |actions| {
            let mut h = Harness::new();
            let bootstrap_len = h.log.len();
            for action in &actions {
                if let Err(msg) = h.step(action) {
                    return Err(TestCaseError::fail(format!("{msg} (after {action:?})")));
                }
            }
            prop_assert!(
                h.accepted >= MIN_ACCEPTED_PER_CASE,
                "only {} accepted steps of {}",
                h.accepted,
                actions.len()
            );
            prop_assert!(h.log.len() > bootstrap_len);

            // Replay from the JSON form on disk, not the in-memory events.
            let json_lines: Vec<String> = h
                .log
                .iter()
                .map(|e| serde_json::to_string(e).unwrap())
                .collect();
            let decoded: Vec<EventEnvelope> = json_lines
                .iter()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect();
            prop_assert_eq!(&decoded, &h.log);
            let replayed = SessionState::replay(&decoded)
                .map_err(|e| TestCaseError::fail(format!("replay of JSON log failed: {e}")))?;
            prop_assert_eq!(replayed, h.state.clone());

            let mut t = totals.lock().unwrap();
            t.accepted += h.accepted;
            t.not_applicable += h.not_applicable;
            for (k, v) in &h.rejected {
                *t.rejected.entry(k).or_default() += v;
            }
            for env in &h.log[bootstrap_len..] {
                let ty = serde_json::to_value(&env.event).unwrap()["type"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                *t.events.entry(ty).or_default() += 1;
            }
            Ok(())
        })
        .unwrap();

    let t = totals.lock().unwrap();
    assert!(
        t.accepted >= CASES as usize * MIN_ACCEPTED_AVG,
        "only {} accepted steps across {CASES} cases",
        t.accepted
    );
    for ty in [
        "learner_submitted",
        "tutor_turn_committed",
        "mastery_updated",
        "devils_advocate_held",
        "difficulty_changed",
        "session_paused",
        "session_resumed",
        "progress_viewed",
        "returned_to_study",
        "just_tell_me_invoked",
        "placement_confirmed",
    ] {
        assert!(
            t.events.get(ty).copied().unwrap_or(0) > 0,
            "generator never produced `{ty}`; events: {:?}",
            t.events
        );
    }
    for reason in ["tutor_turn_pending", "session_paused", "invalid_phase"] {
        assert!(
            t.rejected.get(reason).copied().unwrap_or(0) > 0,
            "generator never hit rejection `{reason}`: {:?}",
            t.rejected
        );
    }
}

#[test]
fn curriculum_topic_id_is_owned_by_engine_not_llm() {
    let now = fixed_time();
    let dag = SkillDag::new();
    let mut curr = sample_curriculum();
    curr.topic_id = TopicId::new("raft").unwrap();

    let out = reduce(
        None,
        &dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-topic").unwrap(),
            topic_prompt: "Raft Consensus".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            ambiguous_intent: false,
            allow_code_exercises: true,
            scheduler: Default::default(),
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        now,
    )
    .unwrap();
    let state = out.state;
    assert_ne!(state.topic_id, curr.topic_id);

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::CurriculumMapped { curriculum: curr }),
        now,
    )
    .unwrap();

    let merged = out
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::PersistVaultMutation {
                mutation: intersect_domain::VaultMutation::MergeCurriculum(c),
            } => Some(c.clone()),
            _ => None,
        })
        .expect("merge mutation");
    assert_eq!(merged.topic_id, state.topic_id);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        intersect_domain::DomainEvent::CurriculumMapped { topic_id, .. } if *topic_id == state.topic_id
    )));
    assert!(
        !dag_from_curriculum(&merged, MasteryLevel::INDEPENDENT)
            .knowledge_frontier(&state.topic_id)
            .is_empty()
    );
}

#[test]
fn missing_verdict_with_pending_submission_is_a_validation_error() {
    let now = fixed_time();
    let no_verdict = || {
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(TutorTurnOutput {
                verdict: None,
                scaffold_markdown: None,
                explanation_markdown: None,
                question: "Next question?".into(),
                surface: prompt_surface("Next question?"),
            }),
        })
    };
    let submit = |state: &SessionState, dag: &SkillDag| {
        reduce(
            Some(state),
            dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission("my answer", 85),
            }),
            now,
        )
        .unwrap()
        .state
    };

    // Deep study: an unscored answer must not be silently dropped.
    let (state, dag, _) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);
    let pending = submit(&state, &dag);
    assert!(matches!(
        reduce(Some(&pending), &dag, no_verdict(), now),
        Err(EngineError::Validation(_))
    ));

    // Final assessment: a missing verdict must not count as a missed item.
    let mut items: Vec<FinalExamItem> = state
        .topic_subskills
        .iter()
        .map(|s| FinalExamItem {
            target_subskills: vec![s.clone()],
            prompt: format!("Verify {}", s),
            integrative: false,
        })
        .collect();
    items.push(FinalExamItem {
        target_subskills: state.topic_subskills[..2].to_vec(),
        prompt: "Connect them".into(),
        integrative: true,
    });
    let exam = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::FinalExamGenerated {
            plan: FinalExamPlan { items },
        }),
        now,
    )
    .unwrap()
    .state;
    let pending = submit(&exam, &dag);
    assert!(matches!(
        reduce(Some(&pending), &dag, no_verdict(), now),
        Err(EngineError::Validation(_))
    ));
}
