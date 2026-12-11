#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use intersect_domain::{
    BeliefId, DomainEvent, EVENT_SCHEMA_VERSION, EventEnvelope, EventSeq, FsrsState,
    HASH_EMBEDDING_DIMS, MasteryLevel, SessionId, SourceId, SourceRecord, Subskill, SubskillId,
    Topic, TopicId,
};
use intersect_memory::{ChunkedSource, VaultConfig};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, ObjectId, Stream, dictionary};

pub fn sid(raw: &str) -> SourceId {
    SourceId::new(raw).unwrap()
}

pub fn tid(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}

pub fn skid(raw: &str) -> SubskillId {
    SubskillId::new(raw).unwrap()
}

pub fn sess(raw: &str) -> SessionId {
    SessionId::new(raw).unwrap()
}

pub fn bid(raw: &str) -> BeliefId {
    BeliefId::new(raw).unwrap()
}

pub fn at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

pub fn utc(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
}

pub fn hash_config() -> VaultConfig {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "hash".into();
    config.embeddings.model = "hash".into();
    config.embeddings.dimensions = HASH_EMBEDDING_DIMS;
    config
}

pub fn page_stream(text: &str) -> Stream {
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(text.as_bytes().to_vec())]),
            Operation::new("ET", vec![]),
        ],
    };
    Stream::new(dictionary! {}, content.encode().unwrap())
}

pub fn push_page(
    doc: &mut Document,
    pages_id: ObjectId,
    resources_id: ObjectId,
    text: &str,
) -> ObjectId {
    let content_id = doc.add_object(page_stream(text));
    doc.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Resources" => resources_id,
        "Contents" => content_id,
    })
}

pub fn build_pdf(pages: &[&str]) -> Vec<u8> {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut kids = Vec::new();
    for text in pages {
        kids.push(Object::from(push_page(
            &mut doc,
            pages_id,
            resources_id,
            text,
        )));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

pub fn source_record(id: &SourceId, origin_path: &Path, chunked: &ChunkedSource) -> SourceRecord {
    SourceRecord {
        id: id.clone(),
        title: chunked.title.clone(),
        kind: chunked.kind,
        origin_path: origin_path.to_string_lossy().into_owned(),
        content_hash: chunked.content_hash.clone(),
        ingested_at: at(),
        chunk_count: chunked.chunks.len(),
        topics: Vec::new(),
        summary_markdown: chunked.outline_markdown.clone(),
        detected_language: Default::default(),
    }
}

pub fn envelope(seq: u64, at: DateTime<Utc>, event: DomainEvent) -> EventEnvelope {
    EventEnvelope {
        schema_version: EVENT_SCHEMA_VERSION,
        seq: EventSeq::new(seq),
        at,
        event,
    }
}

pub fn subskill(id: &str, topics: &[&str], mastery: MasteryLevel) -> Subskill {
    Subskill {
        id: skid(id),
        title: id.into(),
        topics: topics.iter().map(|t| tid(t)).collect(),
        mastery_level: mastery,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: Vec::new(),
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
    }
}

pub fn topic(id: &str, title: &str, subskills: &[&str]) -> Topic {
    Topic {
        id: tid(id),
        title: title.into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: subskills.iter().map(|s| skid(s)).collect(),
        parent_topic: None,
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        placement_completed: false,
        study_language: Default::default(),
    }
}
