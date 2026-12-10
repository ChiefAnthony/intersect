use std::fs;

use intersect_memory::{
    HarnessKind, ProviderConfig, RoleModelsPatch, SettingsError, SettingsUpdate, VaultStore,
    WireProtocol, provider_availability, suggested_models,
};
use tempfile::TempDir;

/// What an older vault looked like: only the HTTP providers, plus unrelated sections.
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

[providers.custom]
protocol = "open_ai_compatible"
base_url = "http://localhost:9999/v1"
api_key_env = "CUSTOM_KEY"

[models]
tutor = "claude-sonnet-5-5"
architect = "claude-sonnet-5-5"
extractor = "claude-haiku-5-5"
ingestion = ""
author = "claude-sonnet-5-5"

[embeddings]
provider = "hash"
model = "bge-m3"
dimensions = 256

[sources]
pdf_extractor = "pdftotext"
"#;

fn old_vault(tmp: &TempDir) -> VaultStore {
    let vault = VaultStore::open(tmp.path().join("vault")).unwrap();
    fs::write(vault.config_path(), OLD_CONFIG).unwrap();
    vault
}

#[test]
fn preset_merge_gives_an_old_config_the_cli_harness_providers_without_rewriting_it() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);

    let config = vault.load_config().unwrap();
    for id in ["claude-code", "opencode-cli", "codex", "agy"] {
        assert!(config.providers.contains_key(id), "missing preset {id}");
    }
    let claude = &config.providers["claude-code"];
    assert_eq!(claude.protocol, WireProtocol::CliHarness);
    assert_eq!(claude.harness, Some(HarnessKind::ClaudeCode));
    assert_eq!(claude.binary.as_deref(), Some("claude"));
    // The file defines `anthropic`, so the file wins over the preset.
    assert!(config.providers["anthropic"].base_url == "https://api.anthropic.com");
    assert!(config.providers.contains_key("custom"));

    assert_eq!(fs::read_to_string(vault.config_path()).unwrap(), OLD_CONFIG);
}

#[test]
fn preset_merge_lets_the_file_win_for_ids_it_defines() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let raw = format!(
        "{OLD_CONFIG}\n[providers.claude-code]\nprotocol = \"cli_harness\"\nharness = \"claude_code\"\nbinary = \"/opt/custom/claude\"\n"
    );
    fs::write(vault.config_path(), raw).unwrap();
    let config = vault.load_config().unwrap();
    assert_eq!(
        config.providers["claude-code"].binary.as_deref(),
        Some("/opt/custom/claude")
    );
}

#[test]
fn update_settings_round_trips_and_preserves_unrelated_fields() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let before = vault.load_config().unwrap();

    let plan = vault
        .plan_settings_update(&SettingsUpdate {
            default_provider: Some("claude-code".into()),
            model: Some("sonnet".into()),
            models: RoleModelsPatch {
                extractor: Some("haiku".into()),
                ..RoleModelsPatch::default()
            },
        })
        .unwrap();
    // Planning alone writes nothing.
    assert_eq!(fs::read_to_string(vault.config_path()).unwrap(), OLD_CONFIG);
    vault.commit_settings_plan(&plan).unwrap();

    let after = vault.load_config().unwrap();
    assert_eq!(after, plan.config);
    assert_eq!(after.default_provider, "claude-code");
    assert_eq!(after.models.tutor, "sonnet");
    assert_eq!(after.models.architect, "sonnet");
    assert_eq!(after.models.ingestion, "sonnet");
    assert_eq!(after.models.author, "sonnet");
    assert_eq!(after.models.extractor, "haiku");

    // Everything else survives byte-for-byte in meaning.
    assert_eq!(after.embeddings, before.embeddings);
    assert_eq!(after.sources, before.sources);
    assert_eq!(after.study_language, before.study_language);
    assert_eq!(after.default_target_level, before.default_target_level);
    assert_eq!(after.desired_retention, before.desired_retention);
    assert_eq!(after.reveal_threshold, before.reveal_threshold);
    assert_eq!(after.providers["custom"], before.providers["custom"]);
    assert_eq!(after.providers["anthropic"], before.providers["anthropic"]);

    // The newly selected provider is written into the file so it is self-describing.
    let raw = fs::read_to_string(vault.config_path()).unwrap();
    assert!(raw.contains("[providers.claude-code]"));
    // No temp files are left behind by the atomic write.
    let leftovers: Vec<_> = fs::read_dir(vault.root())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn update_settings_keeps_unknown_top_level_keys() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let raw = format!("future_flag = \"keep-me\"\n{OLD_CONFIG}");
    fs::write(vault.config_path(), raw).unwrap();
    let plan = vault
        .plan_settings_update(&SettingsUpdate {
            model: Some("opus".into()),
            ..SettingsUpdate::default()
        })
        .unwrap();
    vault.commit_settings_plan(&plan).unwrap();
    assert!(
        fs::read_to_string(vault.config_path())
            .unwrap()
            .contains("future_flag = \"keep-me\"")
    );
}

#[test]
fn update_settings_rejects_an_unknown_provider_without_writing() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let err = vault
        .plan_settings_update(&SettingsUpdate {
            default_provider: Some("nope".into()),
            ..SettingsUpdate::default()
        })
        .unwrap_err();
    assert!(matches!(err, SettingsError::UnknownProvider(id) if id == "nope"));
    assert_eq!(fs::read_to_string(vault.config_path()).unwrap(), OLD_CONFIG);
}

#[test]
fn availability_reports_a_missing_binary_with_its_name() {
    let missing = ProviderConfig {
        protocol: WireProtocol::CliHarness,
        base_url: String::new(),
        api_key_env: String::new(),
        harness: Some(HarnessKind::ClaudeCode),
        binary: Some("intersect-no-such-binary-xyz".into()),
    };
    assert_eq!(
        provider_availability(&missing).unwrap_err(),
        "intersect-no-such-binary-xyz not found on PATH"
    );

    let tmp = TempDir::new().unwrap();
    let bin = tmp.path().join("fake-harness");
    fs::write(&bin, "#!/bin/sh\n").unwrap();
    let present = ProviderConfig {
        binary: Some(bin.to_string_lossy().into_owned()),
        ..missing
    };
    assert!(provider_availability(&present).is_ok());
}

#[test]
fn availability_reports_an_unset_api_key_env() {
    let http = ProviderConfig {
        protocol: WireProtocol::Anthropic,
        base_url: "https://example.invalid".into(),
        api_key_env: "INTERSECT_TEST_KEY_THAT_IS_NEVER_SET".into(),
        harness: None,
        binary: None,
    };
    assert_eq!(
        provider_availability(&http).unwrap_err(),
        "INTERSECT_TEST_KEY_THAT_IS_NEVER_SET is not set"
    );
}

#[test]
fn suggested_models_follow_the_contract_table() {
    assert_eq!(
        suggested_models("claude-code"),
        ["sonnet", "opus", "haiku", "fable"]
    );
    assert_eq!(
        suggested_models("opencode-cli"),
        ["opencode/deepseek-v4.1-flash-free"]
    );
    assert_eq!(
        suggested_models("anthropic"),
        ["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"]
    );
    for id in ["codex", "agy", "openai", "openrouter", "opencode", "custom"] {
        assert!(suggested_models(id).is_empty(), "{id}");
    }
}
