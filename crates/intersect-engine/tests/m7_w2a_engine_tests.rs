use chrono::{TimeZone, Utc};
use intersect_domain::{
    Command, DomainEvent, Effect, EventEnvelope, MasteryLevel, SchedulerConfig, SessionId,
    SkillDag, SourceId, SourceScope, TopicId,
};
use intersect_engine::{EngineInput, SessionState, reduce};
use serde_json::json;

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

fn source(id: &str) -> SourceId {
    SourceId::new(id).unwrap()
}

fn topic(id: &str) -> TopicId {
    TopicId::new(id).unwrap()
}

fn scope(id: &str, hash: &str) -> SourceScope {
    SourceScope {
        source_id: source(id),
        source_content_hash: hash.into(),
        section_indices: Vec::new(),
        page_start: None,
        page_end: None,
    }
}

fn start_track(
    topic_prompt: &str,
    topic_id: Option<TopicId>,
    source_ids: Vec<SourceId>,
    source_scopes: Vec<SourceScope>,
    parent_topic: Option<TopicId>,
    ambiguous_intent: bool,
) -> EngineInput {
    EngineInput::Command(Command::StartTrack {
        session_id: SessionId::new("sess-w2a").unwrap(),
        topic_prompt: topic_prompt.into(),
        target_level: MasteryLevel::INDEPENDENT,
        reveal_threshold: 2,
        ambiguous_intent,
        allow_code_exercises: true,
        scheduler: SchedulerConfig::default(),
        source_ids,
        topic_id,
        source_scopes,
        parent_topic,
    })
}

fn generate_curriculum(effects: &[Effect]) -> &Effect {
    effects
        .iter()
        .find(|effect| matches!(effect, Effect::GenerateCurriculum { .. }))
        .expect("start track should request a curriculum")
}

#[test]
fn explicit_topic_id_wins_over_the_introduction_slug() {
    let explicit = topic("raft-consensus");
    let out = reduce(
        None,
        &SkillDag::new(),
        start_track(
            "Introduction",
            Some(explicit.clone()),
            Vec::new(),
            Vec::new(),
            None,
            false,
        ),
        now(),
    )
    .unwrap();

    assert_eq!(out.state.topic_id, explicit);
    let DomainEvent::SessionStarted { topic_id, .. } = &out.events[0].event else {
        panic!("first event should be session_started");
    };
    assert_eq!(topic_id, &explicit);
    let Effect::GenerateCurriculum { topic_id, .. } = generate_curriculum(&out.effects) else {
        unreachable!();
    };
    assert_eq!(topic_id, &explicit);
}

#[test]
fn missing_topic_id_still_derives_the_slug_from_the_prompt() {
    let out = reduce(
        None,
        &SkillDag::new(),
        start_track("Introduction", None, Vec::new(), Vec::new(), None, false),
        now(),
    )
    .unwrap();
    assert_eq!(out.state.topic_id, topic("introduction"));
}

#[test]
fn scopes_and_parent_topic_round_trip_through_events_state_and_effects() {
    let scopes = vec![scope("book", "book-hash"), scope("paper", "paper-hash")];
    let parent = topic("book-container");
    let out = reduce(
        None,
        &SkillDag::new(),
        start_track(
            "Raft Consensus",
            None,
            vec![source("book"), source("manual")],
            scopes.clone(),
            Some(parent.clone()),
            false,
        ),
        now(),
    )
    .unwrap();

    assert_eq!(
        out.state.source_ids,
        vec![source("book"), source("manual"), source("paper")]
    );
    assert_eq!(out.state.source_scopes, scopes);
    assert_eq!(out.state.parent_topic, Some(parent.clone()));

    let DomainEvent::SessionStarted {
        source_ids,
        source_scopes,
        parent_topic,
        ..
    } = &out.events[0].event
    else {
        panic!("first event should be session_started");
    };
    assert_eq!(
        source_ids,
        &vec![source("book"), source("manual"), source("paper")]
    );
    assert_eq!(source_scopes, &scopes);
    assert_eq!(parent_topic, &Some(parent.clone()));

    let Effect::GenerateCurriculum {
        source_ids,
        source_scopes,
        parent_topic,
        ..
    } = generate_curriculum(&out.effects)
    else {
        unreachable!();
    };
    assert_eq!(
        source_ids,
        &vec![source("book"), source("manual"), source("paper")]
    );
    assert_eq!(source_scopes, &scopes);
    assert_eq!(parent_topic, &Some(parent));

    let replayed = SessionState::replay(&out.events).unwrap();
    assert_eq!(replayed.source_scopes, scopes);
    assert_eq!(replayed.parent_topic, Some(topic("book-container")));

    let json = serde_json::to_string(&out.events).unwrap();
    let decoded: Vec<EventEnvelope> = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, out.events);
    assert_eq!(
        SessionState::replay(&decoded).unwrap().source_scopes,
        scopes
    );
}

#[test]
fn ambiguous_start_carries_scopes_through_confirm_intent() {
    let scopes = vec![scope("book", "book-hash")];
    let parent = topic("book-container");
    let started = reduce(
        None,
        &SkillDag::new(),
        start_track(
            "Raft Consensus",
            None,
            Vec::new(),
            scopes.clone(),
            Some(parent.clone()),
            true,
        ),
        now(),
    )
    .unwrap();
    assert!(
        !started
            .effects
            .iter()
            .any(|effect| matches!(effect, Effect::GenerateCurriculum { .. }))
    );

    let out = reduce(
        Some(&started.state),
        &SkillDag::new(),
        EngineInput::Command(Command::ConfirmIntent {
            mastery_track: true,
        }),
        now(),
    )
    .unwrap();
    let Effect::GenerateCurriculum {
        source_scopes,
        parent_topic,
        ..
    } = generate_curriculum(&out.effects)
    else {
        unreachable!();
    };
    assert_eq!(source_scopes, &scopes);
    assert_eq!(parent_topic, &Some(parent));
}

#[test]
fn empty_scopes_and_parent_topic_are_omitted_and_decode_as_defaults() {
    let out = reduce(
        None,
        &SkillDag::new(),
        start_track("Raft Consensus", None, Vec::new(), Vec::new(), None, false),
        now(),
    )
    .unwrap();
    let encoded = serde_json::to_value(&out.events[0]).unwrap();
    let event = encoded["event"].as_object().unwrap();
    assert!(!event.contains_key("source_scopes"));
    assert!(!event.contains_key("parent_topic"));

    let legacy: Command = serde_json::from_value(json!({
        "type": "start_track",
        "session_id": "sess-w2a",
        "topic_prompt": "Introduction",
        "target_level": 4,
        "reveal_threshold": 2,
        "ambiguous_intent": false,
        "scheduler": {},
        "source_ids": [],
    }))
    .unwrap();
    let Command::StartTrack {
        topic_id,
        source_scopes,
        parent_topic,
        ..
    } = legacy
    else {
        panic!("expected start_track");
    };
    assert_eq!(topic_id, None);
    assert!(source_scopes.is_empty());
    assert_eq!(parent_topic, None);

    let replayed = SessionState::replay(&out.events).unwrap();
    assert!(replayed.source_scopes.is_empty());
    assert_eq!(replayed.parent_topic, None);
}
