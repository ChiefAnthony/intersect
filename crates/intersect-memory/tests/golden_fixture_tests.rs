//! Golden event-log fixtures: the on-disk event format is append-only, so old logs must keep
//! loading, replaying and re-serializing to equivalent JSON.
//!
//! `m1_full_session.events.jsonl` was generated with the real binary in mock mode
//! (`intersect --mock --json start "Raft Consensus" --target 5 --ambiguous`, then `resume`) and
//! exercises every `DomainEvent` variant, including a failed-then-retried final exam.

use std::collections::BTreeSet;
use std::fs;

use intersect_domain::{
    DomainEvent, EventEnvelope, MasteryLevel, SessionId, SubskillId, TrackPhase,
};
use intersect_engine::SessionState;
use intersect_memory::VaultStore;
use serde_json::Value;
use tempfile::TempDir;

const FULL_FIXTURE: &str = include_str!("fixtures/m1_full_session.events.jsonl");

/// Every `DomainEvent` variant (serde `type` tag). Dropping or renaming one from the fixture, or
/// from the enum, must be a visible, deliberate change here.
const EXPECTED_VARIANTS: &[&str] = &[
    "session_started",
    "intent_resolved",
    "curriculum_mapped",
    "diagnostic_turn_recorded",
    "placement_confirmed",
    "learner_submitted",
    "tutor_turn_committed",
    "devils_advocate_held",
    "devils_advocate_resolved",
    "mastery_updated",
    "progress_viewed",
    "returned_to_study",
    "difficulty_changed",
    "just_tell_me_invoked",
    "session_paused",
    "session_resumed",
    "final_assessment_queued",
    "final_assessment_item_scored",
    "track_completed",
];

fn load_full() -> (TempDir, SessionId, Vec<EventEnvelope>) {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let sid = SessionId::new("sess-b3ec3361").unwrap();
    fs::write(vault.session_events_path(&sid), FULL_FIXTURE).unwrap();
    let events = vault.load_session_events(&sid).unwrap();
    (tmp, sid, events)
}

#[test]
fn full_session_fixture_covers_every_domain_event_variant() {
    let present: BTreeSet<String> = FULL_FIXTURE
        .lines()
        .map(|l| {
            let v: Value = serde_json::from_str(l).unwrap();
            v["event"]["type"].as_str().unwrap().to_owned()
        })
        .collect();
    let expected: BTreeSet<String> = EXPECTED_VARIANTS.iter().map(|s| (*s).to_owned()).collect();
    let missing: Vec<_> = expected.difference(&present).collect();
    let unexpected: Vec<_> = present.difference(&expected).collect();
    assert!(missing.is_empty(), "fixture lost variants: {missing:?}");
    assert!(
        unexpected.is_empty(),
        "fixture has variants missing from EXPECTED_VARIANTS (update the list): {unexpected:?}"
    );
}

#[test]
fn full_session_fixture_loads_and_replays_to_completed_track() {
    let (_tmp, sid, events) = load_full();
    assert_eq!(events.len(), FULL_FIXTURE.lines().count());

    let state = SessionState::replay(&events).unwrap();
    assert_eq!(state.session_id, sid);
    assert_eq!(state.phase, TrackPhase::Completed);
    assert_eq!(state.target_level, MasteryLevel::CAN_TEACH);
    assert!(!state.paused);
    assert_eq!(state.last_seq, events.last().unwrap().seq);
    assert_eq!(state.topic_subskills.len(), 4);

    // The track reached its target: the integrative subskill's last mastery update is CanTeach.
    let synthesis = SubskillId::new("raft-consensus-synthesis").unwrap();
    let last_update = events
        .iter()
        .rev()
        .find_map(|e| match &e.event {
            DomainEvent::MasteryUpdated {
                subskill_id,
                after_level,
                ..
            } if *subskill_id == synthesis => Some(*after_level),
            _ => None,
        })
        .expect("synthesis subskill has a mastery update");
    assert_eq!(last_update, MasteryLevel::CAN_TEACH);

    // The first final exam had a failed item, and a second exam was queued and passed.
    let scored: Vec<bool> = events
        .iter()
        .filter_map(|e| match &e.event {
            DomainEvent::FinalAssessmentItemScored { passed, .. } => Some(*passed),
            _ => None,
        })
        .collect();
    assert!(scored.contains(&false), "expected a failed exam item");
    assert!(scored.last().copied().unwrap());
}

#[test]
fn full_session_fixture_replay_is_deterministic() {
    let (_tmp, _sid, events) = load_full();
    let a = SessionState::replay(&events).unwrap();
    let b = SessionState::replay(&events).unwrap();
    assert_eq!(a, b);
}

#[test]
fn every_fixture_line_round_trips_through_the_typed_event_losslessly() {
    for (label, fixture) in [
        (
            "m1_session",
            include_str!("fixtures/m1_session.events.jsonl"),
        ),
        ("m1_full_session", FULL_FIXTURE),
    ] {
        for (i, line) in fixture.lines().enumerate() {
            let original: Value = serde_json::from_str(line).unwrap();
            let typed: EventEnvelope = serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("{label} line {}: {e}", i + 1));
            // Via a string, not `to_value`: f32 fields (edge weights) widen to f64 noise in
            // `to_value` but serialize to their shortest f32 text, exactly as written to disk.
            let reserialized: Value =
                serde_json::from_str(&serde_json::to_string(&typed).unwrap()).unwrap();
            assert_eq!(
                reserialized,
                original,
                "{label} line {} does not round-trip",
                i + 1
            );
        }
    }
}
