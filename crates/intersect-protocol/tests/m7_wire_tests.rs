use chrono::{TimeZone, Utc};
use intersect_domain::{MasteryLevel, SourceId, SourceKind, SourceScope, SourceSection, TopicId};
use intersect_protocol::{
    GetSourceOutlineParams, GetSourceOutlineResult, PlanBookParams, PlanBookResult, SourceSummary,
    StartTrackParams, TopicSummary, methods,
};

fn source_id() -> SourceId {
    SourceId::new("src-raft").unwrap()
}

fn topic_id() -> TopicId {
    TopicId::new("raft-consensus").unwrap()
}

fn source_summary() -> SourceSummary {
    SourceSummary {
        source_id: source_id(),
        title: "Raft book".into(),
        kind: SourceKind::Pdf,
        origin_path: "/books/raft.pdf".into(),
        chunk_count: 80,
        ingested_at: Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap(),
        topics: vec![topic_id()],
    }
}

fn section() -> SourceSection {
    SourceSection {
        source_id: source_id(),
        section_index: 2,
        title: "Log Replication".into(),
        level: 1,
        page_start: Some(25),
        page_end: Some(48),
        chunk_start: 40,
        chunk_end: 79,
    }
}

fn topic_summary(id: TopicId, container: bool) -> TopicSummary {
    TopicSummary {
        topic_id: id,
        title: "Raft".into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskill_count: 5,
        parent_topic: None,
        sources: vec![source_id()],
        is_book_container: container,
    }
}

#[test]
fn start_track_params_v1_payload_stays_byte_identical() {
    let legacy = r#"{"topic":"Raft","target_level":4,"ambiguous":false}"#;
    let params: StartTrackParams = serde_json::from_str(legacy).unwrap();
    assert_eq!(params.topic.as_deref(), Some("Raft"));
    assert_eq!(params.topic_id, None);
    assert!(params.source_scopes.is_empty());
    assert_eq!(params.parent_topic, None);
    assert_eq!(serde_json::to_string(&params).unwrap(), legacy);
}

#[test]
fn start_track_params_round_trip_topic_id_scopes_and_parent() {
    let params = StartTrackParams {
        topic: None,
        capture_id: None,
        target_level: Some(MasteryLevel::GUIDED),
        ambiguous: false,
        source_ids: vec![source_id()],
        topic_id: Some(topic_id()),
        source_scopes: vec![SourceScope {
            source_id: source_id(),
            source_content_hash: "book-hash".into(),
            section_indices: vec![2, 3],
            page_start: Some(25),
            page_end: Some(72),
        }],
        parent_topic: Some(TopicId::new("systems-book").unwrap()),
    };
    let json = serde_json::to_string(&params).unwrap();
    assert_eq!(
        serde_json::from_str::<StartTrackParams>(&json).unwrap(),
        params
    );
}

#[test]
fn topic_summary_v1_payload_stays_byte_identical() {
    let legacy =
        r#"{"topic_id":"raft-consensus","title":"Raft","target_level":4,"subskill_count":5}"#;
    let summary: TopicSummary = serde_json::from_str(legacy).unwrap();
    assert_eq!(summary.parent_topic, None);
    assert!(summary.sources.is_empty());
    assert!(!summary.is_book_container);
    assert_eq!(serde_json::to_string(&summary).unwrap(), legacy);
}

#[test]
fn topic_summary_round_trips_parent_sources_and_book_container() {
    let summary = TopicSummary {
        parent_topic: Some(TopicId::new("systems-book").unwrap()),
        ..topic_summary(topic_id(), true)
    };
    let json = serde_json::to_string(&summary).unwrap();
    assert!(json.contains(r#""is_book_container":true"#));
    assert_eq!(
        serde_json::from_str::<TopicSummary>(&json).unwrap(),
        summary
    );

    let plain = topic_summary(topic_id(), false);
    assert!(
        !serde_json::to_string(&plain)
            .unwrap()
            .contains("is_book_container")
    );
}

#[test]
fn get_source_outline_round_trips() {
    let params = GetSourceOutlineParams {
        source_id: source_id(),
    };
    let json = serde_json::to_string(&params).unwrap();
    assert_eq!(
        serde_json::from_str::<GetSourceOutlineParams>(&json).unwrap(),
        params
    );

    let result = GetSourceOutlineResult {
        source: source_summary(),
        sections: vec![section()],
    };
    let json = serde_json::to_string(&result).unwrap();
    assert_eq!(
        serde_json::from_str::<GetSourceOutlineResult>(&json).unwrap(),
        result
    );
}

#[test]
fn plan_book_params_defaults_and_result_round_trip() {
    let minimal: PlanBookParams = serde_json::from_str(r#"{"source_id":"src-raft"}"#).unwrap();
    assert_eq!(minimal.title, None);
    assert_eq!(minimal.target_level, None);
    assert!(minimal.section_indices.is_empty());
    assert_eq!(minimal.study_language, None);
    let rendered = serde_json::to_string(&minimal).unwrap();
    assert_eq!(rendered, r#"{"source_id":"src-raft"}"#);

    let params = PlanBookParams {
        source_id: source_id(),
        title: Some("Raft".into()),
        target_level: Some(MasteryLevel::INDEPENDENT),
        section_indices: vec![0, 1, 2],
        study_language: Some("sv".into()),
    };
    let json = serde_json::to_string(&params).unwrap();
    assert_eq!(
        serde_json::from_str::<PlanBookParams>(&json).unwrap(),
        params
    );

    let result = PlanBookResult {
        parent_topic: topic_summary(TopicId::new("systems-book").unwrap(), true),
        chapter_topics: vec![topic_summary(topic_id(), false)],
    };
    let json = serde_json::to_string(&result).unwrap();
    assert_eq!(
        serde_json::from_str::<PlanBookResult>(&json).unwrap(),
        result
    );
}

#[test]
fn m7_method_constants_are_frozen() {
    assert_eq!(methods::GET_SOURCE_OUTLINE, "get_source_outline");
    assert_eq!(methods::PLAN_BOOK, "plan_book");
    assert_eq!(intersect_protocol::PROTOCOL_VERSION, 1);
}
