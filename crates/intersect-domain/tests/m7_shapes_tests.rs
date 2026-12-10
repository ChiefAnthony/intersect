use std::collections::HashSet;

use intersect_domain::{
    MappedCurriculum, ProposedSourceAnchor, ProposedSubskill, SourceChunk, SourceChunkRef,
    SourceId, SourceScope, SourceSection, Subskill, Topic, TopicId,
    validate_and_stamp_grounded_curriculum,
};

fn source_id() -> SourceId {
    SourceId::new("src-raft").unwrap()
}

fn other_source_id() -> SourceId {
    SourceId::new("src-other").unwrap()
}

fn chunk(index: u32, citation: &str, content_hash: &str) -> SourceChunk {
    SourceChunk {
        source_id: source_id(),
        chunk_index: index,
        citation: citation.into(),
        file_path: Some("raft.pdf".into()),
        start_line: None,
        end_line: None,
        page: Some(index + 1),
        heading: Some("Leader Election".into()),
        section_index: Some(1),
        content: format!("Chunk {index} body."),
        content_hash: content_hash.into(),
    }
}

fn candidates() -> Vec<SourceChunk> {
    vec![
        chunk(0, "raft.pdf p.1 (# Leader Election)", "hash-zero"),
        chunk(1, "raft.pdf p.2 (# Leader Election)", "hash-one"),
        chunk(2, "raft.pdf p.3 (# Log Replication)", "hash-two"),
        chunk(3, "raft.pdf p.4 (# Safety)", "hash-three"),
    ]
}

fn anchor(source: SourceId, chunk_index: u32) -> ProposedSourceAnchor {
    ProposedSourceAnchor {
        source_id: source,
        chunk_index,
    }
}

#[test]
fn source_section_round_trips_and_skips_missing_pages() {
    let section = SourceSection {
        source_id: source_id(),
        section_index: 3,
        title: "Log Replication".into(),
        level: 1,
        page_start: Some(12),
        page_end: Some(24),
        chunk_start: 40,
        chunk_end: 79,
    };
    let json = serde_json::to_string(&section).unwrap();
    assert_eq!(
        serde_json::from_str::<SourceSection>(&json).unwrap(),
        section
    );

    let bare: SourceSection = serde_json::from_str(
        r#"{"source_id":"src-raft","section_index":0,"title":"Intro","level":0,"chunk_start":0,"chunk_end":4}"#,
    )
    .unwrap();
    assert_eq!(bare.page_start, None);
    assert_eq!(bare.page_end, None);
    let rendered = serde_json::to_string(&bare).unwrap();
    assert!(!rendered.contains("page_start"));
    assert!(!rendered.contains("page_end"));
}

#[test]
fn source_chunk_round_trips_optional_section_index() {
    let with_section = chunk(2, "raft.pdf p.3", "hash-two");
    let json = serde_json::to_string(&with_section).unwrap();
    assert_eq!(
        serde_json::from_str::<SourceChunk>(&json).unwrap(),
        with_section
    );

    let bare: SourceChunk = serde_json::from_str(
        r#"{"source_id":"src-raft","chunk_index":0,"citation":"a","content":"c","content_hash":"h"}"#,
    )
    .unwrap();
    assert_eq!(bare.section_index, None);
    assert!(
        !serde_json::to_string(&bare)
            .unwrap()
            .contains("section_index")
    );
}

#[test]
fn source_chunk_ref_round_trips_and_defaults_empty_hash() {
    let reference = SourceChunkRef {
        source_id: source_id(),
        chunk_index: 1,
        citation: "raft.pdf p.2 (# Leader Election)".into(),
        content_hash: "hash-one".into(),
    };
    let json = serde_json::to_string(&reference).unwrap();
    assert_eq!(
        serde_json::from_str::<SourceChunkRef>(&json).unwrap(),
        reference
    );

    let bare: SourceChunkRef =
        serde_json::from_str(r#"{"source_id":"src-raft","chunk_index":1,"citation":"a"}"#).unwrap();
    assert!(bare.content_hash.is_empty());
    assert!(
        !serde_json::to_string(&bare)
            .unwrap()
            .contains("content_hash")
    );

    let mut seen = HashSet::new();
    assert!(seen.insert(reference.clone()));
    assert!(!seen.insert(reference));
}

#[test]
fn proposed_source_anchor_round_trips_exact_architect_json() {
    let exact: ProposedSourceAnchor =
        serde_json::from_str(r#"{"source_id":"src-raft","chunk_index":2}"#).unwrap();
    assert_eq!(exact, anchor(source_id(), 2));
    assert_eq!(
        serde_json::to_string(&exact).unwrap(),
        r#"{"source_id":"src-raft","chunk_index":2}"#
    );

    let mut seen = HashSet::new();
    assert!(seen.insert(exact.clone()));
    assert!(!seen.insert(exact));
}

#[test]
fn source_scope_round_trips_and_defaults_optional_fields() {
    let scope = SourceScope {
        source_id: source_id(),
        source_content_hash: "book-hash".into(),
        section_indices: vec![1, 2, 3],
        page_start: Some(10),
        page_end: Some(36),
    };
    let json = serde_json::to_string(&scope).unwrap();
    assert_eq!(serde_json::from_str::<SourceScope>(&json).unwrap(), scope);

    let bare: SourceScope = serde_json::from_str(r#"{"source_id":"src-raft"}"#).unwrap();
    assert!(bare.source_content_hash.is_empty());
    assert!(bare.section_indices.is_empty());
    assert_eq!(bare.page_start, None);
    assert_eq!(bare.page_end, None);
    let rendered = serde_json::to_string(&bare).unwrap();
    for absent in [
        "source_content_hash",
        "section_indices",
        "page_start",
        "page_end",
    ] {
        assert!(!rendered.contains(absent), "{absent} should be skipped");
    }

    let mut seen = HashSet::new();
    assert!(seen.insert(scope.clone()));
    assert!(!seen.insert(scope));
}

#[test]
fn subskill_round_trips_source_anchors_and_defaults_empty() {
    let mut subskill: Subskill = serde_json::from_str(
        r#"{"id":"raft-leader-election","title":"Leader Election","topics":["raft-consensus"],"mastery_level":0,"target_level":4}"#,
    )
    .unwrap();
    assert!(subskill.source_anchors.is_empty());
    assert!(
        !serde_json::to_string(&subskill)
            .unwrap()
            .contains("source_anchors")
    );

    subskill.source_anchors = vec![SourceChunkRef {
        source_id: source_id(),
        chunk_index: 1,
        citation: "raft.pdf p.2".into(),
        content_hash: "hash-one".into(),
    }];
    let json = serde_json::to_string(&subskill).unwrap();
    assert_eq!(serde_json::from_str::<Subskill>(&json).unwrap(), subskill);
}

#[test]
fn topic_round_trips_source_scopes_and_defaults_empty() {
    let mut topic: Topic = serde_json::from_str(
        r#"{"id":"raft-consensus","title":"Raft","target_level":4,"subskills":[]}"#,
    )
    .unwrap();
    assert!(topic.source_scopes.is_empty());
    assert!(
        !serde_json::to_string(&topic)
            .unwrap()
            .contains("source_scopes")
    );

    topic.source_scopes = vec![SourceScope {
        source_id: source_id(),
        source_content_hash: "book-hash".into(),
        section_indices: vec![1],
        page_start: Some(10),
        page_end: Some(24),
    }];
    let json = serde_json::to_string(&topic).unwrap();
    assert_eq!(serde_json::from_str::<Topic>(&json).unwrap(), topic);
}

#[test]
fn proposed_subskill_round_trips_anchors_and_defaults_empty() {
    let mut subskill: ProposedSubskill = serde_json::from_str(
        r#"{"id":"raft-leader-election","title":"Leader Election","prerequisites":[],"prerequisite_weights":{}}"#,
    )
    .unwrap();
    assert!(subskill.source_anchors.is_empty());
    assert!(subskill.resolved_anchors.is_empty());

    subskill.source_anchors = vec![anchor(source_id(), 1)];
    subskill.resolved_anchors = vec![SourceChunkRef {
        source_id: source_id(),
        chunk_index: 1,
        citation: "raft.pdf p.2".into(),
        content_hash: "hash-one".into(),
    }];
    let json = serde_json::to_string(&subskill).unwrap();
    assert_eq!(
        serde_json::from_str::<ProposedSubskill>(&json).unwrap(),
        subskill
    );
}

#[test]
fn mapped_curriculum_round_trips_scopes_and_parent_topic() {
    let mut curriculum: MappedCurriculum =
        serde_json::from_str(r#"{"topic_id":"raft-consensus","title":"Raft","subskills":[]}"#)
            .unwrap();
    assert!(curriculum.source_scopes.is_empty());
    assert_eq!(curriculum.parent_topic, None);

    curriculum.parent_topic = Some(TopicId::new("systems-book").unwrap());
    curriculum.source_scopes = vec![SourceScope {
        source_id: source_id(),
        source_content_hash: "book-hash".into(),
        section_indices: vec![2],
        page_start: None,
        page_end: None,
    }];
    let json = serde_json::to_string(&curriculum).unwrap();
    assert_eq!(
        serde_json::from_str::<MappedCurriculum>(&json).unwrap(),
        curriculum
    );

    let mut bare = curriculum;
    bare.parent_topic = None;
    bare.source_scopes.clear();
    let rendered = serde_json::to_string(&bare).unwrap();
    assert!(!rendered.contains("parent_topic"));
    assert!(!rendered.contains("source_scopes"));
}

#[test]
fn validate_stamps_authoritative_citation_and_hash_from_exact_architect_json() {
    let curriculum: MappedCurriculum = serde_json::from_str(
        r#"{
            "topic_id": "raft-consensus",
            "title": "Raft",
            "subskills": [{
                "id": "raft-leader-election",
                "title": "Leader Election",
                "prerequisites": [],
                "prerequisite_weights": {},
                "source_anchors": [
                    {"source_id": "src-raft", "chunk_index": 2},
                    {"source_id": "src-raft", "chunk_index": 0}
                ]
            }]
        }"#,
    )
    .unwrap();

    let stamped = validate_and_stamp_grounded_curriculum(curriculum, &candidates()).unwrap();
    let subskill = &stamped.subskills[0];
    assert_eq!(subskill.source_anchors.len(), 2);
    assert_eq!(
        subskill.resolved_anchors,
        vec![
            SourceChunkRef {
                source_id: source_id(),
                chunk_index: 2,
                citation: "raft.pdf p.3 (# Log Replication)".into(),
                content_hash: "hash-two".into(),
            },
            SourceChunkRef {
                source_id: source_id(),
                chunk_index: 0,
                citation: "raft.pdf p.1 (# Leader Election)".into(),
                content_hash: "hash-zero".into(),
            },
        ]
    );
}

#[test]
fn validate_overwrites_llm_sources_scopes_and_parent_topic() {
    let curriculum: MappedCurriculum = serde_json::from_str(
        r#"{
            "topic_id": "raft-consensus",
            "title": "Raft",
            "sources": ["src-injected"],
            "source_scopes": [{"source_id": "src-injected"}],
            "parent_topic": "llm-parent",
            "subskills": [
                {
                    "id": "raft-leader-election",
                    "title": "Leader Election",
                    "prerequisites": [],
                    "prerequisite_weights": {},
                    "source_anchors": [{"source_id": "src-other", "chunk_index": 0}]
                },
                {
                    "id": "raft-log-replication",
                    "title": "Log Replication",
                    "prerequisites": ["raft-leader-election"],
                    "prerequisite_weights": {"raft-leader-election": 0.7},
                    "source_anchors": [
                        {"source_id": "src-raft", "chunk_index": 2},
                        {"source_id": "src-other", "chunk_index": 0}
                    ]
                }
            ]
        }"#,
    )
    .unwrap();

    let mut candidates = candidates();
    candidates.push(SourceChunk {
        source_id: other_source_id(),
        ..chunk(0, "other.pdf p.1", "hash-other")
    });

    let stamped = validate_and_stamp_grounded_curriculum(curriculum, &candidates).unwrap();
    assert_eq!(
        stamped.sources,
        vec![other_source_id(), source_id()],
        "sources come from stamped anchors in first-seen order"
    );
    assert!(stamped.source_scopes.is_empty());
    assert_eq!(stamped.parent_topic, None);
}

#[test]
fn validate_rejects_empty_candidates() {
    let curriculum = MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft".into(),
        subskills: vec![ProposedSubskill {
            id: intersect_domain::SubskillId::new("raft-leader-election").unwrap(),
            title: "Leader Election".into(),
            prerequisites: Vec::new(),
            prerequisite_weights: Default::default(),
            initial_notes: String::new(),
            source_anchors: vec![anchor(source_id(), 0)],
            resolved_anchors: Vec::new(),
        }],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    let error = validate_and_stamp_grounded_curriculum(curriculum, &[]).unwrap_err();
    assert!(error.contains("no candidate source chunks"), "{error}");
}

#[test]
fn validate_rejects_subskill_without_anchors() {
    let curriculum = MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft".into(),
        subskills: vec![ProposedSubskill {
            id: intersect_domain::SubskillId::new("raft-leader-election").unwrap(),
            title: "Leader Election".into(),
            prerequisites: Vec::new(),
            prerequisite_weights: Default::default(),
            initial_notes: String::new(),
            source_anchors: Vec::new(),
            resolved_anchors: Vec::new(),
        }],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    let error = validate_and_stamp_grounded_curriculum(curriculum, &candidates()).unwrap_err();
    assert!(error.contains("has no source anchors"), "{error}");
}

#[test]
fn validate_rejects_anchor_absent_from_candidates() {
    let curriculum = MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft".into(),
        subskills: vec![ProposedSubskill {
            id: intersect_domain::SubskillId::new("raft-leader-election").unwrap(),
            title: "Leader Election".into(),
            prerequisites: Vec::new(),
            prerequisite_weights: Default::default(),
            initial_notes: String::new(),
            source_anchors: vec![anchor(source_id(), 99)],
            resolved_anchors: Vec::new(),
        }],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    let error = validate_and_stamp_grounded_curriculum(curriculum, &candidates()).unwrap_err();
    assert!(error.contains("missing chunk 99"), "{error}");

    let wrong_source = MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft".into(),
        subskills: vec![ProposedSubskill {
            id: intersect_domain::SubskillId::new("raft-leader-election").unwrap(),
            title: "Leader Election".into(),
            prerequisites: Vec::new(),
            prerequisite_weights: Default::default(),
            initial_notes: String::new(),
            source_anchors: vec![anchor(other_source_id(), 1)],
            resolved_anchors: Vec::new(),
        }],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    let error = validate_and_stamp_grounded_curriculum(wrong_source, &candidates()).unwrap_err();
    assert!(error.contains("src-other"), "{error}");
}

#[test]
fn validate_deduplicates_anchors_preserving_first_seen_order() {
    let curriculum = MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft".into(),
        subskills: vec![ProposedSubskill {
            id: intersect_domain::SubskillId::new("raft-leader-election").unwrap(),
            title: "Leader Election".into(),
            prerequisites: Vec::new(),
            prerequisite_weights: Default::default(),
            initial_notes: String::new(),
            source_anchors: vec![
                anchor(source_id(), 1),
                anchor(source_id(), 0),
                anchor(source_id(), 1),
                anchor(source_id(), 0),
                anchor(source_id(), 3),
            ],
            resolved_anchors: Vec::new(),
        }],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    let stamped = validate_and_stamp_grounded_curriculum(curriculum, &candidates()).unwrap();
    let indices: Vec<u32> = stamped.subskills[0]
        .resolved_anchors
        .iter()
        .map(|reference| reference.chunk_index)
        .collect();
    assert_eq!(indices, vec![1, 0, 3]);
    assert_eq!(
        stamped.subskills[0].resolved_anchors[0].content_hash,
        "hash-one"
    );
    assert_eq!(
        stamped.subskills[0].resolved_anchors[2].content_hash,
        "hash-three"
    );
}
