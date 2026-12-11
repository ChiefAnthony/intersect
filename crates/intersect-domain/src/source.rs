use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{SourceId, TopicId};
use crate::language::StudyLanguage;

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
    /// Language detected from the ingested text. Omitted while English so old notes and fixtures
    /// serialize byte-identically.
    #[serde(default, skip_serializing_if = "StudyLanguage::is_english")]
    pub detected_language: StudyLanguage,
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

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;

#[inline]
fn fnv1a_step(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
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
    let mut add_hash = |hash: u64, weight: f32| {
        let index = ((hash >> 1) as usize) % dims;
        let sign = if hash & 1 == 0 { 1.0 } else { -1.0 };
        vector[index] += sign * weight;
    };
    let u_prefix = fnv1a_step(FNV1A_OFFSET_BASIS, b"u:");
    let b_prefix = fnv1a_step(FNV1A_OFFSET_BASIS, b"b:");
    let t_prefix = fnv1a_step(FNV1A_OFFSET_BASIS, b"t:");
    for word in &words {
        add_hash(fnv1a_step(u_prefix, word.as_bytes()), 1.0);
    }
    for pair in words.windows(2) {
        let h = fnv1a_step(b_prefix, pair[0].as_bytes());
        let h = fnv1a_step(h, &[0x1f]);
        add_hash(fnv1a_step(h, pair[1].as_bytes()), 0.5);
    }
    for word in &words {
        let mut iter = word.char_indices().map(|(idx, _)| idx);
        let (Some(mut b0), Some(mut b1), Some(mut b2)) = (iter.next(), iter.next(), iter.next())
        else {
            continue;
        };
        for b3 in iter {
            add_hash(fnv1a_step(t_prefix, &word.as_bytes()[b0..b3]), 0.25);
            b0 = b1;
            b1 = b2;
            b2 = b3;
        }
        add_hash(fnv1a_step(t_prefix, &word.as_bytes()[b0..]), 0.25);
    }
    let norm = vector.iter().map(|value| value * value).sum::<f32>().sqrt();
    if norm > 0.0 {
        for value in &mut vector {
            *value /= norm;
        }
    }
    vector
}

/// One studyable chapter selected from a source outline, with its nested subsections folded into
/// one section list and page range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedChapter {
    pub root_section: SourceSection,
    pub section_indices: Vec<u32>,
    pub page_start: Option<u32>,
    pub page_end: Option<u32>,
    pub ordinal: usize,
}

fn normalize_heading_title(title: &str) -> String {
    let collapsed: String = title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    collapsed
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_owned()
}

/// Heading vocabulary for one natural language. Adding a language is one more row.
struct BookHeadingWords {
    front_back_exact: &'static [&'static str],
    front_back_prefixes: &'static [&'static str],
    chapter_prefixes: &'static [&'static str],
    part_prefixes: &'static [&'static str],
}

const BOOK_HEADING_LANGUAGES: &[BookHeadingWords] = &[
    BookHeadingWords {
        front_back_exact: &[
            "cover",
            "front cover",
            "back cover",
            "title page",
            "half title",
            "copyright",
            "copyright page",
            "table of contents",
            "contents",
            "brief contents",
            "list of figures",
            "list of tables",
            "list of listings",
            "list of examples",
            "foreword",
            "preface",
            "acknowledgments",
            "acknowledgements",
            "dedication",
            "about this book",
            "about the book",
            "how to read this book",
            "who should read this book",
            "conventions used in this book",
            "glossary",
            "index",
            "bibliography",
            "references",
            "further reading",
            "about the author",
            "about the authors",
            "colophon",
            "afterword",
            "epilogue",
            "errata",
            "credits",
            "notes",
            "endnotes",
            "o'reilly online learning",
            "o\u{2019}reilly online learning",
            "how to contact us",
        ],
        front_back_prefixes: &[
            "praise for ",
            "about the author",
            "acknowledgment",
            "acknowledgement",
            "table of contents",
        ],
        chapter_prefixes: &["chapter ", "ch "],
        part_prefixes: &["part "],
    },
    BookHeadingWords {
        front_back_exact: &[
            "förord",
            "innehåll",
            "innehållsförteckning",
            "facit",
            "repetitionsuppgifter",
            "register",
            "sakregister",
            "förteckning",
            "figurförteckning",
            "tabellförteckning",
            "titelsida",
            "upphovsrätt",
            "tack",
            "tackord",
            "dedikation",
            "epilog",
            "efterord",
            "bilaga",
            "bilagor",
            "litteraturförteckning",
            "källor",
            "referenser",
            "om författaren",
            "kolofon",
            "rättelser",
            "slutord",
        ],
        front_back_prefixes: &[
            "tack till ",
            "svar ",
            "svar,",
            "om författaren",
            "innehåll",
            "förord",
            "bilaga ",
        ],
        chapter_prefixes: &["kapitel ", "kap "],
        part_prefixes: &["del "],
    },
];

/// True when a top-level outline entry is front matter or back matter rather than a study chapter.
/// Deliberately preserves "Introduction"/"Inledning" because many technical books open with a real
/// chapter or section by that name.
pub fn is_front_or_back_matter(title: &str) -> bool {
    let norm = normalize_heading_title(title);
    if norm.is_empty() {
        return true;
    }
    BOOK_HEADING_LANGUAGES.iter().any(|words| {
        words.front_back_exact.contains(&norm.as_str())
            || words
                .front_back_prefixes
                .iter()
                .any(|prefix| norm.starts_with(prefix))
    })
}

/// Returns the text after a leading chapter word such as "Chapter " or "Kapitel ", or `None` when
/// the title does not start with one. Matching is case-insensitive and language-agnostic.
pub fn strip_chapter_word(title: &str) -> Option<&str> {
    let trimmed = title.trim_start();
    let lower = trimmed.to_lowercase();
    BOOK_HEADING_LANGUAGES
        .iter()
        .flat_map(|words| words.chapter_prefixes.iter())
        .find(|prefix| lower.starts_with(**prefix))
        // Lowercasing can change byte lengths for exotic scripts; only slice when it did not.
        .filter(|_| lower.len() == trimmed.len())
        .map(|prefix| trimmed[prefix.len()..].trim_start())
}

fn heading_has_any_prefix(
    title: &str,
    prefixes: impl Fn(&BookHeadingWords) -> &'static [&'static str],
) -> bool {
    let norm = normalize_heading_title(title);
    BOOK_HEADING_LANGUAGES.iter().any(|words| {
        prefixes(words)
            .iter()
            .any(|prefix| norm.starts_with(prefix))
    })
}

fn looks_like_chapter_heading(title: &str) -> bool {
    heading_has_any_prefix(title, |words| words.chapter_prefixes)
}

fn looks_like_part_heading(title: &str) -> bool {
    heading_has_any_prefix(title, |words| words.part_prefixes)
}

/// Groups a source's hierarchical outline into top-level study chapters, folding nested
/// subsections into each chapter's section indices and page span.
///
/// When `requested` is empty, selects top-level chapters (promoting one level below `Part`
/// containers when chapters live there) and excludes front and back matter (falling back to all
/// top-level groups if filtering would leave zero chapters).
///
/// When `requested` is non-empty, honors those exact section indices (allowing optional front or
/// back matter or individual sections when asked explicitly) while still folding unrequested
/// nested descendants and preserving default chapter ordinals for stable IDs across re-plans.
pub fn plan_book_chapters(sections: &[SourceSection], requested: &[u32]) -> Vec<PlannedChapter> {
    if sections.is_empty() {
        return Vec::new();
    }

    let min_level = sections.iter().map(|s| s.level).min().unwrap_or(1);
    let min_has_chapters = sections
        .iter()
        .any(|s| s.level == min_level && looks_like_chapter_heading(&s.title));
    let min_has_parts = sections
        .iter()
        .any(|s| s.level == min_level && looks_like_part_heading(&s.title));
    let next_level_chapters = sections
        .iter()
        .filter(|s| s.level == min_level.saturating_add(1) && looks_like_chapter_heading(&s.title))
        .count();
    let chapter_level = if !min_has_chapters && min_has_parts && next_level_chapters >= 2 {
        min_level.saturating_add(1)
    } else {
        min_level
    };

    let mut top_groups: Vec<PlannedChapter> = Vec::new();
    for (i, section) in sections.iter().enumerate() {
        if section.level != chapter_level {
            continue;
        }
        let mut end = i + 1;
        while end < sections.len() && sections[end].level > chapter_level {
            end += 1;
        }
        let span = &sections[i..end];
        top_groups.push(PlannedChapter {
            root_section: section.clone(),
            section_indices: span.iter().map(|s| s.section_index).collect(),
            page_start: span.iter().filter_map(|s| s.page_start).min(),
            page_end: span.iter().filter_map(|s| s.page_end).max(),
            ordinal: 0,
        });
    }

    let mut default_chapters: Vec<PlannedChapter> = top_groups
        .iter()
        .filter(|group| !is_front_or_back_matter(&group.root_section.title))
        .cloned()
        .collect();
    if default_chapters.is_empty() {
        default_chapters = top_groups;
    }
    for (idx, chapter) in default_chapters.iter_mut().enumerate() {
        chapter.ordinal = idx + 1;
    }

    if requested.is_empty() {
        return default_chapters;
    }

    let req_set: std::collections::BTreeSet<u32> = requested.iter().copied().collect();
    let default_ordinal: std::collections::BTreeMap<u32, usize> = default_chapters
        .iter()
        .map(|chapter| (chapter.root_section.section_index, chapter.ordinal))
        .collect();

    let mut planned = Vec::new();
    for (i, section) in sections.iter().enumerate() {
        if !req_set.contains(&section.section_index) {
            continue;
        }
        let mut end = i + 1;
        while end < sections.len()
            && sections[end].level > section.level
            && !req_set.contains(&sections[end].section_index)
        {
            end += 1;
        }
        let span = &sections[i..end];
        let ordinal = default_ordinal
            .get(&section.section_index)
            .copied()
            .unwrap_or(i + 1);
        planned.push(PlannedChapter {
            root_section: section.clone(),
            section_indices: span.iter().map(|s| s.section_index).collect(),
            page_start: span.iter().filter_map(|s| s.page_start).min(),
            page_end: span.iter().filter_map(|s| s.page_end).max(),
            ordinal,
        });
    }
    planned
}
