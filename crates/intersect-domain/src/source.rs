use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{SourceId, TopicId};

pub const HASH_EMBEDDING_DIMS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Pdf,
    Markdown,
    Codebase,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: SourceId,
    pub title: String,
    pub kind: SourceKind,
    pub origin_path: String,
    pub content_hash: String,
    pub ingested_at: DateTime<Utc>,
    pub chunk_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<TopicId>,
    #[serde(default)]
    pub summary_markdown: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceChunk {
    pub source_id: SourceId,
    pub chunk_index: u32,
    pub citation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_index: Option<u32>,
    pub content: String,
    pub content_hash: String,
}

/// One structural section of a source, such as a PDF chapter or Markdown heading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSection {
    pub source_id: SourceId,
    pub section_index: u32,
    pub title: String,
    pub level: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_end: Option<u32>,
    pub chunk_start: u32,
    pub chunk_end: u32,
}

/// Authoritative, revision-pinned chunk reference persisted on subskills.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceChunkRef {
    pub source_id: SourceId,
    pub chunk_index: u32,
    pub citation: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
}

/// Unvalidated anchor emitted by CurriculumArchitect before Rust stamps citation and content_hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProposedSourceAnchor {
    pub source_id: SourceId,
    pub chunk_index: u32,
}

/// Revision-pinned source scope carried across wire, events, topics, sessions, and retrieval.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceScope {
    pub source_id: SourceId,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_content_hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_indices: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_end: Option<u32>,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Deterministic offline embedding over lowercased word unigrams, word bigrams, and
/// character trigrams, hashed into `dims` signed buckets and L2-normalized.
pub fn hash_embed(text: &str, dims: usize) -> Vec<f32> {
    if dims == 0 {
        return Vec::new();
    }
    let lowered = text.to_lowercase();
    let words: Vec<&str> = lowered
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mut vector = vec![0.0f32; dims];
    let mut add = |feature: &str, weight: f32| {
        let hash = fnv1a(feature.as_bytes());
        let index = ((hash >> 1) as usize) % dims;
        let sign = if hash & 1 == 0 { 1.0 } else { -1.0 };
        vector[index] += sign * weight;
    };
    for word in &words {
        add(&format!("u:{word}"), 1.0);
    }
    for pair in words.windows(2) {
        add(&format!("b:{}\u{1f}{}", pair[0], pair[1]), 0.5);
    }
    for word in &words {
        let chars: Vec<char> = word.chars().collect();
        for trigram in chars.windows(3) {
            let text: String = trigram.iter().copied().collect();
            add(&format!("t:{text}"), 0.25);
        }
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    }
    vector
}
