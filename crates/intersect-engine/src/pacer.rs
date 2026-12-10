//! Pure block-pacer helpers: queue building, target selection, synthesis grouping, and the
//! surprise-review and FlawSpotter schedules. Nothing here emits events; the reducer does.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use intersect_domain::{
    CodeSpan, DebriefSummary, Effect, MasteryLevel, SchedulerConfig, SessionStage, SkillDag,
    Subskill, SubskillId, TopicId, TrackPhase, TurnMode,
};

use crate::fsrs::retrievability;
use crate::state::{PacerState, SessionState};

/// Assessed FrontierClimb turns required between two FlawSpotter exercises.
pub const FLAW_SPOTTER_MIN_TURNS: u8 = 4;
/// Assessed FrontierClimb turns required between two SandboxExercise turns.
pub const SANDBOX_EXERCISE_MIN_TURNS: u8 = 6;
/// Assessed FrontierClimb turns required between two ExcerptInterrogation turns.
pub const EXCERPT_INTERROGATION_MIN_TURNS: u8 = 3;
/// Minimum normal turns after a FlawSpotter before scheduling a SandboxExercise, preventing
/// back-to-back authored surfaces.
pub const AUTHORED_SURFACE_COOLDOWN: u8 = 2;
/// Most due ancestors folded into a synthesis item next to the worked frontier skill.
pub const MAX_SYNTHESIS_ANCESTORS: usize = 2;
/// Most frontier skills a block works on.
pub const MAX_FRONTIER_TARGETS: usize = 2;

/// A skill is due when it has been reviewed and its retrievability fell below the retention goal.
pub fn is_due(subskill: &Subskill, now: DateTime<Utc>, cfg: &SchedulerConfig) -> bool {
    subskill.fsrs.stability > 0.0 && retrievability(&subskill.fsrs, now) < cfg.desired_retention
}

fn lowest_retrievability_first(
    dag: &SkillDag,
    now: DateTime<Utc>,
    ids: impl IntoIterator<Item = SubskillId>,
) -> Vec<SubskillId> {
    let mut keyed: Vec<(f64, SubskillId)> = ids
        .into_iter()
        .filter_map(|id| {
            let r = retrievability(&dag.subskills.get(&id)?.fsrs, now);
            Some((r, id))
        })
        .collect();
    keyed.sort_by(|(ra, ia), (rb, ib)| ra.total_cmp(rb).then_with(|| ia.cmp(ib)));
    keyed.into_iter().map(|(_, id)| id).collect()
}

/// Topic skills that have decayed below the retention goal, lowest retrievability first.
pub fn cold_recall_queue(
    dag: &SkillDag,
    topic: &TopicId,
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
) -> Vec<SubskillId> {
    let due = dag
        .topic_subskills(topic)
        .into_iter()
        .filter(|s| is_due(s, now, cfg))
        .map(|s| s.id.clone());
    let mut queue = lowest_retrievability_first(dag, now, due);
    queue.truncate(usize::from(cfg.cold_recall_max));
    queue
}

/// The first one or two frontier nodes, starting with the placement focus when given. A topic
/// with no frontier falls back to its weakest unmastered skill so a block still has a target.
pub fn frontier_targets(
    dag: &SkillDag,
    topic: &TopicId,
    placement_focus: Option<&SubskillId>,
) -> Vec<SubskillId> {
    let mut targets: Vec<SubskillId> = placement_focus.cloned().into_iter().collect();
    for id in dag.knowledge_frontier(topic) {
        if targets.len() >= MAX_FRONTIER_TARGETS {
            break;
        }
        if !targets.contains(&id) {
            targets.push(id);
        }
    }
    if targets.is_empty()
        && let Some(weakest) = dag
            .topic_subskills(topic)
            .into_iter()
            .filter(|s| s.mastery_level < s.target_level)
            .min_by(|a, b| {
                a.mastery_level
                    .cmp(&b.mastery_level)
                    .then_with(|| a.id.cmp(&b.id))
            })
    {
        targets.push(weakest.id.clone());
    }
    targets
}

/// A block opens on ColdRecall when something is due, otherwise on FrontierClimb.
pub fn initial_stage(cold_queue: &[SubskillId]) -> SessionStage {
    if cold_queue.is_empty() {
        SessionStage::FrontierClimb
    } else {
        SessionStage::ColdRecall
    }
}

pub fn at_target(dag: &SkillDag, id: &SubskillId) -> bool {
    dag.subskills
        .get(id)
        .is_some_and(|s| s.mastery_level >= s.target_level)
}

/// Every transitive prerequisite of `id`, crossing topics. `id` itself is excluded.
pub fn ancestors(dag: &SkillDag, id: &SubskillId) -> BTreeSet<SubskillId> {
    let mut seen = BTreeSet::new();
    let mut stack = vec![id.clone()];
    while let Some(node) = stack.pop() {
        let Some(sub) = dag.subskills.get(&node) else {
            continue;
        };
        for prereq in &sub.prerequisites {
            if prereq != id && seen.insert(prereq.clone()) {
                stack.push(prereq.clone());
            }
        }
    }
    seen
}

/// Up to `limit` due ancestors of `id`, lowest retrievability first, skipping `exclude`.
pub fn due_ancestors(
    dag: &SkillDag,
    id: &SubskillId,
    exclude: &[SubskillId],
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
    limit: usize,
) -> Vec<SubskillId> {
    let due = ancestors(dag, id).into_iter().filter(|a| {
        !exclude.contains(a) && dag.subskills.get(a).is_some_and(|s| is_due(s, now, cfg))
    });
    let mut out = lowest_retrievability_first(dag, now, due);
    out.truncate(limit);
    out
}

/// Synthesis items for the block, at most `cfg.synthesis_items` of them. Each item is a skill group
/// with its lead first. The first item is the worked frontier skill plus its due ancestors. Cold
/// recall failures form their own item, or join the first one when only one item is allowed.
pub fn synthesis_groups(
    dag: &SkillDag,
    worked: Option<&SubskillId>,
    other_target: Option<&SubskillId>,
    cold_failures: &[SubskillId],
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
) -> Vec<Vec<SubskillId>> {
    let max_items = usize::from(cfg.synthesis_items.clamp(1, 2));
    let known = |id: &SubskillId| dag.subskills.contains_key(id);
    let lead_group = |lead: &SubskillId| {
        let mut group = vec![lead.clone()];
        group.extend(due_ancestors(
            dag,
            lead,
            cold_failures,
            now,
            cfg,
            MAX_SYNTHESIS_ANCESTORS,
        ));
        group
    };

    let mut groups: Vec<Vec<SubskillId>> = Vec::new();
    if let Some(lead) = worked.filter(|w| known(w)) {
        groups.push(lead_group(lead));
    }
    let failures: Vec<SubskillId> = cold_failures
        .iter()
        .filter(|f| known(f) && !groups.iter().flatten().any(|g| g == *f))
        .cloned()
        .collect();
    if !failures.is_empty() {
        match groups.first_mut() {
            Some(first) if max_items == 1 => first.extend(failures),
            _ => groups.push(failures),
        }
    }
    if groups.len() < max_items
        && let Some(other) =
            other_target.filter(|o| known(o) && !groups.iter().flatten().any(|g| g == *o))
    {
        groups.push(lead_group(other));
    }
    groups.truncate(max_items);
    groups
}

/// Members in the order they should be scheduled: ancestors before the skills built on them, so
/// each member gets its own explicit review before FIRe could credit it implicitly.
pub fn schedule_order(dag: &SkillDag, members: &[SubskillId]) -> Vec<SubskillId> {
    let mut keyed: Vec<(usize, &SubskillId)> = members
        .iter()
        .map(|m| (ancestors(dag, m).len(), m))
        .collect();
    keyed.sort_by(|(na, ia), (nb, ib)| na.cmp(nb).then_with(|| ia.cmp(ib)));
    keyed.into_iter().map(|(_, id)| id.clone()).collect()
}

/// Number of topic skills currently due.
pub fn due_count(
    dag: &SkillDag,
    topic: &TopicId,
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
) -> usize {
    dag.topic_subskills(topic)
        .into_iter()
        .filter(|s| is_due(s, now, cfg))
        .count()
}

/// Turns between surprise reviews: `clamp(max - due_count, min, max)`. More due skills means
/// surprises come sooner.
pub fn surprise_interval(due_count: usize, cfg: &SchedulerConfig) -> u8 {
    let min = i64::from(cfg.surprise_interval_min);
    let max = i64::from(cfg.surprise_interval_max).max(min);
    let interval = (max - i64::try_from(due_count).unwrap_or(i64::MAX)).clamp(min, max);
    u8::try_from(interval).unwrap_or(u8::MAX)
}

/// The skill to review by surprise: a topic skill at mastery 1 or above that is neither a current
/// target nor the active focus, with the lowest retrievability.
pub fn surprise_candidate(
    dag: &SkillDag,
    topic: &TopicId,
    targets: &[SubskillId],
    active: Option<&SubskillId>,
    now: DateTime<Utc>,
) -> Option<SubskillId> {
    let eligible = dag
        .topic_subskills(topic)
        .into_iter()
        .filter(|s| {
            s.mastery_level >= MasteryLevel::NOVICE
                && !targets.contains(&s.id)
                && active != Some(&s.id)
        })
        .map(|s| s.id.clone());
    lowest_retrievability_first(dag, now, eligible)
        .into_iter()
        .next()
}

/// A FlawSpotter is scheduled once the focus reached Guided, enough turns have passed, and no
/// other authored surface ran inside the cooldown. Code exercises are prose-book gated.
pub fn flaw_spotter_due(
    allow_code_exercises: bool,
    focus_level: MasteryLevel,
    turns_since_flaw_spotter: u8,
    turns_since_sandbox: u8,
    turns_since_excerpt: u8,
) -> bool {
    allow_code_exercises
        && focus_level >= MasteryLevel::GUIDED
        && turns_since_flaw_spotter >= FLAW_SPOTTER_MIN_TURNS
        && turns_since_sandbox >= AUTHORED_SURFACE_COOLDOWN
        && turns_since_excerpt >= AUTHORED_SURFACE_COOLDOWN
}

/// A SandboxExercise is scheduled once the focus reached Guided, enough turns have passed, and
/// no other authored surface ran inside the cooldown. Code exercises are prose-book gated.
pub fn sandbox_exercise_due(
    allow_code_exercises: bool,
    focus_level: MasteryLevel,
    turns_since_sandbox: u8,
    turns_since_flaw_spotter: u8,
    turns_since_excerpt: u8,
) -> bool {
    allow_code_exercises
        && focus_level >= MasteryLevel::GUIDED
        && turns_since_sandbox >= SANDBOX_EXERCISE_MIN_TURNS
        && turns_since_flaw_spotter >= AUTHORED_SURFACE_COOLDOWN
        && turns_since_excerpt >= AUTHORED_SURFACE_COOLDOWN
}

/// An ExcerptInterrogation is scheduled only for sourced sessions, once the focus reached
/// Guided, enough turns have passed, and no other authored surface ran inside the cooldown.
pub fn excerpt_interrogation_due(
    has_sources: bool,
    focus_level: MasteryLevel,
    turns_since_excerpt: u8,
    turns_since_flaw_spotter: u8,
    turns_since_sandbox: u8,
) -> bool {
    has_sources
        && focus_level >= MasteryLevel::GUIDED
        && turns_since_excerpt >= EXCERPT_INTERROGATION_MIN_TURNS
        && turns_since_flaw_spotter >= AUTHORED_SURFACE_COOLDOWN
        && turns_since_sandbox >= AUTHORED_SURFACE_COOLDOWN
}

/// Whether any selected line range touches any flaw range (inclusive on both ends).
pub fn flaw_spans_overlap(selected: &[CodeSpan], flaws: &[CodeSpan]) -> bool {
    selected.iter().any(|s| {
        flaws
            .iter()
            .any(|f| s.start_line <= f.end_line && f.start_line <= s.end_line)
    })
}

/// What the tutor is asked to do next, derived from state alone so a resumed session asks the
/// same thing the live reducer did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TutorContext {
    pub subskill_id: Option<SubskillId>,
    pub turn_mode: TurnMode,
    pub stage: SessionStage,
    pub synthesis_targets: Vec<SubskillId>,
}

pub fn tutor_context(state: &SessionState) -> TutorContext {
    if let Some(surprise) = &state.surprise {
        return TutorContext {
            subskill_id: Some(surprise.target.clone()),
            turn_mode: TurnMode::SurpriseReview,
            stage: state.stage,
            synthesis_targets: Vec::new(),
        };
    }
    let in_synthesis_item = state.stage == SessionStage::CompressedSynthesis
        && state.turn_mode != TurnMode::PrereqCheck
        && state.repair_stack.is_empty();
    TutorContext {
        subskill_id: state.active_subskill.clone(),
        turn_mode: state.turn_mode,
        stage: state.stage,
        synthesis_targets: if in_synthesis_item {
            state
                .pacer
                .synthesis_queue
                .front()
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        },
    }
}

/// The `InvokeTutorAgent` effect for the state's current owed turn.
pub fn tutor_effect(
    state: &SessionState,
    validation_feedback: Option<String>,
    attempt: u8,
) -> Effect {
    let ctx = tutor_context(state);
    let next_subskill = if state.phase == TrackPhase::Diagnostic
        && state.pending_submission.is_some()
        && !state.topic_subskills.is_empty()
    {
        let next_completed = state.diagnostic_completed_turns.saturating_add(1);
        if next_completed < state.diagnostic_target_turns {
            Some(
                state.topic_subskills[(next_completed as usize) % state.topic_subskills.len()]
                    .clone(),
            )
        } else {
            None
        }
    } else {
        None
    };
    Effect::InvokeTutorAgent {
        topic_id: state.topic_id.clone(),
        subskill_id: ctx.subskill_id,
        phase: state.phase,
        turn_mode: ctx.turn_mode,
        stage: ctx.stage,
        synthesis_targets: ctx.synthesis_targets,
        next_subskill,
        difficulty: state.difficulty,
        failed_attempts: state.failed_attempts,
        reveal_threshold: state.reveal_threshold,
        scaffolds_used: state.scaffolds_used_on_subskill,
        validation_feedback,
        attempt,
    }
}

/// The block debrief from what the block's events accumulated in the pacer.
pub fn block_debrief(pacer: &PacerState) -> DebriefSummary {
    let frontier_gains: Vec<String> = pacer
        .block_mastery
        .iter()
        .filter(|(_, (before, after))| after > before)
        .map(|(id, (before, after))| format!("{id}: {} -> {}", before.label(), after.label()))
        .collect();
    let summary_markdown = format!(
        "Block {} complete. {} skill(s) advanced, {} refreshed by implicit review, {} misconception(s) recorded.",
        pacer.block,
        frontier_gains.len(),
        pacer.implicit_refreshes.len(),
        pacer.misconceptions.len(),
    );
    DebriefSummary {
        frontier_gains,
        implicit_fire_refreshes: pacer.implicit_refreshes.clone(),
        newly_recorded_misconceptions: pacer.misconceptions.clone(),
        summary_markdown,
    }
}
