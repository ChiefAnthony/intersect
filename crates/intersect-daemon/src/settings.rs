//! Provider and model settings: the projection served by `get_settings` and the conversion of
//! `update_settings` params into a vault-level [`SettingsUpdate`].

use intersect_memory::{
    ProviderConfig, RoleModels, RoleModelsPatch, SettingsUpdate, VaultConfig, WireProtocol,
    provider_availability, suggested_models,
};
use intersect_protocol::{
    ProviderInfo, ProviderKind, RoleModelsWire, SettingsResult, UpdateSettingsParams,
};

pub(crate) fn role_models_wire(models: &RoleModels) -> RoleModelsWire {
    RoleModelsWire {
        tutor: models.tutor.clone(),
        architect: models.architect.clone(),
        extractor: models.extractor.clone(),
        ingestion: models.ingestion.clone(),
        author: models.author.clone(),
    }
}

fn provider_info(id: &str, config: &ProviderConfig) -> ProviderInfo {
    let availability = provider_availability(config);
    ProviderInfo {
        id: id.to_owned(),
        kind: match config.protocol {
            WireProtocol::CliHarness => ProviderKind::CliHarness,
            WireProtocol::Anthropic | WireProtocol::OpenAiCompatible => ProviderKind::Http,
        },
        available: availability.is_ok(),
        unavailable_reason: availability.err(),
        suggested_models: suggested_models(id)
            .iter()
            .map(|model| (*model).to_owned())
            .collect(),
    }
}

/// Builds the settings projection. `default_provider` and `models` are the live values, which
/// can differ from the file while a per-invocation `--provider` / `--model` override is active.
pub(crate) fn settings_result(
    config: &VaultConfig,
    default_provider: &str,
    models: &RoleModels,
) -> SettingsResult {
    let mut providers: Vec<ProviderInfo> = config
        .providers
        .iter()
        .map(|(id, provider)| provider_info(id, provider))
        .collect();
    providers.sort_by(|a, b| b.available.cmp(&a.available).then_with(|| a.id.cmp(&b.id)));
    SettingsResult {
        default_provider: default_provider.to_owned(),
        models: role_models_wire(models),
        providers,
    }
}

pub(crate) fn settings_update(params: UpdateSettingsParams) -> SettingsUpdate {
    let patch = params.models.unwrap_or_default();
    SettingsUpdate {
        default_provider: params.default_provider,
        model: params.model,
        models: RoleModelsPatch {
            tutor: patch.tutor,
            architect: patch.architect,
            extractor: patch.extractor,
            ingestion: patch.ingestion,
            author: patch.author,
        },
    }
}
