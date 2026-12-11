mod common;

use common::{SAFETY, StudyHarness, exam_items_for, opener, prompt_submission, sid as sub};
use intersect_domain::{
    Command, FinalExamItem, FinalExamPlan, MasteryLevel, RuntimeEvent, TrackPhase, TurnMode,
};
use intersect_engine::EngineError;

fn generate_exam(h: &mut StudyHarness, items: Vec<FinalExamItem>) -> Result<(), EngineError> {
    h.try_runtime(RuntimeEvent::FinalExamGenerated {
        plan: FinalExamPlan { items },
    })
    .map(drop)
}

// ---------- Bug 1: final exam plan validation ----------

#[test]
fn valid_exam_plan_is_accepted() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    let items = exam_items_for(&h.state);
    generate_exam(&mut h, items).unwrap();
    assert_eq!(h.state.phase, TrackPhase::FinalAssessment);
}

#[test]
fn exam_plan_rejects_target_outside_topic_subskills() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    let mut items = exam_items_for(&h.state);
    items[0].target_subskills.push(sub("bogus-subskill"));
    assert!(matches!(
        generate_exam(&mut h, items),
        Err(EngineError::InvalidFinalExam(_))
    ));
}

#[test]
fn exam_plan_rejects_single_target_integrative_item() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    let mut items = exam_items_for(&h.state);
    // Drop the real integrative item; mark a single-target item integrative instead.
    items.pop();
    items[0].integrative = true;
    assert!(matches!(
        generate_exam(&mut h, items),
        Err(EngineError::InvalidFinalExam(_))
    ));
}

#[test]
fn exam_plan_rejects_multi_question_prompts() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    let mut items = exam_items_for(&h.state);
    items[1].prompt = "What is a term? And why does Raft use quorums?".into();
    assert!(matches!(
        generate_exam(&mut h, items),
        Err(EngineError::InvalidFinalExam(_))
    ));
}

// ---------- Bug 2: SubmitAnswer while a tutor turn is owed ----------

#[test]
fn submit_while_tutor_turn_owed_is_rejected() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    h.submit(85);
    assert!(h.state.awaiting_tutor_turn);
    let second = h.try_cmd(Command::SubmitAnswer {
        submission: prompt_submission("second answer", 50),
    });
    assert!(
        second.is_err(),
        "second submit must be rejected, got {second:?}"
    );
}

#[test]
fn submit_before_opening_tutor_question_is_rejected() {
    let mut h = StudyHarness::placement_confirmed(MasteryLevel::INDEPENDENT);
    assert!(h.state.awaiting_tutor_turn);
    let res = h.try_cmd(Command::SubmitAnswer {
        submission: prompt_submission("answer to an unseen question", 50),
    });
    assert!(
        res.is_err(),
        "submit before the opening question must be rejected, got {res:?}"
    );
}

#[test]
fn override_focus_before_opening_tutor_question_is_rejected() {
    let mut h = StudyHarness::placement_confirmed(MasteryLevel::INDEPENDENT);
    let res = h.try_cmd(Command::OverrideFocus {
        subskill_id: sub(SAFETY),
    });
    assert!(
        res.is_err(),
        "override before the opening question must be rejected, got {res:?}"
    );
}

// ---------- Bug 3: OverrideFocus must not escape ForcedRetest or a pending turn ----------

fn into_forced_retest(h: &mut StudyHarness) {
    h.cmd(Command::JustTellMe);
    let mut out = opener("Suppose a leader sees a higher term; what must it do?");
    out.explanation_markdown = Some("Terms are logical clocks.".into());
    h.tutor(out);
    assert_eq!(h.state.turn_mode, TurnMode::ForcedRetest);
}

#[test]
fn override_focus_rejected_during_forced_retest() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    into_forced_retest(&mut h);
    let active = h.state.active_subskill.clone().unwrap();
    for target in [active, sub(SAFETY)] {
        let res = h.try_cmd(Command::OverrideFocus {
            subskill_id: target,
        });
        assert!(
            res.is_err(),
            "override must be rejected under ForcedRetest, got {res:?}"
        );
    }
}

#[test]
fn override_focus_rejected_while_submission_pending() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    h.submit(85);
    let res = h.try_cmd(Command::OverrideFocus {
        subskill_id: sub(SAFETY),
    });
    assert!(
        res.is_err(),
        "override with pending submission must be rejected, got {res:?}"
    );
}

#[test]
fn override_focus_still_allowed_when_idle() {
    let mut h = StudyHarness::deep_study(MasteryLevel::INDEPENDENT);
    h.cmd(Command::OverrideFocus {
        subskill_id: sub(SAFETY),
    });
    assert_eq!(h.state.active_subskill, Some(sub(SAFETY)));
}
