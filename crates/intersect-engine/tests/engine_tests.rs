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
            },
        ],
        overview_markdown: "Raft consensus overview".into(),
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
    assert!(validate_single_question("Explain why a candidate increments its term before voting.").is_ok());

    // Rust `?` operator and SQL `?` placeholders inside code spans pass.
    assert!(validate_single_question(
        "What happens when `let x = foo()?;` runs inside a function returning `Option<T>`?"
    )
    .is_ok());
    assert!(validate_single_question(
        "Given ```sql\nSELECT * FROM t WHERE a = ? AND b = ?;\n```, why does this query avoid injection?"
    )
    .is_ok());
    assert!(validate_single_question(
        "When the log prints \"stale term?\", what state does the follower enter?"
    )
    .is_ok());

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
        validate_turn_fields(&mut output, TrackPhase::Diagnostic, TurnMode::Normal, 0, 2, 0, false),
        Err(ValidationError::ScaffoldNotAllowed { .. })
    ));

    output.scaffold_markdown = None;
    output.explanation_markdown = Some("Direct answer".into());
    assert!(matches!(
        validate_turn_fields(&mut output, TrackPhase::Diagnostic, TurnMode::Normal, 0, 2, 0, false),
        Err(ValidationError::ExplanationNotAllowed { .. })
    ));

    output.explanation_markdown = None;
    assert!(
        validate_turn_fields(&mut output, TrackPhase::Diagnostic, TurnMode::Normal, 0, 2, 0, false).is_ok()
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
        validate_turn_fields(&mut bad, TrackPhase::DeepStudySession, TurnMode::Normal, 1, 2, 0, false),
        Err(ValidationError::ExplanationNotAllowed { .. })
    ));

    // At threshold (failed_attempts == reveal_threshold), explanation_markdown is permitted.
    assert!(
        validate_turn_fields(&mut bad, TrackPhase::DeepStudySession, TurnMode::Normal, 2, 2, 0, false)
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
                question: "Could the old leader ignore the higher term if its log is longer?".into(),
                surface: prompt_surface("Could the old leader ignore the higher term if its log is longer?"),
            }),
        }),
        now,
    )
    .unwrap();
    apply_mutations(&mut dag, &out.effects);
    state = out.state;
    assert_eq!(state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(dag.subskills[&focus].evidence_at_current_level.is_empty());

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
    assert_eq!(dag.subskills[&focus].mastery_level, MasteryLevel::INDEPENDENT);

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
    assert_eq!(dag.subskills[&focus].mastery_level, MasteryLevel::INDEPENDENT);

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
                explanation_markdown: Some("Majority intersection guarantees single leader.".into()),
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

#[derive(Debug, Clone)]
enum PropAction {
    ShowProgress,
    ReturnToStudy,
    Harder,
    Easier,
    Pause,
    Resume,
    SubmitCorrect(u8),
}

fn action_strategy() -> impl Strategy<Value = PropAction> {
    prop_oneof![
        Just(PropAction::ShowProgress),
        Just(PropAction::ReturnToStudy),
        Just(PropAction::Harder),
        Just(PropAction::Easier),
        Just(PropAction::Pause),
        Just(PropAction::Resume),
        (0u8..=100u8).prop_map(PropAction::SubmitCorrect),
    ]
}

proptest! {
    #[test]
    fn pure_replay_is_deterministic_even_if_dag_mutates_after_recording(
        actions in prop::collection::vec(action_strategy(), 1..20)
    ) {
        let now = fixed_time();
        let (mut state, mut dag, mut log) = bootstrap_deep_study(MasteryLevel::INDEPENDENT);

        for action in actions {
            let cmd = match action {
                PropAction::ShowProgress => Command::ShowProgress,
                PropAction::ReturnToStudy => Command::ReturnToStudy,
                PropAction::Harder => Command::SetDifficulty { direction: DifficultyDirection::Harder },
                PropAction::Easier => Command::SetDifficulty { direction: DifficultyDirection::Easier },
                PropAction::Pause => Command::PauseSession,
                PropAction::Resume => Command::ResumeSession,
                PropAction::SubmitCorrect(conf) => {
                    if state.paused || state.phase != TrackPhase::DeepStudySession {
                        continue;
                    }
                    Command::SubmitAnswer { submission: submission("answer", conf) }
                }
            };

            if let Ok(out) = reduce(Some(&state), &dag, EngineInput::Command(cmd.clone()), now) {
                log.extend(out.events);
                state = out.state;

                if matches!(cmd, Command::SubmitAnswer { .. }) {
                    let tutor = reduce(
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
                                question: "Explain the next step.".into(),
                                surface: prompt_surface("Explain the next step."),
                            }),
                        }),
                        now,
                    ).unwrap();
                    apply_mutations(&mut dag, &tutor.effects);
                    log.extend(tutor.events);
                    state = tutor.state;
                }
            }
        }

        // Replay takes zero DAG/config/provider arguments, so mutating DAG afterwards cannot change replay.
        dag.subskills.clear();
        let replayed = SessionState::replay(&log).unwrap();
        prop_assert_eq!(replayed, state);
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
