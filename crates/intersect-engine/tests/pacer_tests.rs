//! Block pacer, FSRS wiring, upward attribution, surprise reviews, repair frames, FlawSpotter
//! and debriefs, driven through `reduce` with scripted tutor turns and an advancing clock.

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, AssessmentVerdict, CheckKind, CodeSpan, Command, ConfidencePct,
    DomainEvent, Effect, EventEnvelope, FlawSpotterArtifact, FsrsRating, FsrsState,
    MappedCurriculum, MasteryLevel, PrerequisiteWeight, ProposedSubskill, ReviewCredit,
    RuntimeEvent, SchedulerConfig, SemanticSurface, SessionId, SessionStage, SkillDag, Subskill,
    SubskillId, Topic, TopicId, TrackPhase, TurnMode, TutorTurnOutput, UserSubmission,
    VaultMutation, VerdictKind,
};
use intersect_engine::{
    EngineError, EngineInput, ReduceOutput, SessionState, ValidationError, reduce, retrievability,
};
use proptest::prelude::*;

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

/// Confident enough to count as evidence (>= 50) yet below the Easy cutoff (85).
const GOOD_CONF: u8 = 70;
/// At or above the Easy cutoff.
const EASY_CONF: u8 = 90;

fn sid(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

const TERMS: &str = "terms-and-clocks";
const ELECTION: &str = "leader-election";
const REPLICATION: &str = "log-replication";

fn prompt_surface(q: &str) -> SemanticSurface {
    SemanticSurface::PromptAndReasonSurface {
        prompt_markdown: q.to_owned(),
        scaffold_card: None,
        explanation_card: None,
        timer_seconds: None,
        hint_locked: false,
    }
}

/// A four-skill chain: terms-and-clocks -> leader-election -> log-replication -> safety-commit-rule.
fn chain_curriculum() -> MappedCurriculum {
    let w = PrerequisiteWeight::new(0.7).unwrap();
    let node = |id: &str, title: &str, prereq: Option<&str>| ProposedSubskill {
        id: sid(id),
        title: title.into(),
        prerequisites: prereq.map(sid).into_iter().collect(),
        prerequisite_weights: prereq
            .map(|p| (sid(p), w))
            .into_iter()
            .collect::<BTreeMap<_, _>>(),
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
            node(
                "safety-commit-rule",
                "Safety Commit Rule",
                Some(REPLICATION),
            ),
        ],
        overview_markdown: "Raft consensus overview".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

fn dag_from(curr: &MappedCurriculum, target: MasteryLevel) -> SkillDag {
    let mut dag = SkillDag::new();
    dag.topics.insert(
        curr.topic_id.clone(),
        Topic {
            id: curr.topic_id.clone(),
            title: curr.title.clone(),
            target_level: target,
            subskills: curr.subskills.iter().map(|s| s.id.clone()).collect(),
            parent_topic: None,
            overview_markdown: curr.overview_markdown.clone(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
        },
    );
    for p in &curr.subskills {
        dag.subskills.insert(
            p.id.clone(),
            Subskill {
                id: p.id.clone(),
                title: p.title.clone(),
                topics: vec![curr.topic_id.clone()],
                mastery_level: MasteryLevel::UNSEEN,
                target_level: target,
                prerequisites: p.prerequisites.clone(),
                prerequisite_weights: p.prerequisite_weights.clone(),
                fsrs: FsrsState::default(),
                evidence_at_current_level: Vec::new(),
                last_applied_events: BTreeMap::new(),
                notes_markdown: String::new(),
                source_anchors: Vec::new(),
            },
        );
    }
    dag
}

/// Seeds a skill's mastery level and, when given, a past review `(stability, days ago)`.
fn seed(dag: &mut SkillDag, id: &str, level: u8, review: Option<(f64, i64)>) {
    let sub = dag.subskills.get_mut(&sid(id)).unwrap();
    sub.mastery_level = MasteryLevel::new(level).unwrap();
    if let Some((stability, days_ago)) = review {
        let last = t0() - Duration::days(days_ago);
        sub.fsrs = FsrsState {
            stability,
            difficulty: 5.0,
            last_reviewed: Some(last),
            due: Some(last + Duration::days(stability.ceil() as i64)),
        };
    }
}

fn verdict(kind: VerdictKind) -> AssessmentVerdict {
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

fn prompt_submission(answer: &str, confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "reasoning about quorums and terms".into(),
        final_answer: answer.to_owned(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

fn apply_mutations(dag: &mut SkillDag, effects: &[Effect]) {
    for effect in effects {
        let Effect::PersistVaultMutation { mutation } = effect else {
            continue;
        };
        match mutation {
            VaultMutation::ApplyMasteryUpdate {
                subskill_id,
                after_level,
                evidence_added,
                evidence_cleared,
                ..
            } => {
                if let Some(sub) = dag.subskills.get_mut(subskill_id) {
                    sub.mastery_level = *after_level;
                    if *evidence_cleared {
                        sub.evidence_at_current_level.clear();
                    } else if let Some(ev) = evidence_added {
                        sub.evidence_at_current_level.push(ev.clone());
                    }
                }
            }
            VaultMutation::ApplyFsrsUpdate {
                subskill_id, after, ..
            } => {
                if let Some(sub) = dag.subskills.get_mut(subskill_id) {
                    sub.fsrs = after.clone();
                }
            }
            _ => {}
        }
    }
}

struct Invocation {
    subskill_id: Option<SubskillId>,
    turn_mode: TurnMode,
    stage: SessionStage,
    synthesis_targets: Vec<SubskillId>,
}

fn invocation(effects: &[Effect]) -> Option<Invocation> {
    effects.iter().find_map(|e| match e {
        Effect::InvokeTutorAgent {
            subskill_id,
            turn_mode,
            stage,
            synthesis_targets,
            ..
        } => Some(Invocation {
            subskill_id: subskill_id.clone(),
            turn_mode: *turn_mode,
            stage: *stage,
            synthesis_targets: synthesis_targets.clone(),
        }),
        _ => None,
    })
}

fn name(env: &EventEnvelope) -> String {
    let text = format!("{:?}", env.event);
    text.split([' ', '{']).next().unwrap_or_default().to_owned()
}

fn has_event(events: &[EventEnvelope], event_name: &str) -> bool {
    events.iter().any(|e| name(e) == event_name)
}

fn fsrs_updates(events: &[EventEnvelope]) -> Vec<(SubskillId, ReviewCredit)> {
    events
        .iter()
        .filter_map(|e| match &e.event {
            DomainEvent::FsrsUpdated {
                subskill_id,
                credit,
                ..
            } => Some((subskill_id.clone(), credit.clone())),
            _ => None,
        })
        .collect()
}

fn explicit(rating: FsrsRating) -> ReviewCredit {
    ReviewCredit::Explicit { rating }
}

/// One `FsrsUpdated` event pairs with exactly one `ApplyFsrsUpdate` mutation carrying its seq.
fn assert_fsrs_effects_match(out: &ReduceOutput) {
    let from_events: Vec<_> = out
        .events
        .iter()
        .filter(|e| matches!(e.event, DomainEvent::FsrsUpdated { .. }))
        .map(|e| e.seq)
        .collect();
    let from_effects: Vec<_> = out
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyFsrsUpdate { seq, .. },
            } => Some(*seq),
            _ => None,
        })
        .collect();
    assert_eq!(
        from_events, from_effects,
        "one FSRS mutation per FsrsUpdated"
    );
}

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

/// Drives `reduce` the way the runtime does: it keeps the log, mirrors vault mutations into the
/// DAG, advances the clock on request, and checks after every step that replaying the log
/// reproduces the reducer's state.
struct Harness {
    state: SessionState,
    dag: SkillDag,
    log: Vec<EventEnvelope>,
    now: DateTime<Utc>,
    last: ReduceOutput,
    /// Authored effects the reducer emitted, in order: "flaw", "sandbox", "excerpt".
    authored: Vec<&'static str>,
}

impl Harness {
    /// Runs the session through the diagnostic and stops in PlacementReview. `seed_dag` shapes
    /// the vault before placement is confirmed.
    fn start(
        target: MasteryLevel,
        scheduler: SchedulerConfig,
        seed_dag: impl FnOnce(&mut SkillDag),
    ) -> Self {
        Self::start_gated(target, scheduler, true, seed_dag)
    }

    /// Like `start` but lets a test forbid code-bearing authored surfaces.
    fn start_gated(
        target: MasteryLevel,
        scheduler: SchedulerConfig,
        allow_code_exercises: bool,
        seed_dag: impl FnOnce(&mut SkillDag),
    ) -> Self {
        let curr = chain_curriculum();
        let empty = SkillDag::new();
        let out = reduce(
            None,
            &empty,
            EngineInput::Command(Command::StartTrack {
                session_id: SessionId::new("pacer-session").unwrap(),
                topic_prompt: "Raft Consensus".into(),
                target_level: target,
                reveal_threshold: 2,
                ambiguous_intent: false,
                allow_code_exercises,
                scheduler,
                source_ids: Vec::new(),
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            }),
            t0(),
        )
        .unwrap();
        let mut dag = dag_from(&curr, target);
        seed_dag(&mut dag);
        let mut harness = Harness {
            state: out.state.clone(),
            dag: empty,
            log: out.events.clone(),
            now: t0(),
            last: out,
            authored: Vec::new(),
        };
        harness.run(EngineInput::Runtime(RuntimeEvent::CurriculumMapped {
            curriculum: curr,
        }));
        harness.dag = dag;
        harness.tutor(tutor_turn(None, "What does a Raft term number represent?"));
        for _ in 0..harness.state.diagnostic_target_turns {
            harness.submit(30);
            harness.tutor(tutor_turn(
                Some(verdict(VerdictKind::Incorrect)),
                "Next diagnostic question?",
            ));
        }
        assert_eq!(harness.state.phase, TrackPhase::PlacementReview);
        harness
    }

    fn try_run(&mut self, input: EngineInput) -> Result<ReduceOutput, EngineError> {
        let out = reduce(Some(&self.state), &self.dag, input, self.now)?;
        self.log.extend(out.events.clone());
        self.state = out.state.clone();
        apply_mutations(&mut self.dag, &out.effects);
        assert_fsrs_effects_match(&out);
        // The effect the reducer asks for is exactly what a resumed runtime derives from state.
        if let Some(effect) = out
            .effects
            .iter()
            .find(|e| matches!(e, Effect::InvokeTutorAgent { .. }))
        {
            assert_eq!(
                *effect,
                intersect_engine::tutor_effect(&self.state, None, 0)
            );
        }
        // A surprise review never shows in the header, and repairs never nest past two frames.
        if self.state.surprise.is_some() {
            assert_ne!(
                self.state.active_view.header.turn_mode,
                TurnMode::SurpriseReview
            );
        }
        assert!(self.state.repair_stack.len() <= intersect_engine::MAX_REPAIR_DEPTH);
        for effect in &out.effects {
            match effect {
                Effect::AuthorArtifact { .. } => self.authored.push("flaw"),
                Effect::AuthorSandboxExercise { .. } => self.authored.push("sandbox"),
                Effect::AuthorExcerptInterrogation { .. } => self.authored.push("excerpt"),
                _ => {}
            }
        }
        self.last = out.clone();
        let replayed = SessionState::replay(&self.log).expect("log must replay");
        assert_eq!(replayed, self.state, "replay must equal the reducer state");
        Ok(out)
    }

    fn run(&mut self, input: EngineInput) -> ReduceOutput {
        self.try_run(input).expect("reduce must accept the input")
    }

    fn later(&mut self, days: i64) {
        self.now += Duration::days(days);
    }

    fn confirm(&mut self, focus: Option<&str>) -> ReduceOutput {
        self.run(EngineInput::Command(Command::ConfirmPlacement {
            override_focus: focus.map(sid),
        }))
    }

    fn submit(&mut self, confidence: u8) -> ReduceOutput {
        self.run(EngineInput::Command(Command::SubmitAnswer {
            submission: prompt_submission("a considered answer", confidence),
        }))
    }

    fn tutor(&mut self, output: TutorTurnOutput) -> ReduceOutput {
        self.run(EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(output),
        }))
    }

    /// The tutor's question when no submission is waiting for a verdict.
    fn opener(&mut self) -> ReduceOutput {
        self.tutor(tutor_turn(None, "Here is your next question."))
    }

    /// A learner answer followed by the tutor's verdict turn. Returns the verdict turn's output.
    fn answer(&mut self, kind: VerdictKind, confidence: u8) -> ReduceOutput {
        self.answer_with(verdict(kind), confidence)
    }

    fn answer_with(&mut self, v: AssessmentVerdict, confidence: u8) -> ReduceOutput {
        self.submit(confidence);
        self.tutor(tutor_turn(Some(v), "And the follow-up question?"))
    }

    fn view_header(&self) -> &intersect_domain::WorkspaceHeader {
        &self.state.active_view.header
    }

    fn debrief(&self) -> &intersect_domain::DebriefSummary {
        match &self.state.active_view.surface {
            SemanticSurface::SessionDebriefSurface {
                debrief,
                track_completed,
            } => {
                assert!(
                    !track_completed,
                    "a block debrief does not complete the track"
                );
                debrief
            }
            other => panic!("expected a block debrief, got {other:?}"),
        }
    }
}

fn sched(f: impl FnOnce(&mut SchedulerConfig)) -> SchedulerConfig {
    let mut cfg = SchedulerConfig::default();
    f(&mut cfg);
    cfg
}

/// terms-and-clocks mastered but decayed; leader-election at Guided is the frontier.
fn decayed_root_guided_frontier(dag: &mut SkillDag) {
    seed(dag, TERMS, 4, Some((2.0, 10)));
    seed(dag, ELECTION, 2, None);
}

// ---------------------------------------------------------------------------------------------
// Scheduler pinning
// ---------------------------------------------------------------------------------------------

#[test]
fn start_track_pins_the_scheduler_in_session_started() {
    let custom = sched(|c| {
        c.desired_retention = 0.85;
        c.cold_recall_max = 1;
    });
    let out = reduce(
        None,
        &SkillDag::new(),
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("pin").unwrap(),
            topic_prompt: "Raft Consensus".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            ambiguous_intent: false,
            allow_code_exercises: true,
            scheduler: custom.clone(),
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        t0(),
    )
    .unwrap();
    assert!(matches!(
        &out.events[0].event,
        DomainEvent::SessionStarted { scheduler, .. } if *scheduler == custom
    ));
    assert_eq!(out.state.scheduler, custom);
}

// ---------------------------------------------------------------------------------------------
// A full block through four stages
// ---------------------------------------------------------------------------------------------

#[test]
fn full_block_runs_cold_recall_frontier_climb_synthesis_and_debrief() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.frontier_turn_budget = 3),
        decayed_root_guided_frontier,
    );

    // Placement opens block 1 on cold recall: the decayed root is due, the frontier is election.
    let out = h.confirm(None);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::StudyBlockStarted { block: 1, cold_recall_queue, frontier_targets, .. }
            if *cold_recall_queue == vec![sid(TERMS)] && *frontier_targets == vec![sid(ELECTION)]
    )));
    assert_eq!(h.state.phase, TrackPhase::DeepStudySession);
    assert_eq!(h.state.stage, SessionStage::ColdRecall);
    assert_eq!(h.view_header().stage, SessionStage::ColdRecall);
    assert_eq!(h.view_header().visible_focus, Some(sid(TERMS)));
    let ask = invocation(&out.effects).expect("tutor is asked for the cold item");
    assert_eq!(ask.stage, SessionStage::ColdRecall);
    assert_eq!(ask.subskill_id, Some(sid(TERMS)));
    assert!(ask.synthesis_targets.is_empty());

    // Cold recall turns carry no hints: a scaffold is rejected outright.
    let mut scaffolded = tutor_turn(None, "A cold question.");
    scaffolded.scaffold_markdown = Some("think about terms".into());
    assert!(matches!(
        h.try_run(EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(scaffolded),
        })),
        Err(EngineError::Validation(
            ValidationError::ScaffoldNotAllowedInStage {
                stage: SessionStage::ColdRecall
            }
        ))
    ));
    h.opener();
    match &h.state.active_view.surface {
        SemanticSurface::PromptAndReasonSurface { hint_locked, .. } => assert!(*hint_locked),
        other => panic!("unexpected surface {other:?}"),
    }

    // One assessed turn clears the cold item and moves the block to the frontier.
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Good))]
    );
    assert!(has_event(&out.events, "StageAdvanced"));
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
    let ask = invocation(&out.effects).expect("tutor opens the frontier");
    assert_eq!(ask.stage, SessionStage::FrontierClimb);
    assert_eq!(ask.subskill_id, Some(sid(ELECTION)));
    h.opener();

    // Frontier turn 1: first review of the day. Turn 2: same UTC day, so no FSRS event.
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(ELECTION), explicit(FsrsRating::Good))]
    );
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    assert!(fsrs_updates(&out.events).is_empty());
    assert_eq!(
        h.dag.subskills[&sid(ELECTION)].mastery_level,
        MasteryLevel::DEVELOPING
    );
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);

    // Turn 3 spends the frontier budget: the climb ends and synthesis begins.
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::StageAdvanced { next_stage: SessionStage::CompressedSynthesis, synthesis_items, .. }
            if *synthesis_items == vec![vec![sid(ELECTION)]]
    )));
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);
    let ask = invocation(&out.effects).expect("tutor writes the synthesis question");
    assert_eq!(ask.stage, SessionStage::CompressedSynthesis);
    assert_eq!(ask.synthesis_targets, vec![sid(ELECTION)]);
    h.opener();

    // The single synthesis item closes the block with a debrief.
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    assert!(has_event(&out.events, "BlockDebriefed"));
    assert_eq!(h.state.stage, SessionStage::Debrief);
    assert_eq!(h.state.phase, TrackPhase::DeepStudySession);
    assert!(!h.state.paused);
    let debrief = h.debrief();
    assert_eq!(debrief.frontier_gains.len(), 1);
    assert!(debrief.frontier_gains[0].starts_with(ELECTION));
    assert_eq!(h.view_header().stage, SessionStage::Debrief);
    assert!(
        invocation(&out.effects).is_none(),
        "nobody is asked anything in a debrief"
    );

    // The whole log replays to the same state, with contiguous sequence numbers.
    for (i, env) in h.log.iter().enumerate() {
        assert_eq!(env.seq.as_u64(), i as u64 + 1);
    }
    assert_eq!(SessionState::replay(&h.log).unwrap(), h.state);
}

#[test]
fn same_utc_day_second_review_emits_no_fsrs_update_and_next_day_does() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
    h.opener();

    let first = h.answer(VerdictKind::Correct, 85);
    assert!(
        fsrs_updates(&first.events)
            .iter()
            .any(|(id, _)| *id == sid(ELECTION))
    );
    let second = h.answer(VerdictKind::Correct, 85);
    assert!(
        fsrs_updates(&second.events).is_empty(),
        "one review per skill per UTC day"
    );
    h.later(1);
    let third = h.answer(VerdictKind::Correct, 85);
    assert_eq!(
        fsrs_updates(&third.events)
            .iter()
            .filter(|(id, _)| *id == sid(ELECTION))
            .count(),
        1
    );
}

#[test]
fn confident_unprompted_correct_answers_rate_easy_and_fan_out() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    let out = h.answer(VerdictKind::Correct, EASY_CONF);
    let updates = fsrs_updates(&out.events);
    assert_eq!(updates[0], (sid(ELECTION), explicit(FsrsRating::Easy)));
    assert!(
        matches!(updates[1].1, ReviewCredit::Implicit { .. }),
        "Easy also fans out"
    );
}

#[test]
fn incorrect_rates_again_and_a_scaffolded_correct_answer_rates_hard() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        |dag| seed(dag, TERMS, 1, None),
    );
    h.confirm(None);
    assert_eq!(h.state.turn_mode, TurnMode::MicroScaffold);

    // The opening question carries the one allowed scaffold.
    let mut opening = tutor_turn(None, "Here is your first question.");
    opening.scaffold_markdown = Some("Think about what a term orders.".into());
    h.tutor(opening);

    // A correct answer inside the hint window is assisted, so it earns Hard, never Good or Easy.
    let out = h.answer(VerdictKind::Correct, EASY_CONF);
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Hard))]
    );

    // A wrong answer on a later day is Again.
    h.later(1);
    let out = h.answer(VerdictKind::Incorrect, 85);
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Again))]
    );
}

#[test]
fn a_held_devils_advocate_defers_the_rating_until_it_resolves() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();

    // A low-confidence correct answer is held: no credit and no FSRS event yet.
    let out = h.answer(VerdictKind::Correct, 30);
    assert!(has_event(&out.events, "DevilsAdvocateHeld"));
    assert!(fsrs_updates(&out.events).is_empty());
    assert_eq!(h.state.turn_mode, TurnMode::DevilsAdvocate);
    assert!(h.state.awaiting_tutor_turn);

    // The new mode owes an opener before the learner can defend the held claim.
    h.opener();

    // The defence resolves it, and the deferred review lands then.
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    assert!(has_event(&out.events, "DevilsAdvocateResolved"));
    assert_eq!(
        fsrs_updates(&out.events)[0].0,
        sid(ELECTION),
        "the rating is recorded when the hold resolves"
    );
}

// ---------------------------------------------------------------------------------------------
// Cold recall failure
// ---------------------------------------------------------------------------------------------

#[test]
fn cold_recall_failure_demotes_records_again_and_joins_synthesis() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.frontier_turn_budget = 1),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();

    let out = h.answer(VerdictKind::Incorrect, 85);

    // Demoted one level, rated Again, no prerequisite detour and no repair frame.
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
            if *subskill_id == sid(TERMS)
                && *before_level == MasteryLevel::INDEPENDENT
                && *after_level == MasteryLevel::DEVELOPING
    )));
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Again))]
    );
    assert!(!has_event(&out.events, "RepairPushed"));
    assert_ne!(h.state.turn_mode, TurnMode::PrereqCheck);
    assert!(h.state.repair_stack.is_empty());
    assert_eq!(h.state.pacer.cold_failures, vec![sid(TERMS)]);

    // The block carries on to the frontier and the failure surfaces again in synthesis.
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
    h.opener();
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::StageAdvanced { next_stage: SessionStage::CompressedSynthesis, synthesis_items, .. }
            if *synthesis_items == vec![vec![sid(ELECTION)], vec![sid(TERMS)]]
    )));
    let ask = invocation(&out.effects).unwrap();
    assert_eq!(ask.synthesis_targets, vec![sid(ELECTION)]);
}

#[test]
fn cold_recall_asks_one_assessed_turn_per_item_lowest_retrievability_first() {
    let mut h = Harness::start(MasteryLevel::INDEPENDENT, sched(|_| {}), |dag| {
        seed(dag, TERMS, 4, Some((2.0, 10)));
        seed(dag, ELECTION, 4, Some((1.0, 10)));
        seed(dag, REPLICATION, 2, None);
    });
    let out = h.confirm(None);
    let queue = out
        .events
        .iter()
        .find_map(|e| match &e.event {
            DomainEvent::StudyBlockStarted {
                cold_recall_queue, ..
            } => Some(cold_recall_queue.clone()),
            _ => None,
        })
        .unwrap();
    // Election decayed further (lower stability), so it is asked first.
    assert_eq!(queue, vec![sid(ELECTION), sid(TERMS)]);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));

    h.opener();
    let out = h.answer(VerdictKind::Correct, 85);
    assert_eq!(
        h.state.stage,
        SessionStage::ColdRecall,
        "second item still to ask"
    );
    assert_eq!(h.state.active_subskill, Some(sid(TERMS)));
    assert_eq!(
        invocation(&out.effects).unwrap().subskill_id,
        Some(sid(TERMS))
    );
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
}

#[test]
fn cold_recall_queue_is_capped_by_cold_recall_max() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 1),
        |dag| {
            seed(dag, TERMS, 4, Some((2.0, 10)));
            seed(dag, ELECTION, 4, Some((1.0, 10)));
            seed(dag, REPLICATION, 2, None);
        },
    );
    let out = h.confirm(None);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::StudyBlockStarted { cold_recall_queue, .. }
            if *cold_recall_queue == vec![sid(ELECTION)]
    )));
}

// ---------------------------------------------------------------------------------------------
// Synthesis failure: attribution, repair, return
// ---------------------------------------------------------------------------------------------

#[test]
fn synthesis_failure_routes_through_prereq_check_repair_and_back_to_the_origin() {
    // FIRe is disabled so the decayed root is still due when synthesis is built.
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.frontier_turn_budget = 1;
            c.fire_min_credit = 1.0;
        }),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
    h.opener();

    let out = h.answer(VerdictKind::Correct, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::StageAdvanced { next_stage: SessionStage::CompressedSynthesis, synthesis_items, .. }
            if *synthesis_items == vec![vec![sid(ELECTION), sid(TERMS)]]
    )));
    assert_eq!(
        invocation(&out.effects).unwrap().synthesis_targets,
        vec![sid(ELECTION), sid(TERMS)]
    );
    h.opener();

    // The synthesis answer fails and names the decayed root: a prerequisite check follows.
    h.later(1);
    let mut miss = verdict(VerdictKind::Incorrect);
    miss.suspected_weak_prereq = Some(sid(TERMS));
    miss.detected_misconceptions = vec!["terms reset on restart".into()];
    let out = h.answer_with(miss, 85);
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(ELECTION), explicit(FsrsRating::Again))]
    );
    assert_eq!(h.state.turn_mode, TurnMode::PrereqCheck);
    assert_eq!(h.state.active_subskill, Some(sid(TERMS)));
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);
    let ask = invocation(&out.effects).unwrap();
    assert_eq!(ask.turn_mode, TurnMode::PrereqCheck);
    assert_eq!(ask.subskill_id, Some(sid(TERMS)));
    h.opener();

    // The prerequisite check fails: demote, Again, and a repair frame remembers the origin.
    let out = h.answer(VerdictKind::Incorrect, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
            if *subskill_id == sid(TERMS)
                && *before_level == MasteryLevel::INDEPENDENT
                && *after_level == MasteryLevel::DEVELOPING
    )));
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Again))]
    );
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::RepairPushed { origin, repair, restore_level }
            if *origin == sid(ELECTION)
                && *repair == sid(TERMS)
                && *restore_level == MasteryLevel::INDEPENDENT
    )));
    assert_eq!(h.state.repair_stack.len(), 1);
    assert_eq!(h.state.active_subskill, Some(sid(TERMS)));
    assert_eq!(h.state.turn_mode, TurnMode::Normal);

    // Focus stays on the repair until mastery is back at the level it had before demotion.
    h.answer(VerdictKind::Correct, 85);
    assert_eq!(
        h.state.repair_stack.len(),
        1,
        "one correct answer is not enough"
    );
    assert_eq!(h.state.active_subskill, Some(sid(TERMS)));
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::RepairPopped { origin } if *origin == sid(ELECTION)
    )));
    assert!(h.state.repair_stack.is_empty());
    assert_eq!(
        h.dag.subskills[&sid(TERMS)].mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);

    // The interrupted synthesis item is asked again, then the block closes.
    let ask = invocation(&out.effects).expect("the synthesis item is re-asked");
    assert_eq!(ask.stage, SessionStage::CompressedSynthesis);
    assert_eq!(ask.synthesis_targets, vec![sid(ELECTION), sid(TERMS)]);
    h.opener();
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(has_event(&out.events, "BlockDebriefed"));
    assert_eq!(
        h.debrief().newly_recorded_misconceptions,
        vec!["terms reset on restart".to_owned()]
    );
}

#[test]
fn passing_the_prereq_check_rates_good_and_returns_without_a_repair() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.frontier_turn_budget = 1;
            c.fire_min_credit = 1.0;
        }),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    h.opener();
    h.later(1);
    let mut miss = verdict(VerdictKind::Incorrect);
    miss.suspected_weak_prereq = Some(sid(TERMS));
    h.answer_with(miss, 85);
    assert_eq!(h.state.turn_mode, TurnMode::PrereqCheck);
    h.opener();

    let out = h.answer(VerdictKind::Correct, 85);
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Good))]
    );
    assert!(!has_event(&out.events, "RepairPushed"));
    assert!(h.state.repair_stack.is_empty());
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);
    assert_ne!(h.state.turn_mode, TurnMode::PrereqCheck);
    assert_eq!(
        invocation(&out.effects).unwrap().synthesis_targets,
        vec![sid(ELECTION), sid(TERMS)]
    );
}

#[test]
fn synthesis_failure_without_a_nomination_picks_the_weakest_member() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.frontier_turn_budget = 1;
            c.fire_min_credit = 1.0;
        }),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    h.opener();
    h.later(1);

    // The verdict names nothing, so the engine nominates the lowest-retrievability member.
    h.answer(VerdictKind::Incorrect, 85);
    assert_eq!(h.state.turn_mode, TurnMode::PrereqCheck);
    assert_eq!(h.state.active_subskill, Some(sid(TERMS)));
}

#[test]
fn a_full_repair_stack_demotes_without_pushing_and_keeps_focus() {
    // safety -> replication -> election -> terms: each failed prerequisite check goes one frame
    // deeper. The third failed check meets a full stack.
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.surprise_interval_min = 50;
            c.surprise_interval_max = 50;
        }),
        |dag| {
            seed(dag, TERMS, 4, None);
            seed(dag, ELECTION, 4, None);
            seed(dag, REPLICATION, 4, None);
            seed(dag, "safety-commit-rule", 2, None);
        },
    );
    h.confirm(None);
    assert_eq!(h.state.active_subskill, Some(sid("safety-commit-rule")));
    h.opener();

    let blames = |prereq: &str| {
        let mut v = verdict(VerdictKind::Incorrect);
        v.suspected_weak_prereq = Some(sid(prereq));
        v
    };

    // safety fails, blames replication; the check fails: frame 1.
    h.answer_with(blames(REPLICATION), 85);
    assert_eq!(h.state.turn_mode, TurnMode::PrereqCheck);
    h.opener();
    h.answer(VerdictKind::Incorrect, 85);
    assert_eq!(h.state.repair_stack.len(), 1);
    assert_eq!(h.state.active_subskill, Some(sid(REPLICATION)));

    // replication fails, blames election; the check fails: frame 2.
    h.answer_with(blames(ELECTION), 85);
    assert_eq!(h.state.turn_mode, TurnMode::PrereqCheck);
    h.opener();
    h.answer(VerdictKind::Incorrect, 85);
    assert_eq!(h.state.repair_stack.len(), 2);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));

    // election fails, blames terms; the check fails against a full stack.
    h.answer_with(blames(TERMS), 85);
    assert_eq!(h.state.turn_mode, TurnMode::PrereqCheck);
    h.opener();
    let out = h.answer(VerdictKind::Incorrect, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
            if *subskill_id == sid(TERMS)
                && *before_level == MasteryLevel::INDEPENDENT
                && *after_level == MasteryLevel::DEVELOPING
    )));
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Again))]
    );
    assert!(!has_event(&out.events, "RepairPushed"));
    assert_eq!(
        h.state.repair_stack.len(),
        intersect_engine::MAX_REPAIR_DEPTH
    );
    assert_eq!(
        h.state.active_subskill,
        Some(sid(ELECTION)),
        "focus stays where the detour began"
    );
    assert_eq!(h.state.turn_mode, TurnMode::Normal);
}

// ---------------------------------------------------------------------------------------------
// Surprise reviews
// ---------------------------------------------------------------------------------------------

fn surprise_harness() -> Harness {
    Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.surprise_interval_min = 1;
            c.surprise_interval_max = 1;
            // FIRe off: an implicit refresh earlier the same day would absorb the target's review.
            c.fire_min_credit = 1.0;
        }),
        decayed_root_guided_frontier,
    )
}

fn assert_stealth(h: &Harness, banner: &str) {
    let header = h.view_header();
    assert_eq!(header.visible_focus, Some(sid(banner)));
    assert_ne!(header.turn_mode, TurnMode::SurpriseReview);
}

/// Every committed view in `events` keeps the banner focus and never shows SurpriseReview.
fn assert_committed_views_stealthy(events: &[EventEnvelope], banner: &str) {
    for env in events {
        if let DomainEvent::TutorTurnCommitted { view, .. } = &env.event {
            assert_eq!(view.header.visible_focus, Some(sid(banner)));
            assert_ne!(view.header.turn_mode, TurnMode::SurpriseReview);
        }
    }
}

#[test]
fn surprise_review_is_stealth_and_a_pass_returns_silently() {
    let mut h = surprise_harness();
    h.confirm(None);
    h.opener();

    // The first assessed frontier turn reaches the interval: a surprise starts on the old banner.
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::SurpriseReviewStarted { target, .. } if *target == sid(TERMS)
    )));
    let ask = invocation(&out.effects).unwrap();
    assert_eq!(ask.turn_mode, TurnMode::SurpriseReview);
    assert_eq!(ask.subskill_id, Some(sid(TERMS)));
    assert_eq!(ask.stage, SessionStage::FrontierClimb);
    assert_eq!(
        h.state.pacer.turns_since_surprise, 0,
        "the counter resets on start"
    );
    assert_stealth(&h, ELECTION);
    assert_committed_views_stealthy(&out.events, ELECTION);
    let before = h.state.active_view.clone();

    // The surprise question appears under the unchanged banner.
    let out = h.opener();
    assert_stealth(&h, ELECTION);
    assert_committed_views_stealthy(&out.events, ELECTION);
    assert_eq!(h.view_header().stage, SessionStage::FrontierClimb);

    // A pass: Good review plus unprompted evidence at the target's level, then a silent return.
    let out = h.answer(VerdictKind::Correct, 85);
    assert_committed_views_stealthy(&out.events, ELECTION);
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Good))]
    );
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::MasteryUpdated { subskill_id, after_level, evidence_added: Some(ev), .. }
            if *subskill_id == sid(TERMS)
                && ev.unprompted
                && ev.level == MasteryLevel::INDEPENDENT
                && *after_level == MasteryLevel::INDEPENDENT
    )));
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::SurpriseReviewResolved { target, passed: true } if *target == sid(TERMS)
    )));
    assert!(!has_event(&out.events, "RepairPushed"));
    assert!(h.state.surprise.is_none());
    assert!(h.state.repair_stack.is_empty());
    assert_eq!(
        h.state.active_view.surface, before.surface,
        "silent return to the old question"
    );
    assert_eq!(h.state.active_view.header, before.header);
    assert!(
        h.state.active_view.last_feedback.is_none(),
        "a passing surprise review never leaks feedback into the restored view"
    );
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
    assert_eq!(h.state.turn_mode, TurnMode::Normal);
    assert_eq!(
        h.state.pacer.frontier_turns_used, 1,
        "a surprise is not a frontier turn"
    );
    assert_eq!(h.state.pacer.turns_since_surprise, 0);

    // The next real frontier answer is assessed against the old skill.
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(
        fsrs_updates(&out.events)
            .iter()
            .all(|(id, _)| *id != sid(TERMS))
    );
}

#[test]
fn surprise_review_failure_demotes_pushes_repair_and_moves_the_banner() {
    let mut h = surprise_harness();
    h.confirm(None);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    h.opener();
    assert_stealth(&h, ELECTION);

    let out = h.answer(VerdictKind::Incorrect, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
            if *subskill_id == sid(TERMS)
                && *before_level == MasteryLevel::INDEPENDENT
                && *after_level == MasteryLevel::DEVELOPING
    )));
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Again))]
    );
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::SurpriseReviewResolved { target, passed: false } if *target == sid(TERMS)
    )));
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::RepairPushed { origin, repair, restore_level }
            if *origin == sid(ELECTION)
                && *repair == sid(TERMS)
                && *restore_level == MasteryLevel::INDEPENDENT
    )));
    assert!(h.state.surprise.is_none());
    assert_eq!(h.state.repair_stack.len(), 1);
    assert_eq!(h.state.active_subskill, Some(sid(TERMS)));
    assert_eq!(
        h.view_header().visible_focus,
        Some(sid(TERMS)),
        "the banner follows focus"
    );

    // Regaining the old level pops the frame and returns to the origin.
    h.answer(VerdictKind::Correct, 85);
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::RepairPopped { origin } if *origin == sid(ELECTION)
    )));
    assert!(h.state.repair_stack.is_empty());
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
}

#[test]
fn surprise_never_targets_the_active_or_a_frontier_skill_and_needs_mastery() {
    // Terms is unseen (mastery 0): it cannot be surprised, so no surprise starts at all.
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.surprise_interval_min = 1;
            c.surprise_interval_max = 1;
        }),
        |dag| seed(dag, ELECTION, 2, None),
    );
    h.confirm(Some(ELECTION));
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    assert!(h.state.surprise.is_none());
}

#[test]
fn surprise_is_not_scheduled_outside_the_frontier_climb() {
    // The interval is one turn, so any frontier turn would start a surprise. Cold recall,
    // the turn that ends the climb, and synthesis never do.
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.surprise_interval_min = 1;
            c.surprise_interval_max = 1;
            c.frontier_turn_budget = 1;
        }),
        |dag| {
            seed(dag, TERMS, 4, Some((2.0, 10)));
            seed(dag, ELECTION, 3, Some((1.0, 10)));
            seed(dag, REPLICATION, 2, None);
        },
    );
    h.confirm(None);
    assert_eq!(h.state.stage, SessionStage::ColdRecall);
    for _ in 0..2 {
        h.opener();
        h.answer(VerdictKind::Correct, 85);
        assert!(h.state.surprise.is_none());
    }
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);
    assert!(h.state.surprise.is_none());
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    assert_eq!(h.state.stage, SessionStage::Debrief);
    assert!(h.state.surprise.is_none());
}

fn just_tell_me_output() -> TutorTurnOutput {
    let mut out = tutor_turn(None, "Fresh-angle retest for `leader-election`.");
    out.explanation_markdown = Some("Direct explanation for `leader-election`.".into());
    out
}

fn event_view(event: &DomainEvent) -> Option<&ActiveWorkspaceView> {
    match event {
        DomainEvent::SessionStarted { view, .. }
        | DomainEvent::IntentResolved { view, .. }
        | DomainEvent::CurriculumMapped { view, .. }
        | DomainEvent::DiagnosticTurnRecorded { view, .. }
        | DomainEvent::PlacementConfirmed { view, .. }
        | DomainEvent::TutorTurnCommitted { view, .. }
        | DomainEvent::ProgressViewed { view }
        | DomainEvent::ReturnedToStudy { view }
        | DomainEvent::SessionPaused { view }
        | DomainEvent::SessionResumed { view }
        | DomainEvent::FinalAssessmentQueued { view, .. }
        | DomainEvent::TrackCompleted { view, .. }
        | DomainEvent::StudyBlockStarted { view, .. }
        | DomainEvent::StageAdvanced { view, .. }
        | DomainEvent::FlawSpotterPresented { view, .. }
        | DomainEvent::BlockDebriefed { view, .. } => Some(view),
        _ => None,
    }
}

/// Every view a reduce output commits or emits must hide the surprise target.
fn assert_views_hide(out: &ReduceOutput, hidden: &str) {
    let mut views: Vec<&ActiveWorkspaceView> = out
        .events
        .iter()
        .filter_map(|e| event_view(&e.event))
        .collect();
    for effect in &out.effects {
        if let Effect::UpdateUiSurface { view } = effect {
            views.push(view);
        }
    }
    for view in views {
        let json = serde_json::to_string(view).unwrap();
        assert!(!json.contains(hidden), "a view leaked `{hidden}`: {json}");
    }
}

fn reference_just_tell_me_view() -> ActiveWorkspaceView {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.surprise_interval_min = 99;
            c.surprise_interval_max = 99;
        }),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    h.run(EngineInput::Command(Command::JustTellMe));
    h.tutor(just_tell_me_output());
    assert!(h.state.surprise.is_none(), "the reference has no surprise");
    h.state.active_view.clone()
}

fn reference_override_focus_view(target: &str) -> ActiveWorkspaceView {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.surprise_interval_min = 99;
            c.surprise_interval_max = 99;
        }),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    h.run(EngineInput::Command(Command::OverrideFocus {
        subskill_id: sid(target),
    }));
    h.state.active_view.clone()
}

#[test]
fn just_tell_me_during_surprise_explains_the_banner_and_grades_the_hidden_item_failed() {
    let mut h = surprise_harness();
    h.confirm(None);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    h.opener();
    assert!(h.state.surprise.is_some());

    let out = h.run(EngineInput::Command(Command::JustTellMe));

    // The hidden target gets the same treatment as a wrong surprise answer.
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
            if *subskill_id == sid(TERMS)
                && *before_level == MasteryLevel::INDEPENDENT
                && *after_level == MasteryLevel::DEVELOPING
    )));
    assert_eq!(
        fsrs_updates(&out.events),
        vec![(sid(TERMS), explicit(FsrsRating::Again))]
    );
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::SurpriseReviewResolved { target, passed: false } if *target == sid(TERMS)
    )));
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::RepairPushed { origin, repair, restore_level }
            if *origin == sid(ELECTION)
                && *repair == sid(TERMS)
                && *restore_level == MasteryLevel::INDEPENDENT
    )));
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::JustTellMeInvoked { subskill_id, next_mode }
            if *subskill_id == sid(ELECTION) && *next_mode == TurnMode::JustTellMe
    )));
    assert_eq!(h.state.surprise, None);
    assert_eq!(h.state.turn_mode, TurnMode::JustTellMe);
    assert_eq!(
        h.state.active_view.header.visible_focus,
        Some(sid(ELECTION)),
        "the banner focus never moves"
    );
    assert_eq!(h.state.active_view.header.turn_mode, TurnMode::JustTellMe);
    assert_views_hide(&out, TERMS);

    // The tutor is asked about the banner focus, not the hidden item.
    let ask = invocation(&out.effects).unwrap();
    assert_eq!(ask.subskill_id, Some(sid(ELECTION)));
    assert_eq!(ask.turn_mode, TurnMode::JustTellMe);

    // The explanation turn locks ForcedRetest and matches a non-surprise JustTellMe exactly.
    let out = h.tutor(just_tell_me_output());
    assert_eq!(h.state.turn_mode, TurnMode::ForcedRetest);
    assert_eq!(h.view_header().visible_focus, Some(sid(ELECTION)));
    assert_views_hide(&out, TERMS);
    assert_eq!(h.state.active_view, reference_just_tell_me_view());
}

#[test]
fn override_focus_during_surprise_defers_the_item_and_moves_focus() {
    let mut h = surprise_harness();
    h.confirm(None);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    h.opener();
    assert!(h.state.surprise.is_some());
    let target_before = h.dag.subskills.get(&sid(TERMS)).unwrap().fsrs.clone();

    let out = h.run(EngineInput::Command(Command::OverrideFocus {
        subskill_id: sid(REPLICATION),
    }));

    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::SurpriseReviewDeferred { target } if *target == sid(TERMS)
    )));
    assert!(
        fsrs_updates(&out.events).is_empty(),
        "a deferral must not grade the hidden item"
    );
    assert!(!has_event(&out.events, "RepairPushed"));
    assert_eq!(h.state.surprise, None);
    assert_eq!(h.state.active_subskill, Some(sid(REPLICATION)));
    assert_views_hide(&out, TERMS);

    // Not lost: the target keeps its FSRS schedule and is still due.
    let target = &h.dag.subskills[&sid(TERMS)];
    assert_eq!(target.fsrs, target_before);
    assert!(
        target.fsrs.due.is_some_and(|due| due <= h.now),
        "the deferred item stays due for a later review"
    );

    let ask = invocation(&out.effects).unwrap();
    assert_eq!(ask.subskill_id, Some(sid(REPLICATION)));

    // The focus shift looks exactly like the same command on a non-surprise turn.
    assert_eq!(
        h.state.active_view,
        reference_override_focus_view(REPLICATION)
    );
}

#[test]
fn override_focus_in_placement_review_starts_block_one_on_that_focus() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        |dag| {
            seed(dag, TERMS, 4, None);
            seed(dag, ELECTION, 2, None);
        },
    );
    let out = h.run(EngineInput::Command(Command::OverrideFocus {
        subskill_id: sid(REPLICATION),
    }));
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::StudyBlockStarted { block: 1, frontier_targets, .. }
            if frontier_targets.first() == Some(&sid(REPLICATION))
    )));
    assert_eq!(h.state.phase, TrackPhase::DeepStudySession);
    assert_eq!(h.state.active_subskill, Some(sid(REPLICATION)));
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
}

// ---------------------------------------------------------------------------------------------
// FIRe and debrief
// ---------------------------------------------------------------------------------------------

#[test]
fn fire_implicit_refresh_lands_in_the_block_debrief() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.frontier_turn_budget = 1;
        }),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();

    // A Good review of election fans implicit credit down to the decayed root.
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    let updates = fsrs_updates(&out.events);
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0], (sid(ELECTION), explicit(FsrsRating::Good)));
    assert_eq!(updates[1].0, sid(TERMS));
    assert!(matches!(
        &updates[1].1,
        ReviewCredit::Implicit { source, .. } if *source == sid(ELECTION)
    ));
    assert_eq!(h.state.pacer.implicit_refreshes, vec![sid(TERMS)]);

    // The root is fresh again, so synthesis is just the worked skill.
    assert!(out.events.iter().any(|e| matches!(
        &e.event,
        DomainEvent::StageAdvanced { synthesis_items, .. }
            if *synthesis_items == vec![vec![sid(ELECTION)]]
    )));
    h.opener();
    let out = h.answer(VerdictKind::Correct, GOOD_CONF);
    assert!(
        fsrs_updates(&out.events).is_empty(),
        "the worked skill was already reviewed today"
    );
    assert_eq!(h.debrief().implicit_fire_refreshes, vec![sid(TERMS)]);
}

#[test]
fn debrief_reports_frontier_gains_and_misconceptions() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.frontier_turn_budget = 3;
        }),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    let mut slip = verdict(VerdictKind::Partial);
    slip.detected_misconceptions = vec!["votes are not persisted".into()];
    h.answer_with(slip, 85);
    h.answer(VerdictKind::Correct, 85);
    h.answer(VerdictKind::Correct, 85);
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    let debrief = h.debrief();
    assert_eq!(
        debrief.newly_recorded_misconceptions,
        vec!["votes are not persisted".to_owned()]
    );
    assert!(debrief.summary_markdown.contains("Block 1"));
}

#[test]
fn start_next_block_and_end_block_close_the_debrief() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.frontier_turn_budget = 1),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    h.answer(VerdictKind::Correct, 85); // cold recall
    h.opener();
    h.answer(VerdictKind::Correct, 85); // frontier
    h.opener();
    h.answer(VerdictKind::Correct, 85); // synthesis
    assert_eq!(h.state.stage, SessionStage::Debrief);

    // Answers and a second debrief command are not available outside their stage.
    assert!(matches!(
        h.try_run(EngineInput::Command(Command::SubmitAnswer {
            submission: prompt_submission("late", 80),
        })),
        Err(EngineError::InvalidStageForCommand { .. })
    ));

    // EndBlock pauses; the paused session refuses a new block until resumed.
    let out = h.run(EngineInput::Command(Command::EndBlock));
    assert!(has_event(&out.events, "SessionPaused"));
    assert!(h.state.paused);
    assert_eq!(h.state.stage, SessionStage::Debrief);
    assert!(matches!(
        h.try_run(EngineInput::Command(Command::StartNextBlock)),
        Err(EngineError::SessionPaused)
    ));
    h.run(EngineInput::Command(Command::ResumeSession));
    assert!(!h.state.paused);

    // A month later, everything reviewed is due again: block 2 opens on cold recall.
    h.later(30);
    let out = h.run(EngineInput::Command(Command::StartNextBlock));
    let queue = out
        .events
        .iter()
        .find_map(|e| match &e.event {
            DomainEvent::StudyBlockStarted {
                block: 2,
                cold_recall_queue,
                ..
            } => Some(cold_recall_queue.clone()),
            _ => None,
        })
        .expect("block 2 starts");
    assert!(!queue.is_empty());
    let mut by_retrievability = queue.clone();
    by_retrievability.sort_by(|a, b| {
        let ra = retrievability(&h.dag.subskills[a].fsrs, h.now);
        let rb = retrievability(&h.dag.subskills[b].fsrs, h.now);
        ra.total_cmp(&rb)
    });
    assert_eq!(queue, by_retrievability, "lowest retrievability first");
    assert_eq!(h.state.pacer.block, 2);
    assert_eq!(h.state.stage, SessionStage::ColdRecall);
    assert!(h.state.pacer.cold_failures.is_empty(), "block state resets");
    assert_eq!(h.state.pacer.frontier_turns_used, 0);

    // StartNextBlock is a debrief-only command.
    assert!(matches!(
        h.try_run(EngineInput::Command(Command::StartNextBlock)),
        Err(EngineError::InvalidStageForCommand { .. })
    ));
    assert!(matches!(
        h.try_run(EngineInput::Command(Command::EndBlock)),
        Err(EngineError::InvalidStageForCommand { .. })
    ));
}

#[test]
fn all_topics_mastered_keeps_the_final_exam_path() {
    let mut h = Harness::start(
        MasteryLevel::GUIDED,
        sched(|c| c.cold_recall_max = 0),
        |dag| {
            seed(dag, TERMS, 2, None);
            seed(dag, ELECTION, 2, None);
            seed(dag, REPLICATION, 2, None);
            seed(dag, "safety-commit-rule", 1, None);
        },
    );
    h.confirm(None);
    assert_eq!(h.state.active_subskill, Some(sid("safety-commit-rule")));
    h.opener();
    // Two confident, unprompted correct answers promote the last skill to the target.
    h.answer(VerdictKind::Correct, 85);
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::GenerateFinalExam { .. }))
    );
    assert_eq!(
        h.state.stage,
        SessionStage::FrontierClimb,
        "no pacer transition"
    );
}

// ---------------------------------------------------------------------------------------------
// ExtractBeliefs and the skill map
// ---------------------------------------------------------------------------------------------

#[test]
fn assessed_turns_extract_beliefs_with_the_verdict_misconceptions() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();

    let mut slip = verdict(VerdictKind::Partial);
    slip.detected_misconceptions = vec!["followers vote twice".into()];
    h.submit(85);
    let out = h.tutor(tutor_turn(Some(slip), "Next question here?"));
    let belief = out.effects.iter().find_map(|e| match e {
        Effect::ExtractBeliefs {
            subskill_id,
            misconceptions,
            scratchpad,
            answer,
            ..
        } => Some((
            subskill_id.clone(),
            misconceptions.clone(),
            scratchpad.clone(),
            answer.clone(),
        )),
        _ => None,
    });
    let (subskill, misconceptions, scratchpad, answer) = belief.expect("beliefs are extracted");
    assert_eq!(subskill, sid(ELECTION));
    assert_eq!(misconceptions, vec!["followers vote twice".to_owned()]);
    assert!(!scratchpad.is_empty() && !answer.is_empty());

    // Nothing to extract from an empty scratchpad and answer.
    h.run(EngineInput::Command(Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "  ".into(),
            final_answer: String::new(),
            confidence_pct: ConfidencePct::new(85).unwrap(),
        },
    }));
    let out = h.tutor(tutor_turn(
        Some(verdict(VerdictKind::Incorrect)),
        "Another one?",
    ));
    assert!(
        !out.effects
            .iter()
            .any(|e| matches!(e, Effect::ExtractBeliefs { .. }))
    );

    // Turns without a submission are not assessed, so nothing is extracted.
    let out = h.opener();
    assert!(
        !out.effects
            .iter()
            .any(|e| matches!(e, Effect::ExtractBeliefs { .. }))
    );
}

#[test]
fn skill_map_shows_real_retrievability() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    let out = h.run(EngineInput::Command(Command::ShowProgress));
    let view = out
        .events
        .iter()
        .find_map(|e| match &e.event {
            DomainEvent::ProgressViewed { view } => Some(view.clone()),
            _ => None,
        })
        .unwrap();
    let SemanticSurface::SkillMapSurface { nodes, .. } = view.surface else {
        panic!("expected a skill map");
    };
    for node in nodes {
        let expected = retrievability(&h.dag.subskills[&node.id].fsrs, h.now);
        assert!(
            (node.retrievability - expected).abs() < 1e-9,
            "node {}",
            node.id
        );
    }
    let terms = h.dag.subskills[&sid(TERMS)].fsrs.clone();
    let r = retrievability(&terms, h.now);
    assert!(
        r > 0.0 && r < 0.9,
        "a decayed skill reads between 0 and the retention goal"
    );
}

// ---------------------------------------------------------------------------------------------
// FlawSpotter
// ---------------------------------------------------------------------------------------------

fn artifact() -> FlawSpotterArtifact {
    FlawSpotterArtifact {
        numbered_artifact: "1: fn vote(term: u64, current: &mut u64) {\n2:     *current = term;\n3:     grant();\n4: }".into(),
        language_or_domain: "rust".into(),
        prompt_question: "Which lines let a stale candidate win a vote?".into(),
        flaw_spans: vec![CodeSpan {
            start_line: 2,
            end_line: 3,
        }],
        answer_explanation: "The term is overwritten before comparing it to the current term.".into(),
    }
}

fn flaw_submission(start: u32, end: u32) -> UserSubmission {
    UserSubmission::FlawSpotter {
        selected_spans: vec![CodeSpan {
            start_line: start,
            end_line: end,
        }],
        explanation: "the term is accepted without comparison".into(),
        confidence_pct: ConfidencePct::new(85).unwrap(),
    }
}

/// Election at Guided; four assessed frontier turns later a FlawSpotter is due.
fn flaw_ready() -> (Harness, ReduceOutput) {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        |dag| seed(dag, ELECTION, 2, None),
    );
    h.confirm(Some(ELECTION));
    h.opener();
    for kind in [
        VerdictKind::Correct,
        VerdictKind::Correct,
        VerdictKind::Correct,
    ] {
        let out = h.answer(kind, 85);
        assert!(
            !out.effects
                .iter()
                .any(|e| matches!(e, Effect::AuthorArtifact { .. })),
            "not due before the fourth assessed turn"
        );
    }
    let out = h.answer(VerdictKind::Incorrect, 85);
    (h, out)
}

#[test]
fn flaw_spotter_is_scheduled_after_four_assessed_turns_at_guided_or_above() {
    let (h, out) = flaw_ready();
    assert!(out.effects.iter().any(|e| matches!(
        e,
        Effect::AuthorArtifact { subskill_id, .. } if *subskill_id == sid(ELECTION)
    )));
    // The tutor's committed turn comes first; the artifact request follows it.
    assert!(has_event(&out.events, "TutorTurnCommitted"));
    assert_eq!(h.state.pacer.turns_since_flaw_spotter, 4);
    // A frontier failure that names no prerequisite stays on the skill (M1 behaviour).
    assert_ne!(h.state.turn_mode, TurnMode::PrereqCheck);
    assert!(h.state.repair_stack.is_empty());
}

#[test]
fn flaw_spotter_is_not_scheduled_below_guided() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        |dag| seed(dag, ELECTION, 1, None),
    );
    h.confirm(Some(ELECTION));
    h.opener();
    for _ in 0..5 {
        let out = h.answer(VerdictKind::Incorrect, 85);
        assert!(
            !out.effects
                .iter()
                .any(|e| matches!(e, Effect::AuthorArtifact { .. }))
        );
    }
}

#[test]
fn flaw_spotter_happy_path_presents_the_artifact_and_grades_the_spans() {
    let (mut h, _) = flaw_ready();
    let art = artifact();
    let out = h.run(EngineInput::Runtime(RuntimeEvent::ArtifactAuthored {
        artifact: art.clone(),
    }));
    assert!(has_event(&out.events, "FlawSpotterPresented"));
    match &h.state.active_view.surface {
        SemanticSurface::FlawSpotterSurface {
            numbered_artifact,
            prompt_question,
            ..
        } => {
            assert_eq!(*numbered_artifact, art.numbered_artifact);
            assert_eq!(*prompt_question, art.prompt_question);
        }
        other => panic!("expected the FlawSpotter surface, got {other:?}"),
    }
    // The answer key stays in the engine; no view mentions it.
    assert_eq!(h.state.pending_flaw_key, Some(art.clone()));
    assert!(!format!("{:?}", h.state.active_view).contains(&art.answer_explanation));
    assert!(
        !out.effects
            .iter()
            .any(|e| format!("{e:?}").contains(&art.answer_explanation))
    );

    // Overlapping span: the tutor's Correct verdict stands, labelled as flaw detection.
    h.run(EngineInput::Command(Command::SubmitAnswer {
        submission: flaw_submission(3, 3),
    }));
    let mut graded = verdict(VerdictKind::Correct);
    graded.check_kind = CheckKind::CausalExplanation;
    let out = h.tutor(tutor_turn(Some(graded), "What would you change?"));
    let committed = committed_verdict(&out.events);
    assert_eq!(committed.verdict, VerdictKind::Correct);
    assert_eq!(committed.check_kind, CheckKind::FlawDetection);
    assert!(
        h.state.pending_flaw_key.is_none(),
        "the key is spent with the exercise"
    );
}

fn committed_verdict(events: &[EventEnvelope]) -> AssessmentVerdict {
    events
        .iter()
        .find_map(|e| match &e.event {
            DomainEvent::TutorTurnCommitted { output, .. } => output.verdict.clone(),
            _ => None,
        })
        .expect("a verdict was committed")
}

#[test]
fn flaw_spotter_without_span_overlap_is_forced_incorrect() {
    let (mut h, _) = flaw_ready();
    h.run(EngineInput::Runtime(RuntimeEvent::ArtifactAuthored {
        artifact: artifact(),
    }));
    h.run(EngineInput::Command(Command::SubmitAnswer {
        submission: flaw_submission(4, 4),
    }));
    // The tutor is generous, but the learner never touched a flawed line.
    let out = h.tutor(tutor_turn(
        Some(verdict(VerdictKind::Correct)),
        "Look at it again?",
    ));
    let committed = committed_verdict(&out.events);
    assert_eq!(committed.verdict, VerdictKind::Incorrect);
    assert_eq!(committed.check_kind, CheckKind::FlawDetection);
    let ratings = fsrs_updates(&out.events);
    assert!(
        ratings
            .iter()
            .all(|(_, credit)| *credit == explicit(FsrsRating::Again)),
        "a forced miss is rated Again, got {ratings:?}"
    );
}

#[test]
fn invalid_flaw_artifacts_are_engine_errors() {
    let (mut h, _) = flaw_ready();
    let mut gap = artifact();
    gap.numbered_artifact = "1: a\n3: c".into();
    let mut no_spans = artifact();
    no_spans.flaw_spans.clear();
    let mut out_of_range = artifact();
    out_of_range.flaw_spans = vec![CodeSpan {
        start_line: 3,
        end_line: 9,
    }];
    for bad in [gap, no_spans, out_of_range] {
        let before = h.state.clone();
        assert!(matches!(
            h.try_run(EngineInput::Runtime(RuntimeEvent::ArtifactAuthored {
                artifact: bad,
            })),
            Err(EngineError::InvalidArtifact(_))
        ));
        assert_eq!(h.state, before, "a rejected artifact changes nothing");
    }
}

#[test]
fn artifact_is_only_accepted_after_a_committed_frontier_turn() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        |dag| seed(dag, ELECTION, 2, None),
    );
    h.confirm(Some(ELECTION));
    h.opener();
    h.submit(85);
    assert!(matches!(
        h.try_run(EngineInput::Runtime(RuntimeEvent::ArtifactAuthored {
            artifact: artifact(),
        })),
        Err(EngineError::InvalidPhaseForCommand { .. })
    ));
}

// ---------------------------------------------------------------------------------------------
// Pure pacer helpers
// ---------------------------------------------------------------------------------------------

mod pure {
    use super::*;
    use intersect_engine::pacer;

    fn dag_with_history() -> SkillDag {
        let mut dag = dag_from(&chain_curriculum(), MasteryLevel::INDEPENDENT);
        seed(&mut dag, TERMS, 4, Some((2.0, 10)));
        seed(&mut dag, ELECTION, 3, Some((1.0, 10)));
        seed(&mut dag, REPLICATION, 2, None);
        dag
    }

    fn topic() -> TopicId {
        TopicId::new("raft-consensus").unwrap()
    }

    #[test]
    fn surprise_interval_clamps_between_the_configured_bounds() {
        let cfg = SchedulerConfig::default();
        assert_eq!(pacer::surprise_interval(0, &cfg), cfg.surprise_interval_max);
        assert_eq!(
            pacer::surprise_interval(2, &cfg),
            cfg.surprise_interval_max - 2
        );
        assert_eq!(
            pacer::surprise_interval(50, &cfg),
            cfg.surprise_interval_min
        );
    }

    #[test]
    fn cold_queue_orders_by_retrievability_and_respects_the_cap() {
        let dag = dag_with_history();
        let cfg = SchedulerConfig::default();
        let queue = pacer::cold_recall_queue(&dag, &topic(), t0(), &cfg);
        assert_eq!(queue, vec![sid(ELECTION), sid(TERMS)]);
        let capped = SchedulerConfig {
            cold_recall_max: 1,
            ..cfg
        };
        assert_eq!(
            pacer::cold_recall_queue(&dag, &topic(), t0(), &capped),
            vec![sid(ELECTION)]
        );
        // Right after a review nothing is due.
        let fresh = t0() - Duration::days(10);
        assert!(pacer::cold_recall_queue(&dag, &topic(), fresh, &capped).is_empty());
    }

    #[test]
    fn frontier_targets_start_with_the_placement_focus() {
        let dag = dag_with_history();
        let targets = pacer::frontier_targets(&dag, &topic(), Some(&sid(REPLICATION)));
        assert_eq!(targets[0], sid(REPLICATION));
        assert!(targets.len() <= pacer::MAX_FRONTIER_TARGETS);
        let none = pacer::frontier_targets(&dag, &topic(), None);
        assert!(!none.is_empty());
    }

    #[test]
    fn synthesis_groups_fold_failures_in_and_respect_the_item_count() {
        let dag = dag_with_history();
        let failures = vec![sid(TERMS)];
        let two = SchedulerConfig::default();
        let groups =
            pacer::synthesis_groups(&dag, Some(&sid(REPLICATION)), None, &failures, t0(), &two);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0][0], sid(REPLICATION));
        assert!(groups[1].contains(&sid(TERMS)));
        let one = SchedulerConfig {
            synthesis_items: 1,
            ..two
        };
        let merged =
            pacer::synthesis_groups(&dag, Some(&sid(REPLICATION)), None, &failures, t0(), &one);
        assert_eq!(merged.len(), 1);
        assert!(merged[0].contains(&sid(TERMS)));
    }

    #[test]
    fn synthesis_adds_at_most_two_due_ancestors_to_the_worked_skill() {
        let dag = dag_with_history();
        let cfg = SchedulerConfig::default();
        let groups = pacer::synthesis_groups(&dag, Some(&sid(REPLICATION)), None, &[], t0(), &cfg);
        assert_eq!(groups[0][0], sid(REPLICATION));
        assert_eq!(&groups[0][1..], &[sid(ELECTION), sid(TERMS)]);
    }

    #[test]
    fn schedule_order_runs_ancestors_first() {
        let dag = dag_with_history();
        let order = pacer::schedule_order(&dag, &[sid(REPLICATION), sid(TERMS), sid(ELECTION)]);
        assert_eq!(order, vec![sid(TERMS), sid(ELECTION), sid(REPLICATION)]);
    }

    #[test]
    fn flaw_spans_overlap_is_inclusive() {
        let span = |a, b| CodeSpan {
            start_line: a,
            end_line: b,
        };
        assert!(pacer::flaw_spans_overlap(&[span(3, 3)], &[span(2, 3)]));
        assert!(pacer::flaw_spans_overlap(&[span(1, 2)], &[span(2, 5)]));
        assert!(!pacer::flaw_spans_overlap(&[span(4, 4)], &[span(2, 3)]));
        assert!(!pacer::flaw_spans_overlap(&[], &[span(2, 3)]));
    }

    #[test]
    fn flaw_spotter_due_needs_guided_and_four_turns() {
        assert!(!pacer::flaw_spotter_due(
            true,
            MasteryLevel::NOVICE,
            9,
            9,
            9
        ));
        assert!(!pacer::flaw_spotter_due(
            true,
            MasteryLevel::GUIDED,
            3,
            9,
            9
        ));
        assert!(pacer::flaw_spotter_due(true, MasteryLevel::GUIDED, 4, 9, 9));
        assert!(!pacer::flaw_spotter_due(
            false,
            MasteryLevel::GUIDED,
            9,
            9,
            9
        ));
        assert!(!pacer::sandbox_exercise_due(
            false,
            MasteryLevel::GUIDED,
            9,
            9,
            9
        ));
    }

    #[test]
    fn surprise_candidate_needs_mastery_and_skips_targets_and_the_active_skill() {
        let dag = dag_with_history();
        let candidate = pacer::surprise_candidate(
            &dag,
            &topic(),
            &[sid(REPLICATION)],
            Some(&sid(ELECTION)),
            t0(),
        );
        assert_eq!(candidate, Some(sid(TERMS)));
        let none = pacer::surprise_candidate(
            &dag,
            &topic(),
            &[sid(REPLICATION), sid(TERMS)],
            Some(&sid(ELECTION)),
            t0(),
        );
        assert_eq!(none, None);
    }
}

// ---------------------------------------------------------------------------------------------
// Replay determinism over random block play
// ---------------------------------------------------------------------------------------------

/// Plays whatever the engine currently expects: placement, openers, answers with scripted
/// verdicts, artifacts and next-block commands. Returns false once the pacer hands off to the
/// final exam, which is out of scope here.
fn advance(h: &mut Harness, kind: VerdictKind, confidence: u8) -> bool {
    match h.state.phase {
        TrackPhase::PlacementReview => {
            h.confirm(None);
            return true;
        }
        TrackPhase::DeepStudySession => {}
        _ => return false,
    }
    if h.last
        .effects
        .iter()
        .any(|e| matches!(e, Effect::GenerateFinalExam { .. }))
    {
        return false;
    }
    if h.state.stage == SessionStage::Debrief {
        h.later(2);
        h.run(EngineInput::Command(Command::StartNextBlock));
        return true;
    }
    if h.last
        .effects
        .iter()
        .any(|e| matches!(e, Effect::AuthorArtifact { .. }))
    {
        h.run(EngineInput::Runtime(RuntimeEvent::ArtifactAuthored {
            artifact: artifact(),
        }));
        return true;
    }
    if h.last.effects.iter().any(|e| {
        matches!(
            e,
            Effect::AuthorSandboxExercise { .. } | Effect::AuthorExcerptInterrogation { .. }
        )
    }) {
        // This harness only materializes FlawSpotter cards; ask the tutor instead so the
        // committed "Preparing an exercise..." transition is cleanly replaced.
        h.opener();
        return true;
    }
    let tutor_owed = h
        .last
        .effects
        .iter()
        .any(|e| matches!(e, Effect::InvokeTutorAgent { .. }));
    if tutor_owed && h.state.pending_submission.is_some() {
        h.tutor(tutor_turn(Some(verdict(kind)), "A follow-up question?"));
    } else if tutor_owed {
        h.opener();
    } else {
        let flaw = h.state.pending_flaw_key.is_some();
        let submission = if flaw {
            flaw_submission(2, 2)
        } else {
            prompt_submission("an answer", confidence)
        };
        h.run(EngineInput::Command(Command::SubmitAnswer { submission }));
    }
    true
}

#[test]
fn allow_code_exercises_gates_flaw_and_sandbox_surfaces() {
    fn play(allow_code_exercises: bool) -> Vec<&'static str> {
        let mut h = Harness::start_gated(
            MasteryLevel::INDEPENDENT,
            sched(|c| {
                c.frontier_turn_budget = 10;
                c.surprise_interval_min = 40;
                c.surprise_interval_max = 40;
            }),
            allow_code_exercises,
            |dag| {
                seed(dag, TERMS, 4, Some((2.0, 10)));
                seed(dag, ELECTION, 3, Some((1.0, 6)));
                seed(dag, REPLICATION, 2, None);
            },
        );
        for _ in 0..200 {
            if !advance(&mut h, VerdictKind::Correct, GOOD_CONF) {
                break;
            }
            if h.authored.contains(&"flaw")
                && h.authored.contains(&"sandbox")
                && h.authored.contains(&"excerpt")
            {
                break;
            }
        }
        h.authored
    }

    let enabled = play(true);
    assert!(
        enabled.contains(&"flaw"),
        "a code-enabled session still schedules a FlawSpotter"
    );
    assert!(
        enabled.contains(&"sandbox"),
        "a code-enabled session still schedules a SandboxExercise"
    );

    let gated = play(false);
    assert!(
        !gated.contains(&"flaw"),
        "a prose-gated session never schedules a FlawSpotter"
    );
    assert!(
        !gated.contains(&"sandbox"),
        "a prose-gated session never schedules a SandboxExercise"
    );
}

/// A tiny deterministic generator so the coverage run below needs no extra dependency.
struct XorShift(u64);

impl XorShift {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// Two schedules: one favouring surprise reviews and short climbs, one with a long climb and no
/// surprises so a FlawSpotter gets its turn.
fn random_harness(flaw_friendly: bool) -> Harness {
    Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            if flaw_friendly {
                c.frontier_turn_budget = 10;
                c.surprise_interval_min = 40;
                c.surprise_interval_max = 40;
            } else {
                c.frontier_turn_budget = 4;
                c.surprise_interval_min = 1;
                c.surprise_interval_max = 3;
            }
        }),
        |dag| {
            seed(dag, TERMS, 4, Some((2.0, 10)));
            seed(dag, ELECTION, 3, Some((1.0, 6)));
            seed(dag, REPLICATION, 2, None);
        },
    )
}

#[test]
fn random_play_reaches_every_pacer_feature_and_always_replays() {
    use std::collections::BTreeSet;
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut modes: Vec<TurnMode> = Vec::new();
    let mut stages: Vec<SessionStage> = Vec::new();
    for seed_value in 1..=120u64 {
        let mut rng = XorShift(seed_value.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut h = random_harness(seed_value % 2 == 0);
        for _ in 0..140 {
            let kind = match rng.next() % 5 {
                0 | 1 => VerdictKind::Correct,
                2 => VerdictKind::Partial,
                _ => VerdictKind::Incorrect,
            };
            let confidence = 40 + (rng.next() % 60) as u8;
            h.later((rng.next() % 3) as i64);
            if !advance(&mut h, kind, confidence) {
                break;
            }
            if !modes.contains(&h.state.turn_mode) {
                modes.push(h.state.turn_mode);
            }
            if !stages.contains(&h.state.stage) {
                stages.push(h.state.stage);
            }
        }
        seen.extend(h.log.iter().map(name));
        assert_eq!(SessionState::replay(&h.log).unwrap(), h.state);
    }
    for required in [
        "StudyBlockStarted",
        "StageAdvanced",
        "BlockDebriefed",
        "FsrsUpdated",
        "SurpriseReviewStarted",
        "SurpriseReviewResolved",
        "RepairPushed",
        "RepairPopped",
        "FlawSpotterPresented",
        "DevilsAdvocateHeld",
    ] {
        assert!(
            seen.contains(required),
            "random play never produced {required}"
        );
    }
    for stage in [
        SessionStage::ColdRecall,
        SessionStage::FrontierClimb,
        SessionStage::CompressedSynthesis,
        SessionStage::Debrief,
    ] {
        assert!(
            stages.contains(&stage),
            "random play never reached {stage:?}"
        );
    }
    assert!(
        modes.contains(&TurnMode::PrereqCheck),
        "random play never ran a prerequisite check"
    );
}

#[test]
fn synthesis_prereq_check_return_to_novice_origin_stays_normal() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.cold_recall_max = 0;
            c.frontier_turn_budget = 1;
            c.surprise_interval_min = 40;
            c.surprise_interval_max = 40;
        }),
        |dag| {
            // TERMS is mastered and decayed; ELECTION is at NOVICE (worked in frontier).
            // CompressedSynthesis will pair lead ELECTION (NOVICE) with decayed prereq TERMS.
            seed(dag, TERMS, 4, Some((2.0, 10)));
            seed(dag, ELECTION, 1, None);
            seed(dag, REPLICATION, 0, None);
        },
    );
    h.confirm(None);
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
    h.opener();
    h.answer(VerdictKind::Partial, 50);
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));

    // Fail synthesis naming TERMS -> PrereqCheck on TERMS.
    h.opener();
    let mut v = verdict(VerdictKind::Incorrect);
    v.suspected_weak_prereq = Some(sid(TERMS));
    h.answer_with(v, 40);
    assert_eq!(h.state.turn_mode, TurnMode::PrereqCheck);

    // Pass the prereq check: returning to NOVICE origin ELECTION in CompressedSynthesis must stay Normal.
    h.opener();
    h.answer(VerdictKind::Correct, 80);
    assert_eq!(h.state.stage, SessionStage::CompressedSynthesis);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
    assert_eq!(h.state.turn_mode, TurnMode::Normal);
}

#[test]
fn failed_final_assessment_resets_pacer_block_for_missed_skills() {
    let mut h = Harness::start(
        MasteryLevel::GUIDED,
        sched(|c| {
            c.cold_recall_max = 0;
            c.frontier_turn_budget = 6;
            c.surprise_interval_min = 40;
            c.surprise_interval_max = 40;
        }),
        |dag| {
            seed(dag, TERMS, 2, None);
            seed(dag, ELECTION, 2, None);
            seed(dag, REPLICATION, 2, None);
            seed(dag, "safety-commit-rule", 1, None);
        },
    );
    h.confirm(None);
    h.opener();
    h.answer(VerdictKind::Correct, 85);
    let out = h.answer(VerdictKind::Correct, 85);
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::GenerateFinalExam { .. })),
        "expected GenerateFinalExam once all skills reached GUIDED"
    );

    let plan = intersect_domain::FinalExamPlan {
        items: vec![
            intersect_domain::FinalExamItem {
                target_subskills: vec![sid(REPLICATION), sid(ELECTION), sid(TERMS)],
                prompt: "Explain terms, election, and replication together.".into(),
                integrative: true,
            },
            intersect_domain::FinalExamItem {
                target_subskills: vec![sid("safety-commit-rule")],
                prompt: "Explain the safety commit rule.".into(),
                integrative: false,
            },
        ],
    };
    h.run(EngineInput::Runtime(RuntimeEvent::FinalExamGenerated {
        plan,
    }));
    assert_eq!(h.state.phase, TrackPhase::FinalAssessment);

    // Pass item 0, fail item 1 -> returns to DeepStudySession with a fresh pacer block.
    h.answer(VerdictKind::Correct, 85);
    h.answer(VerdictKind::Incorrect, 50);
    assert_eq!(h.state.phase, TrackPhase::DeepStudySession);
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);
    assert!(h.state.awaiting_tutor_turn);
    assert_eq!(
        h.state.pacer.frontier_targets,
        vec![sid("safety-commit-rule")]
    );
    assert_eq!(h.state.pacer.frontier_turns_used, 0);
}

#[test]
fn assessed_answers_carry_feedback_and_openers_do_not() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();
    assert!(
        h.state.active_view.last_feedback.is_none(),
        "an unassessed opener carries no feedback"
    );

    let mut partial = verdict(VerdictKind::Partial);
    partial.explanation_of_gap = Some("You named the symptom, not the cause.".into());
    let out = h.answer_with(partial, GOOD_CONF);
    let feedback = out
        .state
        .active_view
        .last_feedback
        .as_ref()
        .expect("an assessed answer carries feedback");
    assert_eq!(feedback.verdict, VerdictKind::Partial);
    assert_eq!(feedback.summary, "You named the symptom, not the cause.");

    h.opener();
    assert!(
        h.state.active_view.last_feedback.is_none(),
        "the next opener clears the feedback line"
    );
}

#[test]
fn feedback_falls_back_to_a_short_line_when_no_gap_explanation_is_given() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| c.cold_recall_max = 0),
        decayed_root_guided_frontier,
    );
    h.confirm(None);
    h.opener();

    let out = h.answer(VerdictKind::Incorrect, GOOD_CONF);
    let feedback = out
        .state
        .active_view
        .last_feedback
        .as_ref()
        .expect("an assessed answer carries feedback");
    assert_eq!(feedback.verdict, VerdictKind::Incorrect);
    assert_eq!(feedback.summary, "Not quite — recheck the invariant.");
}

#[test]
fn teach_back_opener_projects_a_teach_back_surface() {
    let mut h = Harness::start(
        MasteryLevel::CAN_TEACH,
        sched(|c| c.cold_recall_max = 0),
        |dag| {
            seed(dag, TERMS, 5, None);
            seed(dag, ELECTION, 4, None);
        },
    );
    h.confirm(None);
    assert_eq!(h.state.active_subskill, Some(sid(ELECTION)));
    assert_eq!(h.state.turn_mode, TurnMode::EdgeCaseProbe);
    h.opener();

    let graded = h.answer(VerdictKind::Correct, EASY_CONF);
    assert_eq!(
        graded.state.turn_mode,
        TurnMode::TeachBack,
        "a passed edge-case probe moves the engine into teach-back"
    );
    assert!(graded.state.awaiting_tutor_turn);

    let out = h.opener();
    match &out.state.active_view.surface {
        SemanticSurface::TeachBackSurface {
            target_concept,
            evaluation_criteria,
        } => {
            assert_eq!(target_concept, "Leader Election");
            assert_eq!(
                evaluation_criteria,
                &vec![
                    "Here is your next question.".to_owned(),
                    "State the core invariant clearly enough for a peer to apply without notes."
                        .into(),
                    "Explain a concrete failure case or edge case.".into(),
                ]
            );
        }
        other => panic!("expected a TeachBackSurface, got {other:?}"),
    }
    assert!(
        out.state.active_view.last_feedback.is_none(),
        "the teach-back opener is not an assessed answer"
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn block_play_replays_to_the_same_state(
        script in proptest::collection::vec((0u8..3, 40u8..100, 0i64..3), 20..120),
        retention_pct in 70u8..96,
        budget in 1u8..12,
        surprise_free in any::<bool>(),
    ) {
        let mut h = Harness::start(
            MasteryLevel::INDEPENDENT,
            sched(|c| {
                c.desired_retention = f64::from(retention_pct) / 100.0;
                c.frontier_turn_budget = budget;
                c.surprise_interval_min = if surprise_free { 40 } else { 1 };
                c.surprise_interval_max = if surprise_free { 40 } else { 3 };
            }),
            |dag| {
                seed(dag, TERMS, 4, Some((2.0, 10)));
                seed(dag, ELECTION, 3, Some((1.0, 6)));
                seed(dag, REPLICATION, 2, None);
            },
        );
        for (verdict_pick, confidence, days) in script {
            let kind = match verdict_pick {
                0 => VerdictKind::Correct,
                1 => VerdictKind::Partial,
                _ => VerdictKind::Incorrect,
            };
            h.later(days);
            if !advance(&mut h, kind, confidence) {
                break;
            }
        }
        // `run` already compared replay and live state after every step; check the end too.
        prop_assert_eq!(SessionState::replay(&h.log).unwrap(), h.state.clone());
        prop_assert!(h.state.repair_stack.len() <= intersect_engine::MAX_REPAIR_DEPTH);
    }
}

#[test]
fn study_block_is_turn_based_and_ignores_wall_clock_jumps() {
    let mut h = Harness::start(
        MasteryLevel::INDEPENDENT,
        sched(|c| {
            c.frontier_turn_budget = 6;
            c.surprise_interval_min = 40;
            c.surprise_interval_max = 40;
        }),
        |dag| {
            seed(dag, TERMS, 4, Some((2.0, 10)));
            seed(dag, ELECTION, 2, None);
            seed(dag, REPLICATION, 1, None);
        },
    );
    // Confirm placement and advance past ColdRecall into DeepStudySession::FrontierClimb.
    for _ in 0..8 {
        if h.state.phase == TrackPhase::DeepStudySession
            && h.state.stage == SessionStage::FrontierClimb
        {
            break;
        }
        assert!(advance(&mut h, VerdictKind::Correct, 80));
    }
    assert_eq!(h.state.phase, TrackPhase::DeepStudySession);
    assert_eq!(h.state.stage, SessionStage::FrontierClimb);

    // Jump wall clock by 12 hours (more than any wall-clock block timer) and take a single
    // partial turn; the block must stay in FrontierClimb because the turn budget is not spent.
    h.now += chrono::Duration::hours(12);
    assert!(advance(&mut h, VerdictKind::Partial, 60));
    assert_eq!(
        h.state.stage,
        SessionStage::FrontierClimb,
        "a wall-clock jump must not advance a turn-based study block"
    );
}
