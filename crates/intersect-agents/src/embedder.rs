use std::sync::Arc;

use intersect_domain::{HASH_EMBEDDING_DIMS, hash_embed};
use intersect_memory::{VaultConfig, WireProtocol};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::provider::{AgentError, BoxFuture, http_client};

/// Maximum number of inputs sent in one `/embeddings` request.
pub const EMBEDDING_BATCH_SIZE: usize = 64;

pub trait Embedder: std::fmt::Debug + Send + Sync {
    fn model_id(&self) -> &str;
    fn dimensions(&self) -> usize;
    fn embed_batch<'a>(
        &'a self,
        texts: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, AgentError>>;
}

/// Deterministic offline embedder over `intersect_domain::hash_embed`.
#[derive(Debug, Clone)]
pub struct HashEmbedder {
    dims: usize,
}

impl Default for HashEmbedder {
    fn default() -> Self {
        Self {
            dims: HASH_EMBEDDING_DIMS,
        }
    }
}

impl HashEmbedder {
    /// A zero dimension falls back to [`HASH_EMBEDDING_DIMS`] so vectors are never empty.
    pub fn new(dims: usize) -> Self {
        Self {
            dims: if dims == 0 { HASH_EMBEDDING_DIMS } else { dims },
        }
    }
}

impl Embedder for HashEmbedder {
    fn model_id(&self) -> &str {
        "hash-v1"
    }

    fn dimensions(&self) -> usize {
        self.dims
    }

    fn embed_batch<'a>(
        &'a self,
        texts: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, AgentError>> {
        Box::pin(async move {
            Ok(texts
                .iter()
                .map(|text| hash_embed(text, self.dims))
                .collect())
        })
    }
}

#[derive(Debug, Deserialize)]
struct EmbeddingDatum {
    index: usize,
    embedding: Vec<f32>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingDatum>,
}

/// Splits inputs into request-sized slices. Empty input yields no batches.
pub fn batch_texts<'a>(texts: &'a [&'a str]) -> Vec<&'a [&'a str]> {
    texts.chunks(EMBEDDING_BATCH_SIZE).collect()
}

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleEmbedder {
    http: Client,
    base_url: String,
    api_key: String,
    model: String,
    dimensions: Option<usize>,
}

impl OpenAiCompatibleEmbedder {
    /// `dimensions` is the configured vector width; `None` or `Some(0)` leaves it to the
    /// provider and every response is still checked for a consistent, non-empty length.
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        dimensions: Option<usize>,
    ) -> Self {
        Self {
            http: http_client(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key: api_key.into(),
            model: model.into(),
            dimensions: dimensions.filter(|dims| *dims > 0),
        }
    }

    pub fn endpoint(&self) -> String {
        format!("{}/embeddings", self.base_url)
    }

    pub fn build_request_body(model: &str, input: &[&str], dimensions: Option<usize>) -> Value {
        let mut body = json!({ "model": model, "input": input });
        if let Some(dims) = dimensions.filter(|dims| *dims > 0) {
            body["dimensions"] = json!(dims);
        }
        body
    }

    /// Parses an OpenAI embeddings response, reordering by `index` and validating counts and
    /// vector widths. `dimensions` is the configured width, if any.
    pub fn parse_response(
        body: &str,
        expected_count: usize,
        dimensions: Option<usize>,
    ) -> Result<Vec<Vec<f32>>, AgentError> {
        let mut response: EmbeddingResponse = serde_json::from_str(body)
            .map_err(|e| AgentError::Parse(format!("invalid embeddings response: {e}")))?;
        if response.data.len() != expected_count {
            return Err(AgentError::Parse(format!(
                "embeddings response returned {} vectors for {} inputs",
                response.data.len(),
                expected_count
            )));
        }
        response.data.sort_by_key(|datum| datum.index);
        for (position, datum) in response.data.iter().enumerate() {
            if datum.index != position {
                return Err(AgentError::Parse(format!(
                    "embeddings response is missing index {position}: got index {} at position {position}",
                    datum.index
                )));
            }
        }

        let expected_dims = dimensions.filter(|dims| *dims > 0);
        let mut width = expected_dims;
        let mut vectors = Vec::with_capacity(response.data.len());
        for datum in response.data {
            if datum.embedding.is_empty() {
                return Err(AgentError::Parse(format!(
                    "embeddings response for index {} is an empty vector",
                    datum.index
                )));
            }
            match width {
                Some(expected) if datum.embedding.len() != expected => {
                    return Err(AgentError::Parse(format!(
                        "embedding dimension mismatch: expected {expected}, got {}",
                        datum.embedding.len()
                    )));
                }
                None => width = Some(datum.embedding.len()),
                _ => {}
            }
            vectors.push(datum.embedding);
        }
        Ok(vectors)
    }
}

impl Embedder for OpenAiCompatibleEmbedder {
    fn model_id(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        // 0 means "provider default"; the first response pins the width and every later
        // response must match it.
        self.dimensions.unwrap_or(0)
    }

    fn embed_batch<'a>(
        &'a self,
        texts: &'a [&'a str],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, AgentError>> {
        Box::pin(async move {
            let mut vectors = Vec::with_capacity(texts.len());
            let mut width = self.dimensions;
            for batch in batch_texts(texts) {
                let body = Self::build_request_body(&self.model, batch, self.dimensions);
                let resp = self
                    .http
                    .post(self.endpoint())
                    .bearer_auth(&self.api_key)
                    .json(&body)
                    .send()
                    .await?;
                let status = resp.status();
                let text = resp.text().await?;
                if !status.is_success() {
                    return Err(AgentError::ProviderHttp {
                        status: status.as_u16(),
                        body: text,
                    });
                }
                let mut parsed = Self::parse_response(&text, batch.len(), width)?;
                if width.is_none() {
                    width = parsed.first().map(Vec::len);
                }
                vectors.append(&mut parsed);
            }
            Ok(vectors)
        })
    }
}

pub struct EmbedderRegistry;

impl EmbedderRegistry {
    /// Resolves the embedder for ingestion and retrieval. Fails fast when no provider is
    /// configured and the caller did not explicitly opt into offline hashing.
    pub fn resolve(
        config: &VaultConfig,
        mock: bool,
        embedder_override: Option<&str>,
    ) -> Result<Arc<dyn Embedder>, AgentError> {
        let hash_dims = if config.embeddings.dimensions > 0 {
            config.embeddings.dimensions
        } else {
            HASH_EMBEDDING_DIMS
        };
        if mock {
            return Ok(Arc::new(HashEmbedder::default()));
        }
        if embedder_override == Some("hash") {
            return Ok(Arc::new(HashEmbedder::new(hash_dims)));
        }

        let provider_name = embedder_override
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| config.embeddings.provider.trim());
        if provider_name == "hash" {
            return Ok(Arc::new(HashEmbedder::new(hash_dims)));
        }
        if provider_name.is_empty() {
            return Err(AgentError::Config(FALLBACK_HINT.to_owned()));
        }

        let provider = config.providers.get(provider_name).ok_or_else(|| {
            AgentError::Config(format!(
                "embedding provider `{provider_name}` is not defined under [providers] in \
                 vault/config.toml. {FALLBACK_HINT}"
            ))
        })?;
        if provider.protocol != WireProtocol::OpenAiCompatible {
            return Err(AgentError::Config(format!(
                "embedding provider `{provider_name}` uses {:?}; [embeddings] requires an \
                 openai_compatible provider because vectors come from /embeddings. {FALLBACK_HINT}",
                provider.protocol
            )));
        }
        if provider.base_url.trim().is_empty() {
            return Err(AgentError::Config(format!(
                "embedding provider `{provider_name}` has an empty base_url in vault/config.toml. \
                 {FALLBACK_HINT}"
            )));
        }
        if config.embeddings.model.trim().is_empty() {
            return Err(AgentError::Config(format!(
                "no `model` configured under [embeddings] in vault/config.toml. {FALLBACK_HINT}"
            )));
        }
        let key_env = provider.api_key_env.trim();
        if key_env.is_empty() {
            return Err(AgentError::Config(format!(
                "embedding provider `{provider_name}` has an empty api_key_env in \
                 vault/config.toml. {FALLBACK_HINT}"
            )));
        }
        let api_key = api_key_from_lookup(key_env, |name| match intersect_memory::api_key(name) {
            Some(key) => Ok(key.value),
            None => std::env::var(name),
        })?;

        Ok(Arc::new(OpenAiCompatibleEmbedder::new(
            provider.base_url.clone(),
            api_key,
            config.embeddings.model.clone(),
            Some(config.embeddings.dimensions),
        )))
    }
}

const FALLBACK_HINT: &str = "Configure [embeddings] with an OpenAI-compatible provider, model, \
     and API key in vault/config.toml, or pass `--embedder hash` or `--mock` to embed offline.";

fn api_key_from_lookup(
    key_env: &str,
    lookup: impl FnOnce(&str) -> Result<String, std::env::VarError>,
) -> Result<String, AgentError> {
    match lookup(key_env) {
        Ok(key) if !key.trim().is_empty() => Ok(key),
        Ok(_) => Err(AgentError::Config(format!(
            "embedding API key environment variable `{key_env}` is set but empty. {FALLBACK_HINT}"
        ))),
        Err(_) => Err(AgentError::Config(format!(
            "embedding API key environment variable `{key_env}` is not set. {FALLBACK_HINT}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env::VarError;

    #[test]
    fn blank_api_keys_are_treated_as_unset() {
        for value in ["", "   ", "\t\n"] {
            let err = api_key_from_lookup("KEY", |_| Ok(value.to_owned())).unwrap_err();
            assert!(matches!(err, AgentError::Config(_)), "{err}");
            assert!(err.to_string().contains("`KEY`"), "{err}");
            assert!(err.to_string().contains("empty"), "{err}");
        }
        let err = api_key_from_lookup("KEY", |_| Err(VarError::NotPresent)).unwrap_err();
        assert!(err.to_string().contains("not set"), "{err}");
        assert_eq!(
            api_key_from_lookup("KEY", |_| Ok("secret".to_owned())).unwrap(),
            "secret"
        );
    }
}
