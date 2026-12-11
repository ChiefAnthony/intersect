use chrono::{TimeZone, Utc};
use intersect_domain::{
    ExcerptInterrogationArtifact, HASH_EMBEDDING_DIMS, SourceChunk, SourceKind, SourceRecord,
    hash_embed, validate_excerpt_against_chunk, validate_excerpt_artifact_structure,
};
use intersect_domain::{SourceId, TopicId};

fn source_id() -> SourceId {
    SourceId::new("src-raft").unwrap()
}

fn chunk() -> SourceChunk {
    SourceChunk {
        source_id: source_id(),
        chunk_index: 3,
        citation: "raft.md:10-14 (# Leader Election)".into(),
        file_path: Some("raft.md".into()),
        start_line: Some(10),
        end_line: Some(14),
        page: None,
        heading: Some("Leader Election".into()),
        section_index: None,
        content: "A leader needs a majority of votes before it can commit entries.".into(),
        content_hash: "abc123".into(),
    }
}

fn artifact() -> ExcerptInterrogationArtifact {
    ExcerptInterrogationArtifact {
        source_id: source_id(),
        chunk_index: 3,
        citation: "raft.md:10-14 (# Leader Election)".into(),
        excerpt_markdown: "A leader needs a majority\nof votes before it can commit entries."
            .into(),
        highlighted_anchor: "a majority of votes".into(),
        question: "Why does a leader need a majority of votes?".into(),
        grounding_rubric: "Mentions quorum intersection and majority agreement.".into(),
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[test]
fn source_kind_serializes_as_snake_case() {
    for (kind, text) in [
        (SourceKind::Pdf, "pdf"),
        (SourceKind::Markdown, "markdown"),
        (SourceKind::Codebase, "codebase"),
        (SourceKind::File, "file"),
    ] {
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(json, format!("\"{text}\""));
        assert_eq!(serde_json::from_str::<SourceKind>(&json).unwrap(), kind);
    }
}

#[test]
fn source_record_round_trips_and_defaults_optional_fields() {
    let record = SourceRecord {
        id: source_id(),
        title: "Raft paper notes".into(),
        kind: SourceKind::Markdown,
        origin_path: "/notes/raft.md".into(),
        content_hash: "abc123".into(),
        ingested_at: Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap(),
        chunk_count: 12,
        topics: vec![TopicId::new("raft-consensus").unwrap()],
        summary_markdown: "Overview".into(),
        detected_language: Default::default(),
    };
    let json = serde_json::to_string(&record).unwrap();
    assert_eq!(serde_json::from_str::<SourceRecord>(&json).unwrap(), record);

    let bare: SourceRecord = serde_json::from_str(
        r#"{"id":"src-raft","title":"T","kind":"pdf","origin_path":"/p.pdf","content_hash":"h","ingested_at":"2026-12-08T12:00:00Z","chunk_count":1}"#,
    )
    .unwrap();
    assert!(bare.topics.is_empty());
    assert!(bare.summary_markdown.is_empty());
    assert!(!serde_json::to_string(&bare).unwrap().contains("\"topics\""));
}

#[test]
fn source_chunk_round_trips_and_skips_absent_locators() {
    let chunk = chunk();
    let json = serde_json::to_string(&chunk).unwrap();
    assert_eq!(serde_json::from_str::<SourceChunk>(&json).unwrap(), chunk);

    let with_section = SourceChunk {
        section_index: Some(1),
        ..chunk
    };
    let with_section_json = serde_json::to_string(&with_section).unwrap();
    assert_eq!(
        serde_json::from_str::<SourceChunk>(&with_section_json).unwrap(),
        with_section
    );

    let bare: SourceChunk = serde_json::from_str(
        r#"{"source_id":"src-raft","chunk_index":0,"citation":"a","content":"c","content_hash":"h"}"#,
    )
    .unwrap();
    assert_eq!(bare.section_index, None);
    let rendered = serde_json::to_string(&bare).unwrap();
    for absent in [
        "file_path",
        "start_line",
        "end_line",
        "page",
        "heading",
        "section_index",
    ] {
        assert!(!rendered.contains(absent), "{absent} should be skipped");
    }
}

#[test]
fn hash_embed_is_deterministic_unit_norm_and_zero_for_empty_input() {
    let text = "Raft leader election requires a majority quorum.";
    let first = hash_embed(text, HASH_EMBEDDING_DIMS);
    let second = hash_embed(text, HASH_EMBEDDING_DIMS);
    assert_eq!(first, second);
    assert_eq!(first.len(), HASH_EMBEDDING_DIMS);
    let norm = first.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-5, "expected unit norm, got {norm}");
    assert!(first.iter().any(|v| *v != 0.0));

    assert!(hash_embed(text, 0).is_empty());
    assert_eq!(
        hash_embed("   !!! ", 8),
        vec![0.0; 8],
        "empty token stream must map to an all-zero vector"
    );
}

#[test]
fn hash_embed_shared_terms_score_higher_than_unrelated_text() {
    let anchor = hash_embed("raft leader election quorum", HASH_EMBEDDING_DIMS);
    let related = hash_embed("raft leader election safety", HASH_EMBEDDING_DIMS);
    let unrelated = hash_embed("banana bread recipe", HASH_EMBEDDING_DIMS);
    assert!(
        cosine(&anchor, &related) > cosine(&anchor, &unrelated),
        "shared terms must produce a higher cosine similarity"
    );
}

#[test]
fn excerpt_anchor_matches_across_wrapped_whitespace() {
    let mut artifact = artifact();
    artifact.excerpt_markdown = "one two\nthree  four\nfive".into();
    artifact.highlighted_anchor = "two three four".into();
    validate_excerpt_artifact_structure(&artifact).unwrap();
}

#[test]
fn excerpt_structure_rejects_empty_fields_and_missing_anchor() {
    for clear in [
        |a: &mut ExcerptInterrogationArtifact| a.citation.clear(),
        |a: &mut ExcerptInterrogationArtifact| a.excerpt_markdown.clear(),
        |a: &mut ExcerptInterrogationArtifact| a.highlighted_anchor.clear(),
        |a: &mut ExcerptInterrogationArtifact| a.question.clear(),
        |a: &mut ExcerptInterrogationArtifact| a.grounding_rubric.clear(),
    ] {
        let mut artifact = artifact();
        clear(&mut artifact);
        assert!(validate_excerpt_artifact_structure(&artifact).is_err());
    }

    let mut artifact = artifact();
    artifact.highlighted_anchor = "not in the excerpt".into();
    assert!(validate_excerpt_artifact_structure(&artifact).is_err());
}

#[test]
fn excerpt_must_match_the_authoritative_chunk_identity() {
    validate_excerpt_against_chunk(&artifact(), &chunk()).unwrap();

    let mut wrong_source = artifact();
    wrong_source.source_id = SourceId::new("src-other").unwrap();
    assert!(validate_excerpt_against_chunk(&wrong_source, &chunk()).is_err());

    let mut wrong_index = artifact();
    wrong_index.chunk_index = 4;
    assert!(validate_excerpt_against_chunk(&wrong_index, &chunk()).is_err());

    let mut fabricated = artifact();
    fabricated.citation = "raft.md:99-101 (# Fabricated)".into();
    assert!(validate_excerpt_against_chunk(&fabricated, &chunk()).is_err());
}

#[test]
fn topic_and_curriculum_sources_round_trip_and_default_to_empty() {
    let topic: intersect_domain::Topic = serde_json::from_str(
        r#"{"id":"raft-consensus","title":"Raft","target_level":4,"subskills":[]}"#,
    )
    .unwrap();
    assert!(topic.sources.is_empty());

    let mut topic = topic;
    topic.sources = vec![source_id()];
    let json = serde_json::to_string(&topic).unwrap();
    assert!(json.contains("\"sources\":[\"src-raft\"]"));
    assert_eq!(
        serde_json::from_str::<intersect_domain::Topic>(&json).unwrap(),
        topic
    );

    let curriculum: intersect_domain::MappedCurriculum =
        serde_json::from_str(r#"{"topic_id":"raft-consensus","title":"Raft","subskills":[]}"#)
            .unwrap();
    assert!(curriculum.sources.is_empty());

    let curriculum = intersect_domain::MappedCurriculum {
        sources: vec![source_id()],
        ..curriculum
    };
    let json = serde_json::to_string(&curriculum).unwrap();
    assert!(json.contains("\"sources\":[\"src-raft\"]"));
    assert_eq!(
        serde_json::from_str::<intersect_domain::MappedCurriculum>(&json).unwrap(),
        curriculum
    );
}
