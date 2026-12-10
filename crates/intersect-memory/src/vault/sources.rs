use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use intersect_domain::{SourceId, SourceKind, SourceRecord, StudyLanguage, TopicId};
use serde::{Deserialize, Serialize};

use super::{
    VaultError, VaultStore, atomic_write, format_id_wikilink, split_frontmatter, wikilink_inner,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SourceFrontmatter {
    id: SourceId,
    title: String,
    kind: SourceKind,
    origin_path: String,
    content_hash: String,
    ingested_at: DateTime<Utc>,
    chunk_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    topics: Vec<String>,
    #[serde(default, skip_serializing_if = "StudyLanguage::is_english")]
    detected_language: StudyLanguage,
}

/// Deterministic source id: slug of the file or directory name plus 8 hex characters of
/// FNV-1a over the canonical origin path.
pub fn source_id_for(canonical_origin_path: &Path) -> Result<SourceId, VaultError> {
    let name = if canonical_origin_path.is_dir() {
        canonical_origin_path.file_name()
    } else {
        canonical_origin_path
            .file_stem()
            .or_else(|| canonical_origin_path.file_name())
    }
    .and_then(|name| name.to_str())
    .unwrap_or("");
    let slug = intersect_domain::slugify(name)?;
    let hash = super::fnv1a64(canonical_origin_path.to_string_lossy().as_bytes());
    Ok(SourceId::new(format!("{slug}-{:08x}", hash as u32))?)
}

fn source_document(record: &SourceRecord, path: &Path) -> Result<String, VaultError> {
    let fm = SourceFrontmatter {
        id: record.id.clone(),
        title: record.title.clone(),
        kind: record.kind,
        origin_path: record.origin_path.clone(),
        content_hash: record.content_hash.clone(),
        ingested_at: record.ingested_at,
        chunk_count: record.chunk_count,
        topics: record
            .topics
            .iter()
            .map(|topic| format_id_wikilink(topic.as_str()))
            .collect(),
        detected_language: record.detected_language,
    };
    let yaml = serde_yaml_ng::to_string(&fm).map_err(|e| VaultError::Yaml {
        path: path.to_path_buf(),
        source: e,
    })?;
    let mut doc = String::new();
    doc.push_str("---\n");
    doc.push_str(&yaml);
    if !yaml.ends_with('\n') {
        doc.push('\n');
    }
    doc.push_str("---\n");
    doc.push_str(&record.summary_markdown);
    Ok(doc)
}

impl VaultStore {
    pub fn source_path(&self, id: &SourceId) -> PathBuf {
        self.sources_dir().join(format!("{}.md", id.as_str()))
    }

    pub(super) fn write_source_unlocked(&self, record: &SourceRecord) -> Result<(), VaultError> {
        let path = self.source_path(&record.id);
        let doc = source_document(record, &path)?;
        atomic_write(&path, doc.as_bytes())
    }

    pub fn save_source(&self, record: &SourceRecord) -> Result<(), VaultError> {
        let _write_guard = self.acquire_vault_write_lock()?;
        self.write_source_unlocked(record)
    }

    pub fn load_source(&self, id: &SourceId) -> Result<SourceRecord, VaultError> {
        let path = self.source_path(id);
        if !path.exists() {
            return Err(VaultError::SourceNotFound(id.clone()));
        }
        let content = fs::read_to_string(&path).map_err(|e| VaultError::Io {
            path: path.clone(),
            source: e,
        })?;
        let (yaml_str, body) = split_frontmatter(&content, &path)?;
        let fm: SourceFrontmatter =
            serde_yaml_ng::from_str(yaml_str).map_err(|e| VaultError::Yaml {
                path: path.clone(),
                source: e,
            })?;
        let mut topics = Vec::with_capacity(fm.topics.len());
        for raw in &fm.topics {
            topics.push(TopicId::new(wikilink_inner(raw))?);
        }
        Ok(SourceRecord {
            id: fm.id,
            title: fm.title,
            kind: fm.kind,
            origin_path: fm.origin_path,
            content_hash: fm.content_hash,
            ingested_at: fm.ingested_at,
            chunk_count: fm.chunk_count,
            topics,
            summary_markdown: body.to_owned(),
            detected_language: fm.detected_language,
        })
    }

    pub fn list_sources(&self) -> Result<Vec<SourceRecord>, VaultError> {
        let dir = self.sources_dir();
        let mut sources = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| VaultError::Io {
            path: dir.clone(),
            source: e,
        })? {
            let entry = entry.map_err(|e| VaultError::Io {
                path: dir.clone(),
                source: e,
            })?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(id) = SourceId::new(stem) else {
                continue;
            };
            sources.push(self.load_source(&id)?);
        }
        sources.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(sources)
    }

    /// Links a source and a topic in both directions, keeping each side idempotent.
    pub fn link_source_topic(
        &self,
        source_id: &SourceId,
        topic_id: &TopicId,
    ) -> Result<(), VaultError> {
        let _write_guard = self.acquire_vault_write_lock()?;
        let mut record = self.load_source(source_id)?;
        if !record.topics.contains(topic_id) {
            record.topics.push(topic_id.clone());
            self.write_source_unlocked(&record)?;
        }
        let mut topic = self.load_topic(topic_id)?;
        if !topic.sources.contains(source_id) {
            topic.sources.push(source_id.clone());
            self.save_topic(&topic)?;
        }
        Ok(())
    }

    /// Atomically persists a planned book container, its chapter topics, and the source's
    /// linked topic list under one vault write lock. Re-reads existing chapter topics under
    /// the lock so concurrently mapped subskills, notes, and extra sources are never dropped.
    pub fn save_planned_book(
        &self,
        parent: &intersect_domain::Topic,
        chapters: &[intersect_domain::Topic],
        source_id: &SourceId,
    ) -> Result<
        (
            intersect_domain::Topic,
            Vec<intersect_domain::Topic>,
            SourceRecord,
        ),
        VaultError,
    > {
        let _write_guard = self.acquire_vault_write_lock()?;

        let saved_parent = if self.topic_path(&parent.id).exists() {
            let mut existing = self.load_topic(&parent.id)?;
            existing.title = parent.title.clone();
            existing.target_level = parent.target_level;
            for src in &parent.sources {
                if !existing.sources.contains(src) {
                    existing.sources.push(src.clone());
                }
            }
            self.save_topic(&existing)?;
            existing
        } else {
            self.save_topic(parent)?;
            parent.clone()
        };

        let mut saved_chapters = Vec::with_capacity(chapters.len());
        for chapter in chapters {
            let saved = if self.topic_path(&chapter.id).exists() {
                let mut existing = self.load_topic(&chapter.id)?;
                existing.title = chapter.title.clone();
                existing.target_level = chapter.target_level;
                existing.parent_topic = chapter.parent_topic.clone();
                for src in &chapter.sources {
                    if !existing.sources.contains(src) {
                        existing.sources.push(src.clone());
                    }
                }
                existing
                    .source_scopes
                    .retain(|scope| &scope.source_id != source_id);
                for scope in &chapter.source_scopes {
                    if !existing.source_scopes.contains(scope) {
                        existing.source_scopes.push(scope.clone());
                    }
                }
                if existing.overview_markdown.trim().is_empty() {
                    existing.overview_markdown = chapter.overview_markdown.clone();
                }
                self.save_topic(&existing)?;
                existing
            } else {
                self.save_topic(chapter)?;
                chapter.clone()
            };
            saved_chapters.push(saved);
        }

        let mut record = self.load_source(source_id)?;
        if !record.topics.contains(&saved_parent.id) {
            record.topics.push(saved_parent.id.clone());
        }
        for chapter in &saved_chapters {
            if !record.topics.contains(&chapter.id) {
                record.topics.push(chapter.id.clone());
            }
        }
        self.write_source_unlocked(&record)?;

        Ok((saved_parent, saved_chapters, record))
    }
}
