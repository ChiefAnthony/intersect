use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, Command, ConfidencePct, DomainEvent, Effect, EventEnvelope,
    FsrsRating, FsrsState, MasteryLevel, PrerequisiteWeight, ReviewCredit, RuntimeEvent,
    SchedulerConfig, SemanticSurface, SessionId, SkillDag, Subskill, SubskillId, TopicId,
    TrackPhase, TurnMode, TutorTurnOutput, UserSubmission, VaultMutation, VerdictKind,
};
use intersect_engine::{
    EngineError, EngineInput, ReviewReduceOutput, ReviewSessionState, SessionState,
    ValidationError, reduce_review, review_queue,
};

fn id(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

/// FSRS state reviewed `days_ago` days before `t0`, due one day after that.
fn seen(stability: f64, days_ago: i64) -> FsrsState {
    let last = t0() - Duration::days(days_ago);
    FsrsState {
        stability,
        difficulty: 5.0,
        last_reviewed: Some(last),
        due: Some(last + Duration::days(1)),
    }
}

fn subskill(name: &str, level: u8, fsrs: FsrsState) -> Subskill {
    Subskill {
        id: id(name),
        title: format!("Title of {name}"),
        topics: vec![TopicId::new("raft").unwrap()],
        mastery_level: MasteryLevel::new(level).unwrap(),
        target_level: MasteryLevel::new(4).unwrap(),
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs,
        evidence_at_current_level: vec![],
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
    }
}

fn add(dag: &mut SkillDag, name: &str, level: u8, fsrs: FsrsState) {
    dag.subskills.insert(id(name), subskill(name, level, fsrs));
}

fn edge(dag: &mut SkillDag, node: &str, prereq: &str, w: f32) {
    let s = dag.subskills.get_mut(&id(node)).unwrap();
    s.prerequisites.push(id(prereq));
    s.prerequisite_weights
        .insert(id(prereq), PrerequisiteWeight::new(w).unwrap());
}

/// base <- mid <- top. Only `top` is due. base and mid are reviewed recently.
fn chain_with_only_top_due() -> SkillDag {
    let mut dag = SkillDag::new();
    add(&mut dag, "base", 3, fresh(10.0));
    add(&mut dag, "mid", 3, fresh(10.0));
    add(&mut dag, "top", 3, seen(5.0, 9));
    edge(&mut dag, "mid", "base", 0.8);
    edge(&mut dag, "top", "mid", 0.8);
    dag
}

/// Reviewed 5 days before `t0` with a long interval, so it is not due.
fn fresh(stability: f64) -> FsrsState {
    let last = t0() - Duration::days(5);
    FsrsState {
        stability,
        difficulty: 5.0,
        last_reviewed: Some(last),
        due: Some(last + Duration::days(40)),
    }
}

fn question(q: &str) -> TutorTurnOutput {
    TutorTurnOutput {
        verdict: None,
        scaffold_markdown: None,
        explanation_markdown: None,
        question: q.into(),
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: q.into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: true,
        },
    }
}

fn graded(kind: VerdictKind, suspected: Option<&str>, misconceptions: &[&str]) -> TutorTurnOutput {
    let mut out = question("Feedback recorded.");
    out.verdict = Some(AssessmentVerdict {
        verdict: kind,
        check_kind: CheckKind::CausalExplanation,
        explanation_of_gap: None,
        suspected_weak_prereq: suspected.map(id),
        detected_misconceptions: misconceptions.iter().map(|s| (*s).to_owned()).collect(),
    });
    out
}

fn answer(confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "scratch".into(),
        final_answer: "my answer".into(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

/// Drives `reduce_review` like the runtime: folds vault mutations into the DAG
/// and advances the clock between steps.
struct Harness {
    dag: SkillDag,
    now: DateTime<Utc>,
    state: Option<ReviewSessionState>,
    events: Vec<EventEnvelope>,
    last_effects: Vec<Effect>,
}

impl Harness {
    fn new(dag: SkillDag) -> Self {
        Self {
            dag,
            now: t0(),
            state: None,
            events: Vec::new(),
            last_effects: Vec::new(),
        }
    }

    fn try_step(&mut self, input: EngineInput) -> Result<ReviewReduceOutput, EngineError> {
        self.now += Duration::minutes(1);
        let out = reduce_review(self.state.as_ref(), &self.dag, input, self.now)?;
        for eff in &out.effects {
            if let Effect::PersistVaultMutation { mutation } = eff {
                match mutation {
                    VaultMutation::ApplyFsrsUpdate {
                        subskill_id, after, ..
                    } => self.dag.subskills.get_mut(subskill_id).unwrap().fsrs = after.clone(),
                    VaultMutation::ApplyMasteryUpdate {
                        subskill_id,
                        after_level,
                        ..
                    } => {
                        self.dag
                            .subskills
                            .get_mut(subskill_id)
                            .unwrap()
                            .mastery_level = *after_level
                    }
                    _ => {}
                }
            }
        }
        self.events.extend(out.events.iter().cloned());
        self.last_effects = out.effects.clone();
        self.state = Some(out.state.clone());
        Ok(out)
    }

    fn step(&mut self, input: EngineInput) -> ReviewReduceOutput {
        self.try_step(input).expect("step failed")
    }

    fn start(&mut self, quick: bool) -> ReviewReduceOutput {
        self.step(EngineInput::Command(Command::StartReview {
            session_id: SessionId::new("review-1").unwrap(),
            quick,
            scheduler: SchedulerConfig::default(),
        }))
    }

    fn tutor(&mut self, out: TutorTurnOutput) -> ReviewReduceOutput {
        self.step(EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(out),
        }))
    }

    fn submit(&mut self, confidence: u8) -> ReviewReduceOutput {
        self.step(EngineInput::Command(Command::SubmitAnswer {
            submission: answer(confidence),
        }))
    }

    /// Submit an answer, then the tutor's verdict.
    fn grade(&mut self, out: TutorTurnOutput, confidence: u8) -> ReviewReduceOutput {
        self.submit(confidence);
        self.tutor(out)
    }

    fn state(&self) -> &ReviewSessionState {
        self.state.as_ref().unwrap()
    }
}

fn events_of(out: &ReviewReduceOutput) -> impl Iterator<Item = &DomainEvent> {
    out.events.iter().map(|e| &e.event)
}

fn fsrs_updates(out: &ReviewReduceOutput) -> Vec<(SubskillId, ReviewCredit)> {
    events_of(out)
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

fn mastery_updates(out: &ReviewReduceOutput) -> Vec<(SubskillId, MasteryLevel, MasteryLevel)> {
    events_of(out)
        .filter_map(|e| match e {
            DomainEvent::MasteryUpdated {
                subskill_id,
                before_level,
                after_level,
                ..
            } => Some((subskill_id.clone(), *before_level, *after_level)),
            _ => None,
        })
        .collect()
}

fn tutor_effects(out: &ReviewReduceOutput) -> Vec<(&SubskillId, TurnMode, TrackPhase)> {
    out.effects
        .iter()
        .filter_map(|e| match e {
            Effect::InvokeTutorAgent {
                subskill_id: Some(s),
                turn_mode,
                phase,
                ..
            } => Some((s, *turn_mode, *phase)),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- queue

/// 25 due skills (`s00`..`s24`), where a higher index was reviewed longer ago
/// and so has lower retrievability, plus an unseen skill and a not-due skill.
fn many_due_dag() -> SkillDag {
    let mut dag = SkillDag::new();
    for i in 0..25i64 {
        let name = format!("s{i:02}");
        add(&mut dag, &name, 2, seen(2.0, 3 + i));
    }
    add(&mut dag, "unseen", 0, FsrsState::default());
    add(&mut dag, "not-due", 2, fresh(30.0));
    dag
}

#[test]
fn queue_orders_by_lowest_retrievability_then_id_and_ignores_unseen_and_not_due() {
    let dag = many_due_dag();
    let queue = review_queue(&dag, false, t0());
    assert_eq!(queue.len(), 20, "full review caps at 20");
    let expected: Vec<SubskillId> = (0..20).map(|i| id(&format!("s{:02}", 24 - i))).collect();
    assert_eq!(queue, expected);
    assert!(!queue.contains(&id("unseen")));
    assert!(!queue.contains(&id("not-due")));
}

#[test]
fn quick_review_caps_at_five() {
    let dag = many_due_dag();
    let mut h = Harness::new(dag);
    let out = h.start(true);
    let DomainEvent::ReviewSessionStarted { queue, quick, .. } = &out.events[0].event else {
        panic!("first event must be review_session_started");
    };
    assert!(*quick);
    assert_eq!(queue, &["s24", "s23", "s22", "s21", "s20"].map(id).to_vec());
    assert_eq!(h.state().current, Some(id("s24")));
    assert_eq!(h.state().queue.len(), 4);
}

#[test]
fn retrievability_ties_break_by_id() {
    let mut dag = SkillDag::new();
    for n in ["b", "a", "c"] {
        add(&mut dag, n, 2, seen(2.0, 5));
    }
    assert_eq!(
        review_queue(&dag, true, t0()),
        vec![id("a"), id("b"), id("c")]
    );
}

#[test]
fn start_invokes_the_tutor_hint_locked_on_the_first_item() {
    let mut h = Harness::new(many_due_dag());
    let out = h.start(false);
    assert_eq!(
        tutor_effects(&out),
        vec![(&id("s24"), TurnMode::Normal, TrackPhase::Review)]
    );
    let Effect::InvokeTutorAgent {
        scaffolds_used,
        failed_attempts,
        topic_id,
        ..
    } = out
        .effects
        .iter()
        .find(|e| matches!(e, Effect::InvokeTutorAgent { .. }))
        .unwrap()
    else {
        unreachable!()
    };
    assert_eq!((*scaffolds_used, *failed_attempts), (0, 0));
    assert_eq!(topic_id.as_str(), "raft");
    let SemanticSurface::PromptAndReasonSurface { hint_locked, .. } =
        &h.state().active_view.surface
    else {
        panic!("review views use PromptAndReasonSurface");
    };
    assert!(*hint_locked);
    assert_eq!(h.state().active_view.header.phase, TrackPhase::Review);
    assert!(h.state().awaiting_tutor_turn);
}

#[test]
fn start_twice_and_commands_without_a_session_are_rejected() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(true);
    let err = h
        .try_step(EngineInput::Command(Command::StartReview {
            session_id: SessionId::new("review-2").unwrap(),
            quick: true,
            scheduler: SchedulerConfig::default(),
        }))
        .unwrap_err();
    assert_eq!(err, EngineError::SessionAlreadyStarted);

    let err = reduce_review(
        None,
        &SkillDag::new(),
        EngineInput::Command(Command::PauseSession),
        t0(),
    )
    .unwrap_err();
    assert_eq!(err, EngineError::MissingSessionState);
}

// ---------------------------------------------------------------- empty

#[test]
fn empty_queue_completes_immediately_with_a_nothing_due_debrief() {
    let mut dag = SkillDag::new();
    add(&mut dag, "unseen", 0, FsrsState::default());
    add(&mut dag, "not-due", 2, fresh(30.0));
    let mut h = Harness::new(dag);
    let out = h.start(false);

    assert!(tutor_effects(&out).is_empty());
    let kinds: Vec<&str> = events_of(&out)
        .map(|e| match e {
            DomainEvent::ReviewSessionStarted { .. } => "started",
            DomainEvent::ReviewSessionCompleted { .. } => "completed",
            _ => "other",
        })
        .collect();
    assert_eq!(kinds, ["started", "completed"]);
    assert!(h.state().completed);
    let SemanticSurface::SessionDebriefSurface {
        debrief,
        track_completed,
    } = &h.state().active_view.surface
    else {
        panic!("expected a debrief surface");
    };
    assert!(!track_completed);
    assert!(debrief.summary_markdown.to_lowercase().contains("nothing"));
    assert!(debrief.frontier_gains.is_empty());

    let err = h
        .try_step(EngineInput::Command(Command::PauseSession))
        .unwrap_err();
    assert!(matches!(err, EngineError::InvalidPhaseForCommand { .. }));
}

// ---------------------------------------------------------------- pass path

#[test]
fn pass_awards_explicit_credit_and_fire_credit_to_ancestors() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    let opening = h.tutor(question("What does a candidate do when its term is stale?"));
    assert!(
        fsrs_updates(&opening).is_empty(),
        "opening turn needs no verdict"
    );

    // Confidence 90 and unprompted: Easy.
    let out = h.grade(
        graded(VerdictKind::Correct, None, &["old misconception"]),
        90,
    );

    let updates = fsrs_updates(&out);
    assert_eq!(
        updates[0],
        (
            id("top"),
            ReviewCredit::Explicit {
                rating: FsrsRating::Easy
            }
        )
    );
    let implicit: Vec<&SubskillId> = updates
        .iter()
        .filter(|(_, c)| matches!(c, ReviewCredit::Implicit { .. }))
        .map(|(s, _)| s)
        .collect();
    assert_eq!(implicit, vec![&id("base"), &id("mid")]);

    let persisted = out
        .effects
        .iter()
        .filter(|e| {
            matches!(
                e,
                Effect::PersistVaultMutation {
                    mutation: VaultMutation::ApplyFsrsUpdate { .. }
                }
            )
        })
        .count();
    assert_eq!(persisted, updates.len());

    assert!(events_of(&out).any(|e| matches!(
        e,
        DomainEvent::ReviewItemScored { subskill_id, passed: true } if *subskill_id == id("top")
    )));
    assert!(
        mastery_updates(&out).is_empty(),
        "a pass never touches mastery"
    );
    assert!(events_of(&out).any(|e| matches!(e, DomainEvent::ReviewSessionCompleted { .. })));

    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::ExtractBeliefs { subskill_id, scratchpad, answer, misconceptions, .. }
            if *subskill_id == id("top")
                && scratchpad == "scratch"
                && answer == "my answer"
                && misconceptions == &["old misconception".to_owned()]
    )));

    let state = h.state();
    assert!(state.completed);
    let SemanticSurface::SessionDebriefSurface {
        debrief,
        track_completed,
    } = &state.active_view.surface
    else {
        panic!("expected a debrief surface");
    };
    assert!(!track_completed);
    assert_eq!(debrief.frontier_gains, vec!["top: passed".to_owned()]);
    assert_eq!(debrief.implicit_fire_refreshes, vec![id("base"), id("mid")]);
    assert_eq!(
        debrief.newly_recorded_misconceptions,
        vec!["old misconception".to_owned()]
    );
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::PersistVaultMutation {
            mutation: VaultMutation::WriteSessionDebrief { .. }
        }
    )));
}

#[test]
fn pass_moves_to_the_next_item_via_a_fresh_opening_question() {
    let mut dag = SkillDag::new();
    add(&mut dag, "alpha", 2, seen(2.0, 20));
    add(&mut dag, "beta", 2, seen(2.0, 10));
    let mut h = Harness::new(dag);
    h.start(false);
    h.tutor(question("Q about alpha?"));

    let out = h.grade(graded(VerdictKind::Correct, None, &[]), 70);
    assert_eq!(
        tutor_effects(&out),
        vec![(&id("beta"), TurnMode::Normal, TrackPhase::Review)],
        "the engine asks the tutor for an opening question on the next target"
    );
    assert!(h.state().awaiting_tutor_turn);
    assert_eq!(h.state().current, Some(id("beta")));
    assert_eq!(h.state().active_view.header.visible_focus, Some(id("beta")));
    assert!(!h.state().completed);

    // Submitting before the opening question exists is rejected.
    let err = h
        .try_step(EngineInput::Command(Command::SubmitAnswer {
            submission: answer(80),
        }))
        .unwrap_err();
    assert_eq!(
        err,
        EngineError::TutorTurnPending {
            command: "submit_answer"
        }
    );

    h.tutor(question("Q about beta?"));
    assert!(!h.state().awaiting_tutor_turn);
    let SemanticSurface::PromptAndReasonSurface {
        prompt_markdown, ..
    } = &h.state().active_view.surface
    else {
        panic!("expected a prompt surface");
    };
    assert_eq!(prompt_markdown, "Q about beta?");

    h.grade(graded(VerdictKind::Partial, None, &[]), 70);
    assert!(h.state().completed);
    assert_eq!(h.state().results.len(), 2);
    // Partial maps to Hard, which is a recall, so it counts as a pass.
    assert!(h.state().results.iter().all(|r| r.passed));
}

// ---------------------------------------------------------------- fail path

fn two_item_chain() -> SkillDag {
    // `top` and `later` are due. `mid` is fresh, `base` is fresh.
    let mut dag = chain_with_only_top_due();
    add(&mut dag, "later", 2, seen(2.0, 3));
    dag
}

#[test]
fn fail_runs_a_prereq_check_and_demotes_the_prereq_but_never_the_reviewed_skill() {
    let mut h = Harness::new(two_item_chain());
    h.start(false);
    assert_eq!(h.state().current, Some(id("top")));
    h.tutor(question("Q about top?"));

    let out = h.grade(
        graded(VerdictKind::Incorrect, Some("mid"), &["confuses terms"]),
        80,
    );

    // Again via the schedule, and no FIRe on a fail.
    assert_eq!(
        fsrs_updates(&out),
        vec![(
            id("top"),
            ReviewCredit::Explicit {
                rating: FsrsRating::Again
            }
        )]
    );
    assert!(events_of(&out).any(|e| matches!(
        e,
        DomainEvent::ReviewItemScored { subskill_id, passed: false } if *subskill_id == id("top")
    )));
    assert!(
        mastery_updates(&out).is_empty(),
        "the reviewed skill is not demoted"
    );
    assert_eq!(
        tutor_effects(&out),
        vec![(&id("mid"), TurnMode::PrereqCheck, TrackPhase::Review)]
    );
    let check = h.state().prereq_check.clone().unwrap();
    assert_eq!((check.origin, check.prereq), (id("top"), id("mid")));
    assert_eq!(
        h.state().active_view.header.turn_mode,
        TurnMode::PrereqCheck
    );
    assert_eq!(h.state().active_view.header.visible_focus, Some(id("mid")));
    assert_eq!(h.dag.subskills[&id("top")].mastery_level.as_u8(), 3);

    h.tutor(question("Q about mid?"));
    // Prereq check fail: Again on mid plus a demotion by one.
    let out = h.grade(graded(VerdictKind::Vague, None, &[]), 60);
    assert_eq!(
        fsrs_updates(&out),
        vec![(
            id("mid"),
            ReviewCredit::Explicit {
                rating: FsrsRating::Again
            }
        )]
    );
    assert_eq!(
        mastery_updates(&out),
        vec![(
            id("mid"),
            MasteryLevel::new(3).unwrap(),
            MasteryLevel::new(2).unwrap()
        )]
    );
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::PersistVaultMutation {
            mutation: VaultMutation::ApplyMasteryUpdate { subskill_id, after_level, .. }
        } if *subskill_id == id("mid") && after_level.as_u8() == 2
    )));
    assert!(
        !events_of(&out).any(|e| matches!(e, DomainEvent::ReviewItemScored { .. })),
        "a prereq check is not a queue item"
    );

    // The queue continues with the next due item.
    assert!(h.state().prereq_check.is_none());
    assert_eq!(h.state().current, Some(id("later")));
    assert_eq!(
        tutor_effects(&out),
        vec![(&id("later"), TurnMode::Normal, TrackPhase::Review)]
    );

    h.tutor(question("Q about later?"));
    let out = h.grade(graded(VerdictKind::Correct, None, &[]), 70);
    assert!(h.state().completed);
    assert_eq!(h.dag.subskills[&id("top")].mastery_level.as_u8(), 3);
    assert!(mastery_updates(&out).is_empty());

    let SemanticSurface::SessionDebriefSurface { debrief, .. } = &h.state().active_view.surface
    else {
        panic!("expected a debrief");
    };
    assert_eq!(
        debrief.frontier_gains,
        vec!["top: failed".to_owned(), "later: passed".to_owned()]
    );
    assert_eq!(
        debrief.newly_recorded_misconceptions,
        vec!["confuses terms".to_owned()]
    );

    // No event anywhere demotes the reviewed skill.
    assert!(!h.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::MasteryUpdated { subskill_id, .. } if *subskill_id == id("top")
    )));
}

#[test]
fn prereq_check_pass_gives_good_and_continues_without_demotion() {
    let mut h = Harness::new(two_item_chain());
    h.start(false);
    h.tutor(question("Q about top?"));
    h.grade(graded(VerdictKind::Incorrect, Some("mid"), &[]), 80);
    h.tutor(question("Q about mid?"));

    // Confidence 95 would be Easy for an item. A prereq check pass stays Good.
    let out = h.grade(graded(VerdictKind::Correct, None, &[]), 95);
    let updates = fsrs_updates(&out);
    assert_eq!(
        updates[0],
        (
            id("mid"),
            ReviewCredit::Explicit {
                rating: FsrsRating::Good
            }
        )
    );
    assert!(mastery_updates(&out).is_empty());
    assert_eq!(h.state().current, Some(id("later")));
}

#[test]
fn failed_last_item_with_a_prereq_check_completes_after_the_check() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    h.tutor(question("Q about top?"));
    h.grade(graded(VerdictKind::Incorrect, Some("mid"), &[]), 80);
    assert!(!h.state().completed);
    h.tutor(question("Q about mid?"));
    let out = h.grade(graded(VerdictKind::Incorrect, None, &[]), 80);
    assert!(h.state().completed);
    assert_eq!(mastery_updates(&out).len(), 1);
    assert!(tutor_effects(&out).is_empty());
}

#[test]
fn without_a_valid_suspect_the_engine_nominates_the_weakest_prereq() {
    // `top` depends on both `weak` (long unreviewed, so low R, but scheduled
    // out so it is not in the queue) and `solid`.
    let mut dag = SkillDag::new();
    add(&mut dag, "solid", 3, fresh(30.0));
    let mut weak_state = seen(1.0, 30);
    weak_state.due = Some(t0() + Duration::days(10));
    add(&mut dag, "weak", 3, weak_state);
    add(&mut dag, "top", 3, seen(5.0, 9));
    add(&mut dag, "unrelated", 3, fresh(30.0));
    edge(&mut dag, "top", "solid", 0.8);
    edge(&mut dag, "top", "weak", 0.8);

    // Case 1: no suspect. Case 2: a suspect that is not a prerequisite.
    for suspect in [None, Some("unrelated")] {
        let mut h = Harness::new(dag.clone());
        h.start(true);
        assert_eq!(h.state().current, Some(id("top")));
        h.tutor(question("Q about top?"));

        let out = h.grade(graded(VerdictKind::Incorrect, suspect, &[]), 70);
        assert_eq!(
            tutor_effects(&out),
            vec![(&id("weak"), TurnMode::PrereqCheck, TrackPhase::Review)],
            "suspect {suspect:?}"
        );
    }
}

#[test]
fn failure_with_no_weak_prereq_just_moves_on() {
    // The only prerequisite is retained above the desired retention.
    let mut dag = SkillDag::new();
    add(&mut dag, "base", 3, fresh(30.0));
    add(&mut dag, "top", 3, seen(5.0, 9));
    edge(&mut dag, "top", "base", 0.8);
    let mut h = Harness::new(dag);
    h.start(true);
    h.tutor(question("Q about top?"));
    let out = h.grade(graded(VerdictKind::Incorrect, None, &[]), 70);
    assert!(h.state().prereq_check.is_none());
    assert!(h.state().completed);
    assert!(tutor_effects(&out).is_empty());
}

// ---------------------------------------------------------------- same-day

#[test]
fn a_second_review_on_the_same_day_emits_no_fsrs_updates() {
    // Reviewed earlier today but still listed as due.
    let mut dag = SkillDag::new();
    add(&mut dag, "base", 3, seen(5.0, 9));
    add(
        &mut dag,
        "top",
        3,
        FsrsState {
            stability: 3.0,
            difficulty: 5.0,
            last_reviewed: Some(t0() - Duration::hours(2)),
            due: Some(t0() - Duration::minutes(5)),
        },
    );
    edge(&mut dag, "top", "base", 0.9);
    let mut h = Harness::new(dag);
    h.start(false);
    assert_eq!(h.state().current, Some(id("base")));
    h.tutor(question("Q about base?"));
    let first = h.grade(graded(VerdictKind::Correct, None, &[]), 70);
    assert_eq!(
        fsrs_updates(&first).len(),
        1,
        "base is a first review today"
    );

    h.tutor(question("Q about top?"));
    let second = h.grade(graded(VerdictKind::Correct, None, &[]), 90);
    assert!(fsrs_updates(&second).is_empty(), "same-day rule");
    assert!(!second.effects.iter().any(|e| matches!(
        e,
        Effect::PersistVaultMutation {
            mutation: VaultMutation::ApplyFsrsUpdate { .. }
        }
    )));
    // The item still counts in the debrief.
    assert!(events_of(&second).any(|e| matches!(
        e,
        DomainEvent::ReviewItemScored { subskill_id, passed: true } if *subskill_id == id("top")
    )));
}

// ---------------------------------------------------------------- pause

#[test]
fn pause_blocks_submissions_until_resume() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    h.tutor(question("Q about top?"));

    let out = h.step(EngineInput::Command(Command::PauseSession));
    assert!(h.state().paused);
    assert!(h.state().active_view.header.paused);
    assert!(matches!(
        out.events[0].event,
        DomainEvent::SessionPaused { .. }
    ));
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::UpdateUiSurface { .. }))
    );

    let err = h
        .try_step(EngineInput::Command(Command::SubmitAnswer {
            submission: answer(70),
        }))
        .unwrap_err();
    assert_eq!(err, EngineError::SessionPaused);

    h.step(EngineInput::Command(Command::ResumeSession));
    assert!(!h.state().paused);
    assert!(!h.state().active_view.header.paused);
    h.submit(70);
    assert!(h.state().pending_submission.is_some());
}

// ---------------------------------------------------------------- tutor output validation

#[test]
fn graded_turn_requires_a_verdict_and_scaffolds_are_forbidden() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    h.tutor(question("Q about top?"));
    h.submit(70);

    let err = h
        .try_step(EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(question("No verdict?")),
        }))
        .unwrap_err();
    assert_eq!(
        err,
        EngineError::Validation(ValidationError::MissingVerdict)
    );

    let mut scaffolded = graded(VerdictKind::Correct, None, &[]);
    scaffolded.scaffold_markdown = Some("a hint".into());
    let err = h
        .try_step(EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(scaffolded),
        }))
        .unwrap_err();
    assert!(matches!(
        err,
        EngineError::Validation(ValidationError::ScaffoldNotAllowed { .. })
    ));
    // Rejected output leaves the state untouched.
    assert!(h.state().pending_submission.is_some());
}

#[test]
fn validation_failures_re_invoke_the_tutor_until_retries_run_out() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    let out = h.step(EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
        reason: "two questions".into(),
        attempt: 0,
    }));
    assert!(out.events.is_empty());
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::InvokeTutorAgent { validation_feedback: Some(f), attempt: 1, .. } if f == "two questions"
    )));
    let err = h
        .try_step(EngineInput::Runtime(RuntimeEvent::TutorValidationFailed {
            reason: "again".into(),
            attempt: 2,
        }))
        .unwrap_err();
    assert!(matches!(
        err,
        EngineError::ValidationRetriesExhausted { .. }
    ));
}

#[test]
fn opening_question_drops_a_stray_verdict_and_blank_answers_skip_belief_extraction() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    let mut opening = question("Q about top?");
    opening.verdict = graded(VerdictKind::Correct, None, &[]).verdict;
    let out = h.tutor(opening);
    let DomainEvent::TutorTurnCommitted { output, .. } = &out.events[0].event else {
        panic!("expected a committed turn");
    };
    assert!(output.verdict.is_none());

    h.step(EngineInput::Command(Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "  ".into(),
            final_answer: String::new(),
            confidence_pct: ConfidencePct::new(70).unwrap(),
        },
    }));
    let out = h.tutor(graded(VerdictKind::Correct, None, &[]));
    assert!(
        !out.effects
            .iter()
            .any(|e| matches!(e, Effect::ExtractBeliefs { .. }))
    );
}

// ---------------------------------------------------------------- replay

#[test]
fn replaying_emitted_events_reproduces_the_reduced_state_at_every_step() {
    let mut h = Harness::new(two_item_chain());
    let mut snapshots: Vec<(usize, ReviewSessionState)> = Vec::new();
    let mut checkpoint = |h: &Harness| snapshots.push((h.events.len(), h.state().clone()));

    h.start(false);
    checkpoint(&h);
    h.tutor(question("Q about top?"));
    checkpoint(&h);
    h.submit(80);
    checkpoint(&h);
    h.tutor(graded(VerdictKind::Incorrect, Some("mid"), &["m1"]));
    checkpoint(&h);
    h.tutor(question("Q about mid?"));
    checkpoint(&h);
    h.step(EngineInput::Command(Command::PauseSession));
    checkpoint(&h);
    h.step(EngineInput::Command(Command::ResumeSession));
    h.grade(graded(VerdictKind::Incorrect, None, &["m2"]), 50);
    checkpoint(&h);
    h.tutor(question("Q about later?"));
    h.grade(graded(VerdictKind::Correct, None, &["m1"]), 90);
    checkpoint(&h);
    assert!(h.state().completed);

    for (len, expected) in &snapshots {
        let replayed = ReviewSessionState::replay(&h.events[..*len]).unwrap();
        assert_eq!(&replayed, expected, "prefix of {len} events");
    }
    assert_eq!(ReviewSessionState::replay(&h.events).unwrap(), *h.state());
    assert_eq!(
        h.state().misconceptions,
        vec!["m1".to_owned(), "m2".to_owned()],
        "misconceptions are deduplicated in first-seen order"
    );
}

#[test]
fn replay_rejects_bad_logs() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    h.tutor(question("Q about top?"));

    assert!(matches!(
        ReviewSessionState::replay(&[]),
        Err(EngineError::Replay(_))
    ));

    let mut gap = h.events.clone();
    gap[1].seq = intersect_domain::EventSeq::new(5);
    assert!(matches!(
        ReviewSessionState::replay(&gap),
        Err(EngineError::NonContiguousSeq { .. })
    ));

    let mut bad_schema = h.events.clone();
    bad_schema[0].schema_version = 99;
    assert_eq!(
        ReviewSessionState::replay(&bad_schema),
        Err(EngineError::UnsupportedSchemaVersion(99))
    );

    // Skipping the first event leaves a log that does not begin with the review start.
    let mut renumbered = h.events[1..].to_vec();
    renumbered[0].seq = intersect_domain::EventSeq::new(1);
    assert!(matches!(
        ReviewSessionState::replay(&renumbered),
        Err(EngineError::Replay(_))
    ));
}

#[test]
fn deep_study_replay_rejects_a_review_log() {
    let mut h = Harness::new(chain_with_only_top_due());
    h.start(false);
    h.tutor(question("Q about top?"));
    let err = SessionState::replay(&h.events).unwrap_err();
    assert!(matches!(err, EngineError::Replay(_)), "{err:?}");
}
