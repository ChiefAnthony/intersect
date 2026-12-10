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
        _ => &[],
    }
}

fn harness_default_binary(harness: HarnessKind) -> &'static str {
    match harness {
        HarnessKind::Opencode => "opencode",
        HarnessKind::Agy => "agy",
        HarnessKind::ClaudeCode => "claude",
        HarnessKind::Codex => "codex",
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
            match std::env::var(env) {
                Ok(value) if !value.trim().is_empty() => Ok(()),
                _ => Err(format!("{env} is not set")),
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

/// A change to the provider and model settings, validated when planned against a vault.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsUpdate {
    pub default_provider: Option<String>,
    /// Sets all five roles; applied before `models`.
    pub model: Option<String>,
    pub models: RoleModelsPatch,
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
