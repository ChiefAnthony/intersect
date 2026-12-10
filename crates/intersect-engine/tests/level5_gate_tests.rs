use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, ConfidencePct, EvidenceRecord, FsrsState, MasteryLevel, Subskill,
    SubskillId, TurnMode, TurnNumber, VerdictKind,
};
use intersect_engine::{MasteryOutcome, evaluate_mastery_step};

fn independent_subskill() -> Subskill {
    Subskill {
        id: SubskillId::new("leader-election").unwrap(),
        title: "Leader Election".into(),
        topics: vec![],
        mastery_level: MasteryLevel::INDEPENDENT,
        target_level: MasteryLevel::CAN_TEACH,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
    }
}

fn correct(kind: CheckKind) -> AssessmentVerdict {
    AssessmentVerdict {
        verdict: VerdictKind::Correct,
        check_kind: kind,
        explanation_of_gap: None,
        suspected_weak_prereq: None,
        detected_misconceptions: Vec::new(),
    }
}

/// Runs one turn and applies the outcome to the subskill like the reducer does.
fn step(
    s: &mut Subskill,
    mode: TurnMode,
    claimed: CheckKind,
    turn: u32,
    confidence: u8,
    held: Option<&EvidenceRecord>,
) -> MasteryOutcome {
    let now = Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap();
    let out = evaluate_mastery_step(
        s,
        &correct(claimed),
        mode,
        TurnNumber::new(turn),
        ConfidencePct::new(confidence).unwrap(),
        0,
        None,
        held,
        now,
    );
    s.mastery_level = out.after_level;
    if out.evidence_cleared {
        s.evidence_at_current_level.clear();
    }
    if let Some(e) = &out.evidence_added {
        s.evidence_at_current_level.push(e.clone());
    }
    out
}

#[test]
fn llm_claimed_edge_case_and_teach_back_in_normal_mode_do_not_promote_to_level_5() {
    let mut s = independent_subskill();
    step(&mut s, TurnMode::Normal, CheckKind::EdgeCase, 1, 90, None);
    step(&mut s, TurnMode::Normal, CheckKind::TeachBack, 2, 90, None);
    assert_eq!(s.mastery_level, MasteryLevel::INDEPENDENT);
    assert!(
        s.evidence_at_current_level
            .iter()
            .all(|e| !matches!(e.kind, CheckKind::EdgeCase | CheckKind::TeachBack))
    );
}

#[test]
fn llm_claimed_edge_case_in_devils_advocate_fallback_does_not_count() {
    let mut s = independent_subskill();
    step(
        &mut s,
        TurnMode::DevilsAdvocate,
        CheckKind::EdgeCase,
        1,
        90,
        None,
    );
    step(
        &mut s,
        TurnMode::DevilsAdvocate,
        CheckKind::TeachBack,
        2,
        90,
        None,
    );
    assert_eq!(s.mastery_level, MasteryLevel::INDEPENDENT);
}

#[test]
fn held_low_confidence_normal_turn_claims_do_not_count_after_devils_advocate() {
    let mut s = independent_subskill();
    let held = step(&mut s, TurnMode::Normal, CheckKind::EdgeCase, 1, 20, None)
        .hold_devils_advocate
        .expect("low confidence holds credit");
    step(
        &mut s,
        TurnMode::DevilsAdvocate,
        CheckKind::EdgeCase,
        2,
        90,
        Some(&held),
    );
    let held = step(&mut s, TurnMode::Normal, CheckKind::TeachBack, 3, 20, None)
        .hold_devils_advocate
        .expect("low confidence holds credit");
    step(
        &mut s,
        TurnMode::DevilsAdvocate,
        CheckKind::TeachBack,
        4,
        90,
        Some(&held),
    );
    assert_eq!(s.mastery_level, MasteryLevel::INDEPENDENT);
}

#[test]
fn legitimate_edge_case_probe_then_teach_back_turns_promote_to_level_5() {
    let mut s = independent_subskill();
    step(
        &mut s,
        TurnMode::EdgeCaseProbe,
        CheckKind::EdgeCase,
        1,
        90,
        None,
    );
    assert_eq!(s.mastery_level, MasteryLevel::INDEPENDENT);
    step(
        &mut s,
        TurnMode::TeachBack,
        CheckKind::TeachBack,
        2,
        90,
        None,
    );
    assert_eq!(s.mastery_level, MasteryLevel::CAN_TEACH);
}

#[test]
fn engine_driven_edge_case_probe_then_teach_back_promotes_to_level_5() {
    let mut s = independent_subskill();
    // The verdict label is irrelevant: the engine derives the kind from the turn mode.
    let first = step(
        &mut s,
        TurnMode::EdgeCaseProbe,
        CheckKind::Prediction,
        1,
        90,
        None,
    );
    assert_eq!(first.next_mode, TurnMode::TeachBack);
    assert_eq!(s.mastery_level, MasteryLevel::INDEPENDENT);
    assert_eq!(s.evidence_at_current_level[0].kind, CheckKind::EdgeCase);
    step(
        &mut s,
        TurnMode::TeachBack,
        CheckKind::Prediction,
        2,
        90,
        None,
    );
    assert_eq!(s.mastery_level, MasteryLevel::CAN_TEACH);
}

#[test]
fn non_gated_kinds_are_kept_as_stated() {
    let mut s = independent_subskill();
    step(&mut s, TurnMode::Normal, CheckKind::Prediction, 1, 90, None);
    assert_eq!(s.evidence_at_current_level[0].kind, CheckKind::Prediction);
}
