//! FIRe: implicit credit for prerequisites of a reviewed skill.

use std::collections::BTreeMap;

use intersect_domain::{SchedulerConfig, SkillDag, SubskillId};

/// Weight used when a dependent has no `prerequisite_weights` entry for a prereq.
pub const DEFAULT_EDGE_WEIGHT: f64 = 0.5;

/// Credit fraction per ancestor of `source`, keeping the best path product.
///
/// Paths below `fire_min_credit` are dropped and walks stop past
/// `fire_max_depth` edges. Cross-topic edges count. The source is excluded, and
/// nodes that were never reviewed (`stability == 0`) get no entry but are still
/// traversed.
pub fn implicit_credit(
    dag: &SkillDag,
    source: &SubskillId,
    cfg: &SchedulerConfig,
) -> BTreeMap<SubskillId, f64> {
    let mut best: BTreeMap<SubskillId, f64> = BTreeMap::new();
    // Per depth, the best credit reaching each node in exactly that many edges.
    // Credit only shrinks along a path, so the per-node max is all that matters.
    let mut frontier: BTreeMap<SubskillId, f64> = BTreeMap::from([(source.clone(), 1.0)]);

    for _ in 0..cfg.fire_max_depth {
        let mut next: BTreeMap<SubskillId, f64> = BTreeMap::new();
        for (node_id, credit) in &frontier {
            let Some(node) = dag.subskills.get(node_id) else {
                continue;
            };
            for prereq_id in &node.prerequisites {
                let weight = node
                    .prerequisite_weights
                    .get(prereq_id)
                    .map_or(DEFAULT_EDGE_WEIGHT, |w| f64::from(w.as_f32()));
                let path_credit = credit * weight;
                if path_credit < cfg.fire_min_credit || prereq_id == source {
                    continue;
                }
                let slot = next.entry(prereq_id.clone()).or_insert(0.0);
                *slot = slot.max(path_credit);
            }
        }
        if next.is_empty() {
            break;
        }
        for (id, credit) in &next {
            let slot = best.entry(id.clone()).or_insert(0.0);
            *slot = slot.max(*credit);
        }
        frontier = next;
    }

    best.retain(|id, _| {
        dag.subskills
            .get(id)
            .is_some_and(|s| s.fsrs.stability > 0.0)
    });
    best
}
