//! Single-writer background worker for source ingestion.
//!
//! One tokio task owns every write to `vault/sources/*.md`, `source_chunks`, and
//! `source_chunk_vecs`: it canonicalizes the path, chunks the origin, resolves the embedder
//! (failing fast when none is configured), and returns the published summary. Requests are
//! serialized through one channel so two ingests can never interleave.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use chrono::Utc;
use intersect_agents::AgentError;
use intersect_domain::{SourceRecord, StudyLanguage};
use intersect_memory::{
    ChunkedSource, SourceError, SqliteIndex, VaultConfig, VaultStore, chunk_source_path_with_mode,
    source_id_for,
};
use intersect_protocol::{
    BackfillEmbeddingsResult, IngestSourceParams, IngestSourceResult, RebuildVaultResult,
    SourceSummary,
};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::beliefs::DRAIN_TIMEOUT;
use crate::maintenance::{self, MaintenanceError};

#[derive(Debug, Error)]
pub enum IngestionError {
    #[error("source path `{0}` not found")]
    NotFound(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Vault(#[from] intersect_memory::VaultError),
    #[error(transparent)]
    Index(#[from] intersect_memory::index::IndexError),
    #[error(transparent)]
    Source(#[from] SourceError),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error("source ingestion worker is shut down")]
    Closed,
    #[error("{0}")]
    Worker(String),
}

impl From<MaintenanceError> for IngestionError {
    fn from(err: MaintenanceError) -> Self {
        match err {
            MaintenanceError::Vault(err) => Self::Vault(err),
            MaintenanceError::Index(err) => Self::Index(err),
            MaintenanceError::Agent(err) => Self::Agent(err),
            MaintenanceError::Embedding(message) => Self::Worker(message),
        }
    }
}

enum Msg {
    Ingest {
        params: IngestSourceParams,
        reply: oneshot::Sender<Result<IngestSourceResult, IngestionError>>,
    },
    List {
        reply: oneshot::Sender<Result<Vec<SourceSummary>, IngestionError>>,
    },
    Rebuild {
        reply: oneshot::Sender<Result<RebuildVaultResult, IngestionError>>,
    },
    Backfill {
        embedder: Option<String>,
        reply: oneshot::Sender<Result<BackfillEmbeddingsResult, IngestionError>>,
    },
    /// Acknowledged once every job queued before it has finished.
    Flush(oneshot::Sender<()>),
}

pub struct SourceIngestionWorker {
    id: u64,
    tx: Mutex<Option<mpsc::UnboundedSender<Msg>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl SourceIngestionWorker {
    /// Spawns the worker task. Must run inside a tokio runtime.
    pub fn spawn(vault: VaultStore, index: SqliteIndex, config: VaultConfig, mock: bool) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
        let task = tokio::spawn(async move {
            let mut index = index;
            while let Some(msg) = rx.recv().await {
                match msg {
                    Msg::Ingest { params, reply } => {
                        let result = ingest(&vault, &mut index, &config, mock, params).await;
                        let _ = reply.send(result);
                    }
                    Msg::List { reply } => {
                        let result = list_sources(&vault);
                        let _ = reply.send(result);
                    }
                    Msg::Rebuild { reply } => {
                        let result =
                            maintenance::rebuild_index(&vault, &mut index).map_err(Into::into);
                        let _ = reply.send(result);
                    }
                    Msg::Backfill { embedder, reply } => {
                        let result = maintenance::backfill_embeddings(
                            &vault,
                            &mut index,
                            mock,
                            embedder.as_deref(),
                        )
                        .await
                        .map_err(Into::into);
                        let _ = reply.send(result);
                    }
                    Msg::Flush(ack) => {
                        let _ = ack.send(());
                    }
                }
            }
        });
        Self {
            id,
            tx: Mutex::new(Some(tx)),
            task: Mutex::new(Some(task)),
        }
    }

    /// Stable identity of this worker. A daemon starts exactly one; every session shares it.
    pub fn id(&self) -> u64 {
        self.id
    }

    pub async fn ingest_source(
        &self,
        params: IngestSourceParams,
    ) -> Result<IngestSourceResult, IngestionError> {
        let tx = self
            .tx
            .lock()
            .ok()
            .and_then(|tx| tx.clone())
            .ok_or(IngestionError::Closed)?;
        let (reply, done) = oneshot::channel();
        tx.send(Msg::Ingest { params, reply })
            .map_err(|_| IngestionError::Closed)?;
        done.await
            .map_err(|_| IngestionError::Worker("ingestion worker dropped reply".into()))?
    }

    pub async fn list_sources(&self) -> Result<Vec<SourceSummary>, IngestionError> {
        let tx = self
            .tx
            .lock()
            .ok()
            .and_then(|tx| tx.clone())
            .ok_or(IngestionError::Closed)?;
        let (reply, done) = oneshot::channel();
        tx.send(Msg::List { reply })
            .map_err(|_| IngestionError::Closed)?;
        done.await
            .map_err(|_| IngestionError::Worker("ingestion worker dropped reply".into()))?
    }

    /// Rebuilds the index from the vault's files on the worker's own connection, queued behind
    /// any ingest already running.
    pub async fn rebuild(&self) -> Result<RebuildVaultResult, IngestionError> {
        let (reply, done) = oneshot::channel();
        self.send(Msg::Rebuild { reply })?;
        done.await
            .map_err(|_| IngestionError::Worker("ingestion worker dropped reply".into()))?
    }

    /// Embeds every chunk that has no vector, queued behind any ingest already running.
    pub async fn backfill(
        &self,
        embedder: Option<String>,
    ) -> Result<BackfillEmbeddingsResult, IngestionError> {
        let (reply, done) = oneshot::channel();
        self.send(Msg::Backfill { embedder, reply })?;
        done.await
            .map_err(|_| IngestionError::Worker("ingestion worker dropped reply".into()))?
    }

    fn send(&self, msg: Msg) -> Result<(), IngestionError> {
        let tx = self
            .tx
            .lock()
            .ok()
            .and_then(|tx| tx.clone())
            .ok_or(IngestionError::Closed)?;
        tx.send(msg).map_err(|_| IngestionError::Closed)
    }

    /// Resolves once every ingest queued before this call has finished.
    pub async fn flush(&self) {
        let tx = self.tx.lock().ok().and_then(|tx| tx.clone());
        let Some(tx) = tx else { return };
        let (ack, done) = oneshot::channel();
        if tx.send(Msg::Flush(ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// Closes the queue and waits up to `timeout` for the worker to finish. Returns false when
    /// the wait timed out and the remaining jobs were abandoned.
    pub async fn shutdown(&self, timeout: Duration) -> bool {
        let task = {
            if let Ok(mut tx) = self.tx.lock() {
                tx.take();
            }
            self.task.lock().ok().and_then(|mut task| task.take())
        };
        let Some(task) = task else {
            return true;
        };
        let abort = task.abort_handle();
        match tokio::time::timeout(timeout, task).await {
            Ok(_) => true,
            Err(_) => {
                abort.abort();
                eprintln!(
                    "intersect: source ingestion did not finish within {}s; queued jobs dropped",
                    timeout.as_secs()
                );
                false
            }
        }
    }

    pub async fn shutdown_default(&self) -> bool {
        self.shutdown(DRAIN_TIMEOUT).await
    }
}

async fn ingest(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    config: &VaultConfig,
    mock: bool,
    params: IngestSourceParams,
) -> Result<IngestSourceResult, IngestionError> {
    let raw = PathBuf::from(&params.path);
    let canonical = std::fs::canonicalize(&raw).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            IngestionError::NotFound(params.path.clone())
        } else {
            IngestionError::Io(err)
        }
    })?;
    let source_id = match params.source_id.clone() {
        Some(id) => id,
        None => source_id_for(&canonical)?,
    };
    let chunked =
        chunk_source_path_with_mode(&source_id, &canonical, config.sources.pdf_extractor)?;
    let embedder = maintenance::resolve_embedder(config, mock, params.embedder.as_deref())?;

    let origin_path = canonical.to_string_lossy().into_owned();
    let existing = vault.load_source(&source_id).ok();
    if let Some(record) = &existing
        && record.content_hash == chunked.content_hash
        && record.origin_path == origin_path
        && source_vectors_are_current(
            index,
            record,
            &chunked,
            embedder.model_id(),
            embedder.dimensions(),
        )?
    {
        return Ok(IngestSourceResult {
            source: summary_of(record),
            chunk_count: record.chunk_count,
            reused_existing: true,
            skipped: chunked.skipped.clone(),
        });
    }

    let texts: Vec<&str> = chunked
        .chunks
        .iter()
        .map(|chunk| chunk.content.as_str())
        .collect();
    let vectors = embedder.embed_batch(&texts).await?;
    if vectors.len() != texts.len() {
        return Err(IngestionError::Worker(format!(
            "embedder returned {} vectors for {} chunks",
            vectors.len(),
            texts.len()
        )));
    }
    let dims = vectors.first().map(Vec::len).unwrap_or(0);
    if dims == 0 || vectors.iter().any(|vector| vector.len() != dims) {
        return Err(IngestionError::Worker(
            "embedder returned empty or inconsistent vector dimensions".into(),
        ));
    }

    // A single-source ingest must never drop another source's vectors by recreating the shared
    // `vec0` table at a new width/model. Fail fast and point at the full rebuild instead.
    if let (Some(index_model), Some(index_dims)) =
        (index.embedding_model()?, index.embedding_dims()?)
    {
        let model_mismatch = index_model != embedder.model_id();
        let dims_mismatch = index_dims != dims;
        if (model_mismatch || dims_mismatch) && index.has_vectors_for_other_sources(&source_id)? {
            return Err(IngestionError::Worker(format!(
                "embedding model/dimensions changed: the index holds {index_model}/{index_dims} \
                 vectors for other sources, but this ingest resolved {} / {dims}. Re-run \
                 `intersect vault rebuild --embedder <provider>` to re-index every source \
                 consistently.",
                embedder.model_id()
            )));
        }
    }

    let (title, topics, detected_language) = match existing {
        Some(record) => (
            params.title.unwrap_or(record.title),
            record.topics,
            record.detected_language,
        ),
        None => (
            params.title.unwrap_or(chunked.title.clone()),
            Vec::new(),
            StudyLanguage::detect(
                &chunked
                    .chunks
                    .iter()
                    .map(|chunk| chunk.content.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        ),
    };
    let record = SourceRecord {
        id: source_id,
        title,
        kind: chunked.kind,
        origin_path,
        content_hash: chunked.content_hash,
        ingested_at: Utc::now(),
        chunk_count: chunked.chunks.len(),
        topics,
        summary_markdown: chunked.outline_markdown,
        detected_language,
    };
    vault.save_source(&record)?;
    index.upsert_source_with_sections(
        &record,
        &chunked.chunks,
        &chunked.sections,
        Some((embedder.model_id(), dims, &vectors)),
    )?;
    Ok(IngestSourceResult {
        chunk_count: record.chunk_count,
        source: summary_of(&record),
        reused_existing: false,
        skipped: chunked.skipped,
    })
}

fn source_vectors_are_current(
    index: &SqliteIndex,
    record: &SourceRecord,
    chunked: &ChunkedSource,
    model: &str,
    dims: usize,
) -> Result<bool, IngestionError> {
    // The vault note and the index are separate stores. A crash or a failed index write can
    // leave the note ahead of the index, so reuse must compare the indexed content itself.
    if index.source_content_hash(&record.id)?.as_deref() != Some(chunked.content_hash.as_str()) {
        return Ok(false);
    }
    let chunks = index.list_source_chunks(&record.id, usize::MAX)?;
    if chunks.is_empty()
        || chunks.len() != record.chunk_count
        || chunks.len() != chunked.chunks.len()
    {
        return Ok(false);
    }
    let mut expected: Vec<&intersect_domain::SourceChunk> = chunked.chunks.iter().collect();
    expected.sort_by_key(|chunk| chunk.chunk_index);
    let chunks_match = chunks.iter().zip(expected.iter()).all(|(indexed, fresh)| {
        indexed.chunk_index == fresh.chunk_index
            && indexed.citation == fresh.citation
            && indexed.content_hash == fresh.content_hash
    });
    if !chunks_match {
        return Ok(false);
    }
    let model_matches = index.embedding_model()?.as_deref() == Some(model);
    let dims_match = match index.embedding_dims()? {
        Some(index_dims) => dims == 0 || index_dims == dims,
        None => false,
    };
    if !model_matches || !dims_match {
        return Ok(false);
    }
    let missing = index
        .chunks_missing_embeddings()?
        .into_iter()
        .any(|(_, chunk)| chunk.source_id == record.id);
    Ok(!missing)
}

fn list_sources(vault: &VaultStore) -> Result<Vec<SourceSummary>, IngestionError> {
    Ok(vault
        .list_sources()?
        .iter()
        .map(summary_of)
        .collect::<Vec<_>>())
}

fn summary_of(record: &SourceRecord) -> SourceSummary {
    SourceSummary {
        source_id: record.id.clone(),
        title: record.title.clone(),
        kind: record.kind,
        origin_path: record.origin_path.clone(),
        chunk_count: record.chunk_count,
        ingested_at: record.ingested_at,
        topics: record.topics.clone(),
    }
}
