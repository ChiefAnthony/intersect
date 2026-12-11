//! Placed topics enter DeepStudySession directly; unplaced or mid-diagnostic topics still map
//! and diagnose. Replay must reconstruct the same state from the emitted log.

mod common;

use chrono::Duration;
use common::{make_subskill, make_topic, sid as sub, start_track_command, t0 as at, tid};
use intersect_domain::{
    Command, DomainEvent, Effect, FsrsState, MasteryLevel, SkillDag, TopicId, TrackPhase,
};
use intersect_engine::{EngineInput, SessionState, reduce};

fn topic_id() -> TopicId {
    tid("designing-data-intensive-applications")
}

fn dag(placement_completed: bool, mastery: MasteryLevel, fsrs: FsrsState) -> SkillDag {
    let mut dag = SkillDag::new();
    let topic = topic_id();
    let mut t = make_topic(
        topic.as_str(),
        "Designing Data-Intensive Applications",
        MasteryLevel::INDEPENDENT,
        vec![sub("reliability"), sub("scalability")],
    );
    t.placement_completed = placement_completed;
    dag.topics.insert(topic.clone(), t);
    for slug in ["reliability", "scalability"] {
        dag.subskills.insert(
            sub(slug),
            make_subskill(
                slug,
                slug,
                vec![topic.clone()],
                mastery,
                MasteryLevel::INDEPENDENT,
                fsrs.clone(),
            ),
        );
    }
    dag
}

fn start(dag: &SkillDag) -> intersect_engine::ReduceOutput {
    let mut cmd = start_track_command("sess-placed", "Designing Data-Intensive Applications");
    if let Command::StartTrack { topic_id: t, .. } = &mut cmd {
        *t = Some(topic_id());
    }
    reduce(None, dag, EngineInput::Command(cmd), at()).unwrap()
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
fn legacy_mastery_evidence_counts_as_placed() {
    for mastery in [MasteryLevel::NOVICE, MasteryLevel::GUIDED] {
        let dag = dag(false, mastery, FsrsState::default());
        let out = start(&dag);
        assert_direct_deep_study(&out, intersect_domain::SessionStage::FrontierClimb);
    }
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
    let seeded_by_diagnostic = FsrsState {
        stability: 4.0,
        difficulty: 5.0,
        last_reviewed: Some(at() - Duration::minutes(5)),
        due: Some(at() + Duration::days(4)),
    };
    for fsrs in [FsrsState::default(), seeded_by_diagnostic] {
        let dag = dag(false, MasteryLevel::UNSEEN, fsrs);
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
