use std::fs;
use std::path::PathBuf;

use intersect_domain::{EventEnvelope, SessionId, Subskill, SubskillId, Topic};
use rusqlite::{Connection, params};
use thiserror::Error;

use crate::vault::{VaultError, VaultStore};

const INDEX_SCHEMA_VERSION: i64 = 1;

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

pub struct SqliteIndex {
    conn: Connection,
    path: PathBuf,
}

impl SqliteIndex {
    pub fn open_or_rebuild(vault: &VaultStore) -> Result<Self, IndexError> {
        let path = vault.index_path();
        let mut idx = Self {
            conn: Connection::open(&path)?,
            path,
        };

        let version_ok = idx.read_schema_version().ok() == Some(INDEX_SCHEMA_VERSION);
        let stale = vault.take_index_stale();
        if !version_ok || stale {
            if !version_ok {
                // The index is always rebuildable: discard an unreadable or outdated file.
                idx.discard_files()?;
            }
            idx.rebuild_from_vault(vault)?;
        }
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
        Ok(())
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    fn read_schema_version(&self) -> Result<i64, rusqlite::Error> {
        self.conn.query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, String>(0),
        ).and_then(|v| {
            v.parse::<i64>()
                .map_err(|_| rusqlite::Error::InvalidQuery)
        })
    }

    pub fn rebuild_from_vault(&mut self, vault: &VaultStore) -> Result<(), IndexError> {
        vault.reconcile_all_sessions()?;
        let dag = vault.load_dag()?;
        let beliefs = vault.load_beliefs()?;
        let session_ids = vault.list_session_ids()?;

        let tx = self.conn.transaction()?;
        tx.execute_batch(
            "
            DROP TABLE IF EXISTS meta;
            DROP TABLE IF EXISTS topic_subskills;
            DROP TABLE IF EXISTS dag_edges;
            DROP TABLE IF EXISTS beliefs;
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
                "INSERT INTO subskills (id, title, mastery_level, target_level, fsrs_stability, fsrs_difficulty, notes_markdown)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    sub.id.as_str(),
                    sub.title,
                    sub.mastery_level.as_u8() as i64,
                    sub.target_level.as_u8() as i64,
                    sub.fsrs.stability,
                    sub.fsrs.difficulty,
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
        let mut stmt = self
            .conn
            .prepare("SELECT kind, id, title FROM vault_fts WHERE vault_fts MATCH ?1 ORDER BY rank")?;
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
            "INSERT OR REPLACE INTO subskills (id, title, mastery_level, target_level, fsrs_stability, fsrs_difficulty, notes_markdown)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                sub.id.as_str(),
                sub.title,
                sub.mastery_level.as_u8() as i64,
                sub.target_level.as_u8() as i64,
                sub.fsrs.stability,
                sub.fsrs.difficulty,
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
