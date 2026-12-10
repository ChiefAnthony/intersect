//! Vault maintenance shared by `intersect vault rebuild` and the daemon's `rebuild_vault` and
//! `backfill_embeddings` RPCs, so the CLI and the desktop app run one implementation.

use std::sync::Arc;

use intersect_agents::{AgentError, Embedder, EmbedderRegistry};
use intersect_memory::index::IndexError;
use intersect_memory::{SqliteIndex, VaultConfig, VaultError, VaultStore};
use intersect_protocol::{BackfillEmbeddingsResult, RebuildVaultResult};
use thiserror::Error;

/// The `embedder` value that means "whatever the vault configures, else offline hashing".
pub const AUTO_EMBEDDER: &str = "auto";

#[derive(Debug, Error)]
pub enum MaintenanceError {
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error(transparent)]
    Index(#[from] IndexError),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error("{0}")]
    Embedding(String),
}

/// Resolves the embedder for ingest and backfill. `auto` uses the vault's `[embeddings]`
/// provider and falls back to offline `hash` when the vault configures none; any other value
/// is the provider override `EmbedderRegistry` already understands.
pub fn resolve_embedder(
    config: &VaultConfig,
    mock: bool,
    requested: Option<&str>,
) -> Result<Arc<dyn Embedder>, AgentError> {
    let requested = match requested {
        Some(AUTO_EMBEDDER) if config.embeddings.provider.trim().is_empty() => Some("hash"),
        Some(AUTO_EMBEDDER) => None,
        other => other,
    };
    EmbedderRegistry::resolve(config, mock, requested)
}

/// Rebuilds the SQLite index from the vault's files. Source-chunk vectors are dropped by the
/// rebuild; run [`backfill_embeddings`] afterwards to restore them.
pub fn rebuild_index(
    vault: &VaultStore,
    index: &mut SqliteIndex,
) -> Result<RebuildVaultResult, MaintenanceError> {
    index.rebuild_from_vault(vault)?;
    let dag = vault.load_dag()?;
    Ok(RebuildVaultResult {
        topics: dag.topics.len(),
        subskills: dag.subskills.len(),
        dag_edges: index.dag_edge_count()?,
        sources: index.source_count()?,
        vectors: index.source_vector_count()?,
    })
}

/// Embeds every source chunk that has no vector. Does nothing, and resolves no embedder, when
/// no chunk is missing one.
pub async fn backfill_embeddings(
    vault: &VaultStore,
    index: &mut SqliteIndex,
    mock: bool,
    requested: Option<&str>,
) -> Result<BackfillEmbeddingsResult, MaintenanceError> {
    let missing = index.chunks_missing_embeddings()?;
    let mut backfilled = 0usize;
    if !missing.is_empty() {
        let config = vault.load_config()?;
        let embedder = resolve_embedder(&config, mock, requested)?;
        let texts: Vec<&str> = missing
            .iter()
            .map(|(_, chunk)| chunk.content.as_str())
            .collect();
        let vectors = embedder.embed_batch(&texts).await?;
        if vectors.len() != missing.len() {
            return Err(MaintenanceError::Embedding(format!(
                "embedder returned {} vectors for {} missing chunks",
                vectors.len(),
                missing.len()
            )));
        }
        let dims = vectors.first().map(Vec::len).unwrap_or(0);
        if dims == 0 {
            return Err(MaintenanceError::Embedding(
                "embedder returned empty vectors".into(),
            ));
        }
        let pairs: Vec<(i64, Vec<f32>)> = missing
            .iter()
            .zip(vectors)
            .map(|((chunk_id, _), vector)| (*chunk_id, vector))
            .collect();
        index.upsert_chunk_embeddings(embedder.model_id(), dims, &pairs)?;
        backfilled = pairs.len();
    }
    Ok(BackfillEmbeddingsResult {
        backfilled,
        vectors: index.source_vector_count()?,
    })
}
