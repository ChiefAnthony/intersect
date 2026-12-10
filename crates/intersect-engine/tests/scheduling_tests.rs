use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use intersect_domain::{
    ConfidencePct, FSRS5_DEFAULT_WEIGHTS, FsrsRating, FsrsState, MasteryLevel, PrerequisiteWeight,
    ReviewCredit, SchedulerConfig, SkillDag, Subskill, SubskillId, VerdictKind,
};
use intersect_engine::{
    fsrs::{DECAY, FACTOR},
    implicit_credit, interval_days, next_state, nominate_weak_prereq, rating_for, retrievability,
    schedule_outcome,
};

const EPS: f64 = 1e-9;

fn id(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

fn cfg() -> SchedulerConfig {
    SchedulerConfig::default()
}

fn seen(stability: f64, last: DateTime<Utc>) -> FsrsState {
    FsrsState {
        stability,
        difficulty: 5.0,
        last_reviewed: Some(last),
        due: Some(last + Duration::days(stability as i64)),
    }
}

fn close(a: f64, b: f64) {
    assert!((a - b).abs() < EPS, "{a} != {b}");
}

/// `edges`: (node, prereq, weight). `None` weight means no weight entry.
/// `states`: nodes with a given FSRS state; all other nodes are unseen.
fn dag(
    nodes: &[&str],
    edges: &[(&str, &str, Option<f32>)],
    states: &[(&str, FsrsState)],
) -> SkillDag {
    let mut d = SkillDag::new();
    for n in nodes {
        d.subskills.insert(
            id(n),
            Subskill {
                id: id(n),
                title: (*n).into(),
                topics: vec![],
                mastery_level: MasteryLevel::default(),
                target_level: MasteryLevel::default(),
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                fsrs: FsrsState::default(),
                evidence_at_current_level: vec![],
                last_applied_events: BTreeMap::new(),
                notes_markdown: String::new(),
                source_anchors: Vec::new(),
            },
        );
    }
    for (node, prereq, w) in edges {
        let s = d.subskills.get_mut(&id(node)).unwrap();
        s.prerequisites.push(id(prereq));
        if let Some(w) = w {
            s.prerequisite_weights
                .insert(id(prereq), PrerequisiteWeight::new(*w).unwrap());
        }
    }
    for (n, st) in states {
        d.subskills.get_mut(&id(n)).unwrap().fsrs = st.clone();
    }
    d
}

// ---------------------------------------------------------------- FSRS-5

#[test]
fn retrievability_is_zero_when_unreviewed() {
    assert_eq!(retrievability(&FsrsState::default(), t0()), 0.0);
}

#[test]
fn retrievability_matches_power_law() {
    let st = seen(10.0, t0());
    close(retrievability(&st, t0()), 1.0);
    // R(t = S) = 0.9 by construction of FACTOR.
    close(retrievability(&st, t0() + Duration::days(10)), 0.9);
    // Independent evaluation of (1 + 19/81 * 9/10)^-0.5.
    let expected = (1.0 + (19.0 / 81.0) * 0.9_f64).powf(-0.5);
    close(retrievability(&st, t0() + Duration::days(9)), expected);
    close(expected, 0.908_673_799_223_074);
    // Fractional days count.
    let half = retrievability(&st, t0() + Duration::hours(12));
    close(half, (1.0 + FACTOR * 0.05).powf(DECAY));
}

#[test]
fn interval_rounds_and_has_floor_of_one_day() {
    // At 90% retention the interval equals stability.
    assert_eq!(interval_days(10.0, 0.9), 10);
    assert_eq!(interval_days(3.173, 0.9), 3);
    assert_eq!(interval_days(0.4, 0.9), 1);
    // Lower retention stretches the interval; higher shrinks it.
    assert!(interval_days(10.0, 0.8) > 10);
    assert!(interval_days(10.0, 0.95) < 10);
    // 10/FACTOR * (0.8^-2 - 1) = 10 * 81/19 * 0.5625
    assert_eq!(interval_days(10.0, 0.8), 24);
}

#[test]
fn first_good_review_uses_w2_and_d0_of_three() {
    let c = cfg();
    let after = next_state(&FsrsState::default(), FsrsRating::Good, t0(), &c);
    close(after.stability, 3.173);
    // D0(3) = w4 - e^(w5 * 2) + 1
    let d0 = 7.1949 - (0.5345_f64 * 2.0).exp() + 1.0;
    close(after.difficulty, d0);
    close(after.difficulty, 5.282_434_422_319_005);
    assert_eq!(after.last_reviewed, Some(t0()));
    assert_eq!(after.due, Some(t0() + Duration::days(3)));
}

#[test]
fn first_review_init_per_rating() {
    let c = cfg();
    let w = FSRS5_DEFAULT_WEIGHTS;
    for (rating, grade) in [
        (FsrsRating::Again, 1.0_f64),
        (FsrsRating::Hard, 2.0),
        (FsrsRating::Good, 3.0),
        (FsrsRating::Easy, 4.0),
    ] {
        let after = next_state(&FsrsState::default(), rating, t0(), &c);
        close(after.stability, w[rating as usize - 1]);
        let d0 = (w[4] - (w[5] * (grade - 1.0)).exp() + 1.0).clamp(1.0, 10.0);
        close(after.difficulty, d0);
    }
    // Spot values computed independently.
    let easy = next_state(&FsrsState::default(), FsrsRating::Easy, t0(), &c);
    close(easy.stability, 15.69105);
    close(easy.difficulty, 3.224_501_589_371_368_8);
}

/// Multi-step sequence, derived by hand from the FSRS-5 formulas with the
/// default weights. G = grade (1..4), R = (1 + 19/81 * t/S)^-0.5.
///
/// Step 1, day 0, Good (first review):
///   S = w2 = 3.173, D = w4 - e^(w5*2) + 1 = 5.2824344, interval = 3 d.
/// Step 2, day 3, Good, t = 3, R = (1 + 19/81 * 3/3.173)^-0.5 = 0.9008:
///   D' = D + (-w6 * 0) * (10 - D)/9 = D
///   D  = w7 * D0(4) + (1 - w7) * D'            (mean reversion, D0(4) = 3.2245016)
///      = 0.0046 * 3.2245016 + 0.9954 * 5.2824344 = 5.2729679
///   S  = 3.173 * (1 + e^w8 * (11 - 5.2824344) * 3.173^-w9
///                     * (e^(w10 * (1 - R)) - 1))
///      = 10.7389258, interval = 11 d.
/// Step 3, day 14, Again, t = 11, S0 = 10.7389258, D0 = 5.2729679:
///   D' = D + (-w6 * (1 - 3)) * (10 - D)/9 = 5.2729679 + 2.9208 * 0.5252 -> mean reverted = 6.7905677
///   S  = min(S0, w11 * D0^-w12 * ((S0 + 1)^w13 - 1) * e^(w14 * (1 - R)))
///      = 2.1857752, interval = 2 d.
/// Step 4, day 16, Hard, t = 2:  S = 3.0872908, D = 7.2925521, interval = 3 d.
/// Step 5, day 21, Easy, t = 5:  S = 26.0593107, D = 6.8365314, interval = 26 d.
#[test]
fn multi_step_sequence_matches_hand_derivation() {
    let c = cfg();
    let steps = [
        (0, FsrsRating::Good, 3.173, 5.282_434_422_319_005),
        (
            3,
            FsrsRating::Good,
            10.738_925_846_131_59,
            5.272_967_931_287_446,
        ),
        (
            14,
            FsrsRating::Again,
            2.185_775_232_039_225,
            6.790_567_694_566_929,
        ),
        (
            16,
            FsrsRating::Hard,
            3.087_290_843_282_063_6,
            7.292_552_066_720_332,
        ),
        (
            21,
            FsrsRating::Easy,
            26.059_310_692_175_895,
            6.836_531_394_553_69,
        ),
    ];
    let mut state = FsrsState::default();
    for (day, rating, s, d) in steps {
        let now = t0() + Duration::days(day);
        state = next_state(&state, rating, now, &c);
        close(state.stability, s);
        close(state.difficulty, d);
        assert_eq!(state.last_reviewed, Some(now));
        let days = interval_days(s, 0.9);
        assert_eq!(state.due, Some(now + Duration::days(i64::from(days))));
    }
}

#[test]
fn recall_ratings_from_same_prior_state_match_reference() {
    // Prior S = 10, D = 5, reviewed 10 days ago.
    let prior = seen(10.0, t0());
    let now = t0() + Duration::days(10);
    let c = cfg();
    let expected = [
        (
            FsrsRating::Again,
            2.107_696_257_677_866,
            6.607_035_107_311_108,
        ),
        (
            FsrsRating::Hard,
            15.313_912_114_252_68,
            5.799_433_907_311_108_5,
        ),
        (
            FsrsRating::Good,
            32.954_263_992_452_184,
            4.991_832_707_311_108,
        ),
        (
            FsrsRating::Easy,
            78.628_658_484_633_53,
            4.184_231_507_311_108,
        ),
    ];
    for (rating, s, d) in expected {
        let after = next_state(&prior, rating, now, &c);
        close(after.stability, s);
        close(after.difficulty, d);
    }
}

#[test]
fn stability_orders_again_hard_good_easy() {
    let c = cfg();
    for (s, d, gap_days) in [
        (1.0, 3.0, 1),
        (10.0, 5.0, 10),
        (50.0, 8.0, 30),
        (0.5, 9.5, 5),
    ] {
        let prior = FsrsState {
            stability: s,
            difficulty: d,
            last_reviewed: Some(t0()),
            due: None,
        };
        let now = t0() + Duration::days(gap_days);
        let stab = |r| next_state(&prior, r, now, &c).stability;
        let (a, h, g, e) = (
            stab(FsrsRating::Again),
            stab(FsrsRating::Hard),
            stab(FsrsRating::Good),
            stab(FsrsRating::Easy),
        );
        assert!(a < h && h < g && g < e, "S={s} D={d}: {a} {h} {g} {e}");
    }
}

#[test]
fn lapse_never_exceeds_previous_stability_and_difficulty_stays_clamped() {
    let c = cfg();
    let prior = seen(0.2, t0());
    let after = next_state(&prior, FsrsRating::Again, t0() + Duration::days(1), &c);
    assert!(after.stability <= 0.2);
    let mut st = FsrsState::default();
    for i in 0..30 {
        st = next_state(&st, FsrsRating::Again, t0() + Duration::days(i), &c);
        assert!((1.0..=10.0).contains(&st.difficulty));
    }
}

// ------------------------------------------------------------------ FIRe

fn cfg_with(min_credit: f64, depth: u8) -> SchedulerConfig {
    SchedulerConfig {
        fire_min_credit: min_credit,
        fire_max_depth: depth,
        ..cfg()
    }
}

fn all_seen(names: &[&str]) -> Vec<(String, FsrsState)> {
    names
        .iter()
        .map(|n| ((*n).to_string(), seen(5.0, t0())))
        .collect()
}

fn dag_seen(nodes: &[&str], edges: &[(&str, &str, Option<f32>)]) -> SkillDag {
    let states = all_seen(nodes);
    let refs: Vec<(&str, FsrsState)> = states
        .iter()
        .map(|(n, s)| (n.as_str(), s.clone()))
        .collect();
    dag(nodes, edges, &refs)
}

#[test]
fn chain_multiplies_weights_and_defaults_missing_to_half() {
    // c -> b (0.8) -> a (no weight => 0.5)
    let d = dag_seen(&["a", "b", "c"], &[("c", "b", Some(0.8)), ("b", "a", None)]);
    let credit = implicit_credit(&d, &id("c"), &cfg());
    assert_eq!(credit.len(), 2);
    close(credit[&id("b")], f64::from(0.8_f32));
    close(credit[&id("a")], f64::from(0.8_f32) * 0.5);
    assert!(!credit.contains_key(&id("c")), "source excluded");
}

#[test]
fn diamond_keeps_max_path() {
    // top -> left (0.9) -> base (0.9) = 0.81 ; top -> right (0.5) -> base (1.0) = 0.5
    let d = dag_seen(
        &["base", "left", "right", "top"],
        &[
            ("top", "left", Some(0.9)),
            ("top", "right", Some(0.5)),
            ("left", "base", Some(0.9)),
            ("right", "base", Some(1.0)),
        ],
    );
    let credit = implicit_credit(&d, &id("top"), &cfg());
    close(credit[&id("base")], f64::from(0.9_f32) * f64::from(0.9_f32));
    close(credit[&id("left")], f64::from(0.9_f32));
    close(credit[&id("right")], 0.5);
}

#[test]
fn cutoff_drops_weak_paths() {
    // c -> b (0.5) -> a (0.1): a = 0.05 < 0.1 is dropped, b = 0.5 stays.
    let d = dag_seen(
        &["a", "b", "c"],
        &[("c", "b", Some(0.5)), ("b", "a", Some(0.1))],
    );
    let credit = implicit_credit(&d, &id("c"), &cfg());
    assert!(credit.contains_key(&id("b")));
    assert!(!credit.contains_key(&id("a")));
    // Lowering the cutoff brings it back.
    let credit = implicit_credit(&d, &id("c"), &cfg_with(0.01, 4));
    assert!(credit.contains_key(&id("a")));
}

#[test]
fn cutoff_of_one_disables_fire() {
    let d = dag_seen(&["a", "b", "c"], &[("c", "b", Some(0.9)), ("b", "a", None)]);
    assert!(implicit_credit(&d, &id("c"), &cfg_with(1.0, 4)).is_empty());
}

#[test]
fn depth_limit_stops_the_walk() {
    // n4 -> n3 -> n2 -> n1 -> n0, every weight 1.0.
    let d = dag_seen(
        &["n0", "n1", "n2", "n3", "n4"],
        &[
            ("n4", "n3", Some(1.0)),
            ("n3", "n2", Some(1.0)),
            ("n2", "n1", Some(1.0)),
            ("n1", "n0", Some(1.0)),
        ],
    );
    let two = implicit_credit(&d, &id("n4"), &cfg_with(0.1, 2));
    assert_eq!(
        two.keys().cloned().collect::<Vec<_>>(),
        vec![id("n2"), id("n3")]
    );
    let four = implicit_credit(&d, &id("n4"), &cfg_with(0.1, 4));
    assert_eq!(four.len(), 4);
    assert!(implicit_credit(&d, &id("n4"), &cfg_with(0.1, 0)).is_empty());
}

#[test]
fn depth_limit_applies_per_path_not_per_node() {
    // top -> mid1 -> mid2 -> base (weight 1.0 each) and top -> base (0.2).
    // With depth 2 the long path is cut, so base keeps the short-path 0.2.
    let d = dag_seen(
        &["base", "mid1", "mid2", "top"],
        &[
            ("top", "mid1", Some(1.0)),
            ("mid1", "mid2", Some(1.0)),
            ("mid2", "base", Some(1.0)),
            ("top", "base", Some(0.5)),
        ],
    );
    let credit = implicit_credit(&d, &id("top"), &cfg_with(0.1, 2));
    close(credit[&id("base")], 0.5);
    let credit = implicit_credit(&d, &id("top"), &cfg_with(0.1, 3));
    close(credit[&id("base")], 1.0);
}

#[test]
fn unseen_nodes_get_no_entry_but_traversal_continues() {
    // c -> b (unseen) -> a (seen)
    let d = dag(
        &["a", "b", "c"],
        &[("c", "b", Some(0.8)), ("b", "a", Some(0.8))],
        &[("a", seen(5.0, t0())), ("c", seen(5.0, t0()))],
    );
    let credit = implicit_credit(&d, &id("c"), &cfg());
    assert!(!credit.contains_key(&id("b")));
    close(credit[&id("a")], f64::from(0.8_f32) * f64::from(0.8_f32));
}

#[test]
fn credit_crosses_topics() {
    let mut d = dag_seen(&["a", "b"], &[("b", "a", Some(0.7))]);
    d.subskills.get_mut(&id("a")).unwrap().topics =
        vec![intersect_domain::TopicId::new("graphs").unwrap()];
    d.subskills.get_mut(&id("b")).unwrap().topics =
        vec![intersect_domain::TopicId::new("consensus").unwrap()];
    assert_eq!(implicit_credit(&d, &id("b"), &cfg()).len(), 1);
}

// ------------------------------------------------------------ scheduling

#[test]
fn rating_map() {
    let conf = |n| ConfidencePct::new(n).unwrap();
    use FsrsRating::*;
    use VerdictKind::*;
    assert_eq!(rating_for(Incorrect, conf(100), true, false), Again);
    assert_eq!(rating_for(Vague, conf(100), true, false), Again);
    assert_eq!(rating_for(Partial, conf(100), true, false), Hard);
    assert_eq!(rating_for(Correct, conf(100), true, true), Hard);
    assert_eq!(rating_for(Correct, conf(85), true, false), Easy);
    assert_eq!(rating_for(Correct, conf(84), true, false), Good);
    assert_eq!(rating_for(Correct, conf(95), false, false), Good);
    assert_eq!(rating_for(Correct, conf(0), false, false), Good);
}

fn fan_dag() -> SkillDag {
    // top -> p1 (0.8), top -> p2 (0.6), top -> p3 (0.8, unseen). p1 -> p0 (0.5)
    let day_ago = t0() - Duration::days(5);
    dag(
        &["p0", "p1", "p2", "p3", "top"],
        &[
            ("top", "p1", Some(0.8)),
            ("top", "p2", Some(0.6)),
            ("top", "p3", Some(0.8)),
            ("p1", "p0", Some(0.5)),
        ],
        &[
            ("top", seen(4.0, day_ago)),
            ("p0", seen(6.0, day_ago)),
            ("p1", seen(8.0, day_ago)),
            ("p2", seen(2.0, day_ago)),
        ],
    )
}

#[test]
fn good_review_emits_explicit_then_implicit_by_id() {
    let d = fan_dag();
    let c = cfg();
    let out = schedule_outcome(&d, &id("top"), FsrsRating::Good, t0(), &c);
    let ids: Vec<_> = out
        .iter()
        .map(|u| u.subskill_id.as_str().to_string())
        .collect();
    assert_eq!(ids, ["top", "p0", "p1", "p2"], "unseen p3 gets nothing");

    let explicit = &out[0];
    assert_eq!(
        explicit.credit,
        ReviewCredit::Explicit {
            rating: FsrsRating::Good
        }
    );
    assert_eq!(explicit.before, d.subskills[&id("top")].fsrs);
    assert_eq!(
        explicit.after,
        next_state(&explicit.before, FsrsRating::Good, t0(), &c)
    );

    for u in &out[1..] {
        let ReviewCredit::Implicit { source, fraction } = &u.credit else {
            panic!("expected implicit credit");
        };
        assert_eq!(source, &id("top"));
        let s_good = next_state(&u.before, FsrsRating::Good, t0(), &c).stability;
        close(
            u.after.stability,
            u.before.stability + fraction * (s_good - u.before.stability),
        );
        assert!(u.after.stability > u.before.stability);
        close(u.after.difficulty, u.before.difficulty);
        assert_eq!(u.after.last_reviewed, Some(t0()));
        let days = interval_days(u.after.stability, c.desired_retention);
        assert_eq!(u.after.due, Some(t0() + Duration::days(i64::from(days))));
    }
    let fraction_of = |name: &str| match &out
        .iter()
        .find(|u| u.subskill_id == id(name))
        .unwrap()
        .credit
    {
        ReviewCredit::Implicit { fraction, .. } => *fraction,
        ReviewCredit::Explicit { .. } => unreachable!(),
    };
    close(fraction_of("p1"), f64::from(0.8_f32));
    close(fraction_of("p2"), f64::from(0.6_f32));
    close(fraction_of("p0"), f64::from(0.8_f32) * f64::from(0.5_f32));
}

#[test]
fn easy_review_also_fans_out() {
    let out = schedule_outcome(&fan_dag(), &id("top"), FsrsRating::Easy, t0(), &cfg());
    assert_eq!(out.len(), 4);
}

#[test]
fn again_and_hard_do_not_fan_out() {
    for r in [FsrsRating::Again, FsrsRating::Hard] {
        let out = schedule_outcome(&fan_dag(), &id("top"), r, t0(), &cfg());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].credit, ReviewCredit::Explicit { rating: r });
    }
}

#[test]
fn second_review_same_utc_day_yields_nothing() {
    let mut d = fan_dag();
    d.subskills.get_mut(&id("top")).unwrap().fsrs = seen(4.0, t0() - Duration::hours(3));
    assert!(schedule_outcome(&d, &id("top"), FsrsRating::Good, t0(), &cfg()).is_empty());
    // Yesterday late evening is a different UTC day.
    let late = Utc.with_ymd_and_hms(2026, 12, 2, 23, 59, 0).unwrap();
    d.subskills.get_mut(&id("top")).unwrap().fsrs = seen(4.0, late);
    let early = Utc.with_ymd_and_hms(2026, 12, 3, 0, 1, 0).unwrap();
    assert_eq!(
        schedule_outcome(&d, &id("top"), FsrsRating::Good, early, &cfg()).len(),
        4
    );
}

#[test]
fn prereq_reviewed_today_is_skipped_for_implicit_credit() {
    let mut d = fan_dag();
    d.subskills.get_mut(&id("p1")).unwrap().fsrs = seen(8.0, t0() - Duration::hours(2));
    let out = schedule_outcome(&d, &id("top"), FsrsRating::Good, t0(), &cfg());
    let ids: Vec<_> = out
        .iter()
        .map(|u| u.subskill_id.as_str().to_string())
        .collect();
    assert_eq!(ids, ["top", "p0", "p2"]);
}

#[test]
fn unknown_subskill_yields_nothing() {
    assert!(schedule_outcome(&fan_dag(), &id("nope"), FsrsRating::Good, t0(), &cfg()).is_empty());
}

#[test]
fn first_ever_review_of_unseen_skill_is_explicit_init() {
    let d = dag(&["a"], &[], &[]);
    let out = schedule_outcome(&d, &id("a"), FsrsRating::Good, t0(), &cfg());
    assert_eq!(out.len(), 1);
    close(out[0].after.stability, 3.173);
}

#[test]
fn schedule_outcome_is_deterministic() {
    let d = fan_dag();
    let a = schedule_outcome(&d, &id("top"), FsrsRating::Good, t0(), &cfg());
    let b = schedule_outcome(&d, &id("top"), FsrsRating::Good, t0(), &cfg());
    assert_eq!(a, b);
}

#[test]
fn cutoff_of_one_leaves_only_the_explicit_update() {
    let out = schedule_outcome(
        &fan_dag(),
        &id("top"),
        FsrsRating::Good,
        t0(),
        &cfg_with(1.0, 4),
    );
    assert_eq!(out.len(), 1);
}

// ------------------------------------------------------------ nomination

fn nomination_dag() -> SkillDag {
    // "failed" has prereqs: fresh (R ~ 1), stale-a / stale-b equal R, mid (R < .9).
    let now_minus = |days| t0() - Duration::days(days);
    dag(
        &["failed", "fresh", "mid", "stale-a", "stale-b", "outside"],
        &[
            ("failed", "fresh", None),
            ("failed", "mid", None),
            ("failed", "stale-b", None),
            ("failed", "stale-a", None),
        ],
        &[
            ("fresh", seen(10.0, now_minus(1))),
            ("mid", seen(10.0, now_minus(12))),
            ("stale-a", seen(2.0, now_minus(30))),
            ("stale-b", seen(2.0, now_minus(30))),
            ("outside", seen(1.0, now_minus(90))),
        ],
    )
}

#[test]
fn nominates_lowest_retrievability_prereq_with_id_tiebreak() {
    let d = nomination_dag();
    assert_eq!(
        nominate_weak_prereq(&d, &id("failed"), None, t0(), &cfg()),
        Some(id("stale-a"))
    );
}

#[test]
fn nomination_respects_candidates_override() {
    let d = nomination_dag();
    let only = [id("fresh"), id("mid"), id("outside")];
    assert_eq!(
        nominate_weak_prereq(&d, &id("failed"), Some(&only), t0(), &cfg()),
        Some(id("outside"))
    );
    let just_mid = [id("fresh"), id("mid")];
    assert_eq!(
        nominate_weak_prereq(&d, &id("failed"), Some(&just_mid), t0(), &cfg()),
        Some(id("mid"))
    );
}

#[test]
fn nomination_returns_none_when_nothing_is_below_retention() {
    let d = nomination_dag();
    let strong = [id("fresh")];
    assert_eq!(
        nominate_weak_prereq(&d, &id("failed"), Some(&strong), t0(), &cfg()),
        None
    );
    // No prereqs at all, or unknown skill.
    assert_eq!(
        nominate_weak_prereq(&d, &id("fresh"), None, t0(), &cfg()),
        None
    );
    assert_eq!(
        nominate_weak_prereq(&d, &id("nope"), None, t0(), &cfg()),
        None
    );
    assert_eq!(
        nominate_weak_prereq(&d, &id("failed"), Some(&[]), t0(), &cfg()),
        None
    );
}

#[test]
fn nomination_threshold_follows_desired_retention() {
    let d = nomination_dag();
    let strong = [id("mid")];
    // mid: R(12 days, S=10) ~ 0.883 < 0.9 but above a 0.85 target.
    assert_eq!(
        nominate_weak_prereq(&d, &id("failed"), Some(&strong), t0(), &cfg()),
        Some(id("mid"))
    );
    let relaxed = SchedulerConfig {
        desired_retention: 0.85,
        ..cfg()
    };
    assert_eq!(
        nominate_weak_prereq(&d, &id("failed"), Some(&strong), t0(), &relaxed),
        None
    );
}

#[test]
fn unreviewed_prereq_has_zero_retrievability_and_is_nominated() {
    let d = dag(&["a", "b"], &[("b", "a", None)], &[]);
    assert_eq!(
        nominate_weak_prereq(&d, &id("b"), None, t0(), &cfg()),
        Some(id("a"))
    );
}

#[test]
fn fsrs_sanitizes_extreme_retention_and_non_finite_inputs() {
    let zero_ret = SchedulerConfig {
        desired_retention: 0.0,
        ..cfg()
    };
    let nan_ret = SchedulerConfig {
        desired_retention: f64::NAN,
        ..cfg()
    };
    let bad_state = FsrsState {
        stability: f64::NAN,
        difficulty: -2.5,
        last_reviewed: Some(t0() - Duration::days(3)),
        due: None,
    };
    let neg_diff_state = FsrsState {
        stability: 5.0,
        difficulty: -1.0,
        last_reviewed: Some(t0() - Duration::days(3)),
        due: None,
    };

    for (st, c) in [
        (&bad_state, &zero_ret),
        (&neg_diff_state, &zero_ret),
        (&neg_diff_state, &nan_ret),
    ] {
        for rating in [
            FsrsRating::Again,
            FsrsRating::Hard,
            FsrsRating::Good,
            FsrsRating::Easy,
        ] {
            let out = next_state(st, rating, t0(), c);
            assert!(out.stability.is_finite());
            assert!(out.difficulty.is_finite());
            assert!(out.due.is_some());
            assert!(
                serde_json::to_string(&out)
                    .unwrap()
                    .contains(&out.stability.to_string())
            );
        }
    }
    assert!(interval_days(f64::INFINITY, 0.0) <= intersect_engine::fsrs::MAX_INTERVAL_DAYS);
}
