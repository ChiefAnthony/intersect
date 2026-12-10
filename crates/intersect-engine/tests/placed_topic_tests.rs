//! Placed topics enter DeepStudySession directly; unplaced or mid-diagnostic topics still map
//! and diagnose. Replay must reconstruct the same state from the emitted log.

use std::collections::BTreeMap;

use chrono::{Duration, TimeZone, Utc};
use intersect_domain::{
    Command, DomainEvent, Effect, FsrsState, MasteryLevel, SchedulerConfig, SessionId, SkillDag,
    Subskill, SubskillId, Topic, TopicId, TrackPhase,
};
use intersect_engine::{EngineInput, SessionState, reduce};

fn at() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

fn topic_id() -> TopicId {
    TopicId::new("designing-data-intensive-applications").unwrap()
}

fn sub(slug: &str) -> SubskillId {
    SubskillId::new(slug).unwrap()
}

fn dag(placement_completed: bool, mastery: MasteryLevel, fsrs: FsrsState) -> SkillDag {
    let mut dag = SkillDag::new();
    let topic = topic_id();
    dag.topics.insert(
        topic.clone(),
        Topic {
            id: topic.clone(),
            title: "Designing Data-Intensive Applications".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![sub("reliability"), sub("scalability")],
            parent_topic: None,
            overview_markdown: String::new(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed,
        },
    );
    for slug in ["reliability", "scalability"] {
        dag.subskills.insert(
            sub(slug),
            Subskill {
                id: sub(slug),
                title: slug.into(),
                topics: vec![topic.clone()],
                mastery_level: mastery,
                target_level: MasteryLevel::INDEPENDENT,
                prerequisites: Vec::new(),
                prerequisite_weights: BTreeMap::new(),
                fsrs: fsrs.clone(),
                evidence_at_current_level: Vec::new(),
                last_applied_events: BTreeMap::new(),
                notes_markdown: String::new(),
                source_anchors: Vec::new(),
            },
        );
    }
    dag
}

fn start(dag: &SkillDag) -> intersect_engine::ReduceOutput {
    reduce(
        None,
        dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-placed").unwrap(),
            topic_prompt: "Designing Data-Intensive Applications".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            ambiguous_intent: false,
            allow_code_exercises: true,
            scheduler: SchedulerConfig::default(),
            source_ids: Vec::new(),
            topic_id: Some(topic_id()),
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        at(),
    )
    .unwrap()
}

fn assert_direct_deep_study(
    out: &intersect_engine::ReduceOutput,
    expected_stage: intersect_domain::SessionStage,
) {
    assert_eq!(out.state.phase, TrackPhase::DeepStudySession);
    assert_eq!(out.state.stage, expected_stage);
    assert_eq!(out.state.topic_subskills.len(), 2);
    assert!(
        !out.events
            .iter()
            .any(|event| matches!(event.event, DomainEvent::CurriculumMapped { .. })),
        "a placed topic must not map curriculum"
    );
    assert!(
        !out.events
            .iter()
            .any(|event| matches!(event.event, DomainEvent::DiagnosticTurnRecorded { .. })),
        "a placed topic must not run the diagnostic"
    );
    assert!(
        out.events
            .iter()
            .any(|event| matches!(event.event, DomainEvent::StudyBlockStarted { .. })),
        "a placed topic opens a study block directly"
    );
    assert!(
        !out.effects
            .iter()
            .any(|effect| matches!(effect, Effect::GenerateCurriculum { .. })),
        "CurriculumArchitect must not be invoked for a placed topic"
    );
    assert!(
        out.effects
            .iter()
            .any(|effect| matches!(effect, Effect::InvokeTutorAgent { .. })),
        "the block asks the tutor for its opening question"
    );
}

#[test]
fn explicit_placement_completed_starts_in_deep_study_without_mapping_or_diagnostic() {
    let dag = dag(true, MasteryLevel::UNSEEN, FsrsState::default());
    let out = start(&dag);
    assert_direct_deep_study(&out, intersect_domain::SessionStage::FrontierClimb);
}

#[test]
fn legacy_mastery_or_fsrs_evidence_counts_as_placed() {
    for mastery in [MasteryLevel::NOVICE, MasteryLevel::GUIDED] {
        let dag = dag(false, mastery, FsrsState::default());
        let out = start(&dag);
        assert_direct_deep_study(&out, intersect_domain::SessionStage::FrontierClimb);
    }

    let reviewed = FsrsState {
        stability: 4.0,
        difficulty: 5.0,
        last_reviewed: Some(at() - Duration::days(1)),
        due: Some(at() + Duration::days(4)),
    };
    let dag = dag(false, MasteryLevel::UNSEEN, reviewed);
    let out = start(&dag);
    assert_direct_deep_study(&out, intersect_domain::SessionStage::FrontierClimb);
}

#[test]
fn a_due_placed_topic_opens_on_cold_recall() {
    let due = FsrsState {
        stability: 2.0,
        difficulty: 5.0,
        last_reviewed: Some(at() - Duration::days(40)),
        due: Some(at() - Duration::days(1)),
    };
    let dag = dag(true, MasteryLevel::UNSEEN, due);
    let out = start(&dag);
    assert_direct_deep_study(&out, intersect_domain::SessionStage::ColdRecall);
}

#[test]
fn a_fully_mastered_placed_topic_queues_the_final_exam_cleanly() {
    let dag = dag(true, MasteryLevel::INDEPENDENT, FsrsState::default());
    let out = start(&dag);
    assert_eq!(out.state.phase, TrackPhase::DeepStudySession);
    assert!(
        out.effects
            .iter()
            .any(|effect| matches!(effect, Effect::GenerateFinalExam { .. }))
    );
}

#[test]
fn quitting_mid_diagnostic_still_runs_the_diagnostic_next_time() {
    let dag = dag(false, MasteryLevel::UNSEEN, FsrsState::default());
    let out = start(&dag);
    assert_eq!(out.state.phase, TrackPhase::CurriculumMapping);
    assert!(
        out.events
            .iter()
            .all(|event| !matches!(event.event, DomainEvent::StudyBlockStarted { .. }))
    );
    assert!(
        out.effects
            .iter()
            .any(|effect| matches!(effect, Effect::GenerateCurriculum { .. }))
    );
}

#[test]
fn replay_reproduces_the_placed_start_state() {
    let dag = dag(true, MasteryLevel::UNSEEN, FsrsState::default());
    let out = start(&dag);
    let replayed = SessionState::replay(&out.events).unwrap();
    assert_eq!(replayed, out.state);
}

#[test]
fn m1_golden_log_still_needs_no_topic_subskills_field() {
    let raw = include_str!("../../intersect-memory/tests/fixtures/m1_session.events.jsonl");
    for line in raw.lines() {
        let value: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(
            value
                .get("event")
                .and_then(|event| event.get("topic_subskills"))
                .is_none(),
            "legacy logs must not gain the new field: {line}"
        );
        let parsed: intersect_domain::EventEnvelope = serde_json::from_str(line).unwrap();
        assert_eq!(serde_json::to_string(&parsed).unwrap(), line.trim_end());
    }
}
