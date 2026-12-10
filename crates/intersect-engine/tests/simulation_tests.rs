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
        source_anchors: Vec::new(),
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
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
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
    /// Reduction in explicit reviews over every simulated day, study phase included.
    all_days_reduction: f64,
    /// Average re-asks of an item FIRe already refreshed that day, FIRe-on arm, all days.
    reasks_on: f64,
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
        all_days_reduction: 1.0 - all_on / all_off,
        reasks_on: avg(&on_runs, |r| r.reasks_all_days as f64),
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
        "synchronized study: reduction {:.1}%, all-days reduction {:.1}%, retention delta {:+.2} pp",
        c.reduction * 100.0,
        c.all_days_reduction * 100.0,
        c.retention_delta * 100.0
    );
    // Regression for the queue-snapshot bug: before `ReviewItemSkipped`, the FIRe-on arm re-asked
    // ~6 refreshed items per run and every answer was discarded by the one-review-per-day rule.
    assert_eq!(
        c.reasks_on, 0.0,
        "review re-asked items FIRe already refreshed"
    );
    // When everything comes due together, FIRe's saving lands in the first week, before the
    // 8-week window opens, so the bar applies to total load. Retention must not pay for it.
    assert!(
        c.all_days_reduction >= 0.20,
        "FIRe all-days reduction {:.1}% is below 20%",
        c.all_days_reduction * 100.0
    );
    assert!(c.retention_delta >= -0.02);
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

// ---------------------------------------------------------------------------------------------
// 2a. Attribution over weeks, in review mode
// ---------------------------------------------------------------------------------------------

/// A learner driven by a closure, for scripted scenarios.
struct Scripted<F: FnMut(&Ask) -> VerdictKind>(F);

impl<F: FnMut(&Ask) -> VerdictKind> Learner for Scripted<F> {
    fn answer(&mut self, ask: &Ask) -> VerdictKind {
        (self.0)(ask)
    }
}

fn seeded_fsrs(stability: f64, difficulty: f64, reviewed: DateTime<Utc>) -> FsrsState {
    with_schedule(stability, difficulty, reviewed, &SchedulerConfig::default())
}

/// The index of the first event in `log` matching `pred`.
fn position(log: &SessionLog, pred: impl Fn(&DomainEvent) -> bool) -> Option<usize> {
    log.domain_events().position(pred)
}

/// `percent-change` is reviewed every few days and stays fresh. Its prerequisite `decimals` is
/// left alone, with FIRe off so nothing refreshes it, until it has decayed. When the dependent
/// finally fails, the engine nominates the decayed prerequisite (not the fresh `ratios`), the
/// PrereqCheck fails, and `decimals` is demoted. `percent-change` itself is never demoted.
#[test]
fn review_failure_over_weeks_attributes_to_the_decayed_prereq_and_never_demotes_the_reviewed_skill()
{
    let mut dag = build_dag(
        "fractions",
        3,
        &[
            ("decimals", &[]),
            ("ratios", &[]),
            ("percent-change", &[("decimals", 0.7), ("ratios", 0.7)]),
        ],
    );
    // decimals comes due on day 21 with R just under 0.9. ratios is far from due. percent-change
    // was last reviewed on day 0 and is on a short Hard-rated cycle, due again on days 2, 6, 12, 21.
    let seed_state = |dag: &mut SkillDag, name: &str, s: f64| {
        dag.subskills.get_mut(&sid(name)).unwrap().fsrs = seeded_fsrs(s, 5.0, t0());
    };
    seed_state(&mut dag, "decimals", 20.6);
    seed_state(&mut dag, "ratios", 60.0);
    seed_state(&mut dag, "percent-change", 2.0);
    let cfg = SchedulerConfig {
        fire_min_credit: 1.01,
        ..SchedulerConfig::default()
    };
    let top = sid("percent-change");
    let decimals = sid("decimals");

    // percent-change answers Partial (Hard) while its prerequisite is intact and fails once the
    // engine's own estimate of decimals has fallen under the retention goal. A PrereqCheck on
    // decimals fails too, since the memory has really decayed.
    let mut learner = Scripted(|ask: &Ask| {
        if ask.prereq_check {
            return VerdictKind::Incorrect;
        }
        if *ask.skill != top {
            return VerdictKind::Correct;
        }
        let r = retrievability(&ask.dag.subskills[&decimals].fsrs, ask.now);
        if r < 0.9 {
            VerdictKind::Incorrect
        } else {
            VerdictKind::Partial
        }
    });

    let mut logs: Vec<(i64, SessionLog)> = Vec::new();
    for day in 1..=28 {
        let mut now = day_start(day);
        let log = run_review_session(
            &mut dag,
            &mut now,
            &cfg,
            &format!("review-{day}"),
            CONFIDENCE,
            &mut learner,
        );
        assert_replays(&log);
        logs.push((day, log));
    }

    let failing = |log: &SessionLog| {
        log.domain_events().any(|e| {
            matches!(e, DomainEvent::ReviewItemScored { subskill_id, passed: false } if *subskill_id == top)
        })
    };
    let (fail_day, fail_log) = logs
        .iter()
        .find(|(_, l)| failing(l))
        .expect("percent-change eventually fails once decimals has decayed");

    // Before the failure the dependent was reviewed several times and the prerequisite never.
    let explicit_before = |who: &SubskillId| {
        logs.iter()
            .filter(|(d, _)| d < fail_day)
            .flat_map(|(_, l)| fsrs_events(l))
            .filter(|(id, c)| id == who && matches!(c, ReviewCredit::Explicit { .. }))
            .count()
    };
    assert!(
        explicit_before(&top) >= 3,
        "the dependent stays fresh through repeated reviews"
    );
    assert_eq!(
        explicit_before(&decimals),
        0,
        "the prerequisite is left to decay"
    );
    assert!(
        *fail_day >= 7,
        "the failure comes weeks into the run, day {fail_day}"
    );

    // The failing session: Again on the dependent, then a PrereqCheck on the decayed prerequisite
    // (nominated by the engine, since the tutor named none), then Again and a demotion of it.
    let again_top = position(fail_log, |e| {
        matches!(e, DomainEvent::FsrsUpdated { subskill_id, credit: ReviewCredit::Explicit { rating: FsrsRating::Again }, .. } if *subskill_id == top)
    })
    .expect("the dependent is rated Again");
    let check = position(fail_log, |e| {
        matches!(e, DomainEvent::TutorTurnCommitted { next_mode: TurnMode::PrereqCheck, subskill_id: Some(s), .. } if *s == decimals)
    })
    .expect("a PrereqCheck lands on the decayed prerequisite, not on fresh ratios");
    let again_prereq = position(fail_log, |e| {
        matches!(e, DomainEvent::FsrsUpdated { subskill_id, credit: ReviewCredit::Explicit { rating: FsrsRating::Again }, .. } if *subskill_id == decimals)
    })
    .expect("the failed check rates the prerequisite Again");
    let demotion = position(fail_log, |e| {
        matches!(e, DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
            if *subskill_id == decimals
                && *before_level == MasteryLevel::new(3).unwrap()
                && *after_level == MasteryLevel::new(2).unwrap())
    })
    .expect("the failed check demotes the prerequisite by one level");
    assert!(again_top < check && check < again_prereq && again_prereq < demotion);

    // Decision 16: across every session, only the prerequisite was ever demoted.
    let demoted: Vec<SubskillId> = logs
        .iter()
        .flat_map(|(_, l)| l.domain_events())
        .filter_map(|e| match e {
            DomainEvent::MasteryUpdated { subskill_id, .. } => Some(subskill_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(demoted, vec![decimals.clone()]);
    // The prerequisite is then re-learned by an explicit review in a later session.
    assert!(
        logs.iter()
            .filter(|(d, _)| d > fail_day)
            .flat_map(|(_, l)| fsrs_events(l))
            .any(|(id, c)| id == decimals
                && matches!(c, ReviewCredit::Explicit { rating } if rating != FsrsRating::Again)),
        "the demoted prerequisite is restored by a later review"
    );
    assert_eq!(
        dag.subskills[&top].mastery_level,
        MasteryLevel::new(3).unwrap()
    );
    assert_eq!(
        dag.subskills[&decimals].mastery_level,
        MasteryLevel::new(2).unwrap()
    );
    assert_eq!(
        dag.subskills[&sid("ratios")].mastery_level,
        MasteryLevel::new(3).unwrap()
    );
}

// ---------------------------------------------------------------------------------------------
// Deep-study driver
// ---------------------------------------------------------------------------------------------

const TERMS: &str = "terms-and-clocks";
const ELECTION: &str = "leader-election";
const REPLICATION: &str = "log-replication";
const SAFETY: &str = "safety-commit-rule";

fn raft_curriculum() -> MappedCurriculum {
    let w = PrerequisiteWeight::new(0.7).unwrap();
    let node = |id: &str, title: &str, prereq: Option<&str>| ProposedSubskill {
        id: sid(id),
        title: title.into(),
        prerequisites: prereq.map(sid).into_iter().collect(),
        prerequisite_weights: prereq.map(|p| (sid(p), w)).into_iter().collect(),
        initial_notes: String::new(),
        source_anchors: Vec::new(),
        resolved_anchors: Vec::new(),
    };
    MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft Consensus".into(),
        subskills: vec![
            node(TERMS, "Terms and Logical Clocks", None),
            node(ELECTION, "Leader Election", Some(TERMS)),
            node(REPLICATION, "Log Replication", Some(ELECTION)),
            node(SAFETY, "Safety Commit Rule", Some(REPLICATION)),
        ],
        overview_markdown: "Raft consensus overview".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

fn raft_dag() -> SkillDag {
    build_dag(
        "raft-consensus",
        0,
        &[
            (TERMS, &[]),
            (ELECTION, &[(TERMS, 0.7)]),
            (REPLICATION, &[(ELECTION, 0.7)]),
            (SAFETY, &[(REPLICATION, 0.7)]),
        ],
    )
}

fn seed_skill(dag: &mut SkillDag, id: &str, level: u8, review: Option<(f64, i64)>) {
    let sub = dag.subskills.get_mut(&sid(id)).unwrap();
    sub.mastery_level = MasteryLevel::new(level).unwrap();
    if let Some((stability, days_ago)) = review {
        sub.fsrs = seeded_fsrs(stability, 5.0, t0() - Duration::days(days_ago));
    }
}

fn artifact() -> FlawSpotterArtifact {
    FlawSpotterArtifact {
        numbered_artifact: "1: fn vote(term: u64, current: &mut u64) {\n2:     *current = term;\n3:     grant();\n4: }".into(),
        language_or_domain: "rust".into(),
        prompt_question: "Which lines let a stale candidate win a vote?".into(),
        flaw_spans: vec![CodeSpan { start_line: 2, end_line: 3 }],
        answer_explanation: "The term is overwritten before comparing it to the current term.".into(),
    }
}

fn flaw_submission() -> UserSubmission {
    UserSubmission::FlawSpotter {
        selected_spans: vec![CodeSpan {
            start_line: 2,
            end_line: 2,
        }],
        explanation: "the term is accepted without comparison".into(),
        confidence_pct: ConfidencePct::new(85).unwrap(),
    }
}

/// What the learner sees when it must produce a verdict.
struct StepCtx {
    /// `SurpriseReview` when the tutor was told to quiz a past skill under the old banner.
    mode: TurnMode,
}

/// The simulated person for deep-study play.
trait DeepLearner {
    fn decide(&mut self, ctx: &StepCtx) -> (VerdictKind, u8);
    /// Whole days between a block's debrief and the next block.
    fn gap_days(&mut self) -> i64;
}

/// One surprise review as the learner's screen showed it.
#[derive(Debug, Clone)]
struct SurpriseWindow {
    banner: SubskillId,
    target: SubskillId,
    /// `(visible_focus, turn_mode)` of every view committed while the surprise was open.
    committed_views: Vec<(Option<SubskillId>, TurnMode)>,
    passed: Option<bool>,
}

/// Drives `reduce` like the runtime: keeps the log, mirrors vault mutations into the DAG,
/// moves the clock, records every surprise review, and checks after each step that replaying the
/// log reproduces the reducer's state.
struct DeepSim {
    state: SessionState,
    dag: SkillDag,
    log: Vec<EventEnvelope>,
    now: DateTime<Utc>,
    last: ReduceOutput,
    windows: Vec<SurpriseWindow>,
    open_window: Option<usize>,
    /// The verdict and confidence the learner chose for the answer awaiting its tutor turn.
    pick: Option<(VerdictKind, u8)>,
}

impl DeepSim {
    /// Runs the session through the diagnostic and stops in PlacementReview.
    fn start(scheduler: SchedulerConfig, seed_dag: impl FnOnce(&mut SkillDag)) -> Self {
        let curr = raft_curriculum();
        let empty = SkillDag::new();
        let out = reduce(
            None,
            &empty,
            EngineInput::Command(Command::StartTrack {
                session_id: SessionId::new("sim-session").unwrap(),
                topic_prompt: "Raft Consensus".into(),
                target_level: MasteryLevel::INDEPENDENT,
                reveal_threshold: 2,
                ambiguous_intent: false,
                allow_code_exercises: true,
                scheduler,
                source_ids: Vec::new(),
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            }),
            t0(),
        )
        .unwrap();
        let mut dag = raft_dag();
        seed_dag(&mut dag);
        let mut sim = DeepSim {
            state: out.state.clone(),
            dag: empty,
            log: out.events.clone(),
            now: t0(),
            last: out,
            windows: Vec::new(),
            open_window: None,
            pick: None,
        };
        sim.run(EngineInput::Runtime(RuntimeEvent::CurriculumMapped {
            curriculum: curr,
        }));
        sim.dag = dag;
        sim.tutor(tutor_turn(None, "What does a Raft term number represent?"));
        for _ in 0..sim.state.diagnostic_target_turns {
            sim.submit(30);
            sim.tutor(tutor_turn(
                Some(verdict_of(VerdictKind::Incorrect)),
                "Next diagnostic question?",
            ));
        }
        assert_eq!(sim.state.phase, TrackPhase::PlacementReview);
        sim
    }

    fn run(&mut self, input: EngineInput) -> ReduceOutput {
        self.now += Duration::minutes(1);
        let out = reduce(Some(&self.state), &self.dag, input, self.now)
            .expect("reduce must accept the input");
        self.log.extend(out.events.clone());
        self.state = out.state.clone();
        apply_mutations(&mut self.dag, &out.effects);
        self.record_surprises(&out);
        self.last = out.clone();

        let replayed = SessionState::replay(&self.log).expect("log must replay");
        assert_eq!(replayed, self.state, "replay must equal the reducer state");
        out
    }

    /// Tracks each surprise review from `SurpriseReviewStarted` to `SurpriseReviewResolved` and
    /// checks the live header at every step in between.
    fn record_surprises(&mut self, out: &ReduceOutput) {
        for env in &out.events {
            match &env.event {
                DomainEvent::SurpriseReviewStarted { target, .. } => {
                    self.windows.push(SurpriseWindow {
                        banner: self
                            .state
                            .active_subskill
                            .clone()
                            .expect("a surprise starts under a banner"),
                        target: target.clone(),
                        committed_views: Vec::new(),
                        passed: None,
                    });
                    self.open_window = Some(self.windows.len() - 1);
                }
                DomainEvent::TutorTurnCommitted { view, .. } => {
                    if let Some(i) = self.open_window {
                        self.windows[i]
                            .committed_views
                            .push((view.header.visible_focus.clone(), view.header.turn_mode));
                    }
                }
                DomainEvent::SurpriseReviewResolved { passed, .. } => {
                    if let Some(i) = self.open_window.take() {
                        self.windows[i].passed = Some(*passed);
                    }
                }
                _ => {}
            }
        }
        if let (Some(_), Some(i)) = (&self.state.surprise, self.open_window) {
            let header = &self.state.active_view.header;
            assert_eq!(
                header.visible_focus.as_ref(),
                Some(&self.windows[i].banner),
                "the banner never moves during a surprise"
            );
            assert_ne!(header.turn_mode, TurnMode::SurpriseReview);
        }
    }

    fn later(&mut self, days: i64) {
        self.now += Duration::days(days);
    }

    fn submit(&mut self, confidence: u8) -> ReduceOutput {
        self.run(EngineInput::Command(Command::SubmitAnswer {
            submission: submission(confidence),
        }))
    }

    fn tutor(&mut self, output: TutorTurnOutput) -> ReduceOutput {
        self.run(EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(output),
        }))
    }

    fn opener(&mut self) -> ReduceOutput {
        self.tutor(tutor_turn(None, "Here is your next question?"))
    }

    fn confirm(&mut self) -> ReduceOutput {
        self.run(EngineInput::Command(Command::ConfirmPlacement {
            override_focus: None,
        }))
    }

    /// A learner answer then the tutor's verdict. Returns the verdict turn's output.
    fn answer(&mut self, kind: VerdictKind, confidence: u8) -> ReduceOutput {
        self.answer_with(verdict_of(kind), confidence)
    }

    fn answer_with(&mut self, v: AssessmentVerdict, confidence: u8) -> ReduceOutput {
        self.submit(confidence);
        self.tutor(tutor_turn(Some(v), "And the follow-up question?"))
    }

    fn tutor_asked(&self) -> Option<(TurnMode, SessionStage, Option<SubskillId>)> {
        self.last.effects.iter().find_map(|e| match e {
            Effect::InvokeTutorAgent {
                turn_mode,
                stage,
                subskill_id,
                ..
            } => Some((*turn_mode, *stage, subskill_id.clone())),
            _ => None,
        })
    }

    /// Plays whatever the engine expects next. Returns false once the pacer hands off to the
    /// final exam, which is out of scope here.
    fn play_step(&mut self, learner: &mut dyn DeepLearner) -> bool {
        match self.state.phase {
            TrackPhase::PlacementReview => {
                self.confirm();
                return true;
            }
            TrackPhase::DeepStudySession => {}
            _ => return false,
        }
        if self
            .last
            .effects
            .iter()
            .any(|e| matches!(e, Effect::GenerateFinalExam { .. }))
        {
            return false;
        }
        if self.state.stage == SessionStage::Debrief {
            self.later(learner.gap_days());
            self.run(EngineInput::Command(Command::StartNextBlock));
            return true;
        }
        if self
            .last
            .effects
            .iter()
            .any(|e| matches!(e, Effect::AuthorArtifact { .. }))
        {
            self.run(EngineInput::Runtime(RuntimeEvent::ArtifactAuthored {
                artifact: artifact(),
            }));
            return true;
        }
        if self.last.effects.iter().any(|e| {
            matches!(
                e,
                Effect::AuthorSandboxExercise { .. } | Effect::AuthorExcerptInterrogation { .. }
            )
        }) {
            // This simulation only materializes FlawSpotter cards; ask the tutor so the
            // committed "Preparing an exercise..." transition is cleanly replaced.
            self.opener();
            return true;
        }
        let asked = self.tutor_asked();
        if asked.is_some() && self.state.pending_submission.is_some() {
            // A FlawSpotter submission has no pick: the tutor grades its explanation.
            let kind = self.pick.take().map_or(VerdictKind::Correct, |(k, _)| k);
            self.tutor(tutor_turn(Some(verdict_of(kind)), "A follow-up question?"));
        } else if asked.is_some() {
            self.opener();
        } else if self.state.pending_flaw_key.is_some() {
            self.run(EngineInput::Command(Command::SubmitAnswer {
                submission: flaw_submission(),
            }));
        } else {
            // The learner decides the verdict and confidence together when it answers.
            let ctx = intersect_engine::tutor_context(&self.state);
            let pick = learner.decide(&StepCtx {
                mode: ctx.turn_mode,
            });
            self.pick = Some(pick);
            self.submit(pick.1);
        }
        true
    }

    /// Replay from the events as emitted and after a JSON round trip.
    fn assert_replays(&self) {
        let replayed = SessionState::replay(&self.log).expect("log must replay");
        assert_eq!(replayed, self.state);
        let json = serde_json::to_string(&self.log).unwrap();
        let decoded: Vec<EventEnvelope> = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, self.log, "events survive a JSON round trip");
        let replayed = SessionState::replay(&decoded).expect("decoded log must replay");
        assert_eq!(
            replayed, self.state,
            "replay after a JSON round trip must equal the reducer state"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// 3. Stealth over weeks
// ---------------------------------------------------------------------------------------------

/// Answers drawn from a seeded stream. The first surprise review passes and the second fails,
/// so a run always covers both outcomes. Every later surprise passes 60% of the time.
struct SeededLearner {
    rng: SplitMix64,
    surprises_answered: usize,
}

impl SeededLearner {
    fn new(seed: u64) -> Self {
        Self {
            rng: SplitMix64(seed),
            surprises_answered: 0,
        }
    }
}

impl DeepLearner for SeededLearner {
    fn decide(&mut self, ctx: &StepCtx) -> (VerdictKind, u8) {
        let confidence = 60 + (self.rng.next_unit() * 40.0) as u8;
        let roll = self.rng.next_unit();
        let kind = if ctx.mode == TurnMode::SurpriseReview {
            self.surprises_answered += 1;
            let pass = match self.surprises_answered {
                1 => true,
                2 => false,
                _ => roll < 0.6,
            };
            if pass {
                VerdictKind::Correct
            } else {
                VerdictKind::Incorrect
            }
        } else if roll < 0.7 {
            VerdictKind::Correct
        } else if roll < 0.85 {
            VerdictKind::Partial
        } else {
            VerdictKind::Incorrect
        };
        (kind, confidence)
    }

    fn gap_days(&mut self) -> i64 {
        2 + (self.rng.next_unit() * 5.0) as i64
    }
}

/// A block-heavy schedule: surprises come every one to three turns.
fn stealth_scheduler() -> SchedulerConfig {
    SchedulerConfig {
        frontier_turn_budget: 6,
        surprise_interval_min: 1,
        surprise_interval_max: 3,
        ..SchedulerConfig::default()
    }
}

/// Terms and election are known and a few days old, so they are surprise candidates while
/// replication and safety are the frontier.
fn stealth_vault(dag: &mut SkillDag) {
    seed_skill(dag, TERMS, 4, Some((2.0, 10)));
    seed_skill(dag, ELECTION, 3, Some((1.0, 6)));
    seed_skill(dag, REPLICATION, 2, None);
}

/// Plays blocks until `blocks` have started or the pacer hands off to the final exam.
fn play_blocks(sim: &mut DeepSim, learner: &mut SeededLearner, blocks: u32) {
    for _ in 0..4_000 {
        if sim.state.pacer.block >= blocks && sim.state.stage == SessionStage::Debrief {
            return;
        }
        if !sim.play_step(learner) {
            return;
        }
    }
    panic!("the simulation did not settle");
}

#[test]
fn surprise_reviews_across_weeks_never_leak_into_the_banner() {
    let mut passed = 0;
    let mut failed = 0;
    let mut windows_seen = 0;
    let mut blocks_played = 0;
    let mut span_days = 0;
    for seed in 1..=4u64 {
        let mut sim = DeepSim::start(stealth_scheduler(), stealth_vault);
        let mut learner = SeededLearner::new(seed);
        play_blocks(&mut sim, &mut learner, 8);
        sim.assert_replays();

        blocks_played += sim.state.pacer.block;
        span_days += (sim.now - t0()).num_days();
        println!(
            "  seed {seed}: {} blocks, {} days, {} surprises",
            sim.state.pacer.block,
            (sim.now - t0()).num_days(),
            sim.windows.len()
        );

        // Every view committed anywhere in the log hides the surprise mode.
        for env in &sim.log {
            if let DomainEvent::TutorTurnCommitted { view, .. } = &env.event {
                assert_ne!(view.header.turn_mode, TurnMode::SurpriseReview);
            }
        }
        for w in &sim.windows {
            windows_seen += 1;
            assert_ne!(
                w.banner, w.target,
                "a surprise never quizzes the banner skill"
            );
            let resolved = w
                .passed
                .expect("every surprise resolves before the log ends or is open at its end");
            // Views committed while a surprise is open keep the banner. A failure ends the
            // stealth on purpose: its last view moves the banner onto the target as a repair.
            let (stealthy, ending) = if resolved {
                (&w.committed_views[..], None)
            } else {
                match w.committed_views.split_last() {
                    Some((last, rest)) => (rest, Some(last)),
                    None => (&w.committed_views[..], None),
                }
            };
            for (focus, mode) in stealthy {
                assert_eq!(focus.as_ref(), Some(&w.banner));
                assert_ne!(*mode, TurnMode::SurpriseReview);
            }
            if let Some((focus, mode)) = ending {
                assert_ne!(*mode, TurnMode::SurpriseReview);
                assert!(
                    focus.as_ref() == Some(&w.banner) || focus.as_ref() == Some(&w.target),
                    "a failed surprise either stays put (full repair stack) or moves to its target"
                );
            }
            if resolved {
                passed += 1;
            } else {
                failed += 1;
            }
        }
    }
    println!(
        "stealth: {blocks_played} blocks over {span_days} simulated days, {windows_seen} surprises ({passed} passed, {failed} failed)"
    );
    assert!(passed >= 1, "at least one surprise review passed");
    assert!(failed >= 1, "at least one surprise review failed");
}

// ---------------------------------------------------------------------------------------------
// 2b. Attribution over weeks, in a deep-study block
// ---------------------------------------------------------------------------------------------

fn has_event(events: &[EventEnvelope], pred: impl Fn(&DomainEvent) -> bool) -> bool {
    events.iter().any(|e| pred(&e.event))
}

fn explicit_ratings(events: &[EventEnvelope]) -> Vec<(SubskillId, FsrsRating)> {
    events
        .iter()
        .filter_map(|e| match &e.event {
            DomainEvent::FsrsUpdated {
                subskill_id,
                credit: ReviewCredit::Explicit { rating },
                ..
            } => Some((subskill_id.clone(), *rating)),
            _ => None,
        })
        .collect()
}

/// Block 1 goes well and refreshes `terms-and-clocks`. Five weeks later, with FIRe off so
/// nothing kept the root alive, block 2's synthesis item fails. The engine routes through a
/// PrereqCheck on the decayed root, demotes it when the check fails, holds focus on the repair
/// until the root regains its level, and then returns to the origin item.
#[test]
fn synthesis_failure_weeks_later_repairs_the_decayed_prereq_and_returns_to_the_origin() {
    let mut sim = DeepSim::start(
        SchedulerConfig {
            cold_recall_max: 0,
            frontier_turn_budget: 1,
            fire_min_credit: 1.01,
            surprise_interval_min: 50,
            surprise_interval_max: 50,
            ..SchedulerConfig::default()
        },
        |dag| {
            seed_skill(dag, TERMS, 4, Some((2.0, 10)));
            seed_skill(dag, ELECTION, 2, None);
        },
    );
    sim.confirm();

    // Block 1, day 0: a clean climb and synthesis. The synthesis item credits the decayed root.
    sim.opener();
    sim.answer(VerdictKind::Correct, 85);
    assert_eq!(sim.state.stage, SessionStage::CompressedSynthesis);
    sim.opener();
    let out = sim.answer(VerdictKind::Correct, 85);
    assert_eq!(sim.state.stage, SessionStage::Debrief);
    assert!(
        explicit_ratings(&out.events)
            .iter()
            .any(|(id, r)| *id == sid(TERMS) && *r == FsrsRating::Good),
        "block 1's synthesis refreshes the root"
    );
    let refreshed = sim.dag.subskills[&sid(TERMS)].fsrs.clone();
    assert!(refreshed.stability > 2.0);

    // Five weeks pass. Block 2 starts on the next frontier skill with the root long past due.
    sim.later(35);
    let now = sim.now;
    assert!(
        retrievability(&refreshed, now) < 0.9,
        "the root has decayed"
    );
    sim.run(EngineInput::Command(Command::StartNextBlock));
    assert_eq!(sim.state.pacer.block, 2);
    assert_eq!(sim.state.stage, SessionStage::FrontierClimb);
    let origin = sim.state.active_subskill.clone().expect("a frontier focus");
    assert_eq!(origin, sid(ELECTION), "election is still the frontier");
    sim.opener();
    let out = sim.answer(VerdictKind::Correct, 85);
    assert!(
        has_event(&out.events, |e| matches!(
            e,
            DomainEvent::StageAdvanced { next_stage: SessionStage::CompressedSynthesis, synthesis_items, .. }
                if synthesis_items.first().is_some_and(|g| g.contains(&sid(TERMS)))
        )),
        "synthesis folds in the decayed root"
    );
    sim.opener();

    // The synthesis answer fails and blames the root. The next day, so the Again is recorded.
    sim.later(1);
    let mut miss = verdict_of(VerdictKind::Incorrect);
    miss.suspected_weak_prereq = Some(sid(TERMS));
    let out = sim.answer_with(miss, 85);
    assert_eq!(
        explicit_ratings(&out.events),
        vec![(origin.clone(), FsrsRating::Again)]
    );
    assert_eq!(sim.state.turn_mode, TurnMode::PrereqCheck);
    assert_eq!(sim.state.active_subskill, Some(sid(TERMS)));
    sim.opener();

    // The check fails: demote the root, rate it Again, push a repair frame, never nest deeper.
    let out = sim.answer(VerdictKind::Incorrect, 85);
    assert!(has_event(&out.events, |e| matches!(
        e,
        DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
            if *subskill_id == sid(TERMS)
                && *before_level == MasteryLevel::INDEPENDENT
                && *after_level == MasteryLevel::DEVELOPING
    )));
    assert_eq!(
        explicit_ratings(&out.events),
        vec![(sid(TERMS), FsrsRating::Again)]
    );
    assert!(has_event(&out.events, |e| matches!(
        e,
        DomainEvent::RepairPushed { origin: o, repair, restore_level }
            if *o == origin && *repair == sid(TERMS) && *restore_level == MasteryLevel::INDEPENDENT
    )));
    assert_eq!(sim.state.repair_stack.len(), 1);
    assert_eq!(sim.state.active_subskill, Some(sid(TERMS)));

    // Focus stays on the root until it regains the level it had. Then the frame pops.
    let mut popped = None;
    for _ in 0..4 {
        let out = sim.answer(VerdictKind::Correct, 85);
        if has_event(&out.events, |e| {
            matches!(e, DomainEvent::RepairPopped { .. })
        }) {
            popped = Some(out);
            break;
        }
        assert_eq!(sim.state.active_subskill, Some(sid(TERMS)));
    }
    let out = popped.expect("the repair pops once the root is restored");
    assert!(has_event(&out.events, |e| matches!(
        e,
        DomainEvent::RepairPopped { origin: o } if *o == origin
    )));
    assert!(sim.state.repair_stack.is_empty());
    assert_eq!(
        sim.dag.subskills[&sid(TERMS)].mastery_level,
        MasteryLevel::INDEPENDENT,
        "the root is restored"
    );

    // Back on the origin's synthesis item, which is asked again and closes the block.
    assert_eq!(sim.state.active_subskill, Some(origin.clone()));
    assert_eq!(sim.state.stage, SessionStage::CompressedSynthesis);
    sim.opener();
    sim.answer(VerdictKind::Correct, 85);
    assert_eq!(sim.state.stage, SessionStage::Debrief);
    sim.assert_replays();
}

// ---------------------------------------------------------------------------------------------
// 4. Replay
// ---------------------------------------------------------------------------------------------

fn event_name(env: &EventEnvelope) -> String {
    let text = format!("{:?}", env.event);
    text.split([' ', '{']).next().unwrap_or_default().to_owned()
}

/// Every simulated session log replays to the state the reducer ended in, both from the events
/// as emitted and after a `serde_json` round trip. `DeepSim::run` additionally compares replay
/// with the live state after every single step.
#[test]
fn every_simulated_log_replays_to_the_final_state_even_through_json() {
    use std::collections::BTreeSet;

    // Deep-study logs under four schedules: stealth-heavy, FIRe off, a long climb that lets
    // FlawSpotters fire, and the default config.
    let schedules: [fn() -> SchedulerConfig; 4] = [
        stealth_scheduler,
        || SchedulerConfig {
            fire_min_credit: 1.01,
            ..stealth_scheduler()
        },
        || SchedulerConfig {
            frontier_turn_budget: 10,
            surprise_interval_min: 40,
            surprise_interval_max: 40,
            ..SchedulerConfig::default()
        },
        SchedulerConfig::default,
    ];
    let mut kinds: BTreeSet<String> = BTreeSet::new();
    let mut deep_logs = 0;
    for (i, schedule) in schedules.iter().enumerate() {
        for seed in 1..=3u64 {
            let mut sim = DeepSim::start(schedule(), stealth_vault);
            let mut learner = SeededLearner::new(seed * 7 + i as u64);
            play_blocks(&mut sim, &mut learner, 6);
            sim.assert_replays();
            kinds.extend(sim.log.iter().map(event_name));
            deep_logs += 1;
        }
    }
    for required in [
        "StudyBlockStarted",
        "StageAdvanced",
        "BlockDebriefed",
        "FsrsUpdated",
        "MasteryUpdated",
        "SurpriseReviewStarted",
        "SurpriseReviewResolved",
        "RepairPushed",
        "RepairPopped",
        "FlawSpotterPresented",
    ] {
        assert!(
            kinds.contains(required),
            "no simulated log contained {required}"
        );
    }

    // Review logs: every daily session of two FIRe-on and two FIRe-off learners.
    let scenario = Scenario {
        study: Study::Staggered,
        confidence: CONFIDENCE,
    };
    let mut review_logs = 0;
    for (seed, fire_on) in [(11, true), (11, false), (66, true), (66, false)] {
        review_logs += simulate_fire(seed, fire_on, scenario).logs_replayed;
    }
    println!("replayed {deep_logs} deep-study logs and {review_logs} review session logs");
    assert!(review_logs >= 4 * 50);
    assert_eq!(deep_logs, 12);
}
