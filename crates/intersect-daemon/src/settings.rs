//! Provider and model settings: the projection served by `get_settings` and the conversion of
//! `update_settings` params into a vault-level [`SettingsUpdate`].

use intersect_memory::{
    ProviderConfig, RoleEfforts, RoleEffortsPatch, RoleModels, RoleModelsPatch, SettingsUpdate,
    VaultConfig, WireProtocol, effort_levels, provider_availability, recommended_efforts,
    recommended_models, suggested_models,
};
use intersect_protocol::{
    ProviderInfo, ProviderKind, RoleEffortsWire, RoleModelsWire, RpcError, SettingsResult,
    UpdateSettingsParams,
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

pub(crate) fn role_efforts_wire(efforts: &RoleEfforts) -> RoleEffortsWire {
    RoleEffortsWire {
        tutor: efforts.tutor.clone(),
        architect: efforts.architect.clone(),
        extractor: efforts.extractor.clone(),
        author: efforts.author.clone(),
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
        recommended_models: recommended_models(id).as_ref().map(role_models_wire),
        recommended_efforts: recommended_efforts(id).as_ref().map(role_efforts_wire),
        effort_levels: effort_levels(id)
            .iter()
            .map(|level| (*level).to_owned())
            .collect(),
    }
}

/// Builds the settings projection. `default_provider` and `models` are the live values, which
/// can differ from the file while a per-invocation `--provider` / `--model` override is active.
pub(crate) fn settings_result(
    config: &VaultConfig,
    default_provider: &str,
    models: &RoleModels,
    efforts: &RoleEfforts,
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
        efforts: role_efforts_wire(efforts),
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
        efforts: {
            let patch = params.efforts.unwrap_or_default();
            RoleEffortsPatch {
                tutor: patch.tutor,
                architect: patch.architect,
                extractor: patch.extractor,
                author: patch.author,
            }
        },
    }
}

/// Refuses an effort the provider the update leaves in charge does not accept. An empty value
/// (the provider default) is always fine. `provider_id` is the provider after the update.
pub(crate) fn validate_efforts(update: &SettingsUpdate, provider_id: &str) -> Result<(), RpcError> {
    let levels = effort_levels(provider_id);
    let patch = &update.efforts;
    for (role, value) in [
        ("tutor", &patch.tutor),
        ("architect", &patch.architect),
        ("extractor", &patch.extractor),
        ("author", &patch.author),
    ] {
        let Some(value) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        if !levels.contains(&value) {
            let message = if levels.is_empty() {
                format!(
                    "`{provider_id}` takes no effort setting, so the {role} effort `{value}` cannot be set"
                )
            } else {
                format!(
                    "`{value}` is not an effort level `{provider_id}` accepts for the {role}; use one of: {}",
                    levels.join(", ")
                )
            };
            return Err(RpcError::InvalidParams { message });
        }
    }
    Ok(())
}
