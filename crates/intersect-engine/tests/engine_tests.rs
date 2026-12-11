mod common;

use std::collections::BTreeMap;

use common::{
    ELECTION, StudyHarness, TERMS, apply_mutations, chain_curriculum, dag_from, exam_items_for,
    opener, prompt_submission as submission, sched, seed, sid, start_track_command,
    t0 as fixed_time, tid, tutor_turn, verdict_with_kind,
};
use intersect_domain::{
    AssessmentVerdict, CheckKind, Command, ConfidencePct, DifficultyDirection, Effect,
    EventEnvelope, FinalExamItem, FinalExamPlan, MasteryLevel, RuntimeEvent, SemanticSurface,
    SessionStage, SkillDag, StudyLanguage, TrackPhase, TurnMode, TutorTurnOutput, UserSubmission,
    VerdictKind,
};
use intersect_engine::{
    EngineError, EngineInput, MAX_VALIDATION_RETRIES, SessionState, ValidationError, reduce,
    validate_single_question, validate_turn_fields,
};
use proptest::prelude::*;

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
    let mut cmd = start_track_command("sess-intent", "Raft");
    if let Command::StartTrack {
        ambiguous_intent, ..
    } = &mut cmd
    {
        *ambiguous_intent = true;
    }

    let started = reduce(None, &dag, EngineInput::Command(cmd), now).unwrap();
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
    let mut within = opener("What breaks first?");
    within.scaffold_markdown = Some("a".repeat(700));
    assert!(
        validate_turn_fields(
            &mut within,
            TrackPhase::DeepStudySession,
            SessionStage::FrontierClimb,
            TurnMode::MicroScaffold,
            0,
            2,
            0,
            false,
            StudyLanguage::English,
        )
        .is_ok()
    );

    let mut too_long = opener("What breaks first?");
    too_long.scaffold_markdown = Some("a".repeat(701));
    assert_eq!(
        validate_turn_fields(
            &mut too_long,
            TrackPhase::DeepStudySession,
            SessionStage::FrontierClimb,
            TurnMode::MicroScaffold,
            0,
            2,
            0,
            false,
            StudyLanguage::English,
        ),
        Err(ValidationError::ScaffoldTooLong { len: 701, max: 700 })
    );
}

#[test]
fn diagnostic_blocks_scaffolds_explanations_and_strips_gap_feedback() {
    let mut v = verdict_with_kind(VerdictKind::Incorrect, CheckKind::Prediction);
    v.explanation_of_gap = Some("Raft uses monotonic terms".into());
    let mut output = tutor_turn(Some(v), "What happens on a stale term?");
    output.scaffold_markdown = Some("Here is a hint".into());

    assert!(matches!(
        validate_turn_fields(
            &mut output,
            TrackPhase::Diagnostic,
            SessionStage::FrontierClimb,
            TurnMode::Normal,
            0,
            2,
            0,
            false,
            StudyLanguage::English,
        ),
        Err(ValidationError::ScaffoldNotAllowed { .. })
    ));

    output.scaffold_markdown = None;
    output.explanation_markdown = Some("Direct answer".into());
    assert!(matches!(
        validate_turn_fields(
            &mut output,
            TrackPhase::Diagnostic,
            SessionStage::FrontierClimb,
            TurnMode::Normal,
            0,
            2,
            0,
            false,
            StudyLanguage::English,
        ),
        Err(ValidationError::ExplanationNotAllowed { .. })
    ));

    output.explanation_markdown = None;
    assert!(
        validate_turn_fields(
            &mut output,
            TrackPhase::Diagnostic,
            SessionStage::FrontierClimb,
            TurnMode::Normal,
            0,
            2,
            0,
            false,
            StudyLanguage::English,
        )
        .is_ok()
    );
    assert_eq!(output.verdict.unwrap().explanation_of_gap, None);
}

#[test]
fn field_allow_list_blocks_premature_explanation_and_retries_bounded() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);

    let mut bad = opener("What is a term?");
    bad.explanation_markdown = Some("Premature full answer".into());
    assert!(matches!(
        validate_turn_fields(
            &mut bad,
            TrackPhase::DeepStudySession,
            SessionStage::FrontierClimb,
            TurnMode::Normal,
            1,
            2,
            0,
            false,
            StudyLanguage::English,
        ),
        Err(ValidationError::ExplanationNotAllowed { .. })
    ));

    // At threshold (failed_attempts == reveal_threshold), explanation_markdown is permitted.
    assert!(
        validate_turn_fields(
            &mut bad,
            TrackPhase::DeepStudySession,
            SessionStage::FrontierClimb,
            TurnMode::Normal,
            2,
            2,
            0,
            false,
            StudyLanguage::English,
        )
        .is_ok()
    );

    // Retry bound: attempt 1 retries, attempt 2 exhausts.
    let retry = h.runtime(RuntimeEvent::TutorValidationFailed {
        reason: "multiple questions".into(),
        attempt: 1,
    });
    assert!(matches!(
        retry.effects.first(),
        Some(Effect::InvokeTutorAgent { attempt: 2, .. })
    ));

    let exhausted = h.try_runtime(RuntimeEvent::TutorValidationFailed {
        reason: "multiple questions".into(),
        attempt: MAX_VALIDATION_RETRIES,
    });
    assert!(matches!(
        exhausted,
        Err(EngineError::ValidationRetriesExhausted { .. })
    ));
}

#[test]
fn just_tell_me_locks_forced_retest_across_pause_and_resume() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);

    h.cmd(Command::JustTellMe);
    assert_eq!(h.state.turn_mode, TurnMode::JustTellMe);

    // Tutor supplies direct explanation + fresh-angle retest prompt.
    let mut retest = opener(
        "Suppose leader A has term 3 and receives AppendEntries from term 5; what must A do?",
    );
    retest.explanation_markdown =
        Some("Terms act as logical clocks detecting stale leaders.".into());
    h.tutor(retest);
    assert_eq!(h.state.turn_mode, TurnMode::ForcedRetest);

    // Pause, replay from event log, and resume: ForcedRetest must remain locked.
    h.cmd(Command::PauseSession);
    let replayed = SessionState::replay(&h.log).unwrap();
    assert!(replayed.paused);
    assert_eq!(replayed.turn_mode, TurnMode::ForcedRetest);

    // Submitting while paused is rejected.
    assert!(matches!(
        h.try_cmd(Command::SubmitAnswer {
            submission: submission("step down", 80),
        }),
        Err(EngineError::SessionPaused)
    ));

    h.cmd(Command::ResumeSession);
    assert!(!h.state.paused);
    assert_eq!(h.state.turn_mode, TurnMode::ForcedRetest);
}

#[test]
fn low_confidence_devils_advocate_pass_and_fail_and_level5_promotion_gates() {
    // Put active subskill directly at Level 4 to test low-confidence Devil's Advocate + Level 5 gates.
    let mut h = StudyHarness::start(
        MasteryLevel::CAN_TEACH,
        sched(|c| c.cold_recall_max = 0),
        |dag| seed(dag, TERMS, 4, None),
    );
    h.confirm(None);
    h.opener_with("Why does a candidate bump its term?");
    let focus = h.state.active_subskill.clone().unwrap();
    assert_eq!(h.state.turn_mode, TurnMode::EdgeCaseProbe);

    // 1) Correct EdgeCase with LOW confidence (35%) -> must hold credit and enter DevilsAdvocate.
    h.submit_answer("stale term forces step-down", 35);
    let out = h.tutor(tutor_turn(
        Some(verdict_with_kind(VerdictKind::Correct, CheckKind::EdgeCase)),
        "Could the old leader ignore the higher term if its log is longer?",
    ));
    assert_eq!(h.state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(h.dag.subskills[&focus].evidence_at_current_level.is_empty());
    assert!(h.state.awaiting_tutor_turn, "a new mode owes its opener");
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::InvokeTutorAgent {
            turn_mode: TurnMode::DevilsAdvocate,
            ..
        }
    )));

    // The engine discarded the old-mode question, so the opener must arrive before answering.
    h.opener_with("Defend that claim against a partitioned leader?");
    assert!(!h.state.awaiting_tutor_turn);

    // 2) Fail Devil's Advocate -> held credit dropped, failed_attempts incremented.
    h.submit_answer("actually maybe it keeps leading", 40);
    let mut fail = verdict_with_kind(VerdictKind::Incorrect, CheckKind::EdgeCase);
    fail.detected_misconceptions = vec!["longer log overrides higher term".into()];
    h.tutor(tutor_turn(
        Some(fail),
        "Re-evaluate what rule governs RPC term comparison in Raft.",
    ));
    assert_eq!(h.state.failed_attempts, 1);
    assert!(h.state.held_devils_advocate.is_none());
    assert!(h.dag.subskills[&focus].evidence_at_current_level.is_empty());

    // 3) Low-confidence EdgeCase followed by PASSING Devil's Advocate -> commits EdgeCase credit.
    h.submit_answer("higher term always forces follower", 40);
    h.tutor(tutor_turn(
        Some(verdict_with_kind(VerdictKind::Correct, CheckKind::EdgeCase)),
        "Defend that against a partitioned leader?",
    ));
    assert_eq!(h.state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(h.state.awaiting_tutor_turn);
    h.opener_with("Defend that against a partitioned leader?");

    h.submit_answer("rule applies to all RPCs unconditionally", 85);
    let out = h.tutor(tutor_turn(
        Some(verdict_with_kind(VerdictKind::Correct, CheckKind::EdgeCase)),
        "Now teach terms and logical clocks to a peer.",
    ));
    assert_eq!(h.dag.subskills[&focus].evidence_at_current_level.len(), 1);
    assert_eq!(
        h.dag.subskills[&focus].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert_eq!(h.state.turn_mode, TurnMode::EdgeCaseProbe);
    assert!(h.state.awaiting_tutor_turn);
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::InvokeTutorAgent {
            turn_mode: TurnMode::EdgeCaseProbe,
            ..
        }
    )));
    h.opener_with("Identify the nastiest boundary condition in that rule.");

    // 4) Second EdgeCase alone is NOT enough for Level 5 (needs TeachBack too).
    h.submit_answer("another edge case", 90);
    let out = h.tutor(tutor_turn(
        Some(verdict_with_kind(VerdictKind::Correct, CheckKind::EdgeCase)),
        "Teach it clearly.",
    ));
    assert_eq!(
        h.dag.subskills[&focus].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert_eq!(h.state.turn_mode, TurnMode::TeachBack);
    assert!(h.state.awaiting_tutor_turn);
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::InvokeTutorAgent {
            turn_mode: TurnMode::TeachBack,
            ..
        }
    )));
    h.opener_with("Teach that rule to a peer from scratch.");

    // 5) Passing TeachBack promotes Level 4 -> Level 5 and clears evidence_at_current_level.
    h.submit_answer("clear teach-back explanation", 90);
    h.tutor(tutor_turn(
        Some(verdict_with_kind(
            VerdictKind::Correct,
            CheckKind::TeachBack,
        )),
        "Great, moving on.",
    ));
    assert_eq!(
        h.dag.subskills[&focus].mastery_level,
        MasteryLevel::CAN_TEACH
    );
    assert!(h.dag.subskills[&focus].evidence_at_current_level.is_empty());
}

#[test]
fn turn_exchange_pairs_the_shown_question_with_its_answer_not_the_next_one() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    let shown = h
        .state
        .active_question
        .clone()
        .expect("the deep-study opener is the active question");
    assert_eq!(shown, "Why does a candidate bump its term?");

    h.submit_answer("because it observes a higher term", 85);
    h.tutor(tutor_turn(
        Some(verdict_with_kind(
            VerdictKind::Correct,
            CheckKind::CausalExplanation,
        )),
        "Follow-up question Q2?",
    ));

    let exchange = h.state.exchange_window.back().expect("one exchange");
    assert_eq!(exchange.question, shown, "Q1 must pair with A1");
    assert_eq!(exchange.final_answer, "because it observes a higher term");
    assert_ne!(exchange.question, "Follow-up question Q2?");
    assert_eq!(
        h.state.active_question.as_deref(),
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
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    for sub in h.dag.subskills.values_mut() {
        sub.mastery_level = MasteryLevel::INDEPENDENT;
    }
    let items = exam_items_for(&h.state);
    h.runtime(RuntimeEvent::FinalExamGenerated {
        plan: FinalExamPlan {
            items: items.clone(),
        },
    });

    for (idx, item) in items.iter().enumerate() {
        assert_eq!(
            shown_prompt(&h.state).as_deref(),
            Some(item.prompt.as_str())
        );
        assert_eq!(
            h.state.active_question.as_deref(),
            Some(item.prompt.as_str())
        );
        h.submit_answer("exam answer", 85);
        let out = h.tutor(tutor_turn(
            Some(verdict_with_kind(
                VerdictKind::Correct,
                CheckKind::TransferApplication,
            )),
            "Not an exam prompt -- ignore me.",
        ));
        if let Some(next_item) = items.get(idx + 1) {
            let shown = out
                .effects
                .iter()
                .find_map(|e| match e {
                    Effect::UpdateUiSurface { view } => match &view.surface {
                        SemanticSurface::PromptAndReasonSurface {
                            prompt_markdown, ..
                        } => Some(prompt_markdown.as_str()),
                        _ => None,
                    },
                    _ => None,
                })
                .expect("exam turn should update the surface");
            assert_eq!(shown, next_item.prompt, "the engine owns the exam prompt");
            assert_ne!(shown, "Not an exam prompt -- ignore me.");
        }
    }
    assert_eq!(h.state.phase, TrackPhase::Completed);
}

#[test]
fn final_assessment_failure_demotes_only_missed_subskills() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    for sub in h.dag.subskills.values_mut() {
        sub.mastery_level = MasteryLevel::INDEPENDENT;
    }
    let items = exam_items_for(&h.state);
    h.runtime(RuntimeEvent::FinalExamGenerated {
        plan: FinalExamPlan { items },
    });
    assert_eq!(h.state.phase, TrackPhase::FinalAssessment);

    // Pass all items except item 1 (leader-election).
    for idx in 0..h.state.final_exam_items.len() {
        h.submit_answer("exam answer", 85);
        let verdict_kind = if idx == 1 {
            VerdictKind::Incorrect
        } else {
            VerdictKind::Correct
        };
        h.tutor(tutor_turn(
            Some(verdict_with_kind(
                verdict_kind,
                CheckKind::TransferApplication,
            )),
            "Proceeding to next item.",
        ));
    }

    assert_eq!(h.state.phase, TrackPhase::DeepStudySession);
    assert_eq!(
        h.dag.subskills[&sid(ELECTION)].mastery_level,
        MasteryLevel::DEVELOPING
    );
    assert_eq!(
        h.dag.subskills[&sid(TERMS)].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    // Every exam answer is an unassisted recall of its targets, so each one is scheduled.
    for id in &h.state.topic_subskills {
        let fsrs = &h.dag.subskills[id].fsrs;
        assert!(
            fsrs.stability > 0.0,
            "`{id}` was examined but never scheduled"
        );
        assert_eq!(fsrs.last_reviewed, Some(h.now));
    }
}

#[test]
fn diagnostic_confirm_persists_estimates_and_moves_focus_off_mastered_roots() {
    let now = fixed_time();
    let curr = chain_curriculum();
    let mut dag = SkillDag::new();

    let mut state = reduce(
        None,
        &dag,
        EngineInput::Command(start_track_command("sess-diag", "Raft Consensus")),
        now,
    )
    .unwrap()
    .state;
    state = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::CurriculumMapped {
            curriculum: curr.clone(),
        }),
        now,
    )
    .unwrap()
    .state;
    dag = dag_from(&curr, MasteryLevel::INDEPENDENT);

    // Opening diagnostic question.
    state = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(opener("Explain Raft terms.")),
        }),
        now,
    )
    .unwrap()
    .state;

    // Answer root (`terms-and-clocks`) correctly with high confidence (85%),
    // and the remaining 3 subskills with Partial (Level 1) / Incorrect (Level 0).
    for idx in 0..state.diagnostic_target_turns {
        let (ans, conf, vkind) = match idx {
            0 => ("monotonic logical clock", 85, VerdictKind::Correct),
            1 => ("partially know election", 50, VerdictKind::Partial),
            _ => ("not sure", 20, VerdictKind::Incorrect),
        };
        state = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission(ans, conf),
            }),
            now,
        )
        .unwrap()
        .state;

        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(tutor_turn(
                    Some(verdict_with_kind(vkind, CheckKind::Prediction)),
                    "Next diagnostic probe?",
                )),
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
        dag.subskills[&sid(TERMS)].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert_eq!(
        dag.subskills[&sid(ELECTION)].mastery_level,
        MasteryLevel::NOVICE
    );
    assert_eq!(state.active_subskill, Some(sid(ELECTION)));

    // Diagnostic answers that show memory seed FSRS, so a placed-out skill still enters review.
    // An Incorrect answer leaves nothing to schedule.
    let stability = |id: &str| dag.subskills[&sid(id)].fsrs.stability;
    assert!(stability(TERMS) > 0.0, "placed-out root must be scheduled");
    assert!(
        stability(ELECTION) > 0.0,
        "partial recall must be scheduled"
    );
    assert_eq!(stability("log-replication"), 0.0);
    assert_eq!(stability("safety-commit-rule"), 0.0);
}

#[test]
fn forced_retest_ignores_suspected_prereq_and_just_tell_me_clears_devils_advocate() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);

    // Move focus to leader-election (which has prerequisite terms-and-clocks).
    h.cmd(Command::OverrideFocus {
        subskill_id: sid(ELECTION),
    });
    // The refocused question must be shown before the learner can answer it.
    h.opener_with("Why must a leader win a majority?");

    // Trigger low-confidence correct answer -> enters DevilsAdvocate with held credit.
    h.submit_answer("majority quorum", 30);
    h.tutor(tutor_turn(
        Some(verdict_with_kind(
            VerdictKind::Correct,
            CheckKind::Prediction,
        )),
        "Defend your quorum claim?",
    ));
    assert_eq!(h.state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(h.state.held_devils_advocate.is_some());

    // Invoking JustTellMe during DevilsAdvocate must clear held_devils_advocate!
    h.cmd(Command::JustTellMe);
    assert!(h.state.held_devils_advocate.is_none());
    assert_eq!(h.state.turn_mode, TurnMode::JustTellMe);

    // Direct explanation locks ForcedRetest.
    let mut explain = opener("Apply majority intersection to a 5-node cluster.");
    explain.explanation_markdown = Some("Majority intersection guarantees single leader.".into());
    h.tutor(explain);
    assert_eq!(h.state.turn_mode, TurnMode::ForcedRetest);

    // Wrong answer during ForcedRetest that nominates a prerequisite must stay in ForcedRetest
    // on leader-election instead of routing away to PrereqCheck.
    h.submit_answer("2 nodes suffice", 70);
    let mut wrong = verdict_with_kind(VerdictKind::Incorrect, CheckKind::Prediction);
    wrong.suspected_weak_prereq = Some(sid(TERMS));
    h.tutor(tutor_turn(
        Some(wrong),
        "Try again: how many nodes form a majority of 5?",
    ));
    assert_eq!(h.state.turn_mode, TurnMode::ForcedRetest);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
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
        let h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
        Self {
            state: h.state,
            dag: h.dag,
            log: h.log,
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
    let mut curr = chain_curriculum();
    curr.topic_id = tid("raft");

    let state = reduce(
        None,
        &dag,
        EngineInput::Command(start_track_command("sess-topic", "Raft Consensus")),
        now,
    )
    .unwrap()
    .state;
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
        !dag_from(&merged, MasteryLevel::INDEPENDENT)
            .knowledge_frontier(&state.topic_id)
            .is_empty()
    );
}

#[test]
fn missing_verdict_with_pending_submission_is_a_validation_error() {
    let no_verdict = || RuntimeEvent::TutorTurnGenerated {
        output: Box::new(opener("Next question?")),
    };

    // Deep study: an unscored answer must not be silently dropped.
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    h.submit(85);
    assert!(matches!(
        h.try_runtime(no_verdict()),
        Err(EngineError::Validation(_))
    ));

    // Final assessment: a missing verdict must not count as a missed item.
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    let items = exam_items_for(&h.state);
    h.runtime(RuntimeEvent::FinalExamGenerated {
        plan: FinalExamPlan { items },
    });
    h.submit(85);
    assert!(matches!(
        h.try_runtime(no_verdict()),
        Err(EngineError::Validation(_))
    ));
}
