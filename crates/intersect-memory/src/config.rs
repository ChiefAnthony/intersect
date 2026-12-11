use std::collections::BTreeMap;

use intersect_domain::{MasteryLevel, StudyLanguage};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireProtocol {
    Anthropic,
    OpenAiCompatible,
    CliHarness,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    Opencode,
    Agy,
    ClaudeCode,
    Codex,
    Pi,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub protocol: WireProtocol,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key_env: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<HarnessKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
}

/// Model id per role. An empty string means "use the provider's default model".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleModels {
    pub tutor: String,
    pub architect: String,
    pub extractor: String,
    pub ingestion: String,
    pub author: String,
}

/// Reasoning effort per job (`low`, `high`, ...). An empty string means "use the provider's
/// default". There is no `ingestion` entry: that role makes no model call.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleEfforts {
    #[serde(default)]
    pub tutor: String,
    #[serde(default)]
    pub architect: String,
    #[serde(default)]
    pub extractor: String,
    #[serde(default)]
    pub author: String,
}

impl RoleEfforts {
    /// Nothing set: the config file then carries no `[efforts]` table at all.
    pub fn is_unset(&self) -> bool {
        *self == Self::default()
    }

    pub fn apply(&mut self, update: &SettingsUpdate) {
        let patch = &update.efforts;
        for (slot, value) in [
            (&mut self.tutor, &patch.tutor),
            (&mut self.architect, &patch.architect),
            (&mut self.extractor, &patch.extractor),
            (&mut self.author, &patch.author),
        ] {
            if let Some(value) = value {
                *slot = value.trim().to_owned();
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingConfig {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub dimensions: usize,
}

impl EmbeddingConfig {
    fn is_unset(&self) -> bool {
        self.provider.is_empty() && self.model.is_empty() && self.dimensions == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PdfExtractorMode {
    #[default]
    Auto,
    PureRust,
    Pdftotext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SourceConfig {
    #[serde(default)]
    pub pdf_extractor: PdfExtractorMode,
}

impl SourceConfig {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VaultConfig {
    pub default_target_level: MasteryLevel,
    pub desired_retention: f64,
    pub reveal_threshold: u8,
    pub default_provider: String,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub models: RoleModels,
    #[serde(default, skip_serializing_if = "RoleEfforts::is_unset")]
    pub efforts: RoleEfforts,
    #[serde(default, skip_serializing_if = "EmbeddingConfig::is_unset")]
    pub embeddings: EmbeddingConfig,
    #[serde(default, skip_serializing_if = "SourceConfig::is_default")]
    pub sources: SourceConfig,
    /// Explicit study language for every new topic. When unset, ingest detection decides and
    /// English is the final fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub study_language: Option<StudyLanguage>,
}

impl Default for VaultConfig {
    fn default() -> Self {
        let mut providers = BTreeMap::new();
        // Local AI CLI harnesses (zero API keys required).
        providers.insert(
            "opencode-cli".into(),
            ProviderConfig {
                protocol: WireProtocol::CliHarness,
                base_url: String::new(),
                api_key_env: String::new(),
                harness: Some(HarnessKind::Opencode),
                binary: Some("opencode".into()),
            },
        );
        providers.insert(
            "agy".into(),
            ProviderConfig {
                protocol: WireProtocol::CliHarness,
                base_url: String::new(),
                api_key_env: String::new(),
                harness: Some(HarnessKind::Agy),
                binary: Some("agy".into()),
            },
        );
        providers.insert(
            "claude-code".into(),
            ProviderConfig {
                protocol: WireProtocol::CliHarness,
                base_url: String::new(),
                api_key_env: String::new(),
                harness: Some(HarnessKind::ClaudeCode),
                binary: Some("claude".into()),
            },
        );
        providers.insert(
            "codex".into(),
            ProviderConfig {
                protocol: WireProtocol::CliHarness,
                base_url: String::new(),
                api_key_env: String::new(),
                harness: Some(HarnessKind::Codex),
                binary: Some("codex".into()),
            },
        );
        providers.insert(
            "pi".into(),
            ProviderConfig {
                protocol: WireProtocol::CliHarness,
                base_url: String::new(),
                api_key_env: String::new(),
                harness: Some(HarnessKind::Pi),
                binary: Some("pi".into()),
            },
        );

        // Direct cloud HTTP providers (optional API keys).
        providers.insert(
            "anthropic".into(),
            ProviderConfig {
                protocol: WireProtocol::Anthropic,
                base_url: "https://api.anthropic.com".into(),
                api_key_env: "ANTHROPIC_API_KEY".into(),
                harness: None,
                binary: None,
            },
        );
        providers.insert(
            "openai".into(),
            ProviderConfig {
                protocol: WireProtocol::OpenAiCompatible,
                base_url: "https://api.openai.com/v1".into(),
                api_key_env: "OPENAI_API_KEY".into(),
                harness: None,
                binary: None,
            },
        );
        providers.insert(
            "opencode".into(),
            ProviderConfig {
                protocol: WireProtocol::OpenAiCompatible,
                base_url: "https://opencode.ai/zen/v1".into(),
                api_key_env: "OPENCODE_API_KEY".into(),
                harness: None,
                binary: None,
            },
        );
        providers.insert(
            "openrouter".into(),
            ProviderConfig {
                protocol: WireProtocol::OpenAiCompatible,
                base_url: "https://openrouter.ai/api/v1".into(),
                api_key_env: "OPENROUTER_API_KEY".into(),
                harness: None,
                binary: None,
            },
        );

        Self {
            default_target_level: MasteryLevel::INDEPENDENT,
            desired_retention: 0.9,
            reveal_threshold: 2,
            default_provider: "opencode-cli".into(),
            providers,
            models: RoleModels::default(),
            efforts: RoleEfforts::default(),
            embeddings: EmbeddingConfig::default(),
            sources: SourceConfig::default(),
            study_language: None,
        }
    }
}

impl VaultConfig {
    /// Adds every built-in provider preset the config does not already define. An id the file
    /// defines always wins, so an older vault (written before a preset existed) still offers it.
    pub fn merge_builtin_providers(&mut self) {
        for (id, preset) in Self::default().providers {
            self.providers.entry(id).or_insert(preset);
        }
    }
}

/// Model ids worth offering for a provider id. Static; an empty slice means "no suggestions",
/// and any model string is still accepted.
pub fn suggested_models(provider_id: &str) -> &'static [&'static str] {
    match provider_id {
        "claude-code" => &["sonnet", "opus", "haiku", "fable"],
        "opencode-cli" => &["opencode/deepseek-v4.1-flash-free"],
        "anthropic" => &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
        "agy" => &["gemini-4-neon", "gemini-4-hydrogen"],
        _ => &[],
    }
}

/// The role split worth applying for a provider: the strong model on the tutor and the course
/// planner, a mid-tier one writing exercises, the cheapest one taking notes (PRD section 10).
/// `None` when the provider has no known models; the roles then stay on the provider default.
/// Every model named here is also in [`suggested_models`]. `ingestion` drives no LLM call and
/// only follows the note-taker.
pub fn recommended_models(provider_id: &str) -> Option<RoleModels> {
    let split = |tutor_and_architect: &str, author: &str, extractor: &str| RoleModels {
        tutor: tutor_and_architect.to_owned(),
        architect: tutor_and_architect.to_owned(),
        author: author.to_owned(),
        extractor: extractor.to_owned(),
        ingestion: extractor.to_owned(),
    };
    match provider_id {
        "claude-code" => Some(split("opus", "sonnet", "haiku")),
        "anthropic" => Some(split(
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
        )),
        "agy" => Some(split(
            "gemini-4-neon",
            "gemini-4-hydrogen",
            "gemini-4-hydrogen",
        )),
        "opencode-cli" => {
            let one = suggested_models(provider_id).first()?;
            Some(split(one, one, one))
        }
        _ => None,
    }
}

/// Effort levels a provider is known to accept, weakest first. Empty means the provider takes no
/// effort setting: either it has none, or (opencode, whose variants differ per model; the HTTP
/// endpoints other than Anthropic, whose models we cannot name) accepting one cannot be
/// confirmed. These are every level some model of the provider takes; a given model may take
/// fewer, which `list_models` reports.
pub fn effort_levels(provider_id: &str) -> &'static [&'static str] {
    match provider_id {
        "claude-code" | "anthropic" => &["low", "medium", "high", "xhigh", "max"],
        "agy" => &["low", "medium", "high", "xhigh"],
        "codex" => &["low", "medium", "high", "xhigh", "max", "ultra"],
        "pi" => &["off", "minimal", "low", "medium", "high", "xhigh", "max"],
        _ => &[],
    }
}

/// Effort worth setting per job: think hard where the learner is judged, less for writing
/// exercises, least for note-taking. `None` when the provider takes no effort setting.
pub fn recommended_efforts(provider_id: &str) -> Option<RoleEfforts> {
    let levels = effort_levels(provider_id);
    let split = RoleEfforts {
        tutor: "high".into(),
        architect: "high".into(),
        author: "medium".into(),
        extractor: "low".into(),
    };
    [
        &split.tutor,
        &split.architect,
        &split.author,
        &split.extractor,
    ]
    .iter()
    .all(|level| levels.contains(&level.as_str()))
    .then_some(split)
}

fn harness_default_binary(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Opencode => "opencode",
        HarnessKind::Agy => "agy",
        HarnessKind::ClaudeCode => "claude",
        HarnessKind::Codex => "codex",
        HarnessKind::Pi => "pi",
    }
}

/// The binary a CLI harness provider runs: the configured one, else the harness default.
pub fn provider_binary(config: &ProviderConfig) -> Option<String> {
    if config.protocol != WireProtocol::CliHarness {
        return None;
    }
    config
        .binary
        .clone()
        .filter(|binary| !binary.trim().is_empty())
        .or_else(|| {
            config
                .harness
                .map(|harness| harness_default_binary(harness).to_owned())
        })
}

fn binary_resolves(binary: &str) -> bool {
    if binary.contains('/') {
        return std::path::Path::new(binary).is_file();
    }
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) {
        dirs.push(home.join(".opencode").join("bin"));
        dirs.push(home.join(".local").join("bin"));
    }
    dirs.push(std::path::PathBuf::from("/opt/homebrew/bin"));
    dirs.iter().any(|dir| dir.join(binary).is_file())
}

/// Whether a provider can run right now. `Err` carries the operator-facing reason.
pub fn provider_availability(config: &ProviderConfig) -> Result<(), String> {
    match config.protocol {
        WireProtocol::CliHarness => {
            let Some(binary) = provider_binary(config) else {
                return Err("no harness or binary configured".into());
            };
            if binary_resolves(&binary) {
                Ok(())
            } else {
                Err(format!("{binary} not found on PATH"))
            }
        }
        WireProtocol::Anthropic | WireProtocol::OpenAiCompatible => {
            let env = config.api_key_env.trim();
            if env.is_empty() {
                return Err("no api_key_env configured".into());
            }
            match crate::credentials::api_key(env) {
                Some(_) => Ok(()),
                None => Err(format!("{env} is not set")),
            }
        }
    }
}

/// Per-role model patch. `None` leaves a role unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleModelsPatch {
    pub tutor: Option<String>,
    pub architect: Option<String>,
    pub extractor: Option<String>,
    pub ingestion: Option<String>,
    pub author: Option<String>,
}

/// Per-role effort patch. `None` leaves a role unchanged; `Some("")` returns it to the
/// provider default.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RoleEffortsPatch {
    pub tutor: Option<String>,
    pub architect: Option<String>,
    pub extractor: Option<String>,
    pub author: Option<String>,
}

/// A change to the provider and model settings, validated when planned against a vault.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsUpdate {
    pub default_provider: Option<String>,
    /// Sets all five roles; applied before `models`.
    pub model: Option<String>,
    pub models: RoleModelsPatch,
    pub efforts: RoleEffortsPatch,
}

impl SettingsUpdate {
    /// Settles the models for a provider switch. Model names are provider-specific (`opus` means
    /// nothing to opencode), so when `default_provider` differs from `current_provider` every
    /// role the update does not name takes the new provider's recommendation, else clears to the
    /// provider default. An update that sets `model`, or keeps the provider, is returned as is.
    #[must_use]
    pub fn with_provider_defaults(mut self, current_provider: &str) -> Self {
        let Some(next) = self.default_provider.as_deref() else {
            return self;
        };
        if next == current_provider {
            return self;
        }
        // Efforts are provider-specific too (`xhigh` means nothing to Codex), so they never
        // carry over either: an unnamed role takes the recommendation, or the provider default
        // when the caller chose the models itself.
        let named_model = self.model.is_some();
        let recommended_efforts = recommended_efforts(next)
            .filter(|_| !named_model)
            .unwrap_or_default();
        let patch = &mut self.efforts;
        for (slot, value) in [
            (&mut patch.tutor, recommended_efforts.tutor),
            (&mut patch.architect, recommended_efforts.architect),
            (&mut patch.extractor, recommended_efforts.extractor),
            (&mut patch.author, recommended_efforts.author),
        ] {
            slot.get_or_insert(value);
        }
        if named_model {
            return self;
        }
        let fallback = recommended_models(next).unwrap_or_default();
        let patch = &mut self.models;
        for (slot, value) in [
            (&mut patch.tutor, fallback.tutor),
            (&mut patch.architect, fallback.architect),
            (&mut patch.extractor, fallback.extractor),
            (&mut patch.ingestion, fallback.ingestion),
            (&mut patch.author, fallback.author),
        ] {
            slot.get_or_insert(value);
        }
        self
    }
}

impl RoleModels {
    pub fn apply(&mut self, update: &SettingsUpdate) {
        if let Some(model) = &update.model {
            let model = model.trim().to_owned();
            self.tutor = model.clone();
            self.architect = model.clone();
            self.extractor = model.clone();
            self.ingestion = model.clone();
            self.author = model;
        }
        let patch = &update.models;
        for (slot, value) in [
            (&mut self.tutor, &patch.tutor),
            (&mut self.architect, &patch.architect),
            (&mut self.extractor, &patch.extractor),
            (&mut self.ingestion, &patch.ingestion),
            (&mut self.author, &patch.author),
        ] {
            if let Some(value) = value {
                *slot = value.trim().to_owned();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE_CONFIG: &str = r#"
default_target_level = 4
desired_retention = 0.9
reveal_threshold = 2
default_provider = "opencode-cli"

[providers]

[models]
tutor = ""
architect = ""
extractor = ""
ingestion = ""
author = ""
"#;

    #[test]
    fn config_without_embeddings_section_uses_unset_defaults() {
        let config: VaultConfig = toml::from_str(BASE_CONFIG).unwrap();
        assert_eq!(config.embeddings, EmbeddingConfig::default());
        assert!(config.embeddings.provider.is_empty());
        assert!(config.embeddings.model.is_empty());
        assert_eq!(config.embeddings.dimensions, 0);
        assert!(
            !toml::to_string_pretty(&config)
                .unwrap()
                .contains("[embeddings]")
        );
    }

    #[test]
    fn embeddings_section_round_trips() {
        let raw = format!(
            "{BASE_CONFIG}\n[embeddings]\nprovider = \"hash\"\nmodel = \"bge-m3\"\ndimensions = 256\n"
        );
        let config: VaultConfig = toml::from_str(&raw).unwrap();
        assert_eq!(config.embeddings.provider, "hash");
        assert_eq!(config.embeddings.model, "bge-m3");
        assert_eq!(config.embeddings.dimensions, 256);
        assert!(
            toml::to_string_pretty(&config)
                .unwrap()
                .contains("[embeddings]")
        );
    }

    #[test]
    fn config_without_sources_section_defaults_to_auto() {
        let config: VaultConfig = toml::from_str(BASE_CONFIG).unwrap();
        assert_eq!(config.sources.pdf_extractor, PdfExtractorMode::Auto);
        assert!(config.sources.is_default());
    }

    #[test]
    fn default_vault_config_omits_sources_section() {
        let rendered = toml::to_string_pretty(&VaultConfig::default()).unwrap();
        assert!(!rendered.contains("[sources]"));
        assert!(!rendered.contains("pdf_extractor"));
    }

    #[test]
    fn explicit_pdf_extractor_modes_round_trip() {
        for (raw, expected) in [
            ("pure_rust", PdfExtractorMode::PureRust),
            ("pdftotext", PdfExtractorMode::Pdftotext),
        ] {
            let document = format!("{BASE_CONFIG}\n[sources]\npdf_extractor = \"{raw}\"\n");
            let config: VaultConfig = toml::from_str(&document).unwrap();
            assert_eq!(config.sources.pdf_extractor, expected);
            assert!(!config.sources.is_default());

            let rendered = toml::to_string_pretty(&config).unwrap();
            assert!(rendered.contains("[sources]"));
            assert!(rendered.contains(&format!("pdf_extractor = \"{raw}\"")));
            let reparsed: VaultConfig = toml::from_str(&rendered).unwrap();
            assert_eq!(reparsed.sources.pdf_extractor, expected);
        }
    }

    #[test]
    fn explicit_study_language_round_trips_and_is_omitted_by_default() {
        assert!(
            !toml::to_string_pretty(&VaultConfig::default())
                .unwrap()
                .contains("study_language")
        );

        let config: VaultConfig = toml::from_str(
            "default_target_level = 4\ndesired_retention = 0.9\nreveal_threshold = 2\n\
             default_provider = \"opencode-cli\"\nstudy_language = \"sv\"\n\n[providers]\n\n\
             [models]\ntutor = \"\"\narchitect = \"\"\nextractor = \"\"\ningestion = \"\"\n\
             author = \"\"\n",
        )
        .unwrap();
        assert_eq!(config.study_language, Some(StudyLanguage::Swedish));

        let rendered = toml::to_string_pretty(&config).unwrap();
        assert!(rendered.contains("study_language = \"sv\""));
        let reparsed: VaultConfig = toml::from_str(&rendered).unwrap();
        assert_eq!(reparsed.study_language, Some(StudyLanguage::Swedish));
    }
}
