//! Provider and model settings on the Study Desk. The daemon owns every rule (which providers
//! exist, which are usable, what a model name means); this module keeps the panel's draft and
//! hands the daemon's answer back to the view.

use intersect_protocol::{
    BackfillEmbeddingsResult, PartialRoleEfforts, PartialRoleModels, ProviderInfo,
    RebuildVaultResult, RoleEffortsWire, RoleModelsWire, RpcError, SettingsResult,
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

/// One job the daemon hands to a model. The tutor is the strong model; the other three are
/// helpers that can run on cheaper ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    Tutor,
    Planner,
    Writer,
    NoteTaker,
}

impl Job {
    pub const ALL: [Job; 4] = [Job::Tutor, Job::Planner, Job::Writer, Job::NoteTaker];

    pub fn index(self) -> usize {
        match self {
            Job::Tutor => 0,
            Job::Planner => 1,
            Job::Writer => 2,
            Job::NoteTaker => 3,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Job::Tutor => "Tutor",
            Job::Planner => "Course planner",
            Job::Writer => "Exercise writer",
            Job::NoteTaker => "Note-taker",
        }
    }

    pub fn blurb(self) -> &'static str {
        match self {
            Job::Tutor => "Asks the questions and judges your answers",
            Job::Planner => "Maps a topic into a course of skills",
            Job::Writer => "Writes the exercises you practise on",
            Job::NoteTaker => "Tracks what you understand after each answer",
        }
    }

    /// A stable key fragment for the job's controls.
    pub fn slug(self) -> &'static str {
        match self {
            Job::Tutor => "tutor",
            Job::Planner => "planner",
            Job::Writer => "writer",
            Job::NoteTaker => "notes",
        }
    }

    fn model_in(self, models: &RoleModelsWire) -> &str {
        match self {
            Job::Tutor => &models.tutor,
            Job::Planner => &models.architect,
            Job::Writer => &models.author,
            Job::NoteTaker => &models.extractor,
        }
    }

    fn effort_in(self, efforts: &RoleEffortsWire) -> &str {
        match self {
            Job::Tutor => &efforts.tutor,
            Job::Planner => &efforts.architect,
            Job::Writer => &efforts.author,
            Job::NoteTaker => &efforts.extractor,
        }
    }
}

/// What the panel holds for one job, not yet applied.
#[derive(Debug, Clone, Default)]
pub struct JobDraft {
    pub model: TextEdit,
    /// `""` is the provider's default.
    pub effort: String,
}

#[derive(Debug, Clone, Default)]
pub struct SettingsState {
    /// The last state the daemon reported; `None` until it answers or when it has no settings.
    pub current: Option<SettingsResult>,
    pub open: bool,
    /// The provider picked in the panel, not yet applied.
    pub provider: Option<String>,
    /// One draft per job, in [`Job::ALL`] order.
    pub jobs: [JobDraft; 4],
    pub applying: bool,
    pub error: Option<String>,
    /// The last apply succeeded and the draft still matches what the daemon returned.
    pub applied: bool,
    pub maintenance: MaintenanceState,
}

impl SettingsState {
    /// "claude-code · opus + helpers": the provider and the tutor's model, with "+ helpers"
    /// when any other job runs on something else.
    pub fn summary(&self) -> Option<String> {
        let current = self.current.as_ref()?;
        let tutor = Job::Tutor.model_in(&current.models);
        let helpers_differ = Job::ALL
            .iter()
            .any(|job| job.model_in(&current.models) != tutor);
        let tutor = if tutor.is_empty() {
            "provider default"
        } else {
            tutor
        };
        Some(format!(
            "{} · {tutor}{}",
            current.default_provider,
            if helpers_differ { " + helpers" } else { "" }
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

    fn draft_provider(&self) -> Option<&ProviderInfo> {
        self.provider
            .as_deref()
            .and_then(|id| self.provider_info(id))
    }

    /// The picked provider's suggested models.
    pub fn suggestions(&self) -> &[String] {
        self.draft_provider()
            .map_or(&[], |provider| provider.suggested_models.as_slice())
    }

    /// The effort levels the picked provider takes; empty hides the effort choice.
    pub fn effort_levels(&self) -> &[String] {
        self.draft_provider()
            .map_or(&[], |provider| provider.effort_levels.as_slice())
    }

    /// Whether the picked provider has a split worth applying.
    pub fn can_use_recommended(&self) -> bool {
        self.draft_provider().is_some_and(|provider| {
            provider.recommended_models.is_some() || provider.recommended_efforts.is_some()
        })
    }

    pub fn draft_model(&self, job: Job) -> &str {
        &self.jobs[job.index()].model.text
    }

    pub fn draft_effort(&self, job: Job) -> &str {
        &self.jobs[job.index()].effort
    }

    /// Put free text in a job's model field, as typing does.
    pub fn type_model(&mut self, job: Job, text: &str) {
        self.jobs[job.index()].model = TextEdit::new(text);
    }

    fn current_model(&self, job: Job) -> &str {
        self.current
            .as_ref()
            .map_or("", |current| job.model_in(&current.models))
    }

    fn current_effort(&self, job: Job) -> &str {
        self.current
            .as_ref()
            .map_or("", |current| job.effort_in(&current.efforts))
    }

    /// Put the draft back on what the daemon reported.
    fn sync_draft(&mut self) {
        let Some(current) = &self.current else {
            return;
        };
        self.provider = Some(current.default_provider.clone());
        for job in Job::ALL {
            self.jobs[job.index()] = JobDraft {
                model: TextEdit::new(job.model_in(&current.models)),
                effort: job.effort_in(&current.efforts).to_owned(),
            };
        }
    }

    /// What Apply would send, or `None` when there is nothing to change. Only the jobs that
    /// changed are named, always through `models` and `efforts`. A provider switch names every
    /// job, so the daemon never has to guess what the learner meant for the new provider.
    pub fn pending_update(&self) -> Option<UpdateSettingsParams> {
        let current = self.current.as_ref()?;
        let provider = self.provider.as_ref()?;
        let usable = self
            .provider_info(provider)
            .is_some_and(|provider| provider.available);
        if !usable {
            return None;
        }
        let provider_changed = provider != &current.default_provider;
        let takes_effort = !self.effort_levels().is_empty();

        let mut models = PartialRoleModels::default();
        let mut efforts = PartialRoleEfforts::default();
        let (mut models_changed, mut efforts_changed) = (false, false);
        for job in Job::ALL {
            let model = self.draft_model(job).trim();
            if provider_changed || model != self.current_model(job) {
                models_changed |= model != self.current_model(job);
                let slot = match job {
                    Job::Tutor => &mut models.tutor,
                    Job::Planner => &mut models.architect,
                    Job::Writer => &mut models.author,
                    Job::NoteTaker => &mut models.extractor,
                };
                *slot = Some(model.to_owned());
            }
            let effort = if takes_effort {
                self.draft_effort(job)
            } else {
                ""
            };
            if provider_changed || effort != self.current_effort(job) {
                efforts_changed |= effort != self.current_effort(job);
                let slot = match job {
                    Job::Tutor => &mut efforts.tutor,
                    Job::Planner => &mut efforts.architect,
                    Job::Writer => &mut efforts.author,
                    Job::NoteTaker => &mut efforts.extractor,
                };
                *slot = Some(effort.to_owned());
            }
        }
        if !provider_changed && !models_changed && !efforts_changed {
            return None;
        }
        Some(UpdateSettingsParams {
            default_provider: provider_changed.then(|| provider.clone()),
            model: None,
            models: (provider_changed || models_changed).then_some(models),
            efforts: (provider_changed || efforts_changed).then_some(efforts),
        })
    }

    pub fn can_apply(&self) -> bool {
        !self.applying && self.pending_update().is_some()
    }

    /// A model field still holding a preset, what the daemon last reported, or nothing is not
    /// the learner's own text, so a provider switch may replace it.
    fn model_is_untouched(&self, job: Job) -> bool {
        let text = self.draft_model(job).trim();
        text.is_empty()
            || text == self.current_model(job)
            || self.providers().iter().any(|provider| {
                provider.suggested_models.iter().any(|model| model == text)
                    || provider
                        .recommended_models
                        .as_ref()
                        .is_some_and(|split| job.model_in(split) == text)
            })
    }

    fn effort_is_untouched(&self, job: Job) -> bool {
        let effort = self.draft_effort(job);
        effort.is_empty() || effort == self.current_effort(job)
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
        if self.protocol_mismatch.is_some() || self.removal.confirm.is_some() {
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

    /// Pick an available provider. Each job's model and effort move to what the provider
    /// recommends (or the provider default when it recommends nothing); text the learner
    /// typed stays, and an effort the provider does not take is dropped. Picking the provider
    /// the daemon is already using brings untouched jobs back to what it reported.
    pub fn pick_settings_provider(&mut self, id: &str) {
        let settings = &mut self.settings;
        if settings.applying
            || !settings
                .provider_info(id)
                .is_some_and(|provider| provider.available)
        {
            return;
        }
        if settings.provider.as_deref() != Some(id) {
            let in_use = settings
                .current
                .as_ref()
                .is_some_and(|current| current.default_provider == id);
            let info = settings.provider_info(id).cloned();
            let split = info
                .as_ref()
                .and_then(|info| info.recommended_models.clone());
            let efforts = info
                .as_ref()
                .and_then(|info| info.recommended_efforts.clone());
            let levels = info
                .as_ref()
                .map(|info| info.effort_levels.clone())
                .unwrap_or_default();
            for job in Job::ALL {
                let model_untouched = settings.model_is_untouched(job);
                let effort_untouched = settings.effort_is_untouched(job);
                let (model, effort) = if in_use {
                    (
                        settings.current_model(job).to_owned(),
                        settings.current_effort(job).to_owned(),
                    )
                } else {
                    (
                        split
                            .as_ref()
                            .map(|split| job.model_in(split).to_owned())
                            .unwrap_or_default(),
                        efforts
                            .as_ref()
                            .map(|efforts| job.effort_in(efforts).to_owned())
                            .unwrap_or_default(),
                    )
                };
                let draft = &mut settings.jobs[job.index()];
                if model_untouched {
                    draft.model = TextEdit::new(model);
                }
                if effort_untouched {
                    draft.effort = effort;
                } else if !levels.contains(&draft.effort) {
                    draft.effort.clear();
                }
            }
        }
        settings.provider = Some(id.to_owned());
        settings.error = None;
        settings.applied = false;
    }

    /// Choose a model for one job from the provider's suggestions.
    pub fn pick_settings_model(&mut self, job: Job, model: &str) {
        if self.settings.applying {
            return;
        }
        self.settings.type_model(job, model);
        self.settings.error = None;
        self.settings.applied = false;
    }

    /// Choose an effort for one job: one of the provider's levels, or `""` for its default.
    pub fn pick_settings_effort(&mut self, job: Job, effort: &str) {
        if self.settings.applying
            || (!effort.is_empty() && !self.settings.effort_levels().iter().any(|l| l == effort))
        {
            return;
        }
        self.settings.jobs[job.index()].effort = effort.to_owned();
        self.settings.error = None;
        self.settings.applied = false;
    }

    /// Fill every job from the picked provider's recommended split.
    pub fn use_recommended_settings(&mut self) {
        let settings = &mut self.settings;
        if settings.applying {
            return;
        }
        let Some(info) = settings.draft_provider().cloned() else {
            return;
        };
        for job in Job::ALL {
            if let Some(split) = &info.recommended_models {
                settings.jobs[job.index()].model = TextEdit::new(job.model_in(split));
            }
            if let Some(efforts) = &info.recommended_efforts {
                settings.jobs[job.index()].effort = job.effort_in(efforts).to_owned();
            }
        }
        settings.error = None;
        settings.applied = false;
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
