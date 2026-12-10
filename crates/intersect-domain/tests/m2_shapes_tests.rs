use chrono::{TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, CaptureStatus, CodeSpan, DebriefSummary,
    DifficultyBias, DomainEvent, Effect, EventSeq, FSRS5_DEFAULT_WEIGHTS, FlawSpotterArtifact,
    FsrsRating, FsrsState, MasteryLevel, ReviewCredit, RuntimeEvent, SchedulerConfig,
    SemanticSurface, SessionId, SessionStage, SourceRef, SubskillId, TopicId, TrackPhase,
    TurnFeedback, TurnMode, TurnNumber, VaultMutation, VerdictKind, WorkspaceHeader,
};

fn sub(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn view() -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: Some(TopicId::new("raft-consensus").unwrap()),
            phase: TrackPhase::DeepStudySession,
            stage: SessionStage::ColdRecall,
            visible_focus: Some(sub("leader-election")),
            turn_mode: TurnMode::Normal,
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
        frontier_gains: vec!["gain".into()],
        implicit_fire_refreshes: vec![sub("terms")],
        newly_recorded_misconceptions: vec![],
        summary_markdown: "done".into(),
    }
}

fn artifact() -> FlawSpotterArtifact {
    FlawSpotterArtifact {
        numbered_artifact: "1: a\n2: b".into(),
        language_or_domain: "rust".into(),
        prompt_question: "what is wrong?".into(),
        flaw_spans: vec![CodeSpan {
            start_line: 2,
            end_line: 2,
        }],
        answer_explanation: "line 2 is wrong".into(),
    }
}

fn fsrs(stability: f64) -> FsrsState {
    FsrsState {
        stability,
        difficulty: 5.0,
        last_reviewed: Some(Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()),
        due: None,
    }
}

#[test]
fn every_new_event_variant_round_trips_through_json() {
    let events = vec![
        DomainEvent::FsrsUpdated {
            subskill_id: sub("terms"),
            credit: ReviewCredit::Explicit {
                rating: FsrsRating::Good,
            },
            before: FsrsState::default(),
            after: fsrs(3.2),
        },
        DomainEvent::FsrsUpdated {
            subskill_id: sub("terms"),
            credit: ReviewCredit::Implicit {
                source: sub("leader-election"),
                fraction: 0.42,
            },
            before: fsrs(3.0),
            after: fsrs(3.5),
        },
        DomainEvent::StudyBlockStarted {
            block: 1,
            cold_recall_queue: vec![sub("terms")],
            frontier_targets: vec![sub("leader-election")],
            view: view(),
        },
        DomainEvent::StageAdvanced {
            next_stage: SessionStage::CompressedSynthesis,
            synthesis_items: vec![vec![sub("terms"), sub("leader-election")]],
            view: view(),
        },
        DomainEvent::SurpriseReviewStarted {
            target: sub("terms"),
            return_mode: TurnMode::Normal,
        },
        DomainEvent::SurpriseReviewResolved {
            target: sub("terms"),
            passed: true,
        },
        DomainEvent::RepairPushed {
            origin: sub("leader-election"),
            repair: sub("terms"),
            restore_level: MasteryLevel::GUIDED,
        },
        DomainEvent::RepairPopped {
            origin: sub("leader-election"),
        },
        DomainEvent::FlawSpotterPresented {
            artifact: artifact(),
            view: view(),
        },
        DomainEvent::BlockDebriefed {
            debrief: debrief(),
            view: view(),
        },
        DomainEvent::ReviewSessionStarted {
            session_id: SessionId::new("review-1").unwrap(),
            quick: true,
            queue: vec![sub("terms")],
            scheduler: SchedulerConfig::default(),
            view: view(),
        },
        DomainEvent::ReviewItemScored {
            subskill_id: sub("terms"),
            passed: false,
        },
        DomainEvent::ReviewSessionCompleted {
            debrief: debrief(),
            view: view(),
        },
    ];
    for event in events {
        let json = serde_json::to_string(&event).unwrap();
        let back: DomainEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event, "round trip failed for {json}");
    }
}

#[test]
fn new_effects_runtime_event_and_vault_mutation_round_trip() {
    let effects = vec![
        Effect::ExtractBeliefs {
            session_id: SessionId::new("s1").unwrap(),
            turn: TurnNumber::new(4),
            subskill_id: sub("terms"),
            scratchpad: "pad".into(),
            answer: "ans".into(),
            misconceptions: vec!["m".into()],
        },
        Effect::AuthorArtifact {
            subskill_id: sub("terms"),
            difficulty: DifficultyBias::Harder,
        },
        Effect::PersistVaultMutation {
            mutation: VaultMutation::ApplyFsrsUpdate {
                session_id: SessionId::new("s1").unwrap(),
                seq: EventSeq::new(9),
                subskill_id: sub("terms"),
                before: FsrsState::default(),
                after: fsrs(2.0),
            },
        },
    ];
    for e in effects {
        let back: Effect = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
        assert_eq!(back, e);
    }
    let rt = RuntimeEvent::ArtifactAuthored {
        artifact: artifact(),
    };
    let back: RuntimeEvent = serde_json::from_str(&serde_json::to_string(&rt).unwrap()).unwrap();
    assert_eq!(back, rt);
}

#[test]
fn session_started_without_scheduler_deserializes_to_default() {
    let mut value = serde_json::to_value(DomainEvent::SessionStarted {
        session_id: SessionId::new("s1").unwrap(),
        topic_id: TopicId::new("raft-consensus").unwrap(),
        topic_title: "Raft".into(),
        target_level: MasteryLevel::INDEPENDENT,
        reveal_threshold: 2,
        initial_prompt: "Raft".into(),
        ambiguous_intent: false,
        allow_code_exercises: true,
        scheduler: SchedulerConfig {
            desired_retention: 0.8,
            ..SchedulerConfig::default()
        },
        source_ids: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
        topic_subskills: Vec::new(),
        view: view(),
    })
    .unwrap();
    value.as_object_mut().unwrap().remove("scheduler");
    let DomainEvent::SessionStarted { scheduler, .. } = serde_json::from_value(value).unwrap()
    else {
        panic!("wrong variant");
    };
    assert_eq!(scheduler, SchedulerConfig::default());
}

#[test]
fn session_started_allow_code_exercises_defaults_true_and_omits_when_true() {
    let event = |allow_code_exercises| DomainEvent::SessionStarted {
        session_id: SessionId::new("s1").unwrap(),
        topic_id: TopicId::new("raft-consensus").unwrap(),
        topic_title: "Raft".into(),
        target_level: MasteryLevel::INDEPENDENT,
        reveal_threshold: 2,
        initial_prompt: "Raft".into(),
        ambiguous_intent: false,
        allow_code_exercises,
        scheduler: SchedulerConfig::default(),
        source_ids: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
        view: view(),
        topic_subskills: Vec::new(),
    };

    let enabled = serde_json::to_value(event(true)).unwrap();
    assert!(
        enabled.get("allow_code_exercises").is_none(),
        "true must stay off the wire so M1-M7 logs are byte-identical"
    );
    let gated = serde_json::to_value(event(false)).unwrap();
    assert_eq!(gated["allow_code_exercises"], serde_json::json!(false));

    // A legacy event without the field replays as code-enabled.
    let mut legacy = enabled;
    legacy
        .as_object_mut()
        .unwrap()
        .remove("allow_code_exercises");
    let DomainEvent::SessionStarted {
        allow_code_exercises,
        ..
    } = serde_json::from_value(legacy).unwrap()
    else {
        panic!("wrong variant");
    };
    assert!(allow_code_exercises);
}

#[test]
fn scheduler_defaults_match_plan_and_weights_serialize_as_array() {
    let cfg = SchedulerConfig::default();
    assert_eq!(cfg.desired_retention, 0.9);
    assert_eq!(cfg.fsrs_weights, FSRS5_DEFAULT_WEIGHTS);
    assert_eq!(cfg.fsrs_weights.len(), 19);
    assert_eq!((cfg.fire_min_credit, cfg.fire_max_depth), (0.1, 4));
    assert_eq!(
        (
            cfg.frontier_turn_budget,
            cfg.cold_recall_max,
            cfg.synthesis_items
        ),
        (12, 3, 2)
    );
    assert_eq!(
        (cfg.surprise_interval_min, cfg.surprise_interval_max),
        (3, 8)
    );
    let json = serde_json::to_value(&cfg).unwrap();
    assert_eq!(json["fsrs_weights"].as_array().unwrap().len(), 19);
    // A partial config fills in the rest from defaults.
    let partial: SchedulerConfig = serde_json::from_str(r#"{"desired_retention":0.85}"#).unwrap();
    assert_eq!(partial.desired_retention, 0.85);
    assert_eq!(partial.fsrs_weights, FSRS5_DEFAULT_WEIGHTS);
}

#[test]
fn rating_serializes_snake_case_with_fsrs_numeric_values() {
    assert_eq!(
        serde_json::to_string(&FsrsRating::Again).unwrap(),
        "\"again\""
    );
    assert_eq!(FsrsRating::Again as u8, 1);
    assert_eq!(FsrsRating::Easy as u8, 4);
}

#[test]
fn absent_feedback_is_omitted_and_present_feedback_round_trips() {
    let absent = serde_json::to_value(view()).unwrap();
    assert!(
        absent.get("last_feedback").is_none(),
        "an unassessed view must serialize exactly as before"
    );

    let mut assessed = view();
    assessed.last_feedback = Some(TurnFeedback {
        verdict: VerdictKind::Partial,
        summary: "You named the symptom, not the cause.".into(),
    });
    let json = serde_json::to_string(&assessed).unwrap();
    let back: ActiveWorkspaceView = serde_json::from_str(&json).unwrap();
    assert_eq!(back, assessed);
    assert!(json.contains("\"last_feedback\""));
    assert!(json.contains("\"partial\""));
}

#[test]
fn capture_item_round_trips_and_validates_id() {
    let item = CaptureItem {
        id: CaptureId::new("cap-1").unwrap(),
        concept: "log compaction".into(),
        source: Some(SourceRef {
            path: "notes/raft.md".into(),
            line: Some(12),
        }),
        captured_at: Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap(),
        status: CaptureStatus::Mapped {
            topic_id: TopicId::new("raft-consensus").unwrap(),
        },
    };
    let back: CaptureItem = serde_json::from_str(&serde_json::to_string(&item).unwrap()).unwrap();
    assert_eq!(back, item);
    assert!(CaptureId::new("Not A Slug").is_err());
}
