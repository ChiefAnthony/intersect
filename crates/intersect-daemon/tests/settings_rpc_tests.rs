//! `get_settings` / `update_settings`: validation, atomic persistence, and how a change reaches
//! new and already-open sessions.

use std::fs;
use std::sync::{Arc, Mutex};

use intersect_agents::{CompletionRequest, MockLlmProvider};
use intersect_daemon::{Daemon, DaemonHandle, DaemonOptions, SessionEvent};
use intersect_domain::{Command, ConfidencePct, SessionId, UserSubmission};
use intersect_memory::VaultStore;
use intersect_protocol::{
    ApiKeyStatus, DispatchCommandEnvelope, DispatchCommandParams, ListModelsParams,
    PartialRoleEfforts, PartialRoleModels, ProviderKind, RpcError, SetApiKeyParams, SettingsResult,
    StartTrackParams, UpdateSettingsParams,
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

# Only the key test touches this one: keys are shared by every test in the process.
[providers.keyed]
protocol = "open_ai_compatible"
base_url = "http://localhost:9/v1"
api_key_env = "INTERSECT_SETTINGS_TEST_KEY_STORED"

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
            efforts: None,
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

fn efforts_of(result: &SettingsResult) -> [&str; 4] {
    [
        &result.efforts.tutor,
        &result.efforts.architect,
        &result.efforts.author,
        &result.efforts.extractor,
    ]
}

fn models_of_result(result: &SettingsResult) -> [&str; 4] {
    [
        &result.models.tutor,
        &result.models.architect,
        &result.models.author,
        &result.models.extractor,
    ]
}

fn provider_named<'a>(
    settings: &'a SettingsResult,
    id: &str,
) -> &'a intersect_protocol::ProviderInfo {
    settings.providers.iter().find(|p| p.id == id).unwrap()
}

#[tokio::test]
async fn get_settings_offers_each_provider_its_split_and_effort_levels() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let settings = daemon.handle().get_settings().unwrap();
    assert_eq!(
        efforts_of(&settings),
        ["", "", "", ""],
        "an old config has none"
    );

    let claude = provider_named(&settings, "claude-code");
    let split = claude.recommended_models.as_ref().unwrap();
    assert_eq!(
        (
            &split.tutor[..],
            &split.architect[..],
            &split.author[..],
            &split.extractor[..]
        ),
        ("opus", "opus", "sonnet", "haiku")
    );
    assert_eq!(split.ingestion, "haiku");
    let efforts = claude.recommended_efforts.as_ref().unwrap();
    assert_eq!(
        (
            &efforts.tutor[..],
            &efforts.architect[..],
            &efforts.author[..],
            &efforts.extractor[..]
        ),
        ("high", "high", "medium", "low")
    );
    assert_eq!(
        claude.effort_levels,
        ["low", "medium", "high", "xhigh", "max"]
    );

    let codex = provider_named(&settings, "codex");
    assert_eq!(codex.recommended_models, None);
    assert_eq!(
        codex.effort_levels,
        ["low", "medium", "high", "xhigh", "max", "ultra"]
    );
    let opencode = provider_named(&settings, "opencode-cli");
    assert!(opencode.recommended_models.is_some());
    assert_eq!(opencode.recommended_efforts, None);
    assert!(opencode.effort_levels.is_empty());
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn switching_provider_applies_the_recommended_split_and_writes_it() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();
    let result = update(
        &handle,
        UpdateSettingsParams {
            default_provider: Some("claude-code".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    assert_eq!(
        models_of_result(&result),
        ["opus", "opus", "sonnet", "haiku"]
    );
    assert_eq!(result.models.ingestion, "haiku");
    assert_eq!(efforts_of(&result), ["high", "high", "medium", "low"]);
    assert_eq!(handle.get_settings().unwrap(), result);

    let config = VaultStore::open_without_reconcile(tmp.path())
        .unwrap()
        .load_config()
        .unwrap();
    assert_eq!(config.models.tutor, "opus");
    assert_eq!(config.efforts.extractor, "low");
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn switching_to_a_provider_without_a_recommendation_clears_to_its_default() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();
    // The vault starts with old-* models on anthropic; none of them mean anything to opencode.
    let result = update(
        &handle,
        UpdateSettingsParams {
            default_provider: Some("codex".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    assert_eq!(models_of_result(&result), ["", "", "", ""]);
    assert_eq!(result.models.ingestion, "");
    // codex takes effort, so it gets the effort split even with no model recommendation.
    assert_eq!(efforts_of(&result), ["high", "high", "medium", "low"]);

    // Then to a provider with models but no effort levels: efforts do not carry over.
    let result = update(
        &handle,
        UpdateSettingsParams {
            default_provider: Some("opencode-cli".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    let one = "opencode/deepseek-v4.1-flash-free";
    assert_eq!(models_of_result(&result), [one; 4]);
    assert_eq!(efforts_of(&result), ["", "", "", ""]);
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn a_switch_that_names_a_model_keeps_it_and_leaves_efforts_on_the_default() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let result = update(
        &daemon.handle(),
        UpdateSettingsParams {
            default_provider: Some("claude-code".into()),
            model: Some("sonnet".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    assert_eq!(models_of_result(&result), ["sonnet"; 4]);
    assert_eq!(efforts_of(&result), ["", "", "", ""]);
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn update_settings_changes_only_the_efforts_named() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();
    let set = |efforts: PartialRoleEfforts| UpdateSettingsParams {
        efforts: Some(efforts),
        ..UpdateSettingsParams::default()
    };
    let result = update(
        &handle,
        set(PartialRoleEfforts {
            tutor: Some("max".into()),
            extractor: Some("low".into()),
            ..PartialRoleEfforts::default()
        }),
    )
    .unwrap();
    assert_eq!(efforts_of(&result), ["max", "", "", "low"]);
    assert_eq!(result.models.tutor, "old-tutor", "models are untouched");
    let result = update(
        &handle,
        set(PartialRoleEfforts {
            tutor: Some(String::new()),
            ..PartialRoleEfforts::default()
        }),
    )
    .unwrap();
    assert_eq!(efforts_of(&result), ["", "", "", "low"]);
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn an_effort_the_provider_does_not_accept_is_refused_and_writes_nothing() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let handle = daemon.handle();
    let before = fs::read_to_string(tmp.path().join("config.toml")).unwrap();
    let refuse = |params: UpdateSettingsParams| {
        let err = update(&handle, params).unwrap_err();
        assert!(matches!(err, RpcError::InvalidParams { .. }), "{err:?}");
        err.to_string()
    };
    let tutor = |level: &str| PartialRoleEfforts {
        tutor: Some(level.into()),
        ..PartialRoleEfforts::default()
    };

    // The live provider (anthropic) has a fixed list.
    let message = refuse(UpdateSettingsParams {
        efforts: Some(tutor("turbo")),
        ..UpdateSettingsParams::default()
    });
    assert!(
        message.contains("low, medium, high, xhigh, max"),
        "{message}"
    );
    // A level one provider has and another lacks is judged against the provider that results.
    refuse(UpdateSettingsParams {
        default_provider: Some("agy".into()),
        efforts: Some(tutor("max")),
        ..UpdateSettingsParams::default()
    });
    // A provider with no effort levels takes none at all.
    let message = refuse(UpdateSettingsParams {
        default_provider: Some("opencode-cli".into()),
        efforts: Some(tutor("high")),
        ..UpdateSettingsParams::default()
    });
    assert!(message.contains("takes no effort"), "{message}");

    assert_eq!(
        fs::read_to_string(tmp.path().join("config.toml")).unwrap(),
        before
    );
    let settings = handle.get_settings().unwrap();
    assert_eq!(settings.default_provider, "anthropic");
    assert_eq!(efforts_of(&settings), ["", "", "", ""]);
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn an_open_session_sends_the_new_effort_from_its_next_call_including_the_note_taker() {
    let tmp = TempDir::new().unwrap();
    let (daemon, recorded) = start(&tmp).await;
    let handle = daemon.handle();
    let connection = handle.connect();

    let accepted = connection.start_track(track("Raft Consensus")).unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;
    update(
        &handle,
        UpdateSettingsParams {
            efforts: Some(PartialRoleEfforts {
                tutor: Some("high".into()),
                extractor: Some("low".into()),
                ..PartialRoleEfforts::default()
            }),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();
    recorded.lock().unwrap().clear();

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
    // The note-taker runs on the shared belief worker, after the turn.
    for _ in 0..100 {
        if !efforts_for(&recorded, "extractor").is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let tutor = efforts_for(&recorded, "tutor");
    assert!(!tutor.is_empty(), "no tutor call");
    assert!(
        tutor.iter().all(|e| e.as_deref() == Some("high")),
        "{tutor:?}"
    );
    let extractor = efforts_for(&recorded, "extractor");
    assert!(!extractor.is_empty(), "no note-taker call");
    assert!(
        extractor.iter().all(|e| e.as_deref() == Some("low")),
        "{extractor:?}"
    );
    assert!(daemon.shutdown().await);
}

fn efforts_for(recorded: &Recorded, role: &str) -> Vec<Option<String>> {
    recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.dynamic_prompt.contains(&format!("ROLE={role}")))
        .map(|request| request.effort.clone())
        .collect()
}

#[tokio::test]
async fn an_api_key_is_saved_outside_the_vault_and_never_returned() {
    let tmp = TempDir::new().unwrap();
    let keys = TempDir::new().unwrap();
    let file = keys.path().join("credentials.toml");
    intersect_memory::use_credentials_file(file.clone());
    let (daemon, _) = start(&tmp).await;
    let set = |provider: &str, key: &str| {
        daemon.handle().set_api_key(SetApiKeyParams {
            provider: provider.into(),
            key: key.into(),
        })
    };

    let before = daemon.handle().get_settings().unwrap();
    assert_eq!(
        provider_named(&before, "keyed").api_key,
        Some(ApiKeyStatus::Missing)
    );
    assert_eq!(provider_named(&before, "claude-code").api_key, None);

    let saved = set("keyed", "  sk-test-secret\n").unwrap();
    let keyless = provider_named(&saved, "keyed");
    assert!(keyless.available);
    assert_eq!(keyless.api_key, Some(ApiKeyStatus::Stored));
    assert!(
        !serde_json::to_string(&saved)
            .unwrap()
            .contains("sk-test-secret")
    );
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains("sk-test-secret")
    );
    let config = fs::read_to_string(tmp.path().join("config.toml")).unwrap();
    assert!(!config.contains("sk-test-secret"));

    // The provider can now be chosen, which an unset key refuses.
    update(
        &daemon.handle(),
        UpdateSettingsParams {
            default_provider: Some("keyed".into()),
            ..UpdateSettingsParams::default()
        },
    )
    .unwrap();

    for (provider, key) in [
        ("keyed", "two sk-words"),
        ("claude-code", "sk-x"),
        ("nope", "sk-x"),
    ] {
        match set(provider, key).unwrap_err() {
            RpcError::InvalidParams { message } => assert!(!message.contains("sk-"), "{message}"),
            other => panic!("{other:?}"),
        }
    }

    let removed = set("keyed", "").unwrap();
    assert_eq!(
        provider_named(&removed, "keyed").api_key,
        Some(ApiKeyStatus::Missing)
    );
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn list_models_falls_back_to_presets_and_says_why() {
    let tmp = TempDir::new().unwrap();
    let (daemon, _) = start(&tmp).await;
    let list = async |provider: &str| {
        daemon
            .handle()
            .list_models(ListModelsParams {
                provider: provider.into(),
            })
            .await
    };
    let claude = list("claude-code").await.unwrap();
    assert_eq!(claude.error, None);
    assert_eq!(claude.models[0].id, "opus");
    assert_eq!(claude.models[0].label, "Opus");
    assert!(claude.models[0].effort_levels.contains(&"max".to_owned()));

    // No key, so the provider cannot be asked.
    let keyless = list("keyless").await.unwrap();
    assert!(keyless.error.is_some());
    assert!(keyless.models.is_empty());

    assert!(matches!(
        list("nope").await,
        Err(RpcError::InvalidParams { .. })
    ));
    assert!(daemon.shutdown().await);
}
