//! `get_settings` / `update_settings`: validation, atomic persistence, and how a change reaches
//! new and already-open sessions.

use std::fs;
use std::sync::{Arc, Mutex};

use intersect_agents::{CompletionRequest, MockLlmProvider};
use intersect_daemon::{Daemon, DaemonHandle, DaemonOptions, SessionEvent};
use intersect_domain::{Command, ConfidencePct, SessionId, UserSubmission};
use intersect_memory::VaultStore;
use intersect_protocol::{
    DispatchCommandEnvelope, DispatchCommandParams, PartialRoleModels, ProviderKind, RpcError,
    SettingsResult, StartTrackParams, UpdateSettingsParams,
};
use tempfile::TempDir;
use tokio::sync::broadcast;

/// An older vault: only HTTP providers, plus sections the settings change must not touch.
const OLD_CONFIG: &str = r#"
default_target_level = 4
desired_retention = 0.9
reveal_threshold = 2
default_provider = "anthropic"
study_language = "sv"

[providers.anthropic]
protocol = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"

[providers.keyless]
protocol = "open_ai_compatible"
base_url = "http://localhost:9/v1"
api_key_env = "INTERSECT_SETTINGS_TEST_KEY_NEVER_SET"

[models]
tutor = "old-tutor"
architect = "old-architect"
extractor = "old-extractor"
ingestion = ""
author = "old-author"

[embeddings]
provider = "hash"
model = "hash"
dimensions = 256
"#;

type Recorded = Arc<Mutex<Vec<CompletionRequest>>>;

async fn start(tmp: &TempDir) -> (Daemon, Recorded) {
    let vault = VaultStore::open(tmp.path()).unwrap();
    fs::write(vault.config_path(), OLD_CONFIG).unwrap();
    drop(vault);
    let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
    let mut options = DaemonOptions::new(
        tmp.path(),
        Arc::new(MockLlmProvider::with_recorder(Arc::clone(&recorded))),
    );
    options.socket_path = tmp.path().join("intersect.sock");
    options.start_watcher = false;
    (Daemon::start(options).await.unwrap(), recorded)
}

fn track(topic: &str) -> StartTrackParams {
    StartTrackParams {
        topic: Some(topic.into()),
        capture_id: None,
        target_level: None,
        ambiguous: false,
        source_ids: Vec::new(),
        topic_id: None,
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

async fn wait_for_idle(handle: &DaemonHandle, session_id: &SessionId) {
    let mut subscription = handle.subscribe(session_id).unwrap();
    if !subscription.status.busy {
        return;
    }
    loop {
        match subscription.receiver.recv().await {
            Ok(SessionEvent::Status(status)) if !status.busy => return,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => panic!("session stream closed: {err}"),
        }
    }
}

fn models_of(recorded: &Recorded, role: &str) -> Vec<String> {
    recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.dynamic_prompt.contains(&format!("ROLE={role}")))
        .map(|request| request.model.clone())
        .collect()
}

fn update(handle: &DaemonHandle, params: UpdateSettingsParams) -> Result<SettingsResult, RpcError> {
    handle.update_settings(params)
}

#[tokio::test]
async fn get_settings_lists_presets_for_an_old_vault_with_availability() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let settings = daemon.handle().get_settings().unwrap();

    assert_eq!(settings.default_provider, "anthropic");
    assert_eq!(settings.models.tutor, "old-tutor");
    assert_eq!(settings.models.ingestion, "");

    let ids: Vec<&str> = settings.providers.iter().map(|p| p.id.as_str()).collect();
    for id in ["claude-code", "opencode-cli", "codex", "agy", "anthropic"] {
        assert!(ids.contains(&id), "missing {id} in {ids:?}");
    }
    let claude = settings
        .providers
        .iter()
        .find(|p| p.id == "claude-code")
        .unwrap();
    assert_eq!(claude.kind, ProviderKind::CliHarness);
    assert_eq!(
        claude.suggested_models,
        ["sonnet", "opus", "haiku", "fable"]
    );
    let keyless = settings
        .providers
        .iter()
        .find(|p| p.id == "keyless")
        .unwrap();
    assert_eq!(keyless.kind, ProviderKind::Http);
    assert!(!keyless.available);
    assert_eq!(
        keyless.unavailable_reason.as_deref(),
        Some("INTERSECT_SETTINGS_TEST_KEY_NEVER_SET is not set")
    );
    // Available providers sort first, then by id.
    let first_unavailable = settings.providers.iter().position(|p| !p.available);
    if let Some(index) = first_unavailable {
        assert!(settings.providers[index..].iter().all(|p| !p.available));
    }
    for pair in settings.providers.windows(2) {
        if pair[0].available == pair[1].available {
            assert!(pair[0].id < pair[1].id);
        }
    }
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn update_settings_rejects_an_unknown_provider_as_invalid_params() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();
    let before = fs::read_to_string(tmp.path().join("config.toml")).unwrap();

    let err = update(
        &handle,
        UpdateSettingsParams {
            default_provider: Some("no-such-provider".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, RpcError::InvalidParams { .. }), "{err:?}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("config.toml")).unwrap(),
        before
    );
    assert_eq!(handle.get_settings().unwrap().default_provider, "anthropic");
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn update_settings_refuses_a_provider_that_cannot_start_and_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();
    let before = fs::read_to_string(tmp.path().join("config.toml")).unwrap();

    let err = update(
        &handle,
        UpdateSettingsParams {
            default_provider: Some("keyless".into()),
            model: Some("whatever".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, RpcError::InvalidParams { .. }), "{err:?}");
    assert_eq!(
        fs::read_to_string(tmp.path().join("config.toml")).unwrap(),
        before
    );
    let settings = handle.get_settings().unwrap();
    assert_eq!(settings.default_provider, "anthropic");
    assert_eq!(settings.models.tutor, "old-tutor");
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn update_settings_round_trips_and_preserves_unrelated_fields() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();

    let result = update(
        &handle,
        UpdateSettingsParams {
            default_provider: Some("claude-code".into()),
            model: Some("sonnet".into()),
            models: Some(PartialRoleModels {
                extractor: Some("haiku".into()),
                ..PartialRoleModels::default()
            }),
        },
    )
    .unwrap();
    assert_eq!(result.default_provider, "claude-code");
    assert_eq!(result.models.tutor, "sonnet");
    assert_eq!(result.models.architect, "sonnet");
    assert_eq!(result.models.ingestion, "sonnet");
    assert_eq!(result.models.author, "sonnet");
    assert_eq!(result.models.extractor, "haiku");
    assert_eq!(handle.get_settings().unwrap(), result);

    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let config = vault.load_config().unwrap();
    assert_eq!(config.default_provider, "claude-code");
    assert_eq!(config.models.extractor, "haiku");
    assert_eq!(config.embeddings.provider, "hash");
    assert_eq!(config.embeddings.dimensions, 256);
    assert_eq!(
        config.study_language,
        Some(intersect_domain::StudyLanguage::Swedish)
    );
    assert!(config.providers.contains_key("keyless"));
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn a_session_started_after_update_settings_uses_the_new_model() {
    let tmp = TempDir::new().unwrap();
    let (daemon, recorded) = start(&tmp).await;
    let handle = daemon.handle();
    let connection = handle.connect();

    let first = connection.start_track(track("Raft Consensus")).unwrap();
    wait_for_idle(&handle, &first.session_id).await;
    assert!(
        models_of(&recorded, "architect")
            .iter()
            .all(|model| model == "old-architect")
    );
    assert!(!models_of(&recorded, "architect").is_empty());

    update(
        &handle,
        UpdateSettingsParams {
            model: Some("swapped-model".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    recorded.lock().unwrap().clear();

    let second = connection.start_track(track("Paxos Consensus")).unwrap();
    wait_for_idle(&handle, &second.session_id).await;
    let architect = models_of(&recorded, "architect");
    assert!(
        !architect.is_empty(),
        "the new session never called the architect"
    );
    assert!(
        architect.iter().all(|model| model == "swapped-model"),
        "{architect:?}"
    );
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn an_open_session_uses_the_new_model_from_its_next_llm_call() {
    let tmp = TempDir::new().unwrap();
    let (daemon, recorded) = start(&tmp).await;
    let handle = daemon.handle();
    let connection = handle.connect();

    let accepted = connection.start_track(track("Raft Consensus")).unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;
    update(
        &handle,
        UpdateSettingsParams {
            model: Some("live-swapped".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    recorded.lock().unwrap().clear();

    // Same session, no reopen: the answer triggers further tutor and extractor calls.
    let mut subscription = handle.subscribe(&accepted.session_id).unwrap();
    let expected = subscription.status.view_seq;
    connection
        .dispatch_command(DispatchCommandParams::Envelope(DispatchCommandEnvelope {
            command: Command::SubmitAnswer {
                submission: UserSubmission::PromptAndReason {
                    reasoning_scratchpad: "quorum intersection".into(),
                    final_answer: "a majority agrees".into(),
                    confidence_pct: ConfidencePct::new(90).unwrap(),
                },
            },
            expected_seq: Some(expected),
        }))
        .await
        .unwrap();
    loop {
        match subscription.receiver.recv().await {
            Ok(SessionEvent::Status(status)) if !status.busy => break,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => panic!("session stream closed: {err}"),
        }
    }

    let requests = recorded.lock().unwrap().clone();
    assert!(!requests.is_empty(), "the open session made no LLM call");
    assert!(
        requests
            .iter()
            .all(|request| request.model == "live-swapped"),
        "{:?}",
        requests.iter().map(|r| r.model.clone()).collect::<Vec<_>>()
    );
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn update_settings_swaps_the_provider_client_without_a_restart() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();

    // A CLI harness provider builds without its binary; availability is reported separately.
    let result = update(
        &handle,
        UpdateSettingsParams {
            default_provider: Some("codex".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    assert_eq!(result.default_provider, "codex");
    assert_eq!(handle.get_settings().unwrap().default_provider, "codex");
    assert!(daemon.shutdown().await);
}
