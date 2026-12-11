use std::fs;

use intersect_memory::{
    HarnessKind, ProviderConfig, RoleEfforts, RoleEffortsPatch, RoleModels, RoleModelsPatch,
    SettingsError, SettingsUpdate, VaultConfig, VaultStore, WireProtocol, effort_levels,
    provider_availability, recommended_efforts, recommended_models, suggested_models,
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
            ..SettingsUpdate::default()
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
    assert_eq!(
        suggested_models("agy"),
        ["gemini-4-neon", "gemini-4-hydrogen"]
    );
    for id in ["codex", "openai", "openrouter", "opencode", "custom"] {
        assert!(suggested_models(id).is_empty(), "{id}");
    }
}

fn roles(
    tutor: &str,
    architect: &str,
    author: &str,
    extractor: &str,
    ingestion: &str,
) -> RoleModels {
    RoleModels {
        tutor: tutor.into(),
        architect: architect.into(),
        extractor: extractor.into(),
        ingestion: ingestion.into(),
        author: author.into(),
    }
}

#[test]
fn recommended_models_put_the_strong_model_on_the_tutor_and_cheap_ones_on_helpers() {
    assert_eq!(
        recommended_models("claude-code"),
        Some(roles("opus", "opus", "sonnet", "haiku", "haiku"))
    );
    assert_eq!(
        recommended_models("anthropic"),
        Some(roles(
            "claude-opus-5-5",
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-haiku-5-5"
        ))
    );
    let one = "opencode/deepseek-v4.1-flash-free";
    assert_eq!(
        recommended_models("opencode-cli"),
        Some(roles(one, one, one, one, one))
    );
    let (neon, hydrogen) = ("gemini-4-neon", "gemini-4-hydrogen");
    assert_eq!(
        recommended_models("agy"),
        Some(roles(neon, neon, hydrogen, hydrogen, hydrogen))
    );
    for id in ["codex", "openai", "openrouter", "opencode", "custom"] {
        assert_eq!(recommended_models(id), None, "{id}");
    }
}

#[test]
fn every_recommended_model_is_also_a_suggestion() {
    for id in ["claude-code", "anthropic", "agy", "opencode-cli"] {
        let recommended = recommended_models(id).unwrap();
        for model in [
            &recommended.tutor,
            &recommended.architect,
            &recommended.author,
            &recommended.extractor,
            &recommended.ingestion,
        ] {
            assert!(
                suggested_models(id).contains(&model.as_str()),
                "{id}: {model}"
            );
        }
    }
}

fn switch(provider: &str) -> SettingsUpdate {
    SettingsUpdate {
        default_provider: Some(provider.into()),
        ..SettingsUpdate::default()
    }
}

#[test]
fn a_provider_switch_applies_the_recommended_split() {
    let update = switch("claude-code").with_provider_defaults("opencode-cli");
    let mut models = roles("old", "old", "old", "old", "old");
    models.apply(&update);
    assert_eq!(models, roles("opus", "opus", "sonnet", "haiku", "haiku"));
}

#[test]
fn a_provider_switch_without_a_recommendation_clears_to_the_provider_default() {
    let update = switch("codex").with_provider_defaults("claude-code");
    let mut models = roles("opus", "opus", "sonnet", "haiku", "haiku");
    models.apply(&update);
    assert_eq!(models, roles("", "", "", "", ""));
}

#[test]
fn a_provider_switch_fills_only_the_roles_the_caller_left_out() {
    let mut update = switch("claude-code");
    update.models.tutor = Some("fable".into());
    let update = update.with_provider_defaults("opencode-cli");
    let mut models = roles("old", "old", "old", "old", "old");
    models.apply(&update);
    assert_eq!(models, roles("fable", "opus", "sonnet", "haiku", "haiku"));
}

#[test]
fn naming_a_model_or_keeping_the_provider_leaves_the_update_alone() {
    let mut named = switch("claude-code");
    named.model = Some("sonnet".into());
    let settled = named.clone().with_provider_defaults("codex");
    assert_eq!(settled.models, named.models, "the named model stands alone");
    assert_eq!(settled.model, named.model);

    assert_eq!(
        switch("claude-code").with_provider_defaults("claude-code"),
        switch("claude-code")
    );
    let only_models = SettingsUpdate {
        models: RoleModelsPatch {
            extractor: Some("haiku".into()),
            ..RoleModelsPatch::default()
        },
        ..SettingsUpdate::default()
    };
    assert_eq!(
        only_models.clone().with_provider_defaults("codex"),
        only_models
    );
}

fn efforts(tutor: &str, architect: &str, author: &str, extractor: &str) -> RoleEfforts {
    RoleEfforts {
        tutor: tutor.into(),
        architect: architect.into(),
        author: author.into(),
        extractor: extractor.into(),
    }
}

#[test]
fn effort_levels_are_only_listed_where_the_provider_is_known_to_take_them() {
    assert_eq!(
        effort_levels("claude-code"),
        ["low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(
        effort_levels("anthropic"),
        ["low", "medium", "high", "xhigh", "max"]
    );
    assert_eq!(effort_levels("agy"), ["low", "medium", "high", "xhigh"]);
    assert_eq!(
        effort_levels("codex"),
        ["low", "medium", "high", "xhigh", "max", "ultra"]
    );
    // opencode's variants differ per model and the HTTP endpoints take models we cannot name.
    for id in ["opencode-cli", "openai", "openrouter", "opencode", "custom"] {
        assert!(effort_levels(id).is_empty(), "{id}");
    }
}

#[test]
fn recommended_efforts_follow_the_job_and_only_use_supported_levels() {
    for id in ["claude-code", "anthropic", "agy", "codex"] {
        let recommended = recommended_efforts(id).unwrap_or_else(|| panic!("{id}"));
        assert_eq!(
            recommended,
            efforts("high", "high", "medium", "low"),
            "{id}"
        );
        for level in [
            &recommended.tutor,
            &recommended.architect,
            &recommended.author,
            &recommended.extractor,
        ] {
            assert!(effort_levels(id).contains(&level.as_str()), "{id}: {level}");
        }
    }
    for id in ["opencode-cli", "openai", "custom"] {
        assert_eq!(recommended_efforts(id), None, "{id}");
    }
}

#[test]
fn an_old_config_loads_with_no_efforts_and_is_not_rewritten_with_a_table() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let config = vault.load_config().unwrap();
    assert_eq!(config.efforts, RoleEfforts::default());
    assert!(
        !toml::to_string_pretty(&config)
            .unwrap()
            .contains("[efforts]")
    );
    assert!(
        !toml::to_string_pretty(&VaultConfig::default())
            .unwrap()
            .contains("efforts")
    );
    // A models-only change keeps the file free of the new table too.
    let plan = vault
        .plan_settings_update(&SettingsUpdate {
            model: Some("m".into()),
            ..SettingsUpdate::default()
        })
        .unwrap();
    vault.commit_settings_plan(&plan).unwrap();
    let raw = fs::read_to_string(vault.config_path()).unwrap();
    assert!(!raw.contains("efforts"), "{raw}");
}

#[test]
fn efforts_round_trip_through_the_config_file_and_clear_back_out() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let set = vault
        .plan_settings_update(&SettingsUpdate {
            efforts: RoleEffortsPatch {
                tutor: Some("high".into()),
                extractor: Some(" low ".into()),
                ..RoleEffortsPatch::default()
            },
            ..SettingsUpdate::default()
        })
        .unwrap();
    vault.commit_settings_plan(&set).unwrap();
    let raw = fs::read_to_string(vault.config_path()).unwrap();
    assert!(raw.contains("[efforts]"), "{raw}");
    let config = vault.load_config().unwrap();
    assert_eq!(config.efforts, efforts("high", "", "", "low"));
    assert_eq!(config.models.tutor, "claude-sonnet-5-5", "models untouched");

    let cleared = vault
        .plan_settings_update(&SettingsUpdate {
            efforts: RoleEffortsPatch {
                tutor: Some(String::new()),
                extractor: Some(String::new()),
                ..RoleEffortsPatch::default()
            },
            ..SettingsUpdate::default()
        })
        .unwrap();
    vault.commit_settings_plan(&cleared).unwrap();
    let raw = fs::read_to_string(vault.config_path()).unwrap();
    assert!(!raw.contains("efforts"), "{raw}");
}

#[test]
fn a_provider_switch_takes_the_recommended_efforts_or_clears_them() {
    let mut efforts_now = efforts("max", "max", "max", "max");
    efforts_now.apply(&switch("claude-code").with_provider_defaults("opencode-cli"));
    assert_eq!(efforts_now, efforts("high", "high", "medium", "low"));

    // opencode-cli has no effort levels: nothing carries over.
    let mut efforts_now = efforts("high", "high", "medium", "low");
    efforts_now.apply(&switch("opencode-cli").with_provider_defaults("claude-code"));
    assert_eq!(efforts_now, RoleEfforts::default());
}

#[test]
fn a_provider_switch_keeps_the_efforts_the_caller_named_and_clears_the_rest_when_a_model_is_named()
{
    let mut update = switch("claude-code");
    update.efforts.tutor = Some("max".into());
    let mut now = efforts("low", "low", "low", "low");
    now.apply(&update.with_provider_defaults("codex"));
    assert_eq!(now, efforts("max", "high", "medium", "low"));

    let mut named = switch("claude-code");
    named.model = Some("sonnet".into());
    let mut now = efforts("low", "low", "low", "low");
    now.apply(&named.with_provider_defaults("codex"));
    assert_eq!(now, RoleEfforts::default());
}

#[test]
fn keeping_the_provider_never_touches_efforts() {
    let update = switch("codex").with_provider_defaults("codex");
    assert_eq!(update, switch("codex"));
    let mut now = efforts("high", "", "", "");
    now.apply(&update);
    assert_eq!(now, efforts("high", "", "", ""));
}
