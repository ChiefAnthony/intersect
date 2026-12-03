//! Multi-week simulations that serve as Milestone 2's headline exit criteria.
//!
//! Everything here is deterministic. Randomness comes from a SplitMix64 mixer written in this
//! file and the clock only moves when the test moves it.
//!
//! - FIRe headline: an 8-week learner with a hidden "true memory" model, FIRe on versus off.
//! - Attribution over weeks: review-mode and deep-study failures route upward to a decayed
//!   prerequisite and never demote the skill under review.
//! - Stealth over weeks: surprise reviews never leak into the visible banner.
//! - Replay: every simulated session log replays to the final state, also after a JSON round trip.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, CodeSpan, Command, ConfidencePct, DomainEvent, Effect,
    EventEnvelope, FlawSpotterArtifact, FsrsRating, FsrsState, MappedCurriculum, MasteryLevel,
    PrerequisiteWeight, ProposedSubskill, ReviewCredit, RuntimeEvent, SchedulerConfig,
    SemanticSurface, SessionId, SessionStage, SkillDag, Subskill, SubskillId, Topic, TopicId,
    TrackPhase, TurnMode, TutorTurnOutput, UserSubmission, VaultMutation, VerdictKind,
};
use intersect_engine::fsrs::with_schedule;
use intersect_engine::{
    EngineInput, ReduceOutput, ReviewSessionState, SessionState, implicit_credit, next_state,
    reduce, reduce_review, retrievability, schedule_outcome,
};

// ---------------------------------------------------------------------------------------------
// Deterministic randomness
// ---------------------------------------------------------------------------------------------

/// One SplitMix64 finalizer round. Hashing a counter gives a random-access stream, so two runs
/// that diverge still see the same draw for the same (day, skill, ask) coordinates.
fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Uniform in [0, 1) from a seed and up to three coordinates.
fn unit(seed: u64, a: u64, b: u64, c: u64) -> f64 {
    let h = mix(mix(mix(mix(seed) ^ a) ^ b) ^ c);
    (h >> 11) as f64 / (1u64 << 53) as f64
}

/// Sequential SplitMix64 for scripts that just need "the next number".
struct SplitMix64(u64);

impl SplitMix64 {
    fn next_unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        (mix(self.0 ^ 0x1234_5678) >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn hash_str(s: &str) -> u64 {
    s.bytes().fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
    })
}

// ---------------------------------------------------------------------------------------------
// Shared fixtures
// ---------------------------------------------------------------------------------------------

fn sid(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 9, 0, 0).unwrap()
}

fn day_start(day: i64) -> DateTime<Utc> {
    t0() + Duration::days(day)
}

fn prompt_surface(q: &str) -> SemanticSurface {
    SemanticSurface::PromptAndReasonSurface {
        prompt_markdown: q.to_owned(),
        scaffold_card: None,
        explanation_card: None,
        timer_seconds: None,
        hint_locked: true,
    }
}

fn verdict_of(kind: VerdictKind) -> AssessmentVerdict {
    AssessmentVerdict {
        verdict: kind,
        check_kind: CheckKind::CausalExplanation,
        explanation_of_gap: None,
        suspected_weak_prereq: None,
        detected_misconceptions: vec![],
    }
}

fn tutor_turn(v: Option<AssessmentVerdict>, question: &str) -> TutorTurnOutput {
    TutorTurnOutput {
        verdict: v,
        scaffold_markdown: None,
        explanation_markdown: None,
        question: question.to_owned(),
        surface: prompt_surface(question),
    }
}

fn submission(confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "reasoning".into(),
        final_answer: "an answer".into(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

/// Confidence at which the headline learner reports every answer. It sits on the Easy cutoff.
const CONFIDENCE: u8 = 85;

fn blank_subskill(name: &str, topic: &TopicId, level: u8) -> Subskill {
    Subskill {
        id: sid(name),
        title: format!("Title of {name}"),
        topics: vec![topic.clone()],
        mastery_level: MasteryLevel::new(level).unwrap(),
        target_level: MasteryLevel::new(4).unwrap(),
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: vec![],
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
    }
}

/// Builds a one-topic DAG from `(id, [(prereq, weight)])` rows.
fn build_dag(topic: &str, level: u8, rows: &[(&str, &[(&str, f32)])]) -> SkillDag {
    let topic_id = TopicId::new(topic).unwrap();
    let mut dag = SkillDag::new();
    dag.topics.insert(
        topic_id.clone(),
        Topic {
            id: topic_id.clone(),
            title: topic.to_owned(),
            target_level: MasteryLevel::new(4).unwrap(),
            subskills: rows.iter().map(|(n, _)| sid(n)).collect(),
            parent_topic: None,
            overview_markdown: String::new(),
        },
    );
    for (name, prereqs) in rows {
        let mut s = blank_subskill(name, &topic_id, level);
        for (p, w) in *prereqs {
            s.prerequisites.push(sid(p));
            s.prerequisite_weights
                .insert(sid(p), PrerequisiteWeight::new(*w).unwrap());
        }
        dag.subskills.insert(sid(name), s);
    }
    dag
}

/// Folds `ApplyFsrsUpdate` and `ApplyMasteryUpdate` mutations into the DAG, the way the vault
/// does once the runtime persists them.
fn apply_mutations(dag: &mut SkillDag, effects: &[Effect]) {
    for effect in effects {
        let Effect::PersistVaultMutation { mutation } = effect else {
            continue;
        };
        match mutation {
            VaultMutation::ApplyFsrsUpdate {
                subskill_id, after, ..
            } => {
                dag.subskills.get_mut(subskill_id).unwrap().fsrs = after.clone();
            }
            VaultMutation::ApplyMasteryUpdate {
                subskill_id,
                after_level,
                evidence_added,
                evidence_cleared,
                ..
            } => {
                let sub = dag.subskills.get_mut(subskill_id).unwrap();
                sub.mastery_level = *after_level;
                if *evidence_cleared {
                    sub.evidence_at_current_level.clear();
                } else if let Some(ev) = evidence_added {
                    sub.evidence_at_current_level.push(ev.clone());
                }
            }
            _ => {}
        }
    }
}

fn mean(xs: &[f64]) -> f64 {
    xs.iter().sum::<f64>() / xs.len() as f64
}

// ---------------------------------------------------------------------------------------------
// Review-session driver
// ---------------------------------------------------------------------------------------------

/// What the driver tells the learner before it must answer.
struct Ask<'a> {
    skill: &'a SubskillId,
    /// True when this is a PrereqCheck detour rather than a queued item.
    prereq_check: bool,
    now: DateTime<Utc>,
    /// The engine's own view of the vault, before this answer is scored.
    dag: &'a SkillDag,
}

/// The simulated person. `answer` returns the verdict for what the tutor just asked.
trait Learner {
    fn answer(&mut self, ask: &Ask) -> VerdictKind;
}

/// One finished review session.
struct SessionLog {
    events: Vec<EventEnvelope>,
    state: ReviewSessionState,
}

impl SessionLog {
    fn domain_events(&self) -> impl Iterator<Item = &DomainEvent> {
        self.events.iter().map(|e| &e.event)
    }

    /// Learner answers graded in this session, queue items and prerequisite checks alike.
    fn graded_turns(&self) -> usize {
        self.domain_events()
            .filter(|e| matches!(e, DomainEvent::LearnerSubmitted { .. }))
            .count()
    }

    fn queue_len(&self) -> usize {
        match &self.events[0].event {
            DomainEvent::ReviewSessionStarted { queue, .. } => queue.len(),
            other => panic!("a review log starts with review_session_started, got {other:?}"),
        }
    }
}

/// Replay must reproduce the live state, from the events as emitted and after a JSON round trip.
fn assert_replays(log: &SessionLog) {
    let replayed = ReviewSessionState::replay(&log.events).expect("log must replay");
    assert_eq!(replayed, log.state, "replay must equal the reduced state");

    let json = serde_json::to_string(&log.events).unwrap();
    let decoded: Vec<EventEnvelope> = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, log.events, "events survive a JSON round trip");
    let replayed = ReviewSessionState::replay(&decoded).expect("decoded log must replay");
    assert_eq!(
        replayed, log.state,
        "replay after a JSON round trip must equal the reduced state"
    );
}

/// Runs one standalone review session to completion. The clock moves one minute per step, as
/// in the review tests. Vault mutations are folded into `dag` between reduces.
fn run_review_session(
    dag: &mut SkillDag,
    now: &mut DateTime<Utc>,
    cfg: &SchedulerConfig,
    session: &str,
    confidence: u8,
    learner: &mut dyn Learner,
) -> SessionLog {
    let mut state: Option<ReviewSessionState> = None;
    let mut events: Vec<EventEnvelope> = Vec::new();

    let mut step = |dag: &mut SkillDag,
                    now: &mut DateTime<Utc>,
                    state: &mut Option<ReviewSessionState>,
                    input: EngineInput| {
        *now += Duration::minutes(1);
        let out = reduce_review(state.as_ref(), dag, input, *now).expect("review step");
        apply_mutations(dag, &out.effects);
        events.extend(out.events.iter().cloned());
        *state = Some(out.state);
    };

    step(
        dag,
        now,
        &mut state,
        EngineInput::Command(Command::StartReview {
            session_id: SessionId::new(session).unwrap(),
            quick: false,
            scheduler: cfg.clone(),
        }),
    );

    for _ in 0..1_000 {
        let st = state.as_ref().unwrap();
        if st.completed {
            let state = state.take().unwrap();
            return SessionLog { events, state };
        }
        let input = if !st.awaiting_tutor_turn {
            EngineInput::Command(Command::SubmitAnswer {
                submission: submission(confidence),
            })
        } else if st.pending_submission.is_some() {
            let skill = st.active_subskill().expect("an active item").clone();
            let kind = learner.answer(&Ask {
                skill: &skill,
                prereq_check: st.prereq_check.is_some(),
                now: *now,
                dag,
            });
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(tutor_turn(Some(verdict_of(kind)), "Feedback recorded.")),
            })
        } else {
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(tutor_turn(None, "What is the key idea?")),
            })
        };
        step(dag, now, &mut state, input);
    }
    panic!("review session did not finish");
}

fn fsrs_events(log: &SessionLog) -> Vec<(SubskillId, ReviewCredit)> {
    log.domain_events()
        .filter_map(|e| match e {
            DomainEvent::FsrsUpdated {
                subskill_id,
                credit,
                ..
            } => Some((subskill_id.clone(), credit.clone())),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// 1. The FIRe headline test
// ---------------------------------------------------------------------------------------------

/// The hidden "true memory" learner.
///
/// Assumption (the premise FIRe rests on): practicing a skill also exercises every skill it
/// builds on. So an explicit success on `X` strengthens each ancestor `A` of `X` by the same
/// path fraction `f` that FIRe uses, `S' = S + f * (S_good - S)`, with difficulty unchanged and
/// the review stamped now. This happens whether or not the scheduler knows about it. A
/// scheduler with FIRe off is therefore ignorant of real memory gains and re-asks skills the
/// learner already refreshed.
///
/// Each skill carries its own ground-truth FSRS-5 state, seeded with its own difficulty and
/// stability so the engine's generic first-review state is a deliberate misfit. Explicit
/// practice updates the truth with the rating the engine assigns to the same answer. Recall
/// succeeds with probability equal to the true retrievability at that moment.
struct TrueMemoryLearner {
    seed: u64,
    /// Ground-truth FSRS state per skill, stored on a DAG so `implicit_credit` can walk it.
    truth: SkillDag,
    cfg: SchedulerConfig,
    /// Ask counter per (day, skill), so common random numbers pair the two arms.
    asks: BTreeMap<(i64, SubskillId), u64>,
    /// What the engine rates a recalled queue item: Easy at confidence >= 85, else Good.
    queue_rating: FsrsRating,
    explicit_reviews: usize,
    reasks_after_refresh: usize,
    lapses: usize,
    /// Ratings the model applied during the current session, for the engine cross-check.
    session_ratings: Vec<(SubskillId, FsrsRating)>,
}

impl TrueMemoryLearner {
    fn new(seed: u64, structure: &SkillDag, confidence: u8) -> Self {
        // FIRe's own settings, fixed for the truth whatever the scheduler is configured with.
        let cfg = SchedulerConfig::default();
        let mut truth = structure.clone();
        for sub in truth.subskills.values_mut() {
            sub.fsrs = FsrsState::default();
        }
        Self {
            seed,
            truth,
            cfg,
            asks: BTreeMap::new(),
            queue_rating: if confidence >= 85 {
                FsrsRating::Easy
            } else {
                FsrsRating::Good
            },
            explicit_reviews: 0,
            reasks_after_refresh: 0,
            lapses: 0,
            session_ratings: Vec::new(),
        }
    }

    /// First study of `skill`: a Good practice that also exercises its prerequisites, after
    /// which the skill's own memory gets its idiosyncratic stability and difficulty.
    fn introduce(&mut self, skill: &SubskillId, now: DateTime<Utc>) {
        self.practice(skill, FsrsRating::Good, now);
        let h = hash_str(skill.as_str());
        let stability = self.cfg.fsrs_weights[2] * (0.7 + 0.7 * unit(self.seed, 1, h, 0));
        let difficulty = 3.5 + 4.0 * unit(self.seed, 2, h, 0);
        self.truth.subskills.get_mut(skill).unwrap().fsrs =
            with_schedule(stability, difficulty, now, &self.cfg);
    }

    fn true_retrievability(&self, id: &SubskillId, now: DateTime<Utc>) -> f64 {
        retrievability(&self.truth.subskills[id].fsrs, now)
    }

    fn mean_retrievability(&self, now: DateTime<Utc>) -> f64 {
        let rs: Vec<f64> = self
            .truth
            .subskills
            .keys()
            .map(|id| self.true_retrievability(id, now))
            .collect();
        mean(&rs)
    }

    /// Strengthens `skill` and, on a success, its ancestors by FIRe's path fractions.
    fn practice(&mut self, skill: &SubskillId, rating: FsrsRating, now: DateTime<Utc>) {
        let before = self.truth.subskills[skill].fsrs.clone();
        if matches!(rating, FsrsRating::Good | FsrsRating::Easy) {
            for (ancestor, fraction) in implicit_credit(&self.truth, skill, &self.cfg) {
                let prior = self.truth.subskills[&ancestor].fsrs.clone();
                let s_good = next_state(&prior, FsrsRating::Good, now, &self.cfg).stability;
                let stability = prior.stability + fraction * (s_good - prior.stability);
                self.truth.subskills.get_mut(&ancestor).unwrap().fsrs =
                    with_schedule(stability, prior.difficulty, now, &self.cfg);
            }
        }
        self.truth.subskills.get_mut(skill).unwrap().fsrs =
            next_state(&before, rating, now, &self.cfg);
    }
}

impl Learner for TrueMemoryLearner {
    fn answer(&mut self, ask: &Ask) -> VerdictKind {
        let day = (ask.now - t0()).num_days();
        let n = self.asks.entry((day, ask.skill.clone())).or_insert(0);
        let k = *n;
        *n += 1;

        let r = self.true_retrievability(ask.skill, ask.now);
        let recalled = unit(self.seed, 3 + day as u64, hash_str(ask.skill.as_str()), k) < r;

        self.explicit_reviews += 1;
        if !recalled {
            self.lapses += 1;
        }
        let engine_state = &ask.dag.subskills[ask.skill].fsrs;
        if !ask.prereq_check
            && engine_state
                .last_reviewed
                .is_some_and(|t| t.date_naive() == ask.now.date_naive())
        {
            self.reasks_after_refresh += 1;
        }

        // The rating the engine gives this answer: Again on a miss, Good on a prerequisite
        // check pass, and Easy (confidence >= 85) or Good for a queue answer. The test asserts
        // the engine agrees.
        let rating = match (recalled, ask.prereq_check) {
            (false, _) => FsrsRating::Again,
            (true, true) => FsrsRating::Good,
            (true, false) => self.queue_rating,
        };
        self.session_ratings.push((ask.skill.clone(), rating));
        self.practice(ask.skill, rating, ask.now);

        if recalled {
            VerdictKind::Correct
        } else {
            VerdictKind::Incorrect
        }
    }
}

/// Eight nodes in four layers, every edge weight below one. The ids sort so that dependents
/// and prerequisites interleave, because the queue breaks retrievability ties by id.
///
/// ```text
/// limits -> derivatives -> gradients -> backprop
/// limits -> derivatives -> chain-rule -> backprop
/// vectors -> matrices -> gradients -> optimization
/// ```
fn calculus_dag() -> SkillDag {
    build_dag(
        "calculus",
        3,
        &[
            ("limits", &[]),
            ("vectors", &[]),
            ("derivatives", &[("limits", 0.8)]),
            ("matrices", &[("vectors", 0.7)]),
            ("gradients", &[("derivatives", 0.8), ("matrices", 0.6)]),
            ("chain-rule", &[("derivatives", 0.7)]),
            ("backprop", &[("gradients", 0.8), ("chain-rule", 0.7)]),
            ("optimization", &[("gradients", 0.6)]),
        ],
    )
}

const WEEKS: i64 = 8;
const DAYS: i64 = WEEKS * 7;

#[derive(Debug, Clone, Default)]
struct RunStats {
    /// Every answer graded, queue items and PrereqChecks alike.
    explicit_reviews: usize,
    /// `ReviewItemScored` events: queue items only.
    queue_items: usize,
    prereq_checks: usize,
    /// Queue items asked after FIRe had already refreshed them the same day.
    reasks_after_refresh: usize,
    lapses: usize,
    /// Explicit answers over days 1..=63, study-phase reviews included.
    explicit_all_days: usize,
    /// Re-asks over days 1..=63, study-phase reviews included.
    reasks_all_days: usize,
    implicit_updates: usize,
    /// Mean true retrievability of all skills at the start of each day, before reviewing.
    mean_true_r_pre: f64,
    /// The same, sampled after each day's session.
    mean_true_r_post: f64,
    /// Mean true retrievability of all skills after the last session, day 63.
    final_true_r: f64,
    sessions: usize,
    /// Review logs that were replayed (also through JSON) and matched the reduced state.
    logs_replayed: usize,
}

/// How the initial study phase is laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Study {
    /// One new skill per day on days 0..=7, prerequisites first, as a person would learn a DAG.
    Staggered,
    /// All eight skills in one sitting on day 0. Every skill then comes due on the same day.
    Synchronized,
}

/// Skills in prerequisite-first order, one layer after another.
const STUDY_ORDER: [&str; 8] = [
    "limits",
    "vectors",
    "derivatives",
    "matrices",
    "gradients",
    "chain-rule",
    "backprop",
    "optimization",
];

#[derive(Debug, Clone, Copy)]
struct Scenario {
    study: Study,
    /// Confidence on every answer. 85 or more rates a recalled queue item Easy, below that Good.
    confidence: u8,
}

/// First day of the measured window. Study ends on day 7, so the 8 weeks are days 8..=63.
const WINDOW_START: i64 = 8;
const LAST_DAY: i64 = WINDOW_START + DAYS - 1;

/// One 8-week run.
///
/// Study phase (documented shortcut): instead of running deep-study blocks, each skill is
/// introduced with one explicit Good review through the engine's own `schedule_outcome`, applied
/// to the vault like a persisted mutation. FIRe fans out to already-studied prerequisites when it
/// is on. The learner's truth is introduced at the same moment with its own difficulty and
/// stability. Every skill has stability > 0 before day 8.
///
/// Daily review sessions run from day 1, before that day's study, so the queue never contains a
/// skill that was introduced the same morning. Only days 8..=63 are measured.
fn simulate_fire(seed: u64, fire_on: bool, scenario: Scenario) -> RunStats {
    let Scenario { study, confidence } = scenario;
    let mut cfg = SchedulerConfig::default();
    if !fire_on {
        // The cutoff is strict and every weight is below one, so no path ever clears it.
        cfg.fire_min_credit = 1.01;
    }
    let mut dag = calculus_dag();
    let mut learner = TrueMemoryLearner::new(seed, &dag, confidence);

    let introduce = |dag: &mut SkillDag, learner: &mut TrueMemoryLearner, name: &str, now| {
        let id = sid(name);
        for u in schedule_outcome(dag, &id, FsrsRating::Good, now, &cfg) {
            dag.subskills.get_mut(&u.subskill_id).unwrap().fsrs = u.after;
        }
        learner.introduce(&id, now);
    };

    let mut stats = RunStats::default();
    let mut baseline = (0, 0, 0);
    let mut pre = Vec::new();
    let mut post = Vec::new();
    let evening = Duration::hours(8);
    if study == Study::Synchronized {
        for name in STUDY_ORDER {
            introduce(&mut dag, &mut learner, name, day_start(0) + evening);
        }
    }
    for day in 0..=LAST_DAY {
        let mut now = day_start(day);
        if day == WINDOW_START {
            baseline = (
                learner.explicit_reviews,
                learner.reasks_after_refresh,
                learner.lapses,
            );
        }
        if day >= WINDOW_START {
            pre.push(learner.mean_retrievability(now));
        }

        if day >= 1 {
            let log = run_review_session(
                &mut dag,
                &mut now,
                &cfg,
                &format!("review-{day}"),
                confidence,
                &mut learner,
            );
            assert_replays(&log);
            stats.logs_replayed += 1;
            check_engine_agrees_with_truth_ratings(&log, &mut learner);
            assert!(log.queue_len() <= 20);

            if day >= WINDOW_START {
                let scored = log
                    .domain_events()
                    .filter(|e| matches!(e, DomainEvent::ReviewItemScored { .. }))
                    .count();
                stats.sessions += 1;
                stats.queue_items += scored;
                stats.prereq_checks += log.graded_turns() - scored;
                stats.implicit_updates += fsrs_events(&log)
                    .iter()
                    .filter(|(_, c)| matches!(c, ReviewCredit::Implicit { .. }))
                    .count();
                post.push(learner.mean_retrievability(now));
            }
        }

        if study == Study::Staggered
            && let Some(name) = STUDY_ORDER.get(day as usize)
        {
            introduce(&mut dag, &mut learner, name, day_start(day) + evening);
        }
    }
    stats.explicit_reviews = learner.explicit_reviews - baseline.0;
    stats.reasks_after_refresh = learner.reasks_after_refresh - baseline.1;
    stats.lapses = learner.lapses - baseline.2;
    stats.explicit_all_days = learner.explicit_reviews;
    stats.reasks_all_days = learner.reasks_after_refresh;
    stats.mean_true_r_pre = mean(&pre);
    stats.mean_true_r_post = mean(&post);
    stats.final_true_r = *post.last().expect("the window has days");
    stats
}

/// The learner model assumes it knows the rating the engine gives each answer. Every explicit
/// rating the engine recorded must be one the model applied to its own truth.
fn check_engine_agrees_with_truth_ratings(log: &SessionLog, learner: &mut TrueMemoryLearner) {
    for (skill, credit) in fsrs_events(log) {
        if let ReviewCredit::Explicit { rating } = credit {
            assert!(
                learner
                    .session_ratings
                    .iter()
                    .any(|(s, r)| *s == skill && *r == rating),
                "engine rated {skill} {rating:?}, which the learner model never applied"
            );
        }
    }
    learner.session_ratings.clear();
}

const SEEDS: [u64; 8] = [11, 22, 33, 44, 55, 66, 77, 88];

struct Comparison {
    reduction: f64,
    retention_delta: f64,
}

/// Runs every seed with FIRe on and off, prints the table and the averages.
fn compare_fire(scenario: Scenario) -> Comparison {
    let mut on_runs = Vec::new();
    let mut off_runs = Vec::new();
    println!();
    println!(
        "FIRe comparison, {scenario:?}: {WEEKS} weeks, daily full review, 8-skill layered DAG"
    );
    println!(
        "seed | explicit on/off | queue on/off | prereq-chk on/off | re-asks on/off | lapses on/off | \
         pre-R on/off | post-R on/off | implicit(on) | all-days on/off"
    );
    for seed in SEEDS {
        let on = simulate_fire(seed, true, scenario);
        let off = simulate_fire(seed, false, scenario);
        println!(
            "{seed:>4} | {:>4} / {:>4}     | {:>4} / {:>4}  | {:>3} / {:>3}         | {:>3} / {:>3}      | {:>3} / {:>3}     | {:.4} / {:.4} | {:.4} / {:.4} | {} | {} / {}",
            on.explicit_reviews,
            off.explicit_reviews,
            on.queue_items,
            off.queue_items,
            on.prereq_checks,
            off.prereq_checks,
            on.reasks_after_refresh,
            off.reasks_after_refresh,
            on.lapses,
            off.lapses,
            on.mean_true_r_pre,
            off.mean_true_r_pre,
            on.mean_true_r_post,
            off.mean_true_r_post,
            on.implicit_updates,
            on.explicit_all_days,
            off.explicit_all_days,
        );
        assert_eq!(
            off.implicit_updates, 0,
            "FIRe off must never credit implicitly"
        );
        assert!(on.implicit_updates > 0, "FIRe on must credit implicitly");
        on_runs.push(on);
        off_runs.push(off);
    }

    let avg =
        |runs: &[RunStats], f: fn(&RunStats) -> f64| mean(&runs.iter().map(f).collect::<Vec<_>>());
    let reviews_on = avg(&on_runs, |r| r.explicit_reviews as f64);
    let reviews_off = avg(&off_runs, |r| r.explicit_reviews as f64);
    let r_on = avg(&on_runs, |r| r.mean_true_r_pre);
    let r_off = avg(&off_runs, |r| r.mean_true_r_pre);
    let post_on = avg(&on_runs, |r| r.mean_true_r_post);
    let post_off = avg(&off_runs, |r| r.mean_true_r_post);
    let reduction = 1.0 - reviews_on / reviews_off;
    let all_on = avg(&on_runs, |r| r.explicit_all_days as f64);
    let all_off = avg(&off_runs, |r| r.explicit_all_days as f64);
    println!(
        "avg explicit reviews over all days (study phase included): on {all_on:.2}, off {all_off:.2}, reduction {:.1}%",
        (1.0 - all_on / all_off) * 100.0
    );
    println!(
        "avg explicit reviews: on {reviews_on:.2}, off {reviews_off:.2}, reduction {:.1}%",
        reduction * 100.0
    );
    println!(
        "avg re-asks over all days: on {:.2}, off {:.2}",
        avg(&on_runs, |r| r.reasks_all_days as f64),
        avg(&off_runs, |r| r.reasks_all_days as f64)
    );
    println!(
        "avg re-asks after refresh (window): on {:.2}, off {:.2}",
        avg(&on_runs, |r| r.reasks_after_refresh as f64),
        avg(&off_runs, |r| r.reasks_after_refresh as f64)
    );
    println!(
        "avg mean true retention (pre-session): on {r_on:.4}, off {r_off:.4}, delta {:+.2} pp",
        (r_on - r_off) * 100.0
    );
    println!(
        "avg final-day true retention: on {:.4}, off {:.4}",
        avg(&on_runs, |r| r.final_true_r),
        avg(&off_runs, |r| r.final_true_r)
    );
    println!(
        "avg mean true retention (post-session): on {post_on:.4}, off {post_off:.4}, delta {:+.2} pp",
        (post_on - post_off) * 100.0
    );
    Comparison {
        reduction,
        retention_delta: r_on - r_off,
    }
}

#[test]
fn fire_cuts_explicit_reviews_by_a_fifth_at_the_same_retention() {
    let c = compare_fire(Scenario {
        study: Study::Staggered,
        confidence: CONFIDENCE,
    });
    assert!(
        c.reduction >= 0.20,
        "FIRe must need at least 20% fewer explicit reviews, got {:.1}%",
        c.reduction * 100.0
    );
    assert!(
        c.retention_delta >= -0.02,
        "FIRe's mean true retention must be within 2 pp of FIRe off, got {:+.2} pp",
        c.retention_delta * 100.0
    );
}

/// Diagnostic for the confound behind the headline number: when every skill is studied in one
/// sitting they all come due together, and the queue snapshot re-asks skills that FIRe refreshed
/// earlier in the same session. Prints only.
#[test]
fn fire_diagnostic_synchronized_study() {
    let c = compare_fire(Scenario {
        study: Study::Synchronized,
        confidence: CONFIDENCE,
    });
    println!(
        "synchronized study: reduction {:.1}%, retention delta {:+.2} pp",
        c.reduction * 100.0,
        c.retention_delta * 100.0
    );
}

/// Diagnostic: the headline schedule with answers at confidence 70, so a recalled item is rated
/// Good rather than Easy. Stability then grows slower and the 8 weeks hold more reviews. Prints
/// only.
#[test]
fn fire_diagnostic_good_ratings() {
    let c = compare_fire(Scenario {
        study: Study::Staggered,
        confidence: 70,
    });
    println!(
        "good ratings: reduction {:.1}%, retention delta {:+.2} pp",
        c.reduction * 100.0,
        c.retention_delta * 100.0
    );
}

