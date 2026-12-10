//! Provider and model settings on the Study Desk. The daemon owns every rule (which providers
//! exist, which are usable, what a model name means); this module keeps the panel's draft and
//! hands the daemon's answer back to the view.

use intersect_protocol::{
    BackfillEmbeddingsResult, ProviderInfo, RebuildVaultResult, RpcError, SettingsResult,
    UpdateSettingsParams,
};
use rune::TextEdit;

use crate::app::UiAppState;
use crate::transport::{MaintenanceAction, ResponseError};

/// The vault maintenance buttons: which action is running and what the daemon last said.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MaintenanceState {
    pub running: Option<MaintenanceAction>,
    pub message: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SettingsState {
    /// The last state the daemon reported; `None` until it answers or when it has no settings.
    pub current: Option<SettingsResult>,
    pub open: bool,
    /// The provider picked in the panel, not yet applied.
    pub provider: Option<String>,
    /// The model typed or picked in the panel, not yet applied.
    pub model: TextEdit,
    pub applying: bool,
    pub error: Option<String>,
    /// The last apply succeeded and the draft still matches what the daemon returned.
    pub applied: bool,
    pub maintenance: MaintenanceState,
}

impl SettingsState {
    /// "claude-code · sonnet": the provider and the tutor's model.
    pub fn summary(&self) -> Option<String> {
        let current = self.current.as_ref()?;
        Some(format!(
            "{} · {}",
            current.default_provider, current.models.tutor
        ))
    }

    pub fn providers(&self) -> &[ProviderInfo] {
        self.current
            .as_ref()
            .map_or(&[], |current| current.providers.as_slice())
    }

    fn provider_info(&self, id: &str) -> Option<&ProviderInfo> {
        self.providers().iter().find(|provider| provider.id == id)
    }

    /// The picked provider's suggested models.
    pub fn suggestions(&self) -> &[String] {
        self.provider
            .as_deref()
            .and_then(|id| self.provider_info(id))
            .map_or(&[], |provider| provider.suggested_models.as_slice())
    }

    /// Put the draft back on what the daemon reported.
    fn sync_draft(&mut self) {
        if let Some(current) = &self.current {
            self.provider = Some(current.default_provider.clone());
            self.model = TextEdit::new(current.models.tutor.clone());
        }
    }

    /// What Apply would send, or `None` when there is nothing to change.
    pub fn pending_update(&self) -> Option<UpdateSettingsParams> {
        let current = self.current.as_ref()?;
        let provider = self.provider.as_ref()?;
        let usable = self
            .provider_info(provider)
            .is_some_and(|provider| provider.available);
        if !usable {
            return None;
        }
        let model = self.model.text.trim();
        let provider_changed = provider != &current.default_provider;
        let model_changed = !model.is_empty() && model != current.models.tutor;
        if !provider_changed && !model_changed {
            return None;
        }
        Some(UpdateSettingsParams {
            default_provider: provider_changed.then(|| provider.clone()),
            model: (!model.is_empty()).then(|| model.to_owned()),
            models: None,
        })
    }

    pub fn can_apply(&self) -> bool {
        !self.applying && self.pending_update().is_some()
    }

    /// A model field still holding a preset (or nothing) is not the learner's own text, so a
    /// provider switch may replace it.
    fn model_is_untouched(&self) -> bool {
        let text = self.model.text.trim();
        text.is_empty()
            || self
                .providers()
                .iter()
                .any(|provider| provider.suggested_models.iter().any(|model| model == text))
    }
}

/// The daemon's reason in the learner's words.
pub(crate) fn error_text(error: &ResponseError) -> String {
    match error {
        ResponseError::Message(message) => message.clone(),
        ResponseError::Typed(
            RpcError::InvalidParams { message } | RpcError::Engine { message },
        ) => message.clone(),
        ResponseError::Typed(other) => other.to_string(),
    }
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

impl UiAppState {
    pub fn toggle_settings(&mut self) {
        if self.settings.open {
            self.close_settings();
        } else {
            self.open_settings();
        }
    }

    pub fn open_settings(&mut self) {
        if self.protocol_mismatch.is_some() {
            return;
        }
        self.settings.open = true;
        self.settings.error = None;
        self.settings.applied = false;
        self.settings.sync_draft();
        if self.settings.current.is_none() && self.transport_ready() {
            let _ = self.transport.get_settings();
        }
    }

    pub fn close_settings(&mut self) {
        self.settings.open = false;
        self.settings.error = None;
        self.settings.applied = false;
        self.settings.maintenance.message = None;
        self.settings.maintenance.error = None;
        self.settings.sync_draft();
    }

    pub fn maintenance_idle(&self) -> bool {
        self.settings.maintenance.running.is_none() && self.transport_ready()
    }

    /// Ask the daemon to rebuild its index from the vault's files.
    pub fn rebuild_index(&mut self) {
        if !self.maintenance_idle() {
            return;
        }
        let result = self.transport.rebuild_vault();
        self.begin_maintenance(MaintenanceAction::RebuildIndex, result);
    }

    /// Ask the daemon to embed every source chunk that has no vector.
    pub fn backfill_embeddings(&mut self) {
        if !self.maintenance_idle() {
            return;
        }
        let result = self.transport.backfill_embeddings();
        self.begin_maintenance(MaintenanceAction::BackfillEmbeddings, result);
    }

    fn begin_maintenance(
        &mut self,
        action: MaintenanceAction,
        result: Result<intersect_protocol::RequestId, crate::transport::TransportError>,
    ) {
        let maintenance = &mut self.settings.maintenance;
        maintenance.message = None;
        match result {
            Ok(_) => {
                maintenance.running = Some(action);
                maintenance.error = None;
            }
            Err(error) => maintenance.error = Some(error.to_string()),
        }
    }

    pub(crate) fn vault_rebuilt(&mut self, result: RebuildVaultResult) {
        let mut message = format!(
            "Index rebuilt: {}, {}, {}.",
            plural(result.topics, "topic", "topics"),
            plural(result.subskills, "skill", "skills"),
            plural(result.sources, "source", "sources"),
        );
        if result.vectors == 0 && result.sources > 0 {
            message.push_str(" Backfill embeddings to search your sources again.");
        }
        let maintenance = &mut self.settings.maintenance;
        maintenance.running = None;
        maintenance.error = None;
        maintenance.message = Some(message);
    }

    pub(crate) fn embeddings_backfilled(&mut self, result: BackfillEmbeddingsResult) {
        let message = if result.backfilled == 0 {
            format!(
                "Embeddings are up to date ({}).",
                plural(result.vectors, "chunk", "chunks")
            )
        } else {
            format!(
                "Backfilled {} ({} in total).",
                plural(result.backfilled, "chunk", "chunks"),
                result.vectors
            )
        };
        let maintenance = &mut self.settings.maintenance;
        maintenance.running = None;
        maintenance.error = None;
        maintenance.message = Some(message);
    }

    pub(crate) fn maintenance_failed(&mut self, error: &ResponseError) {
        let maintenance = &mut self.settings.maintenance;
        maintenance.running = None;
        maintenance.message = None;
        maintenance.error = Some(error_text(error));
    }

    /// Pick an available provider. A model field that still holds a preset moves to the new
    /// provider's first suggestion; typed text stays.
    pub fn pick_settings_provider(&mut self, id: &str) {
        let settings = &mut self.settings;
        if settings.applying
            || !settings
                .provider_info(id)
                .is_some_and(|provider| provider.available)
        {
            return;
        }
        let first = settings
            .provider_info(id)
            .and_then(|provider| provider.suggested_models.first().cloned());
        if settings.provider.as_deref() != Some(id)
            && let Some(first) = first
            && settings.model_is_untouched()
        {
            settings.model = TextEdit::new(first);
        }
        settings.provider = Some(id.to_owned());
        settings.error = None;
        settings.applied = false;
    }

    pub fn pick_settings_model(&mut self, model: &str) {
        if self.settings.applying {
            return;
        }
        self.settings.model = TextEdit::new(model);
        self.settings.error = None;
        self.settings.applied = false;
    }

    /// Send the draft to the daemon; the panel shows whatever comes back.
    pub fn apply_settings(&mut self) {
        let Some(params) = self.settings.pending_update() else {
            return;
        };
        if self.settings.applying || !self.transport_ready() {
            return;
        }
        match self.transport.update_settings(params) {
            Ok(_) => {
                self.settings.applying = true;
                self.settings.error = None;
                self.settings.applied = false;
            }
            Err(error) => self.settings.error = Some(error.to_string()),
        }
    }

    pub(crate) fn settings_loaded(&mut self, result: SettingsResult) {
        self.settings.current = Some(result);
        if !self.settings.open || self.settings.provider.is_none() {
            self.settings.sync_draft();
        }
    }

    pub(crate) fn settings_updated(&mut self, result: SettingsResult) {
        self.settings.current = Some(result);
        self.settings.applying = false;
        self.settings.error = None;
        self.settings.applied = true;
        self.settings.sync_draft();
    }

    pub(crate) fn settings_update_failed(&mut self, error: &ResponseError) {
        self.settings.applying = false;
        self.settings.applied = false;
        self.settings.error = Some(error_text(error));
    }
}
