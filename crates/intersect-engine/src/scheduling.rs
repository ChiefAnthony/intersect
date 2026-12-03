//! The one scheduling helper shared by the deep-study and review reducers.

use chrono::{DateTime, Utc};
use intersect_domain::{
    ConfidencePct, FsrsRating, FsrsState, ReviewCredit, SchedulerConfig, SkillDag, SubskillId,
    VerdictKind,
};

use crate::fire::implicit_credit;
use crate::fsrs::{next_state, retrievability, with_schedule};

/// Confidence at or above which an unprompted correct answer rates Easy.
pub const EASY_CONFIDENCE_PCT: u8 = 85;

#[derive(Debug, Clone, PartialEq)]
pub struct FsrsUpdate {
    pub subskill_id: SubskillId,
    pub credit: ReviewCredit,
    pub before: FsrsState,
    pub after: FsrsState,
}

fn reviewed_on_day_of(state: &FsrsState, now: DateTime<Utc>) -> bool {
    state
        .last_reviewed
        .is_some_and(|t| t.date_naive() == now.date_naive())
}

/// Explicit update for `subskill_id` plus FIRe fan-out on Good/Easy.
///
/// One FSRS review per subskill per UTC day: if the subskill was already
/// reviewed today the whole outcome is empty, FIRe included. Prerequisites
/// reviewed today are skipped. Output order is explicit first, then implicit
/// updates by `SubskillId`.
pub fn schedule_outcome(
    dag: &SkillDag,
    subskill_id: &SubskillId,
    rating: FsrsRating,
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
) -> Vec<FsrsUpdate> {
    let Some(subskill) = dag.subskills.get(subskill_id) else {
        return Vec::new();
    };
    if reviewed_on_day_of(&subskill.fsrs, now) {
        return Vec::new();
    }

    let mut updates = vec![FsrsUpdate {
        subskill_id: subskill_id.clone(),
        credit: ReviewCredit::Explicit { rating },
        before: subskill.fsrs.clone(),
        after: next_state(&subskill.fsrs, rating, now, cfg),
    }];

    if matches!(rating, FsrsRating::Good | FsrsRating::Easy) {
        // BTreeMap iteration gives the SubskillId ordering.
        for (prereq_id, fraction) in implicit_credit(dag, subskill_id, cfg) {
            let Some(prereq) = dag.subskills.get(&prereq_id) else {
                continue;
            };
            if reviewed_on_day_of(&prereq.fsrs, now) {
                continue;
            }
            let before = prereq.fsrs.clone();
            let s_good = next_state(&before, FsrsRating::Good, now, cfg).stability;
            let stability = before.stability + fraction * (s_good - before.stability);
            let after = with_schedule(stability, before.difficulty, now, cfg);
            updates.push(FsrsUpdate {
                subskill_id: prereq_id,
                credit: ReviewCredit::Implicit {
                    source: subskill_id.clone(),
                    fraction,
                },
                before,
                after,
            });
        }
    }
    updates
}

pub fn rating_for(
    verdict: VerdictKind,
    confidence: ConfidencePct,
    unprompted: bool,
    assisted: bool,
) -> FsrsRating {
    match verdict {
        VerdictKind::Incorrect | VerdictKind::Vague => FsrsRating::Again,
        VerdictKind::Partial => FsrsRating::Hard,
        VerdictKind::Correct if assisted => FsrsRating::Hard,
        VerdictKind::Correct if confidence.as_u8() >= EASY_CONFIDENCE_PCT && unprompted => {
            FsrsRating::Easy
        }
        VerdictKind::Correct => FsrsRating::Good,
    }
}

/// Weakest prerequisite of `failed` whose retrievability is below
/// `desired_retention`. Considers `candidates` when given, else the direct
/// prerequisites. Ties break by `SubskillId`. A never-reviewed prerequisite has
/// retrievability 0.0 and so qualifies.
pub fn nominate_weak_prereq(
    dag: &SkillDag,
    failed: &SubskillId,
    candidates: Option<&[SubskillId]>,
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
) -> Option<SubskillId> {
    let pool: &[SubskillId] = match candidates {
        Some(c) => c,
        None => &dag.subskills.get(failed)?.prerequisites,
    };
    pool.iter()
        .filter_map(|id| {
            let r = retrievability(&dag.subskills.get(id)?.fsrs, now);
            (r < cfg.desired_retention).then_some((r, id))
        })
        .min_by(|(ra, ia), (rb, ib)| ra.total_cmp(rb).then_with(|| ia.cmp(ib)))
        .map(|(_, id)| id.clone())
}
