use std::fs;
use std::path::PathBuf;

use chrono::{DateTime, SecondsFormat, Utc};
use intersect_domain::{
    BeliefId, BeliefRecord, CaptureId, CaptureItem, CaptureStatus, EventEnvelope, FsrsState,
    SessionId, Subskill, SubskillId, Topic, TopicId,
};
use rusqlite::{Connection, params};
use thiserror::Error;

use crate::vault::{VaultError, VaultStore};

const INDEX_SCHEMA_VERSION: i64 = 2;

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

/// Puts the index in WAL mode so the watcher's connection can read and write alongside the session's.
fn configure_connection(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
    Ok(())
}

pub struct SqliteIndex {
    conn: Connection,
    path: PathBuf,
}

impl SqliteIndex {
    pub fn open_or_rebuild(vault: &VaultStore) -> Result<Self, IndexError> {
        let path = vault.index_path();
        let conn = Connection::open(&path)?;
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
            idx.rebuild_from_vault(vault)?;
        }
        configure_connection(&idx.conn)?;
        Ok(idx)
    }

    fn discard_files(&mut self) -> Result<(), IndexError> {
        // Swap in an in-memory connection to close the file before deleting it.
        self.conn = Connection::open_in_memory()?;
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
        let dag = vault.load_dag()?;
        let beliefs = vault.load_beliefs()?;
        let captures = vault.list_captures()?;
        let session_ids = vault.list_session_ids()?;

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
            DROP TABLE IF EXISTS vault_fts;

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
            CREATE INDEX subskills_fsrs_due ON subskills (fsrs_due);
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
            ",
        )?;

        tx.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)",
            params![INDEX_SCHEMA_VERSION.to_string()],
        )?;

        for topic in dag.topics.values() {
            tx.execute(
                "INSERT INTO topics (id, title, target_level, parent_topic, overview_markdown)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    topic.id.as_str(),
                    topic.title,
                    topic.target_level.as_u8() as i64,
                    topic.parent_topic.as_ref().map(|t| t.as_str()),
                    topic.overview_markdown,
                ],
            )?;
            tx.execute(
                "INSERT INTO vault_fts (kind, id, title, content) VALUES ('topic', ?1, ?2, ?3)",
                params![topic.id.as_str(), topic.title, topic.overview_markdown],
            )?;
        }

        for sub in dag.subskills.values() {
            tx.execute(
                "INSERT INTO subskills (id, title, mastery_level, target_level, fsrs_stability, fsrs_difficulty, fsrs_due, notes_markdown)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    sub.id.as_str(),
                    sub.title,
                    sub.mastery_level.as_u8() as i64,
                    sub.target_level.as_u8() as i64,
                    sub.fsrs.stability,
                    sub.fsrs.difficulty,
                    due_text(&sub.fsrs),
                    sub.notes_markdown,
                ],
            )?;
            for topic_id in &sub.topics {
                tx.execute(
                    "INSERT OR IGNORE INTO topic_subskills (topic_id, subskill_id) VALUES (?1, ?2)",
                    params![topic_id.as_str(), sub.id.as_str()],
                )?;
            }
            for prereq in &sub.prerequisites {
                let weight = sub
                    .prerequisite_weights
                    .get(prereq)
                    .map(|w| w.as_f32() as f64)
                    .unwrap_or(0.5);
                tx.execute(
                    "INSERT OR IGNORE INTO dag_edges (prereq_id, dependent_id, weight) VALUES (?1, ?2, ?3)",
                    params![prereq.as_str(), sub.id.as_str(), weight],
                )?;
            }
            tx.execute(
                "INSERT INTO vault_fts (kind, id, title, content) VALUES ('subskill', ?1, ?2, ?3)",
                params![sub.id.as_str(), sub.title, sub.notes_markdown],
            )?;
        }

        for belief in &beliefs {
            tx.execute(
                "INSERT INTO beliefs (id, proposition, reasoning_pattern, status, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    belief.id.as_str(),
                    belief.proposition,
                    belief.reasoning_pattern,
                    format!("{:?}", belief.status),
                    belief.updated_at.to_rfc3339(),
                ],
            )?;
            tx.execute(
                "INSERT INTO vault_fts (kind, id, title, content) VALUES ('belief', ?1, ?2, ?3)",
                params![
                    belief.id.as_str(),
                    belief.proposition,
                    belief.reasoning_pattern
                ],
            )?;
        }

        for capture in &captures {
            Self::write_capture(&tx, capture)?;
        }

        for sid in &session_ids {
            let events = vault.load_session_events(sid)?;
            for env in &events {
                let payload = serde_json::to_string(&env.event)?;
                tx.execute(
                    "INSERT INTO session_events (session_id, seq, schema_version, at, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        sid.as_str(),
                        env.seq.as_u64() as i64,
                        env.schema_version as i64,
                        env.at.to_rfc3339(),
                        payload,
                    ],
                )?;
            }
            let debrief_path = vault.session_debrief_path(sid);
            if debrief_path.exists()
                && let Ok(content) = fs::read_to_string(&debrief_path)
            {
                tx.execute(
                    "INSERT INTO vault_fts (kind, id, title, content) VALUES ('session', ?1, ?2, ?3)",
                    params![sid.as_str(), sid.as_str(), content],
                )?;
            }
        }

        tx.commit()?;
        Ok(())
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
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM dag_edges", [], |r| r.get(0))?;
        Ok(count as usize)
    }

    pub fn session_event_count(&self, session_id: &SessionId) -> Result<usize, IndexError> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM session_events WHERE session_id = ?1",
            params![session_id.as_str()],
            |r| r.get(0),
        )?;
        Ok(count as usize)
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
        for env in envelopes {
            let payload = serde_json::to_string(&env.event)?;
            tx.execute(
                "INSERT OR REPLACE INTO session_events (session_id, seq, schema_version, at, payload_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    session_id.as_str(),
                    env.seq.as_u64() as i64,
                    env.schema_version as i64,
                    env.at.to_rfc3339(),
                    payload,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_topic(&mut self, topic: &Topic) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO topics (id, title, target_level, parent_topic, overview_markdown)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                topic.id.as_str(),
                topic.title,
                topic.target_level.as_u8() as i64,
                topic.parent_topic.as_ref().map(|t| t.as_str()),
                topic.overview_markdown,
            ],
        )?;
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'topic' AND id = ?1",
            params![topic.id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO vault_fts (kind, id, title, content) VALUES ('topic', ?1, ?2, ?3)",
            params![topic.id.as_str(), topic.title, topic.overview_markdown],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_subskill(&mut self, sub: &Subskill) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO subskills (id, title, mastery_level, target_level, fsrs_stability, fsrs_difficulty, fsrs_due, notes_markdown)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                sub.id.as_str(),
                sub.title,
                sub.mastery_level.as_u8() as i64,
                sub.target_level.as_u8() as i64,
                sub.fsrs.stability,
                sub.fsrs.difficulty,
                due_text(&sub.fsrs),
                sub.notes_markdown,
            ],
        )?;
        tx.execute(
            "DELETE FROM topic_subskills WHERE subskill_id = ?1",
            params![sub.id.as_str()],
        )?;
        for topic_id in &sub.topics {
            tx.execute(
                "INSERT OR IGNORE INTO topic_subskills (topic_id, subskill_id) VALUES (?1, ?2)",
                params![topic_id.as_str(), sub.id.as_str()],
            )?;
        }
        tx.execute(
            "DELETE FROM dag_edges WHERE dependent_id = ?1",
            params![sub.id.as_str()],
        )?;
        for prereq in &sub.prerequisites {
            let weight = sub
                .prerequisite_weights
                .get(prereq)
                .map(|w| w.as_f32() as f64)
                .unwrap_or(0.5);
            tx.execute(
                "INSERT OR IGNORE INTO dag_edges (prereq_id, dependent_id, weight) VALUES (?1, ?2, ?3)",
                params![prereq.as_str(), sub.id.as_str(), weight],
            )?;
        }
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'subskill' AND id = ?1",
            params![sub.id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO vault_fts (kind, id, title, content) VALUES ('subskill', ?1, ?2, ?3)",
            params![sub.id.as_str(), sub.title, sub.notes_markdown],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_belief(&mut self, belief: &BeliefRecord) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO beliefs (id, proposition, reasoning_pattern, status, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                belief.id.as_str(),
                belief.proposition,
                belief.reasoning_pattern,
                format!("{:?}", belief.status),
                belief.updated_at.to_rfc3339(),
            ],
        )?;
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'belief' AND id = ?1",
            params![belief.id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO vault_fts (kind, id, title, content) VALUES ('belief', ?1, ?2, ?3)",
            params![
                belief.id.as_str(),
                belief.proposition,
                belief.reasoning_pattern
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_belief(&mut self, id: &BeliefId) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM beliefs WHERE id = ?1", params![id.as_str()])?;
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'belief' AND id = ?1",
            params![id.as_str()],
        )?;
        tx.commit()?;
        Ok(())
    }

    fn write_capture(tx: &rusqlite::Transaction<'_>, c: &CaptureItem) -> Result<(), IndexError> {
        tx.execute(
            "INSERT OR REPLACE INTO captures (id, concept, source_path, source_line, captured_at, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                c.id.as_str(),
                c.concept,
                c.source.as_ref().map(|s| s.path.as_str()),
                c.source.as_ref().and_then(|s| s.line).map(i64::from),
                c.captured_at.to_rfc3339(),
                capture_status_text(&c.status),
            ],
        )?;
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'capture' AND id = ?1",
            params![c.id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO vault_fts (kind, id, title, content) VALUES ('capture', ?1, ?2, ?3)",
            params![c.id.as_str(), c.concept, capture_fts_content(c)],
        )?;
        Ok(())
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
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'capture' AND id = ?1",
            params![id.as_str()],
        )?;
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
            "DELETE FROM dag_edges WHERE dependent_id = ?1 OR prereq_id = ?1",
            params![id.as_str()],
        )?;
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'subskill' AND id = ?1",
            params![id.as_str()],
        )?;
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
            "DELETE FROM vault_fts WHERE kind = 'topic' AND id = ?1",
            params![id.as_str()],
        )?;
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

    pub fn capture_count(&self) -> Result<usize, IndexError> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM captures", [], |r| r.get(0))?;
        Ok(n as usize)
    }

    pub fn belief_count(&self) -> Result<usize, IndexError> {
        let n: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM beliefs", [], |r| r.get(0))?;
        Ok(n as usize)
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

    pub fn upsert_session_debrief(
        &mut self,
        session_id: &SessionId,
        content: &str,
    ) -> Result<(), IndexError> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM vault_fts WHERE kind = 'session' AND id = ?1",
            params![session_id.as_str()],
        )?;
        tx.execute(
            "INSERT INTO vault_fts (kind, id, title, content) VALUES ('session', ?1, ?2, ?3)",
            params![session_id.as_str(), session_id.as_str(), content],
        )?;
        tx.commit()?;
        Ok(())
    }
}
