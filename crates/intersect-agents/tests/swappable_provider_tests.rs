use std::sync::Arc;

use intersect_agents::{
    AgentError, CompletionRequest, LlmProvider, MockLlmProvider, SwappableProvider,
    UnavailableProvider,
};

fn request(model: &str) -> CompletionRequest {
    CompletionRequest {
        model: model.into(),
        static_system_prefix: "ROLE=tutor".into(),
        dynamic_prompt: "hello".into(),
        max_tokens: 16,
        effort: None,
    }
}

#[tokio::test]
async fn a_swap_reaches_every_holder_of_the_shared_provider_on_its_next_call() {
    let first = MockLlmProvider::new();
    let first_log = first.recorder();
    let second = MockLlmProvider::new();
    let second_log = second.recorder();

    let swappable = Arc::new(SwappableProvider::new(Arc::new(first)));
    let shared_by_a_session: Arc<dyn LlmProvider> = Arc::clone(&swappable) as Arc<dyn LlmProvider>;

    let _ = shared_by_a_session.complete(&request("one")).await;
    swappable.swap(Arc::new(second));
    let _ = shared_by_a_session.complete(&request("two")).await;

    let first_models: Vec<String> = first_log
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.model.clone())
        .collect();
    let second_models: Vec<String> = second_log
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.model.clone())
        .collect();
    assert_eq!(first_models, ["one"]);
    assert_eq!(second_models, ["two"]);
}

#[tokio::test]
async fn an_unavailable_provider_fails_every_call_with_its_reason() {
    let provider = UnavailableProvider::new("ANTHROPIC_API_KEY is not set");
    let err = provider.complete(&request("m")).await.unwrap_err();
    assert!(matches!(err, AgentError::ProviderUnavailable(_)));
    assert!(err.to_string().contains("ANTHROPIC_API_KEY is not set"));
}
