use chrono::{DateTime, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, ConfidencePct, EvidenceRecord, MasteryLevel, Subskill,
    SubskillId, TurnMode, TurnNumber, VerdictKind,
};

pub const UNPROMPTED_WINDOW_TURNS: u32 = 2;
pub const LOW_CONFIDENCE_THRESHOLD: u8 = 50;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MasteryOutcome {
    pub hold_devils_advocate: Option<EvidenceRecord>,
    pub devils_advocate_resolved: Option<bool>,
    pub before_level: MasteryLevel,
    pub after_level: MasteryLevel,
    pub evidence_added: Option<EvidenceRecord>,
    pub evidence_cleared: bool,
    pub failed_attempts: u8,
    pub next_mode: TurnMode,
    pub prereq_check_target: Option<SubskillId>,
}

/// True while a hint (scaffold or JustTellMe) is recent enough to taint a correct answer.
pub fn within_hint_window(recent_hint_turn: Option<TurnNumber>, turn: TurnNumber) -> bool {
    recent_hint_turn
        .is_some_and(|h| turn.as_u32().saturating_sub(h.as_u32()) <= UNPROMPTED_WINDOW_TURNS)
}

/// Whether a correct answer in `turn_mode` at `turn` counts as unprompted evidence.
pub fn is_unprompted(
    turn_mode: TurnMode,
    recent_hint_turn: Option<TurnNumber>,
    turn: TurnNumber,
) -> bool {
    !matches!(turn_mode, TurnMode::MicroScaffold | TurnMode::JustTellMe)
        && !within_hint_window(recent_hint_turn, turn)
}

fn meets_promotion_gate(
    current_level: MasteryLevel,
    existing: &[EvidenceRecord],
    candidate: &EvidenceRecord,
) -> bool {
    if current_level >= MasteryLevel::CAN_TEACH {
        return false;
    }

    let at_level: Vec<&EvidenceRecord> = existing
        .iter()
        .filter(|e| e.level == current_level)
        .chain(std::iter::once(candidate))
        .collect();

    if at_level.len() < 2 {
        return false;
    }

    if !at_level.iter().any(|e| e.unprompted) {
        return false;
    }

    // Promoting 4 -> 5 (CanTeach) requires both adversarial edge-case and teach-back checks.
    if current_level == MasteryLevel::INDEPENDENT {
        let has_edge_case = at_level.iter().any(|e| e.kind == CheckKind::EdgeCase);
        let has_teach_back = at_level.iter().any(|e| e.kind == CheckKind::TeachBack);
        return has_edge_case && has_teach_back;
    }

    true
}

/// The engine, not the LLM, decides whether a turn counts as gated evidence.
/// EdgeCase/TeachBack are only credited from their dedicated turn modes.
fn evidence_kind(turn_mode: TurnMode, claimed: CheckKind) -> CheckKind {
    match (turn_mode, claimed) {
        (TurnMode::EdgeCaseProbe, _) => CheckKind::EdgeCase,
        (TurnMode::TeachBack, _) => CheckKind::TeachBack,
        (_, CheckKind::EdgeCase | CheckKind::TeachBack) => CheckKind::CausalExplanation,
        (_, kind) => kind,
    }
}

fn next_mode_for_level(
    level: MasteryLevel,
    target: MasteryLevel,
    evidence: &[EvidenceRecord],
) -> TurnMode {
    if level == MasteryLevel::INDEPENDENT && target == MasteryLevel::CAN_TEACH {
        let has_edge = evidence
            .iter()
            .any(|e| e.level == MasteryLevel::INDEPENDENT && e.kind == CheckKind::EdgeCase);
        if !has_edge {
            return TurnMode::EdgeCaseProbe;
        }
        return TurnMode::TeachBack;
    }
    TurnMode::Normal
}

#[allow(clippy::too_many_arguments)]
pub fn evaluate_mastery_step(
    subskill: &Subskill,
    verdict: &AssessmentVerdict,
    turn_mode: TurnMode,
    turn: TurnNumber,
    confidence_pct: ConfidencePct,
    failed_attempts: u8,
    recent_hint_turn: Option<TurnNumber>,
    held_devils_advocate: Option<&EvidenceRecord>,
    now: DateTime<Utc>,
) -> MasteryOutcome {
    let before_level = subskill.mastery_level;

    // Resolve an active Devil's Advocate confirmation turn first.
    if turn_mode == TurnMode::DevilsAdvocate {
        if verdict.verdict == VerdictKind::Correct {
            let committed = held_devils_advocate.cloned().unwrap_or(EvidenceRecord {
                level: before_level,
                turn,
                kind: evidence_kind(turn_mode, verdict.check_kind),
                unprompted: true,
                confidence_pct,
                recorded_at: now,
            });
            let promoted = meets_promotion_gate(
                before_level,
                &subskill.evidence_at_current_level,
                &committed,
            );
            let after_level = if promoted {
                before_level.promote()
            } else {
                before_level
            };
            let next_evidence: Vec<EvidenceRecord> = if promoted {
                Vec::new()
            } else {
                subskill
                    .evidence_at_current_level
                    .iter()
                    .cloned()
                    .chain(std::iter::once(committed.clone()))
                    .collect()
            };
            return MasteryOutcome {
                hold_devils_advocate: None,
                devils_advocate_resolved: Some(true),
                before_level,
                after_level,
                evidence_added: if promoted { None } else { Some(committed) },
                evidence_cleared: promoted,
                failed_attempts: 0,
                next_mode: next_mode_for_level(after_level, subskill.target_level, &next_evidence),
                prereq_check_target: None,
            };
        } else {
            // Failed Devil's Advocate: drop held credit and keep probing.
            return MasteryOutcome {
                hold_devils_advocate: None,
                devils_advocate_resolved: Some(false),
                before_level,
                after_level: before_level,
                evidence_added: None,
                evidence_cleared: false,
                failed_attempts: failed_attempts.saturating_add(1),
                next_mode: TurnMode::Normal,
                prereq_check_target: verdict.suspected_weak_prereq.clone(),
            };
        }
    }

    if verdict.verdict == VerdictKind::Correct {
        let unprompted = is_unprompted(turn_mode, recent_hint_turn, turn);

        let candidate = EvidenceRecord {
            level: before_level,
            turn,
            kind: evidence_kind(turn_mode, verdict.check_kind),
            unprompted,
            confidence_pct,
            recorded_at: now,
        };

        // Low-confidence correct answer requires Devil's Advocate defense before credit.
        if confidence_pct.as_u8() < LOW_CONFIDENCE_THRESHOLD {
            return MasteryOutcome {
                hold_devils_advocate: Some(candidate),
                devils_advocate_resolved: None,
                before_level,
                after_level: before_level,
                evidence_added: None,
                evidence_cleared: false,
                failed_attempts,
                next_mode: TurnMode::DevilsAdvocate,
                prereq_check_target: None,
            };
        }

        let promoted = meets_promotion_gate(
            before_level,
            &subskill.evidence_at_current_level,
            &candidate,
        );
        let after_level = if promoted {
            before_level.promote()
        } else {
            before_level
        };
        let next_evidence: Vec<EvidenceRecord> = if promoted {
            Vec::new()
        } else {
            subskill
                .evidence_at_current_level
                .iter()
                .cloned()
                .chain(std::iter::once(candidate.clone()))
                .collect()
        };

        return MasteryOutcome {
            hold_devils_advocate: None,
            devils_advocate_resolved: None,
            before_level,
            after_level,
            evidence_added: if promoted { None } else { Some(candidate) },
            evidence_cleared: promoted,
            failed_attempts: 0,
            next_mode: next_mode_for_level(after_level, subskill.target_level, &next_evidence),
            prereq_check_target: None,
        };
    }

    // Partial, Vague, or Incorrect.
    if turn_mode == TurnMode::PrereqCheck {
        // Confirmed weak prerequisite: demote by 1 level and shift to repair it.
        let (before, after, cleared) = demote_subskill(subskill);
        return MasteryOutcome {
            hold_devils_advocate: None,
            devils_advocate_resolved: None,
            before_level: before,
            after_level: after,
            evidence_added: None,
            evidence_cleared: cleared,
            failed_attempts: failed_attempts.saturating_add(1),
            next_mode: TurnMode::Normal,
            prereq_check_target: None,
        };
    }

    let next_failed = failed_attempts.saturating_add(1);
    // Never route away to a prerequisite check while locked in ForcedRetest.
    let prereq_target = if turn_mode == TurnMode::ForcedRetest {
        None
    } else {
        verdict.suspected_weak_prereq.clone()
    };
    let next_mode = if turn_mode == TurnMode::ForcedRetest {
        TurnMode::ForcedRetest
    } else if prereq_target.is_some() {
        TurnMode::PrereqCheck
    } else {
        TurnMode::Normal
    };

    MasteryOutcome {
        hold_devils_advocate: None,
        devils_advocate_resolved: None,
        before_level,
        after_level: before_level,
        evidence_added: None,
        evidence_cleared: false,
        failed_attempts: next_failed,
        next_mode,
        prereq_check_target: prereq_target,
    }
}

/// Mastery step for a turn that gets exactly one assessment (PrereqCheck, surprise review).
///
/// There is no second turn to defend a low-confidence answer, so a Devil's Advocate hold is
/// dropped: the answer still counts as a pass for scheduling, but earns no evidence.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_single_turn(
    subskill: &Subskill,
    verdict: &AssessmentVerdict,
    turn_mode: TurnMode,
    turn: TurnNumber,
    confidence_pct: ConfidencePct,
    failed_attempts: u8,
    recent_hint_turn: Option<TurnNumber>,
    now: DateTime<Utc>,
) -> MasteryOutcome {
    let mut outcome = evaluate_mastery_step(
        subskill,
        verdict,
        turn_mode,
        turn,
        confidence_pct,
        failed_attempts,
        recent_hint_turn,
        None,
        now,
    );
    if outcome.hold_devils_advocate.take().is_some() {
        outcome.next_mode = TurnMode::Normal;
    }
    outcome
}

pub fn demote_subskill(subskill: &Subskill) -> (MasteryLevel, MasteryLevel, bool) {
    let before = subskill.mastery_level;
    let after = before.demote();
    (before, after, true)
}
