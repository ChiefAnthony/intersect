use std::collections::BTreeMap;

use intersect_domain::MasteryLevel;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleModels {
    pub tutor: String,
    pub architect: String,
    pub extractor: String,
    pub ingestion: String,
    pub author: String,
}

impl Default for RoleModels {
    fn default() -> Self {
        Self {
            tutor: "opencode/deepseek-v4.1-flash-free".into(),
            architect: "opencode/deepseek-v4.1-flash-free".into(),
            extractor: "opencode/deepseek-v4.1-flash-free".into(),
            ingestion: "opencode/deepseek-v4.1-flash-free".into(),
            author: "opencode/deepseek-v4.1-flash-free".into(),
        }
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
        }
    }
}
