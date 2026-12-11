use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use intersect_domain::{
    BeliefId, BeliefRecord, CaptureId, CaptureItem, CaptureStatus, EventEnvelope, FsrsState,
    HASH_EMBEDDING_DIMS, SessionId, SourceChunk, SourceChunkRef, SourceId, SourceKind,
    SourceRecord, SourceScope, SourceSection, Subskill, SubskillId, Topic, TopicId, hash_embed,
};
use rusqlite::{Connection, Row, params, params_from_iter};
use thiserror::Error;

use crate::chunker::chunk_source_path_with_mode;
use crate::config::{PdfExtractorMode, VaultConfig};
use crate::vault::{RemovalOutcome, VaultError, VaultStore};
use crate::vec_ext::{embedding_to_blob, register_vec0};

const INDEX_SCHEMA_VERSION: i64 = 5;

const SOURCE_CHUNK_COLUMNS: &str = "sc.source_id, sc.chunk_index, sc.citation, sc.file_path, \
     sc.start_line, sc.end_line, sc.page, sc.heading, sc.section_index, sc.content, sc.content_hash";

fn due_text(fsrs: &FsrsState) -> Option<String> {
    fsrs.due
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Micros, true))
}

fn capture_status_text(status: &CaptureStatus) -> String {
    match status {
        CaptureStatus::Pending => "pending".to_owned(),
        CaptureStatus::Mapped { topic_id } => format!("mapped:{topic_id}"),
        CaptureStatus::Dismissed => "dismissed".to_owned(),
    }
}

fn capture_fts_content(c: &CaptureItem) -> String {
    match &c.source {
        Some(src) => format!("{} {}", c.concept, src.path),
        None => c.concept.clone(),
    }
}

#[derive(Debug, Error)]
pub enum IndexError {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error("json serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid vector: {0}")]
    Vector(String),
    #[error("source `{0}` is not indexed")]
    SourceMissing(SourceId),
    #[error(
        "source `{source_id}` changed since it was scoped: expected revision `{expected}`, found `{actual}`; re-ingest or re-map the curriculum"
    )]
    SourceDrift {
        source_id: SourceId,
        expected: String,
        actual: String,
    },
    #[error("chunk {chunk_index} of source `{source_id}` is missing from the index")]
    ChunkMissing {
        source_id: SourceId,
        chunk_index: u32,
    },
    #[error(
        "chunk {chunk_index} of source `{source_id}` changed since it was anchored: expected `{expected}`, found `{actual}`"
    )]
    ChunkDrift {
        source_id: SourceId,
        chunk_index: u32,
        expected: String,
        actual: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FtsHit {
    pub kind: String,
    pub id: String,
    pub title: String,
}

const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn is_busy_error(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

/// Puts the rebuildable SQLite index in WAL mode with fast crash-safe settings so the
/// watcher and session connections can read and write concurrently without per-commit fsyncs.
fn configure_connection(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -16000;",
    )?;
    Ok(())
}

fn meta_value(conn: &Connection, key: &str) -> Option<String> {
    let mut stmt = conn
        .prepare_cached("SELECT value FROM meta WHERE key = ?1")
        .ok()?;
    stmt.query_row(params![key], |row| row.get(0)).ok()
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.prepare_cached("SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1")
        .and_then(|mut stmt| stmt.query_row(params![name], |row| row.get::<_, i64>(0)))
        .map(|count| count > 0)
        .unwrap_or(false)
}

/// Recreates the `vec0` table when the embedding model or dimensionality changes.
fn ensure_vec_table(conn: &Connection, model: &str, dims: usize) -> Result<(), rusqlite::Error> {
    if dims == 0 {
        return Ok(());
    }
    let unchanged = table_exists(conn, "source_chunk_vecs")
        && meta_value(conn, "embedding_dims").as_deref() == Some(dims.to_string().as_str())
        && meta_value(conn, "embedding_model").as_deref() == Some(model);
    if !unchanged {
        conn.execute_batch("DROP TABLE IF EXISTS source_chunk_vecs;")?;
        conn.execute_batch(&format!(
            "CREATE VIRTUAL TABLE source_chunk_vecs USING vec0(
                 chunk_id INTEGER PRIMARY KEY,
                 embedding float[{dims}] distance_metric=cosine
             );"
        ))?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('embedding_dims', ?1)",
        params![dims.to_string()],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO meta (key, value) VALUES ('embedding_model', ?1)",
        params![model],
    )?;
    Ok(())
}

pub(crate) fn embedding_settings(config: &VaultConfig) -> (String, usize) {
    let dims = if config.embeddings.dimensions > 0 {
        config.embeddings.dimensions
    } else {
        HASH_EMBEDDING_DIMS
    };
    let model = if !config.embeddings.model.is_empty() {
        config.embeddings.model.clone()
    } else if config.embeddings.provider == "hash" {
        "hash-v1".to_owned()
    } else if !config.embeddings.provider.is_empty() {
        config.embeddings.provider.clone()
    } else {
        "hash-v1".to_owned()
    };
    (model, dims)
}

fn kind_text(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Pdf => "pdf",
        SourceKind::Markdown => "markdown",
        SourceKind::Codebase => "codebase",
        SourceKind::File => "file",
    }
}

/// Fast-path extractor for canonical `EventEnvelope` JSONL lines written by `serde_json`
/// (`{"schema_version":1,"seq":N,"at":"...","event":{...}}`). Returns `None` on any unexpected
/// key order or malformed suffix so the caller falls back to full typed JSON parsing.
fn parse_canonical_event_line(line: &str) -> Option<(i64, i64, &str, &str)> {
    let s = line.trim();
    let s = s.strip_prefix('{')?.strip_suffix('}')?.trim_start();
    let s = s
        .strip_prefix("\"schema_version\"")?
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let comma = s.find(',')?;
    let schema_version: i64 = s[..comma].trim().parse().ok()?;
    let s = s[comma + 1..].trim_start();
    let s = s
        .strip_prefix("\"seq\"")?
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let comma = s.find(',')?;
    let seq: i64 = s[..comma].trim().parse().ok()?;
    let s = s[comma + 1..].trim_start();
    let s = s
        .strip_prefix("\"at\"")?
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let s = s.strip_prefix('"')?;
    let end_quote = s.find('"')?;
    let at = &s[..end_quote];
    let s = s[end_quote + 1..]
        .trim_start()
        .strip_prefix(',')?
        .trim_start();
    let s = s
        .strip_prefix("\"event\"")?
        .trim_start()
        .strip_prefix(':')?
        .trim();
    if !s.starts_with('{') || !s.ends_with('}') {
        return None;
    }
    Some((schema_version, seq, at, s))
}

fn chunk_fts_id(chunk: &SourceChunk) -> String {
    format!("{}:{}", chunk.source_id.as_str(), chunk.chunk_index)
}

fn chunk_from_row(row: &Row<'_>, offset: usize) -> rusqlite::Result<SourceChunk> {
    let source_id: String = row.get(offset)?;
    let source_id = SourceId::new(&source_id).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(SourceChunk {
        source_id,
        chunk_index: row.get::<_, i64>(offset + 1)? as u32,
        citation: row.get(offset + 2)?,
        file_path: row.get(offset + 3)?,
        start_line: row
            .get::<_, Option<i64>>(offset + 4)?
            .map(|value| value as u32),
        end_line: row
            .get::<_, Option<i64>>(offset + 5)?
            .map(|value| value as u32),
        page: row
            .get::<_, Option<i64>>(offset + 6)?
            .map(|value| value as u32),
        heading: row.get(offset + 7)?,
        section_index: row
            .get::<_, Option<i64>>(offset + 8)?
            .map(|value| value as u32),
        content: row.get(offset + 9)?,
        content_hash: row.get(offset + 10)?,
    })
}

fn insert_chunk(tx: &rusqlite::Transaction<'_>, chunk: &SourceChunk) -> Result<i64, IndexError> {
    let mut chunk_stmt = tx.prepare_cached(
        "INSERT INTO source_chunks
             (source_id, chunk_index, citation, file_path, start_line, end_line, page, heading,
              section_index, content, content_hash)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    chunk_stmt.execute(params![
        chunk.source_id.as_str(),
        chunk.chunk_index as i64,
        chunk.citation,
        chunk.file_path,
        chunk.start_line.map(i64::from),
        chunk.end_line.map(i64::from),
        chunk.page.map(i64::from),
        chunk.heading,
        chunk.section_index.map(i64::from),
        chunk.content,
        chunk.content_hash,
    ])?;
    let chunk_id = tx.last_insert_rowid();
    let fts_id = chunk_fts_id(chunk);
    insert_fts(tx, "source_chunk", &fts_id, &chunk.citation, &chunk.content)?;
    Ok(chunk_id)
}

fn insert_fts(
    tx: &rusqlite::Transaction<'_>,
    kind: &str,
    id: &str,
    title: &str,
    content: &str,
) -> Result<(), IndexError> {
    let mut fts_stmt = tx.prepare_cached(
        "INSERT INTO vault_fts (kind, id, title, content) VALUES (?1, ?2, ?3, ?4)",
    )?;
    fts_stmt.execute(params![kind, id, title, content])?;
    let fts_rowid = tx.last_insert_rowid();
    let mut map_stmt = tx.prepare_cached(
        "INSERT OR REPLACE INTO vault_fts_ids (kind, id, fts_rowid) VALUES (?1, ?2, ?3)",
    )?;
    map_stmt.execute(params![kind, id, fts_rowid])?;
    Ok(())
}

fn delete_fts(tx: &rusqlite::Transaction<'_>, kind: &str, id: &str) -> Result<(), IndexError> {
    let mut lookup =
        tx.prepare_cached("SELECT fts_rowid FROM vault_fts_ids WHERE kind = ?1 AND id = ?2")?;
    let existing: Option<i64> = match lookup.query_row(params![kind, id], |r| r.get(0)) {
        Ok(rowid) => Some(rowid),
        Err(rusqlite::Error::QueryReturnedNoRows) => None,
        Err(err) => return Err(err.into()),
    };
    if let Some(rowid) = existing {
        let mut del_fts = tx.prepare_cached("DELETE FROM vault_fts WHERE rowid = ?1")?;
        del_fts.execute(params![rowid])?;
        let mut del_map =
            tx.prepare_cached("DELETE FROM vault_fts_ids WHERE kind = ?1 AND id = ?2")?;
        del_map.execute(params![kind, id])?;
    }
    Ok(())
}

fn replace_fts(
    tx: &rusqlite::Transaction<'_>,
    kind: &str,
    id: &str,
    title: &str,
    content: &str,
) -> Result<(), IndexError> {
    delete_fts(tx, kind, id)?;
    insert_fts(tx, kind, id, title, content)
}

fn delete_source_rows(tx: &rusqlite::Transaction<'_>, id: &SourceId) -> Result<(), IndexError> {
    if table_exists(tx, "source_chunk_vecs") {
        tx.execute(
            "DELETE FROM source_chunk_vecs
             WHERE chunk_id IN (SELECT chunk_id FROM source_chunks WHERE source_id = ?1)",
            params![id.as_str()],
        )?;
    }
    tx.execute(
        "DELETE FROM source_chunks WHERE source_id = ?1",
        params![id.as_str()],
    )?;
    tx.execute(
        "DELETE FROM source_sections WHERE source_id = ?1",
        params![id.as_str()],
    )?;
    tx.execute(
        "DELETE FROM source_topics WHERE source_id = ?1",
        params![id.as_str()],
    )?;
    tx.execute("DELETE FROM sources WHERE id = ?1", params![id.as_str()])?;
    delete_fts(tx, "source", id.as_str())?;
    let prefix_lo = format!("{}:", id.as_str());
    let prefix_hi = format!("{};", id.as_str());
    let mut stmt = tx.prepare_cached(
        "SELECT fts_rowid FROM vault_fts_ids
         WHERE kind = 'source_chunk' AND id >= ?1 AND id < ?2",
    )?;
    let rowids = stmt
        .query_map(params![prefix_lo, prefix_hi], |r| r.get::<_, i64>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if !rowids.is_empty() {
        let mut del_fts = tx.prepare_cached("DELETE FROM vault_fts WHERE rowid = ?1")?;
        for rowid in rowids {
            del_fts.execute(params![rowid])?;
        }
        let mut del_map = tx.prepare_cached(
            "DELETE FROM vault_fts_ids WHERE kind = 'source_chunk' AND id >= ?1 AND id < ?2",
        )?;
        del_map.execute(params![prefix_lo, prefix_hi])?;
    }
    Ok(())
}

fn write_source_metadata(
    tx: &rusqlite::Transaction<'_>,
    record: &SourceRecord,
    content_hash: &str,
    chunk_count: usize,
    replace_topics: bool,
    fresh: bool,
) -> Result<(), IndexError> {
    let mut stmt = tx.prepare_cached(
        "INSERT OR REPLACE INTO sources
             (id, title, kind, origin_path, content_hash, ingested_at, chunk_count,
              summary_markdown)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    stmt.execute(params![
        record.id.as_str(),
        record.title,
        kind_text(record.kind),
        record.origin_path,
        content_hash,
        record.ingested_at.to_rfc3339(),
        chunk_count as i64,
        record.summary_markdown,
    ])?;
    if replace_topics && !fresh {
        let mut del = tx.prepare_cached("DELETE FROM source_topics WHERE source_id = ?1")?;
        del.execute(params![record.id.as_str()])?;
    }
    let mut topic_stmt = tx.prepare_cached(
        "INSERT OR IGNORE INTO source_topics (source_id, topic_id) VALUES (?1, ?2)",
    )?;
    for topic_id in &record.topics {
        topic_stmt.execute(params![record.id.as_str(), topic_id.as_str()])?;
    }
    if fresh {
        insert_fts(
            tx,
            "source",
            record.id.as_str(),
            &record.title,
            &record.summary_markdown,
        )
    } else {
        replace_fts(
            tx,
            "source",
            record.id.as_str(),
            &record.title,
            &record.summary_markdown,
        )
    }
}

fn write_source(
    tx: &rusqlite::Transaction<'_>,
    record: &SourceRecord,
    chunks: &[SourceChunk],
    sections: &[SourceSection],
    embeddings: Option<(&str, usize, &[Vec<f32>])>,
) -> Result<(), IndexError> {
    delete_source_rows(tx, &record.id)?;
    write_source_metadata(
        tx,
        record,
        &record.content_hash,
        record.chunk_count,
        false,
        false,
    )?;
    write_source_sections(tx, &record.id, sections, false)?;
    for (index, chunk) in chunks.iter().enumerate() {
        let chunk_id = insert_chunk(tx, chunk)?;
        if let Some((_, _, vectors)) = embeddings {
            let mut vec_stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO source_chunk_vecs (chunk_id, embedding) VALUES (?1, ?2)",
            )?;
            vec_stmt.execute(params![chunk_id, embedding_to_blob(&vectors[index])])?;
        }
    }
    Ok(())
}

fn sections_for_record(
    record: &SourceRecord,
    chunks: &[SourceChunk],
    mode: PdfExtractorMode,
) -> Vec<SourceSection> {
    if let Ok(chunked) =
        chunk_source_path_with_mode(&record.id, Path::new(&record.origin_path), mode)
        && chunked.chunks.len() == chunks.len()
        && chunked.content_hash == record.content_hash
        && !chunked.sections.is_empty()
    {
        return chunked.sections;
    }
    let page_start = chunks.iter().filter_map(|chunk| chunk.page).min();
    let page_end = chunks.iter().filter_map(|chunk| chunk.page).max();
    vec![SourceSection {
        source_id: record.id.clone(),
        section_index: 0,
        title: record.title.clone(),
        level: 0,
        page_start,
        page_end,
        chunk_start: 0,
        chunk_end: chunks.len().saturating_sub(1) as u32,
    }]
}

fn write_source_sections(
    tx: &rusqlite::Transaction<'_>,
    source_id: &SourceId,
    sections: &[SourceSection],
    fresh: bool,
) -> Result<(), IndexError> {
    if !fresh {
        let mut del = tx.prepare_cached("DELETE FROM source_sections WHERE source_id = ?1")?;
        del.execute(params![source_id.as_str()])?;
    }
    let mut stmt = tx.prepare_cached(
        "INSERT OR REPLACE INTO source_sections
             (source_id, section_index, title, level, page_start, page_end, chunk_start,
              chunk_end)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    )?;
    for section in sections {
        stmt.execute(params![
            section.source_id.as_str(),
            section.section_index as i64,
            section.title,
            section.level as i64,
            section.page_start.map(i64::from),
            section.page_end.map(i64::from),
            section.chunk_start as i64,
            section.chunk_end as i64,
        ])?;
    }
    Ok(())
}

fn section_from_row(row: &Row<'_>, offset: usize) -> rusqlite::Result<SourceSection> {
    let source_id: String = row.get(offset)?;
    let source_id = SourceId::new(&source_id).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(SourceSection {
        source_id,
        section_index: row.get::<_, i64>(offset + 1)? as u32,
        title: row.get(offset + 2)?,
        level: row.get::<_, i64>(offset + 3)? as u8,
        page_start: row
            .get::<_, Option<i64>>(offset + 4)?
            .map(|value| value as u32),
        page_end: row
            .get::<_, Option<i64>>(offset + 5)?
            .map(|value| value as u32),
        chunk_start: row.get::<_, i64>(offset + 6)? as u32,
        chunk_end: row.get::<_, i64>(offset + 7)? as u32,
    })
}

fn insert_subskill_source(
    tx: &rusqlite::Transaction<'_>,
    subskill_id: &SubskillId,
    anchor: &SourceChunkRef,
) -> Result<(), IndexError> {
    let mut stmt = tx.prepare_cached(
        "INSERT OR REPLACE INTO subskill_sources
             (subskill_id, source_id, chunk_index, citation, content_hash)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    stmt.execute(params![
        subskill_id.as_str(),
        anchor.source_id.as_str(),
        anchor.chunk_index as i64,
        anchor.citation,
        anchor.content_hash,
    ])?;
    Ok(())
}

fn delete_subskill_sources(
    tx: &rusqlite::Transaction<'_>,
    subskill_id: &SubskillId,
) -> Result<(), IndexError> {
    let mut stmt = tx.prepare_cached("DELETE FROM subskill_sources WHERE subskill_id = ?1")?;
    stmt.execute(params![subskill_id.as_str()])?;
    Ok(())
}

fn push_source_id_filter(
    source_ids: &[SourceId],
    sql: &mut String,
    values: &mut Vec<rusqlite::types::Value>,
) {
    if source_ids.is_empty() {
        return;
    }
    sql.push_str(" AND sc.source_id IN (");
    for (index, id) in source_ids.iter().enumerate() {
        if index > 0 {
            sql.push(',');
        }
        values.push(rusqlite::types::Value::Text(id.as_str().to_owned()));
        sql.push_str(&format!("?{}", values.len()));
    }
    sql.push(')');
}

fn push_scope_filter(
    scopes: &[SourceScope],
    sql: &mut String,
    values: &mut Vec<rusqlite::types::Value>,
) {
    if scopes.is_empty() {
        return;
    }
    sql.push_str(" AND (");
    for (scope_index, scope) in scopes.iter().enumerate() {
        if scope_index > 0 {
            sql.push_str(" OR ");
        }
        sql.push('(');
        values.push(rusqlite::types::Value::Text(
            scope.source_id.as_str().to_owned(),
        ));
        sql.push_str(&format!("sc.source_id = ?{}", values.len()));
        if !scope.section_indices.is_empty() {
            sql.push_str(
                " AND EXISTS (
                     SELECT 1 FROM source_sections ss
                     WHERE ss.source_id = sc.source_id
                       AND ss.section_index IN (",
            );
            for (index, section_index) in scope.section_indices.iter().enumerate() {
                if index > 0 {
                    sql.push(',');
                }
                values.push(rusqlite::types::Value::Integer(i64::from(*section_index)));
                sql.push_str(&format!("?{}", values.len()));
            }
            sql.push_str(
                ")
                       AND sc.chunk_index BETWEEN ss.chunk_start AND ss.chunk_end
                 )",
            );
        }
        if let Some(page_start) = scope.page_start {
            values.push(rusqlite::types::Value::Integer(i64::from(page_start)));
            sql.push_str(&format!(" AND sc.page >= ?{}", values.len()));
        }
        if let Some(page_end) = scope.page_end {
            values.push(rusqlite::types::Value::Integer(i64::from(page_end)));
            sql.push_str(&format!(" AND sc.page <= ?{}", values.len()));
        }
        sql.push(')');
    }
    sql.push(')');
}

fn sample_evenly(chunks: Vec<SourceChunk>, limit: usize) -> Vec<SourceChunk> {
    if limit == 0 || chunks.len() <= limit {
        return chunks;
    }
    if limit == 1 {
        return chunks.into_iter().take(1).collect();
    }
    let count = chunks.len();
    let mut sampled = Vec::with_capacity(limit);
    let mut last = None;
    for index in 0..limit {
        let position = index * (count - 1) / (limit - 1);
        if last != Some(position) {
            sampled.push(chunks[position].clone());
            last = Some(position);
        }
    }
    sampled
}

pub struct SqliteIndex {
    conn: Connection,
    path: PathBuf,
}

impl SqliteIndex {
    pub fn open_or_rebuild(vault: &VaultStore) -> Result<Self, IndexError> {
        let path = vault.index_path();
        let conn = Connection::open(&path)?;
        register_vec0(&conn)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let mut idx = Self { conn, path };

        let version_ok = match idx.read_schema_version() {
            Ok(v) => v == INDEX_SCHEMA_VERSION,
            Err(err) if is_busy_error(&err) => return Err(err.into()),
            Err(_) => false,
        };
        let stale = vault.take_index_stale();
        if !version_ok || stale {
            if !version_ok {
                // The index is always rebuildable: discard an unreadable or outdated file.
                idx.discard_files()?;
            }
            configure_connection(&idx.conn)?;
            idx.rebuild_from_vault(vault)?;
        } else {
            configure_connection(&idx.conn)?;
        }
        Ok(idx)
    }

    fn discard_files(&mut self) -> Result<(), IndexError> {
        // Swap in an in-memory connection to close the file before deleting it.
        self.conn = Connection::open_in_memory()?;
        register_vec0(&self.conn)?;
        for suffix in ["", "-wal", "-shm"] {
            let mut file = self.path.clone().into_os_string();
            file.push(suffix);
            match fs::remove_file(&file) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(IndexError::Vault(VaultError::Io {
                        path: file.into(),
                        source: e,
                    }));
                }
            }
        }
        self.conn = Connection::open(&self.path)?;
        register_vec0(&self.conn)?;
        self.conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(())
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    fn read_schema_version(&self) -> Result<i64, rusqlite::Error> {
        self.conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |row| row.get::<_, String>(0),
            )
            .and_then(|v| v.parse::<i64>().map_err(|_| rusqlite::Error::InvalidQuery))
    }

    pub fn rebuild_from_vault(&mut self, vault: &VaultStore) -> Result<(), IndexError> {
        vault.reconcile_all_sessions()?;
        let dag_load = vault.load_dag_report_arc()?;
        let dag = &dag_load.dag;
        let beliefs = vault.load_beliefs_arc()?;
        let captures = vault.list_captures()?;
        let session_ids = vault.list_session_ids()?;
        let config = vault.load_config()?;
        let sources = vault.list_sources()?;
        let (embedding_model, embedding_dims) = embedding_settings(&config);
        let use_hash_embeddings = config.embeddings.provider == "hash";

        let pdf_mode = config.sources.pdf_extractor;
        let prepare_source = |source: &SourceRecord| {
            let chunked = match chunk_source_path_with_mode(
                &source.id,
                Path::new(&source.origin_path),
                pdf_mode,
            ) {
                Ok(chunked) => Some(chunked),
                Err(err) => {
                    eprintln!(
                        "intersect index: source {} has no readable origin ({}); keeping metadata only",
                        source.id, err
                    );
                    None
                }
            };
            let vectors = if use_hash_embeddings {
                chunked.as_ref().map(|chunked| {
                    chunked
                        .chunks
                        .iter()
                        .map(|chunk| hash_embed(&chunk.content, embedding_dims))
                        .collect::<Vec<_>>()
                })
            } else {
                None
            };
            (chunked, vectors)
        };
        let prepared_sources: Vec<_> = if sources.len() > 1 {
            std::thread::scope(|scope| {
                let handles: Vec<_> = sources
                    .iter()
                    .map(|source| scope.spawn(move || prepare_source(source)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().expect("source rebuild worker panicked"))
                    .collect()
            })
        } else {
            sources.iter().map(prepare_source).collect()
        };

        let tx = self.conn.transaction()?;
        tx.execute_batch(
            "
            DROP TABLE IF EXISTS meta;
            DROP TABLE IF EXISTS topic_subskills;
            DROP TABLE IF EXISTS dag_edges;
            DROP TABLE IF EXISTS beliefs;
            DROP TABLE IF EXISTS captures;
            DROP TABLE IF EXISTS session_events;
            DROP TABLE IF EXISTS subskills;
            DROP TABLE IF EXISTS topics;
            DROP TABLE IF EXISTS vault_fts_ids;
            DROP TABLE IF EXISTS vault_fts;
            DROP TABLE IF EXISTS source_chunk_vecs;
            DROP TABLE IF EXISTS source_sections;
            DROP TABLE IF EXISTS subskill_sources;
            DROP TABLE IF EXISTS source_chunks;
            DROP TABLE IF EXISTS source_topics;
            DROP TABLE IF EXISTS sources;

            CREATE TABLE meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
            CREATE TABLE topics (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                target_level INTEGER NOT NULL,
                parent_topic TEXT,
                overview_markdown TEXT NOT NULL
            );
            CREATE TABLE subskills (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                mastery_level INTEGER NOT NULL,
                target_level INTEGER NOT NULL,
                fsrs_stability REAL NOT NULL,
                fsrs_difficulty REAL NOT NULL,
                fsrs_due TEXT,
                notes_markdown TEXT NOT NULL
            );
            CREATE TABLE topic_subskills (
                topic_id TEXT NOT NULL,
                subskill_id TEXT NOT NULL,
                PRIMARY KEY (topic_id, subskill_id)
            );
            CREATE TABLE dag_edges (
                prereq_id TEXT NOT NULL,
                dependent_id TEXT NOT NULL,
                weight REAL NOT NULL,
                PRIMARY KEY (prereq_id, dependent_id)
            );
            CREATE TABLE beliefs (
                id TEXT PRIMARY KEY,
                proposition TEXT NOT NULL,
                reasoning_pattern TEXT NOT NULL,
                status TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE captures (
                id TEXT PRIMARY KEY,
                concept TEXT NOT NULL,
                source_path TEXT,
                source_line INTEGER,
                captured_at TEXT NOT NULL,
                status TEXT NOT NULL
            );
            CREATE TABLE session_events (
                session_id TEXT NOT NULL,
                seq INTEGER NOT NULL,
                schema_version INTEGER NOT NULL,
                at TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                PRIMARY KEY (session_id, seq)
            );
            CREATE VIRTUAL TABLE vault_fts USING fts5(
                kind,
                id,
                title,
                content
            );
            CREATE TABLE vault_fts_ids (
                kind TEXT NOT NULL,
                id TEXT NOT NULL,
                fts_rowid INTEGER NOT NULL,
                PRIMARY KEY (kind, id)
            );
            CREATE TABLE sources (
                id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                kind TEXT NOT NULL,
                origin_path TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                ingested_at TEXT NOT NULL,
                chunk_count INTEGER NOT NULL,
                summary_markdown TEXT NOT NULL
            );
            CREATE TABLE source_topics (
                source_id TEXT NOT NULL,
                topic_id TEXT NOT NULL,
                PRIMARY KEY (source_id, topic_id)
            );
            CREATE TABLE source_chunks (
                chunk_id INTEGER PRIMARY KEY,
                source_id TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                citation TEXT NOT NULL,
                file_path TEXT,
                start_line INTEGER,
                end_line INTEGER,
                page INTEGER,
                heading TEXT,
                section_index INTEGER,
                content TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                UNIQUE (source_id, chunk_index)
            );
            CREATE TABLE source_sections (
                source_id TEXT NOT NULL,
                section_index INTEGER NOT NULL,
                title TEXT NOT NULL,
                level INTEGER NOT NULL,
                page_start INTEGER,
                page_end INTEGER,
                chunk_start INTEGER NOT NULL,
                chunk_end INTEGER NOT NULL,
                PRIMARY KEY (source_id, section_index)
            );
            CREATE TABLE subskill_sources (
                subskill_id TEXT NOT NULL,
                source_id TEXT NOT NULL,
                chunk_index INTEGER NOT NULL,
                citation TEXT NOT NULL,
                content_hash TEXT NOT NULL,
                PRIMARY KEY (subskill_id, source_id, chunk_index)
            );
            ",
        )?;

        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)",
            params![INDEX_SCHEMA_VERSION.to_string()],
        )?;
        ensure_vec_table(&tx, &embedding_model, embedding_dims)?;

        for topic in dag.topics.values() {
            Self::write_topic_inner(&tx, topic, true)?;
        }

        for sub in dag.subskills.values() {
            Self::write_subskill_inner(&tx, sub, true)?;
        }

        for belief in beliefs.iter() {
            Self::write_belief_inner(&tx, belief, true)?;
        }

        for capture in &captures {
            Self::write_capture_inner(&tx, capture, true)?;
        }

        for sid in &session_ids {
            Self::write_session_events_from_vault(&tx, vault, sid)?;
            let debrief_path = vault.session_debrief_path(sid);
            if debrief_path.exists()
                && let Ok(content) = fs::read_to_string(&debrief_path)
            {
                Self::write_session_debrief(&tx, sid, &content)?;
            }
        }

        for (source, (chunked, vectors)) in sources.iter().zip(prepared_sources) {
            let indexed_hash = match &chunked {
                Some(chunked) if chunked.content_hash != source.content_hash => {
                    eprintln!(
                        "intersect index: source {} origin changed since its last ingest \
                         (vault revision {}, indexed revision {}); storing the indexed revision so \
                         scopes pinned to the old one fail closed until the source is re-ingested",
                        source.id, source.content_hash, chunked.content_hash
                    );
                    chunked.content_hash.clone()
                }
                Some(chunked) => chunked.content_hash.clone(),
                None => source.content_hash.clone(),
            };
            let indexed_chunk_count = chunked
                .as_ref()
                .map(|chunked| chunked.chunks.len())
                .unwrap_or(source.chunk_count);
            write_source_metadata(&tx, source, &indexed_hash, indexed_chunk_count, false, true)?;
            let Some(chunked) = chunked else {
                continue;
            };
            write_source_sections(&tx, &source.id, &chunked.sections, true)?;
            for (chunk_idx, chunk) in chunked.chunks.iter().enumerate() {
                let chunk_id = insert_chunk(&tx, chunk)?;
                if let Some(vectors) = vectors.as_ref() {
                    let mut vec_stmt = tx.prepare_cached(
                        "INSERT OR REPLACE INTO source_chunk_vecs (chunk_id, embedding)
                         VALUES (?1, ?2)",
                    )?;
                    vec_stmt.execute(params![chunk_id, embedding_to_blob(&vectors[chunk_idx])])?;
                }
            }
        }

        tx.execute_batch(
            "
            CREATE INDEX subskills_fsrs_due ON subskills (fsrs_due);
            CREATE INDEX topic_subskills_by_subskill ON topic_subskills (subskill_id);
            CREATE INDEX dag_edges_by_dependent ON dag_edges (dependent_id);
            CREATE INDEX source_topics_by_topic ON source_topics (topic_id);
            ",
        )?;

        tx.commit()?;
        Ok(())
    }

    /// Replaces a source's metadata, chunks, and FTS rows in one transaction.
    ///
    /// Sections are recovered by re-chunking the source's current origin; callers that already
    /// hold a chunked source can use [`Self::upsert_source_with_sections`] to pass them directly.
    pub fn upsert_source_with_chunks(
        &mut self,
        record: &SourceRecord,
        chunks: &[SourceChunk],
        embeddings: Option<(&str, usize, &[Vec<f32>])>,
    ) -> Result<(), IndexError> {
        let sections = sections_for_record(record, chunks, PdfExtractorMode::Auto);
        self.upsert_source_with_sections(record, chunks, &sections, embeddings)
    }

    /// Replaces a source's metadata, chunks, sections, and FTS rows in one transaction.
    pub fn upsert_source_with_sections(
        &mut self,
        record: &SourceRecord,
        chunks: &[SourceChunk],
        sections: &[SourceSection],
        embeddings: Option<(&str, usize, &[Vec<f32>])>,
    ) -> Result<(), IndexError> {
        if let Some((model, dims, vectors)) = embeddings {
            if dims == 0 {
                return Err(IndexError::Vector(
                    "embedding dimensions must be non-zero".into(),
                ));
            }
            if vectors.len() != chunks.len() {
                return Err(IndexError::Vector(format!(
                    "expected {} vectors for {} chunks, got {}",
                    chunks.len(),
                    chunks.len(),
                    vectors.len()
                )));
            }
            for vector in vectors {
                if vector.len() != dims {
                    return Err(IndexError::Vector(format!(
                        "expected {dims}-dimensional vector, got {}",
                        vector.len()
                    )));
                }
            }
            ensure_vec_table(&self.conn, model, dims)?;
        }
        let tx = self.conn.transaction()?;
        write_source(&tx, record, chunks, sections, embeddings)?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_chunk_embeddings(
        &mut self,
        model: &str,
        dims: usize,
        pairs: &[(i64, Vec<f32>)],
    ) -> Result<(), IndexError> {
        if dims == 0 {
            return Err(IndexError::Vector(
                "embedding dimensions must be non-zero".into(),
            ));
        }
        for (_, vector) in pairs {
            if vector.len() != dims {
                return Err(IndexError::Vector(format!(
                    "expected {dims}-dimensional vector, got {}",
                    vector.len()
                )));
            }
        }
        ensure_vec_table(&self.conn, model, dims)?;
        let tx = self.conn.transaction()?;
        for (chunk_id, vector) in pairs {
            tx.execute(
                "INSERT OR REPLACE INTO source_chunk_vecs (chunk_id, embedding) VALUES (?1, ?2)",
                params![chunk_id, embedding_to_blob(vector)],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn chunks_missing_embeddings(&self) -> Result<Vec<(i64, SourceChunk)>, IndexError> {
        let sql = if table_exists(&self.conn, "source_chunk_vecs") {
            format!(
                "SELECT sc.chunk_id, {SOURCE_CHUNK_COLUMNS}
                 FROM source_chunks sc
                 LEFT JOIN source_chunk_vecs v ON v.chunk_id = sc.chunk_id
                 WHERE v.chunk_id IS NULL
                 ORDER BY sc.source_id, sc.chunk_index"
            )
        } else {
            format!(
                "SELECT sc.chunk_id, {SOURCE_CHUNK_COLUMNS}
                 FROM source_chunks sc
                 ORDER BY sc.source_id, sc.chunk_index"
            )
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map([], |row| Ok((row.get(0)?, chunk_from_row(row, 1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_source(&mut self, id: &SourceId) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        delete_source_rows(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    fn query_source_chunks_vec(
        &self,
        query_embedding: &[f32],
        k: usize,
        limit: usize,
        push_filter: impl FnOnce(&mut String, &mut Vec<rusqlite::types::Value>),
    ) -> Result<Vec<(SourceChunk, f64)>, IndexError> {
        if limit == 0 || !table_exists(&self.conn, "source_chunk_vecs") {
            return Ok(Vec::new());
        }
        let mut sql = format!(
            "WITH knn AS (
                 SELECT chunk_id, distance FROM source_chunk_vecs
                 WHERE embedding MATCH ?1 AND k = ?2
             )
             SELECT {SOURCE_CHUNK_COLUMNS}, knn.distance
             FROM knn JOIN source_chunks sc ON sc.chunk_id = knn.chunk_id
             WHERE 1 = 1"
        );
        let mut values = vec![
            rusqlite::types::Value::Blob(embedding_to_blob(query_embedding)),
            rusqlite::types::Value::Integer(k as i64),
        ];
        push_filter(&mut sql, &mut values);
        values.push(rusqlite::types::Value::Integer(limit as i64));
        sql.push_str(&format!(
            " ORDER BY knn.distance ASC LIMIT ?{}",
            values.len()
        ));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(values), |row| {
                Ok((chunk_from_row(row, 0)?, row.get::<_, f64>(11)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn query_source_chunks_fts(
        &self,
        query: &str,
        limit: usize,
        push_filter: impl FnOnce(&mut String, &mut Vec<rusqlite::types::Value>),
    ) -> Result<Vec<SourceChunk>, IndexError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut sql = format!(
            "SELECT {SOURCE_CHUNK_COLUMNS}
             FROM vault_fts
             JOIN source_chunks sc
               ON sc.source_id = substr(vault_fts.id, 1, instr(vault_fts.id, ':') - 1)
              AND sc.chunk_index = CAST(substr(vault_fts.id, instr(vault_fts.id, ':') + 1) AS INTEGER)
             WHERE vault_fts MATCH ?1 AND vault_fts.kind = 'source_chunk'"
        );
        let mut values = vec![rusqlite::types::Value::Text(query.to_owned())];
        push_filter(&mut sql, &mut values);
        values.push(rusqlite::types::Value::Integer(limit as i64));
        sql.push_str(&format!(" ORDER BY vault_fts.rank LIMIT ?{}", values.len()));
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params_from_iter(values), |row| chunk_from_row(row, 0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// KNN over source chunk vectors, optionally restricted to `source_ids`.
    pub fn search_source_chunks_vec(
        &self,
        query_embedding: &[f32],
        source_ids: &[SourceId],
        limit: usize,
    ) -> Result<Vec<(SourceChunk, f64)>, IndexError> {
        let k = if source_ids.is_empty() {
            limit
        } else {
            limit.saturating_mul(8).max(limit)
        };
        self.query_source_chunks_vec(query_embedding, k, limit, |sql, values| {
            push_source_id_filter(source_ids, sql, values);
        })
    }

    pub fn search_source_chunks_fts(
        &self,
        query: &str,
        source_ids: &[SourceId],
        limit: usize,
    ) -> Result<Vec<SourceChunk>, IndexError> {
        self.query_source_chunks_fts(query, limit, |sql, values| {
            push_source_id_filter(source_ids, sql, values);
        })
    }

    pub fn list_source_chunks(
        &self,
        source_id: &SourceId,
        limit: usize,
    ) -> Result<Vec<SourceChunk>, IndexError> {
        let sql = format!(
            "SELECT {SOURCE_CHUNK_COLUMNS} FROM source_chunks sc
             WHERE sc.source_id = ?1 ORDER BY sc.chunk_index LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![source_id.as_str(), limit as i64], |row| {
                chunk_from_row(row, 0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_source_sections(
        &self,
        source_id: &SourceId,
    ) -> Result<Vec<SourceSection>, IndexError> {
        let mut stmt = self.conn.prepare(
            "SELECT source_id, section_index, title, level, page_start, page_end, chunk_start,
                    chunk_end
             FROM source_sections WHERE source_id = ?1 ORDER BY section_index",
        )?;
        let rows = stmt
            .query_map(params![source_id.as_str()], |row| section_from_row(row, 0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Verifies that every scope's source exists and, when pinned, still has the expected
    /// content hash. Fails closed on a missing source or revision drift.
    pub fn verify_source_scopes(&self, scopes: &[SourceScope]) -> Result<(), IndexError> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT content_hash FROM sources WHERE id = ?1")?;
        for scope in scopes {
            let mut rows = stmt.query(params![scope.source_id.as_str()])?;
            let Some(row) = rows.next()? else {
                return Err(IndexError::SourceMissing(scope.source_id.clone()));
            };
            let actual: String = row.get(0)?;
            if !scope.source_content_hash.is_empty() && actual != scope.source_content_hash {
                return Err(IndexError::SourceDrift {
                    source_id: scope.source_id.clone(),
                    expected: scope.source_content_hash.clone(),
                    actual,
                });
            }
        }
        Ok(())
    }

    /// Returns `(source_id, chunk_index)` keys matching any scope's section/page filters without
    /// fetching chunk bodies.
    pub fn list_scoped_chunk_keys(
        &self,
        scopes: &[SourceScope],
    ) -> Result<HashSet<(SourceId, u32)>, IndexError> {
        self.verify_source_scopes(scopes)?;
        if scopes.is_empty() {
            return Ok(HashSet::new());
        }
        let mut sql =
            String::from("SELECT sc.source_id, sc.chunk_index FROM source_chunks sc WHERE 1 = 1");
        let mut values = Vec::new();
        push_scope_filter(scopes, &mut sql, &mut values);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let keys = stmt
            .query_map(params_from_iter(values), |row| {
                let source_id: String = row.get(0)?;
                let source_id = SourceId::new(&source_id).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
                Ok((source_id, row.get::<_, i64>(1)? as u32))
            })?
            .collect::<Result<HashSet<_>, _>>()?;
        Ok(keys)
    }

    /// Returns chunks matching any scope's section/page filters, sampled evenly across the
    /// matching set when it exceeds `limit`.
    pub fn list_scoped_chunks(
        &self,
        scopes: &[SourceScope],
        limit: usize,
    ) -> Result<Vec<SourceChunk>, IndexError> {
        self.verify_source_scopes(scopes)?;
        if scopes.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut sql = format!("SELECT {SOURCE_CHUNK_COLUMNS} FROM source_chunks sc WHERE 1 = 1");
        let mut values = Vec::new();
        push_scope_filter(scopes, &mut sql, &mut values);
        sql.push_str(" ORDER BY sc.source_id, sc.chunk_index");
        let mut stmt = self.conn.prepare(&sql)?;
        let chunks = stmt
            .query_map(params_from_iter(values), |row| chunk_from_row(row, 0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(sample_evenly(chunks, limit))
    }

    /// Loads the referenced chunks in order, failing closed if any is missing or its content
    /// hash no longer matches the anchored revision.
    pub fn load_verified_chunks(
        &self,
        refs: &[SourceChunkRef],
    ) -> Result<Vec<SourceChunk>, IndexError> {
        let sql = format!(
            "SELECT {SOURCE_CHUNK_COLUMNS} FROM source_chunks sc
             WHERE sc.source_id = ?1 AND sc.chunk_index = ?2"
        );
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let mut chunks = Vec::with_capacity(refs.len());
        for reference in refs {
            let mut rows = stmt.query(params![
                reference.source_id.as_str(),
                reference.chunk_index as i64
            ])?;
            let Some(row) = rows.next()? else {
                return Err(IndexError::ChunkMissing {
                    source_id: reference.source_id.clone(),
                    chunk_index: reference.chunk_index,
                });
            };
            let chunk = chunk_from_row(row, 0)?;
            if !reference.content_hash.is_empty() && chunk.content_hash != reference.content_hash {
                return Err(IndexError::ChunkDrift {
                    source_id: reference.source_id.clone(),
                    chunk_index: reference.chunk_index,
                    expected: reference.content_hash.clone(),
                    actual: chunk.content_hash,
                });
            }
            chunks.push(chunk);
        }
        Ok(chunks)
    }

    /// KNN over source chunk vectors restricted to scoped sections and page ranges.
    pub fn search_source_chunks_vec_scoped(
        &self,
        scopes: &[SourceScope],
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<SourceChunk>, IndexError> {
        self.verify_source_scopes(scopes)?;
        if scopes.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        // `vec0` maintains a top-k array with O(N * k) scan; try a tight k first and only widen
        // if scoped filtering leaves fewer than `limit` matches.
        let tight_k = limit.saturating_mul(4).max(16);
        let wide_k = limit.saturating_mul(32).max(64);
        let rows =
            self.query_source_chunks_vec(query_embedding, tight_k, limit, |sql, values| {
                push_scope_filter(scopes, sql, values);
            })?;
        if rows.len() >= limit || tight_k >= wide_k {
            return Ok(rows.into_iter().map(|(chunk, _)| chunk).collect());
        }
        let rows =
            self.query_source_chunks_vec(query_embedding, wide_k, limit, |sql, values| {
                push_scope_filter(scopes, sql, values);
            })?;
        Ok(rows.into_iter().map(|(chunk, _)| chunk).collect())
    }

    /// FTS5 search restricted to scoped sections and page ranges.
    pub fn search_source_chunks_fts_scoped(
        &self,
        scopes: &[SourceScope],
        query: &str,
        limit: usize,
    ) -> Result<Vec<SourceChunk>, IndexError> {
        self.verify_source_scopes(scopes)?;
        if scopes.is_empty() {
            return Ok(Vec::new());
        }
        self.query_source_chunks_fts(query, limit, |sql, values| {
            push_scope_filter(scopes, sql, values);
        })
    }

    /// Anchors persisted for a subskill, ordered deterministically.
    pub fn subskill_source_anchors(
        &self,
        id: &SubskillId,
    ) -> Result<Vec<SourceChunkRef>, IndexError> {
        let mut stmt = self.conn.prepare(
            "SELECT source_id, chunk_index, citation, content_hash
             FROM subskill_sources WHERE subskill_id = ?1
             ORDER BY source_id, chunk_index",
        )?;
        let rows = stmt
            .query_map(params![id.as_str()], |row| {
                let source_id: String = row.get(0)?;
                let source_id = SourceId::new(&source_id).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
                Ok(SourceChunkRef {
                    source_id,
                    chunk_index: row.get::<_, i64>(1)? as u32,
                    citation: row.get(2)?,
                    content_hash: row.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn count_table(&self, table: &str) -> Result<usize, IndexError> {
        let count: i64 =
            self.conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })?;
        Ok(count as usize)
    }

    pub fn source_count(&self) -> Result<usize, IndexError> {
        self.count_table("sources")
    }

    /// Updates a source's metadata and topic links without touching its chunks or vectors.
    pub fn upsert_source_record(&mut self, record: &SourceRecord) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        write_source_metadata(
            &tx,
            record,
            &record.content_hash,
            record.chunk_count,
            true,
            false,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn embedding_model(&self) -> Result<Option<String>, IndexError> {
        Ok(meta_value(&self.conn, "embedding_model"))
    }

    pub fn embedding_dims(&self) -> Result<Option<usize>, IndexError> {
        Ok(meta_value(&self.conn, "embedding_dims").and_then(|value| value.parse().ok()))
    }

    /// The content hash currently stored for a source, if the index knows it.
    pub fn source_content_hash(&self, id: &SourceId) -> Result<Option<String>, IndexError> {
        let mut stmt = self
            .conn
            .prepare("SELECT content_hash FROM sources WHERE id = ?1")?;
        let mut rows = stmt.query(params![id.as_str()])?;
        match rows.next()? {
            Some(row) => Ok(Some(row.get(0)?)),
            None => Ok(None),
        }
    }

    /// True when any source other than `exclude` has at least one stored vector.
    pub fn has_vectors_for_other_sources(&self, exclude: &SourceId) -> Result<bool, IndexError> {
        if !table_exists(&self.conn, "source_chunk_vecs") {
            return Ok(false);
        }
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*)
             FROM source_chunk_vecs v
             JOIN source_chunks sc ON sc.chunk_id = v.chunk_id
             WHERE sc.source_id != ?1",
            params![exclude.as_str()],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Topic ids linked to a source, ordered by id.
    pub fn source_topics(&self, id: &SourceId) -> Result<Vec<TopicId>, IndexError> {
        let mut stmt = self
            .conn
            .prepare("SELECT topic_id FROM source_topics WHERE source_id = ?1 ORDER BY topic_id")?;
        let rows = stmt
            .query_map(params![id.as_str()], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|raw| TopicId::new(raw).ok())
            .collect())
    }

    pub fn source_vector_count(&self) -> Result<usize, IndexError> {
        if !table_exists(&self.conn, "source_chunk_vecs") {
            return Ok(0);
        }
        self.count_table("source_chunk_vecs")
    }

    pub fn search_fts(&self, query: &str) -> Result<Vec<FtsHit>, IndexError> {
        let mut stmt = self.conn.prepare(
            "SELECT kind, id, title FROM vault_fts WHERE vault_fts MATCH ?1 ORDER BY rank",
        )?;
        let rows = stmt
            .query_map(params![query], |row| {
                Ok(FtsHit {
                    kind: row.get(0)?,
                    id: row.get(1)?,
                    title: row.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn subskill_mastery(&self, id: &SubskillId) -> Result<Option<u8>, IndexError> {
        let mut stmt = self
            .conn
            .prepare("SELECT mastery_level FROM subskills WHERE id = ?1")?;
        let mut rows = stmt.query(params![id.as_str()])?;
        if let Some(row) = rows.next()? {
            let lvl: i64 = row.get(0)?;
            Ok(Some(lvl as u8))
        } else {
            Ok(None)
        }
    }

    pub fn dag_edge_count(&self) -> Result<usize, IndexError> {
        self.count_table("dag_edges")
    }

    pub fn session_event_count(&self, session_id: &SessionId) -> Result<usize, IndexError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM session_events WHERE session_id = ?1",
            params![session_id.as_str()],
            |r| r.get(0),
        )?;
        Ok(count as usize)
    }

    fn write_events(
        tx: &rusqlite::Transaction<'_>,
        session_id: &SessionId,
        envelopes: &[EventEnvelope],
    ) -> Result<(), IndexError> {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO session_events (session_id, seq, schema_version, at, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for env in envelopes {
            let payload = serde_json::to_string(&env.event)?;
            stmt.execute(params![
                session_id.as_str(),
                env.seq.as_u64() as i64,
                env.schema_version as i64,
                env.at.to_rfc3339(),
                payload,
            ])?;
        }
        Ok(())
    }

    /// Streams canonical JSONL session events directly into `session_events` without
    /// deserializing and re-serializing every `DomainEvent`, falling back to full typed loading
    /// if a line has non-canonical formatting or a torn trailing record.
    fn write_session_events_from_vault(
        tx: &rusqlite::Transaction<'_>,
        vault: &VaultStore,
        session_id: &SessionId,
    ) -> Result<(), IndexError> {
        let path = vault.session_events_path(session_id);
        let bytes = match fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(VaultError::Io { path, source: e }.into()),
        };
        if let Ok(text) = std::str::from_utf8(&bytes) {
            let mut parsed_rows: Vec<(i64, i64, &str, &str)> = Vec::new();
            let mut expected_seq = 1i64;
            let mut ok = true;
            for raw_line in text.lines() {
                let line = raw_line.trim_end_matches('\r');
                if line.is_empty() {
                    continue;
                }
                if let Some((schema_version, seq, at, payload)) = parse_canonical_event_line(line)
                    && schema_version == intersect_domain::EVENT_SCHEMA_VERSION as i64
                    && seq == expected_seq
                {
                    parsed_rows.push((seq, schema_version, at, payload));
                    expected_seq += 1;
                } else {
                    ok = false;
                    break;
                }
            }
            if ok {
                let mut stmt = tx.prepare_cached(
                    "INSERT OR REPLACE INTO session_events (session_id, seq, schema_version, at, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for (seq, schema_version, at, payload) in parsed_rows {
                    stmt.execute(params![
                        session_id.as_str(),
                        seq,
                        schema_version,
                        at,
                        payload,
                    ])?;
                }
                return Ok(());
            }
        }
        let events = vault.load_session_events(session_id)?;
        Self::write_events(tx, session_id, &events)
    }

    pub fn upsert_events(
        &mut self,
        session_id: &SessionId,
        envelopes: &[EventEnvelope],
    ) -> Result<(), IndexError> {
        if envelopes.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        Self::write_events(&tx, session_id, envelopes)?;
        tx.commit()?;
        Ok(())
    }

    fn write_topic(tx: &rusqlite::Transaction<'_>, topic: &Topic) -> Result<(), IndexError> {
        Self::write_topic_inner(tx, topic, false)
    }

    fn write_topic_inner(
        tx: &rusqlite::Transaction<'_>,
        topic: &Topic,
        fresh: bool,
    ) -> Result<(), IndexError> {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO topics (id, title, target_level, parent_topic, overview_markdown)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        stmt.execute(params![
            topic.id.as_str(),
            topic.title,
            topic.target_level.as_u8() as i64,
            topic.parent_topic.as_ref().map(|t| t.as_str()),
            topic.overview_markdown,
        ])?;
        if fresh {
            insert_fts(
                tx,
                "topic",
                topic.id.as_str(),
                &topic.title,
                &topic.overview_markdown,
            )?;
        } else {
            replace_fts(
                tx,
                "topic",
                topic.id.as_str(),
                &topic.title,
                &topic.overview_markdown,
            )?;
            let mut del = tx.prepare_cached("DELETE FROM source_topics WHERE topic_id = ?1")?;
            del.execute(params![topic.id.as_str()])?;
        }
        if !topic.sources.is_empty() {
            let mut src_stmt = tx.prepare_cached(
                "INSERT OR IGNORE INTO source_topics (source_id, topic_id) VALUES (?1, ?2)",
            )?;
            for source_id in &topic.sources {
                src_stmt.execute(params![source_id.as_str(), topic.id.as_str()])?;
            }
        }
        Ok(())
    }

    pub fn upsert_topic(&mut self, topic: &Topic) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        Self::write_topic(&tx, topic)?;
        tx.commit()?;
        Ok(())
    }

    fn write_subskill(tx: &rusqlite::Transaction<'_>, sub: &Subskill) -> Result<(), IndexError> {
        Self::write_subskill_inner(tx, sub, false)
    }

    fn write_subskill_inner(
        tx: &rusqlite::Transaction<'_>,
        sub: &Subskill,
        fresh: bool,
    ) -> Result<(), IndexError> {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO subskills (id, title, mastery_level, target_level, fsrs_stability, fsrs_difficulty, fsrs_due, notes_markdown)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        stmt.execute(params![
            sub.id.as_str(),
            sub.title,
            sub.mastery_level.as_u8() as i64,
            sub.target_level.as_u8() as i64,
            sub.fsrs.stability,
            sub.fsrs.difficulty,
            due_text(&sub.fsrs),
            sub.notes_markdown,
        ])?;
        if !fresh {
            let mut del =
                tx.prepare_cached("DELETE FROM topic_subskills WHERE subskill_id = ?1")?;
            del.execute(params![sub.id.as_str()])?;
        }
        if !sub.topics.is_empty() {
            let mut topic_stmt = tx.prepare_cached(
                "INSERT OR IGNORE INTO topic_subskills (topic_id, subskill_id) VALUES (?1, ?2)",
            )?;
            for topic_id in &sub.topics {
                topic_stmt.execute(params![topic_id.as_str(), sub.id.as_str()])?;
            }
        }
        if !fresh {
            delete_subskill_sources(tx, &sub.id)?;
        }
        for anchor in &sub.source_anchors {
            insert_subskill_source(tx, &sub.id, anchor)?;
        }
        if !fresh {
            let mut del = tx.prepare_cached("DELETE FROM dag_edges WHERE dependent_id = ?1")?;
            del.execute(params![sub.id.as_str()])?;
        }
        if !sub.prerequisites.is_empty() {
            let mut edge_stmt = tx.prepare_cached(
                "INSERT OR IGNORE INTO dag_edges (prereq_id, dependent_id, weight) VALUES (?1, ?2, ?3)",
            )?;
            for prereq in &sub.prerequisites {
                let weight = sub
                    .prerequisite_weights
                    .get(prereq)
                    .map(|w| w.as_f32() as f64)
                    .unwrap_or(0.5);
                edge_stmt.execute(params![prereq.as_str(), sub.id.as_str(), weight])?;
            }
        }
        if fresh {
            insert_fts(
                tx,
                "subskill",
                sub.id.as_str(),
                &sub.title,
                &sub.notes_markdown,
            )
        } else {
            replace_fts(
                tx,
                "subskill",
                sub.id.as_str(),
                &sub.title,
                &sub.notes_markdown,
            )
        }
    }

    pub fn upsert_subskill(&mut self, sub: &Subskill) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        Self::write_subskill(&tx, sub)?;
        tx.commit()?;
        Ok(())
    }

    /// Commits a batch of topic, subskill, and session-debrief index updates in one transaction.
    pub fn upsert_batch(
        &mut self,
        topics: &[Topic],
        subskills: &[Subskill],
        debriefs: &[(SessionId, String)],
    ) -> Result<(), IndexError> {
        if topics.is_empty() && subskills.is_empty() && debriefs.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        for topic in topics {
            Self::write_topic(&tx, topic)?;
        }
        for sub in subskills {
            Self::write_subskill(&tx, sub)?;
        }
        for (sid, content) in debriefs {
            Self::write_session_debrief(&tx, sid, content)?;
        }
        tx.commit()?;
        Ok(())
    }

    fn write_belief(
        tx: &rusqlite::Transaction<'_>,
        belief: &BeliefRecord,
    ) -> Result<(), IndexError> {
        Self::write_belief_inner(tx, belief, false)
    }

    fn write_belief_inner(
        tx: &rusqlite::Transaction<'_>,
        belief: &BeliefRecord,
        fresh: bool,
    ) -> Result<(), IndexError> {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO beliefs (id, proposition, reasoning_pattern, status, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        stmt.execute(params![
            belief.id.as_str(),
            belief.proposition,
            belief.reasoning_pattern,
            format!("{:?}", belief.status),
            belief.updated_at.to_rfc3339(),
        ])?;
        if fresh {
            insert_fts(
                tx,
                "belief",
                belief.id.as_str(),
                &belief.proposition,
                &belief.reasoning_pattern,
            )
        } else {
            replace_fts(
                tx,
                "belief",
                belief.id.as_str(),
                &belief.proposition,
                &belief.reasoning_pattern,
            )
        }
    }

    pub fn upsert_belief(&mut self, belief: &BeliefRecord) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        Self::write_belief(&tx, belief)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_belief(&mut self, id: &BeliefId) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM beliefs WHERE id = ?1", params![id.as_str()])?;
        delete_fts(&tx, "belief", id.as_str())?;
        tx.commit()?;
        Ok(())
    }

    fn write_capture(tx: &rusqlite::Transaction<'_>, c: &CaptureItem) -> Result<(), IndexError> {
        Self::write_capture_inner(tx, c, false)
    }

    fn write_capture_inner(
        tx: &rusqlite::Transaction<'_>,
        c: &CaptureItem,
        fresh: bool,
    ) -> Result<(), IndexError> {
        let mut stmt = tx.prepare_cached(
            "INSERT OR REPLACE INTO captures (id, concept, source_path, source_line, captured_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        stmt.execute(params![
            c.id.as_str(),
            c.concept,
            c.source.as_ref().map(|s| s.path.as_str()),
            c.source.as_ref().and_then(|s| s.line).map(i64::from),
            c.captured_at.to_rfc3339(),
            capture_status_text(&c.status),
        ])?;
        if fresh {
            insert_fts(
                tx,
                "capture",
                c.id.as_str(),
                &c.concept,
                &capture_fts_content(c),
            )
        } else {
            replace_fts(
                tx,
                "capture",
                c.id.as_str(),
                &c.concept,
                &capture_fts_content(c),
            )
        }
    }

    pub fn upsert_capture(&mut self, capture: &CaptureItem) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        Self::write_capture(&tx, capture)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_capture(&mut self, id: &CaptureId) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM captures WHERE id = ?1", params![id.as_str()])?;
        delete_fts(&tx, "capture", id.as_str())?;
        tx.commit()?;
        Ok(())
    }

    /// Removes the subskill row, its topic membership, all incident DAG edges
    /// (both as dependent and as prerequisite), and its FTS entry.
    pub fn delete_subskill(&mut self, id: &SubskillId) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM subskills WHERE id = ?1", params![id.as_str()])?;
        tx.execute(
            "DELETE FROM topic_subskills WHERE subskill_id = ?1",
            params![id.as_str()],
        )?;
        tx.execute(
            "DELETE FROM subskill_sources WHERE subskill_id = ?1",
            params![id.as_str()],
        )?;
        tx.execute(
            "DELETE FROM dag_edges WHERE dependent_id = ?1 OR prereq_id = ?1",
            params![id.as_str()],
        )?;
        delete_fts(&tx, "subskill", id.as_str())?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_topic(&mut self, id: &TopicId) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM topics WHERE id = ?1", params![id.as_str()])?;
        tx.execute(
            "DELETE FROM topic_subskills WHERE topic_id = ?1",
            params![id.as_str()],
        )?;
        tx.execute(
            "DELETE FROM source_topics WHERE topic_id = ?1",
            params![id.as_str()],
        )?;
        delete_fts(&tx, "topic", id.as_str())?;
        tx.commit()?;
        Ok(())
    }

    /// Subskills whose FSRS due time is at or before `now`, earliest due first.
    pub fn due_subskills(
        &self,
        now: DateTime<Utc>,
        limit: usize,
    ) -> Result<Vec<SubskillId>, IndexError> {
        let now = now.to_rfc3339_opts(SecondsFormat::Micros, true);
        let mut stmt = self.conn.prepare(
            "SELECT id FROM subskills WHERE fsrs_due IS NOT NULL AND fsrs_due <= ?1
             ORDER BY fsrs_due ASC, id ASC LIMIT ?2",
        )?;
        let ids = stmt
            .query_map(params![now, limit as i64], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids
            .into_iter()
            .filter_map(|s| SubskillId::new(s).ok())
            .collect())
    }

    pub fn topic_count(&self) -> Result<usize, IndexError> {
        self.count_table("topics")
    }

    pub fn subskill_count(&self) -> Result<usize, IndexError> {
        self.count_table("subskills")
    }

    /// Brings the index in step with an executed removal.
    pub fn apply_removal(
        &mut self,
        vault: &VaultStore,
        outcome: &RemovalOutcome,
    ) -> Result<(), IndexError> {
        for id in &outcome.removed_sessions {
            self.delete_session_events(id)?;
        }
        for id in &outcome.removed_beliefs {
            self.delete_belief(id)?;
        }
        for id in &outcome.removed_sources {
            self.delete_source(id)?;
        }
        for id in &outcome.removed_subskills {
            self.delete_subskill(id)?;
        }
        for id in &outcome.removed_topics {
            self.delete_topic(id)?;
        }
        for id in &outcome.removed_captures {
            self.delete_capture(id)?;
        }
        for id in &outcome.edited_subskills {
            if vault.subskill_path(id).exists() {
                self.upsert_subskill(&vault.load_subskill(id)?)?;
            }
        }
        for id in &outcome.edited_topics {
            if vault.topic_path(id).exists() {
                self.upsert_topic(&vault.load_topic(id)?)?;
            }
        }
        for id in &outcome.edited_sources {
            if vault.source_path(id).exists() {
                self.upsert_source_record(&vault.load_source(id)?)?;
            }
        }
        for id in &outcome.edited_captures {
            if vault.capture_path(id).exists() {
                self.upsert_capture(&vault.load_capture(id)?)?;
            }
        }
        if !outcome.edited_beliefs.is_empty() {
            for belief in vault.load_beliefs()? {
                if outcome.edited_beliefs.contains(&belief.id) {
                    self.upsert_belief(&belief)?;
                }
            }
        }
        Ok(())
    }

    /// Forgets the indexed events of one session.
    pub fn delete_session_events(&mut self, session_id: &SessionId) -> Result<(), IndexError> {
        self.conn.execute(
            "DELETE FROM session_events WHERE session_id = ?1",
            params![session_id.as_str()],
        )?;
        Ok(())
    }

    pub fn capture_count(&self) -> Result<usize, IndexError> {
        self.count_table("captures")
    }

    pub fn belief_count(&self) -> Result<usize, IndexError> {
        self.count_table("beliefs")
    }

    /// RFC3339 (microsecond, `Z`) due text for a subskill, `None` if absent or not scheduled.
    pub fn subskill_due(&self, id: &SubskillId) -> Result<Option<String>, IndexError> {
        let mut stmt = self
            .conn
            .prepare("SELECT fsrs_due FROM subskills WHERE id = ?1")?;
        let mut rows = stmt.query(params![id.as_str()])?;
        match rows.next()? {
            Some(row) => Ok(row.get::<_, Option<String>>(0)?),
            None => Ok(None),
        }
    }

    fn write_session_debrief(
        tx: &rusqlite::Transaction<'_>,
        session_id: &SessionId,
        content: &str,
    ) -> Result<(), IndexError> {
        replace_fts(
            tx,
            "session",
            session_id.as_str(),
            session_id.as_str(),
            content,
        )
    }

    pub fn upsert_session_debrief(
        &mut self,
        session_id: &SessionId,
        content: &str,
    ) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        Self::write_session_debrief(&tx, session_id, content)?;
        tx.commit()?;
        Ok(())
    }
}
