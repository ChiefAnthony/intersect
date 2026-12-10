//! Replay projection of the M2 deep-study events into `SessionState`.

use chrono::{DateTime, TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, CodeSpan, DebriefSummary, DifficultyBias, DomainEvent,
    EVENT_SCHEMA_VERSION, EventEnvelope, EventSeq, FlawSpotterArtifact, MasteryLevel,
    SchedulerConfig, SemanticSurface, SessionId, SessionStage, SubskillId, TopicId, TrackPhase,
    TurnMode, WorkspaceHeader,
};
use intersect_engine::{EngineError, RepairFrame, SessionState, SurpriseState};

fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

fn sub(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn view(stage: SessionStage, mode: TurnMode, focus: Option<&str>) -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: Some(TopicId::new("raft-consensus").unwrap()),
            phase: TrackPhase::DeepStudySession,
            stage,
            visible_focus: focus.map(sub),
            turn_mode: mode,
            difficulty: DifficultyBias::Standard,
            paused: false,
        },
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: "q".into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: true,
        },
        last_feedback: None,
    }
}

fn debrief() -> DebriefSummary {
    DebriefSummary {
        frontier_gains: vec![],
        implicit_fire_refreshes: vec![],
        newly_recorded_misconceptions: vec![],
        summary_markdown: "done".into(),
    }
}

fn log(events: Vec<DomainEvent>) -> Vec<EventEnvelope> {
    events
        .into_iter()
        .enumerate()
        .map(|(i, event)| EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(i as u64 + 1),
            at: at(),
            event,
        })
        .collect()
}

fn started(scheduler: SchedulerConfig) -> DomainEvent {
    DomainEvent::SessionStarted {
        session_id: SessionId::new("s1").unwrap(),
        topic_id: TopicId::new("raft-consensus").unwrap(),
        topic_title: "Raft".into(),
        target_level: MasteryLevel::INDEPENDENT,
        reveal_threshold: 2,
        initial_prompt: "Raft".into(),
        ambiguous_intent: false,
        allow_code_exercises: true,
        scheduler,
        source_ids: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
        view: view(SessionStage::FrontierClimb, TurnMode::Normal, None),
        topic_subskills: Vec::new(),
    }
}

#[test]
fn golden_m1_fixture_still_replays() {
    let raw = include_str!("../../intersect-memory/tests/fixtures/m1_session.events.jsonl");
    let events: Vec<EventEnvelope> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let state = SessionState::replay(&events).unwrap();
    assert_eq!(state.scheduler, SchedulerConfig::default());
    assert_eq!(state.pacer.block, 0);
    assert!(state.surprise.is_none() && state.repair_stack.is_empty());
    assert_eq!(state.difficulty, DifficultyBias::Harder);
    assert!(state.paused);
}

#[test]
fn pinned_scheduler_is_projected() {
    let cfg = SchedulerConfig {
        desired_retention: 0.8,
        ..SchedulerConfig::default()
    };
    let state = SessionState::replay(&log(vec![started(cfg.clone())])).unwrap();
    assert_eq!(state.scheduler, cfg);
}

#[test]
fn replay_rejects_a_log_starting_with_review_session_started() {
    let events = log(vec![DomainEvent::ReviewSessionStarted {
        session_id: SessionId::new("review-1").unwrap(),
        quick: false,
        queue: vec![sub("terms")],
        scheduler: SchedulerConfig::default(),
        view: view(SessionStage::ColdRecall, TurnMode::Normal, None),
    }]);
    assert!(matches!(
        SessionState::replay(&events),
        Err(EngineError::Replay(_))
    ));
}

#[test]
fn review_events_cannot_be_applied_to_a_study_session() {
    let events = log(vec![started(SchedulerConfig::default())]);
    let mut state = SessionState::replay(&events).unwrap();
    for event in [
        DomainEvent::ReviewItemScored {
            subskill_id: sub("terms"),
            passed: true,
        },
        DomainEvent::ReviewSessionCompleted {
            debrief: debrief(),
            view: view(SessionStage::Debrief, TurnMode::Normal, None),
        },
    ] {
        let env = EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(2),
            at: at(),
            event,
        };
        assert!(matches!(
            state.apply_event(&env),
            Err(EngineError::Replay(_))
        ));
    }
}

#[test]
fn block_replay_projects_pacer_surprise_repair_and_debrief() {
    let banner = view(
        SessionStage::FrontierClimb,
        TurnMode::Normal,
        Some("leader-election"),
    );
    let events = log(vec![
        started(SchedulerConfig::default()),
        DomainEvent::StudyBlockStarted {
            block: 1,
            cold_recall_queue: vec![sub("terms"), sub("votes")],
            frontier_targets: vec![sub("leader-election")],
            view: view(SessionStage::ColdRecall, TurnMode::Normal, Some("terms")),
        },
        DomainEvent::StageAdvanced {
            next_stage: SessionStage::FrontierClimb,
            synthesis_items: vec![],
            view: banner.clone(),
        },
        DomainEvent::SurpriseReviewStarted {
            target: sub("terms"),
            return_mode: TurnMode::Normal,
        },
        DomainEvent::SurpriseReviewResolved {
            target: sub("terms"),
            passed: false,
        },
        DomainEvent::RepairPushed {
            origin: sub("leader-election"),
            repair: sub("terms"),
            restore_level: MasteryLevel::GUIDED,
        },
        DomainEvent::RepairPopped {
            origin: sub("leader-election"),
        },
        DomainEvent::StageAdvanced {
            next_stage: SessionStage::CompressedSynthesis,
            synthesis_items: vec![vec![sub("leader-election"), sub("terms")]],
            view: view(
                SessionStage::CompressedSynthesis,
                TurnMode::Normal,
                Some("leader-election"),
            ),
        },
        DomainEvent::BlockDebriefed {
            debrief: debrief(),
            view: view(SessionStage::Debrief, TurnMode::Normal, None),
        },
    ]);

    // Check intermediate states by replaying prefixes.
    let after_start = SessionState::replay(&events[..2]).unwrap();
    assert_eq!(after_start.pacer.block, 1);
    assert_eq!(after_start.stage, SessionStage::ColdRecall);
    assert_eq!(
        after_start.pacer.cold_recall_queue,
        [sub("terms"), sub("votes")]
    );
    assert_eq!(after_start.pacer.frontier_targets, [sub("leader-election")]);
    assert_eq!(after_start.phase, TrackPhase::DeepStudySession);
    assert_eq!(after_start.active_subskill, Some(sub("terms")));

    let after_frontier = SessionState::replay(&events[..3]).unwrap();
    assert_eq!(after_frontier.stage, SessionStage::FrontierClimb);
    assert!(after_frontier.pacer.cold_recall_queue.is_empty());
    assert_eq!(after_frontier.active_subskill, Some(sub("leader-election")));

    let surprised = SessionState::replay(&events[..4]).unwrap();
    assert_eq!(
        surprised.surprise,
        Some(SurpriseState {
            target: sub("terms"),
            return_mode: TurnMode::Normal,
            resume_view: banner.clone(),
        })
    );
    assert_eq!(surprised.turn_mode, TurnMode::SurpriseReview);
    // Stealth: the learner-visible view is unchanged by the surprise.
    assert_eq!(surprised.active_view, banner);

    let resolved = SessionState::replay(&events[..5]).unwrap();
    assert!(resolved.surprise.is_none());
    assert_eq!(resolved.turn_mode, TurnMode::Normal);
    assert_eq!(resolved.pacer.turns_since_surprise, 0);

    let repairing = SessionState::replay(&events[..6]).unwrap();
    assert_eq!(
        repairing.repair_stack,
        [RepairFrame {
            origin: sub("leader-election"),
            repair: sub("terms"),
            restore_level: MasteryLevel::GUIDED,
        }]
    );

    let end = SessionState::replay(&events).unwrap();
    assert!(end.repair_stack.is_empty());
    assert_eq!(
        end.pacer.synthesis_queue,
        [vec![sub("leader-election"), sub("terms")]]
    );
    assert_eq!(end.stage, SessionStage::Debrief);
    assert_eq!(end.last_seq, EventSeq::new(9));
}

#[test]
fn flaw_spotter_presented_holds_the_answer_key() {
    let artifact = FlawSpotterArtifact {
        numbered_artifact: "1: a\n2: b".into(),
        language_or_domain: "rust".into(),
        prompt_question: "what is wrong?".into(),
        flaw_spans: vec![CodeSpan {
            start_line: 2,
            end_line: 2,
        }],
        answer_explanation: "line 2".into(),
    };
    let events = log(vec![
        started(SchedulerConfig::default()),
        DomainEvent::FlawSpotterPresented {
            artifact: artifact.clone(),
            view: view(SessionStage::FrontierClimb, TurnMode::Normal, Some("terms")),
        },
    ]);
    let state = SessionState::replay(&events).unwrap();
    assert_eq!(state.pending_flaw_key, Some(artifact));
}

#[test]
fn repair_stack_invariants_are_enforced_on_replay() {
    let push = |o: &str, r: &str| DomainEvent::RepairPushed {
        origin: sub(o),
        repair: sub(r),
        restore_level: MasteryLevel::NOVICE,
    };
    // Depth is capped at 2.
    let too_deep = log(vec![
        started(SchedulerConfig::default()),
        push("a", "b"),
        push("b", "c"),
        push("c", "d"),
    ]);
    assert!(matches!(
        SessionState::replay(&too_deep),
        Err(EngineError::Replay(_))
    ));
    // Pops must match the top frame, and cannot pop an empty stack.
    let wrong_pop = log(vec![
        started(SchedulerConfig::default()),
        push("a", "b"),
        DomainEvent::RepairPopped { origin: sub("zzz") },
    ]);
    assert!(matches!(
        SessionState::replay(&wrong_pop),
        Err(EngineError::Replay(_))
    ));
    let empty_pop = log(vec![
        started(SchedulerConfig::default()),
        DomainEvent::RepairPopped { origin: sub("a") },
    ]);
    assert!(matches!(
        SessionState::replay(&empty_pop),
        Err(EngineError::Replay(_))
    ));
}
