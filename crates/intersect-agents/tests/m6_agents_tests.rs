use intersect_agents::{
    AgentError, EMBEDDING_BATCH_SIZE, Embedder, EmbedderRegistry, HashEmbedder,
    OpenAiCompatibleEmbedder, batch_texts,
};
use intersect_domain::HASH_EMBEDDING_DIMS;
use intersect_memory::{EmbeddingConfig, ProviderConfig, VaultConfig, WireProtocol};

fn unset_missing_key() -> &'static str {
    "INTERSECT_M6_TEST_EMBEDDING_KEY_6F1D2B90"
}

fn openai_config(model: &str, dimensions: usize) -> VaultConfig {
    let mut config = VaultConfig::default();
    config.providers.insert(
        "acme".into(),
        ProviderConfig {
            protocol: WireProtocol::OpenAiCompatible,
            base_url: "https://example.test/v1".into(),
            api_key_env: "PATH".into(),
            harness: None,
            binary: None,
        },
    );
    config.embeddings = EmbeddingConfig {
        provider: "acme".into(),
        model: model.into(),
        dimensions,
    };
    config
}

#[test]
fn default_config_fails_fast_instead_of_falling_back() {
    let err = EmbedderRegistry::resolve(&VaultConfig::default(), false, None).unwrap_err();
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    let message = err.to_string();
    assert!(message.contains("[embeddings]"), "{message}");
    assert!(message.contains("--embedder hash"), "{message}");
    assert!(message.contains("--mock"), "{message}");
}

#[test]
fn explicit_offline_opt_ins_succeed() {
    let config = VaultConfig::default();
    for embedder in [
        EmbedderRegistry::resolve(&config, true, None).unwrap(),
        EmbedderRegistry::resolve(&config, false, Some("hash")).unwrap(),
    ] {
        assert_eq!(embedder.model_id(), "hash-v1");
        assert_eq!(embedder.dimensions(), HASH_EMBEDDING_DIMS);
    }

    let mut hash_config = VaultConfig::default();
    hash_config.embeddings.provider = "hash".into();
    hash_config.embeddings.dimensions = 32;
    let embedder = EmbedderRegistry::resolve(&hash_config, false, None).unwrap();
    assert_eq!(embedder.model_id(), "hash-v1");
    assert_eq!(embedder.dimensions(), 32);
}

#[test]
fn mock_wins_over_a_broken_provider_config() {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "missing-provider".into();
    let embedder = EmbedderRegistry::resolve(&config, true, None).unwrap();
    assert_eq!(embedder.model_id(), "hash-v1");
}

#[test]
fn missing_api_key_fails_fast() {
    let mut config = openai_config("text-embedding-3-small", 8);
    config.providers.get_mut("acme").unwrap().api_key_env = unset_missing_key().into();
    let err = EmbedderRegistry::resolve(&config, false, None).unwrap_err();
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(err.to_string().contains(unset_missing_key()), "{err}");
}

#[test]
fn missing_model_base_url_and_non_openai_protocol_fail_fast() {
    let no_model = openai_config("", 8);
    assert!(matches!(
        EmbedderRegistry::resolve(&no_model, false, None).unwrap_err(),
        AgentError::Config(_)
    ));

    let mut no_base_url = openai_config("text-embedding-3-small", 8);
    no_base_url.providers.get_mut("acme").unwrap().base_url = String::new();
    assert!(matches!(
        EmbedderRegistry::resolve(&no_base_url, false, None).unwrap_err(),
        AgentError::Config(_)
    ));

    let mut anthropic = openai_config("text-embedding-3-small", 8);
    anthropic.providers.get_mut("acme").unwrap().protocol = WireProtocol::Anthropic;
    let err = EmbedderRegistry::resolve(&anthropic, false, None).unwrap_err();
    assert!(err.to_string().contains("openai_compatible"), "{err}");

    let mut unknown = openai_config("text-embedding-3-small", 8);
    unknown.embeddings.provider = "nope".into();
    assert!(matches!(
        EmbedderRegistry::resolve(&unknown, false, None).unwrap_err(),
        AgentError::Config(_)
    ));
}

#[test]
fn configured_openai_provider_resolves_with_its_dimensions() {
    let config = openai_config("text-embedding-3-small", 1536);
    let embedder = EmbedderRegistry::resolve(&config, false, None).unwrap();
    assert_eq!(embedder.model_id(), "text-embedding-3-small");
    assert_eq!(embedder.dimensions(), 1536);

    let override_reached = EmbedderRegistry::resolve(&config, false, Some("acme")).unwrap();
    assert_eq!(override_reached.model_id(), "text-embedding-3-small");

    let unconfigured_dims = openai_config("text-embedding-3-small", 0);
    let embedder = EmbedderRegistry::resolve(&unconfigured_dims, false, None).unwrap();
    assert_eq!(
        embedder.dimensions(),
        0,
        "provider default is unknown until first response"
    );
}

#[tokio::test]
async fn hash_embedder_is_deterministic_unit_norm_and_batch_shaped() {
    let embedder = HashEmbedder::new(48);
    let texts = ["alpha beta", "alpha beta", "gamma"];
    let vectors = embedder.embed_batch(&texts).await.unwrap();
    assert_eq!(vectors.len(), texts.len());
    for vector in &vectors {
        assert_eq!(vector.len(), 48);
        let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-5, "norm was {norm}");
    }
    assert_eq!(vectors[0], vectors[1], "same text must hash identically");
    assert_ne!(vectors[0], vectors[2]);

    assert_eq!(HashEmbedder::new(0).dimensions(), HASH_EMBEDDING_DIMS);
}

#[tokio::test]
async fn empty_batch_makes_no_request_and_splits_at_64() {
    let embedder = OpenAiCompatibleEmbedder::new("http://127.0.0.1:1", "key", "model", Some(4));
    assert!(embedder.embed_batch(&[]).await.unwrap().is_empty());

    let texts: Vec<String> = (0..(EMBEDDING_BATCH_SIZE * 2 + 5))
        .map(|i| format!("text {i}"))
        .collect();
    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
    let batches = batch_texts(&refs);
    assert_eq!(batches.len(), 3);
    assert_eq!(batches[0].len(), EMBEDDING_BATCH_SIZE);
    assert_eq!(batches[1].len(), EMBEDDING_BATCH_SIZE);
    assert_eq!(batches[2].len(), 5);
}

#[test]
fn request_body_includes_dimensions_only_when_configured() {
    let body = OpenAiCompatibleEmbedder::build_request_body("m", &["a", "b"], Some(16));
    assert_eq!(body["model"], "m");
    assert_eq!(body["input"], serde_json::json!(["a", "b"]));
    assert_eq!(body["dimensions"], 16);

    let body = OpenAiCompatibleEmbedder::build_request_body("m", &["a"], None);
    assert!(body.get("dimensions").is_none());
    let body = OpenAiCompatibleEmbedder::build_request_body("m", &["a"], Some(0));
    assert!(body.get("dimensions").is_none());
}

#[test]
fn response_is_sorted_by_index_and_checked_for_shape() {
    let body = r#"{"data":[
        {"index":2,"embedding":[3.0,3.0]},
        {"index":0,"embedding":[1.0,1.0]},
        {"index":1,"embedding":[2.0,2.0]}
    ]}"#;
    let vectors = OpenAiCompatibleEmbedder::parse_response(body, 3, Some(2)).unwrap();
    assert_eq!(
        vectors,
        vec![vec![1.0, 1.0], vec![2.0, 2.0], vec![3.0, 3.0]]
    );

    let summed = OpenAiCompatibleEmbedder::parse_response(body, 3, None).unwrap();
    assert_eq!(
        summed, vectors,
        "unconfigured dimensions still pin the response width"
    );
}

#[test]
fn response_parsing_rejects_malformed_data() {
    let count_mismatch = r#"{"data":[{"index":0,"embedding":[1.0]}]}"#;
    assert!(OpenAiCompatibleEmbedder::parse_response(count_mismatch, 2, Some(1)).is_err());

    let dimension_mismatch =
        r#"{"data":[{"index":0,"embedding":[1.0]},{"index":1,"embedding":[1.0,2.0]}]}"#;
    assert!(OpenAiCompatibleEmbedder::parse_response(dimension_mismatch, 2, Some(2)).is_err());
    assert!(OpenAiCompatibleEmbedder::parse_response(dimension_mismatch, 2, None).is_err());

    let empty_vector = r#"{"data":[{"index":0,"embedding":[]}]}"#;
    assert!(OpenAiCompatibleEmbedder::parse_response(empty_vector, 1, None).is_err());

    let missing_index = r#"{"data":[{"embedding":[1.0]}]}"#;
    assert!(OpenAiCompatibleEmbedder::parse_response(missing_index, 1, Some(1)).is_err());

    let duplicate_index =
        r#"{"data":[{"index":0,"embedding":[1.0]},{"index":0,"embedding":[2.0]}]}"#;
    assert!(OpenAiCompatibleEmbedder::parse_response(duplicate_index, 2, Some(1)).is_err());

    assert!(OpenAiCompatibleEmbedder::parse_response("not json", 0, None).is_err());
}
