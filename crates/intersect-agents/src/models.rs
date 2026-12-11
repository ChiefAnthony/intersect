//! Which models a provider offers, asked of the provider itself where it can answer.

use std::process::Stdio;
use std::time::Duration;

use intersect_memory::{
    HarnessKind, ProviderConfig, WireProtocol, api_key, effort_levels, provider_binary,
    suggested_models,
};
use serde_json::Value;

use crate::pi::PiRpcClient;
use crate::provider::{AgentError, AnthropicClient, CliHarnessClient};

const LIST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelOption {
    /// What goes in the model setting.
    pub id: String,
    /// What to show the learner.
    pub label: String,
    /// Effort levels this model accepts, weakest first; empty when it takes none.
    pub effort_levels: Vec<String>,
}

impl ModelOption {
    fn new(id: &str, label: &str, levels: &[&str]) -> Self {
        Self {
            id: id.to_owned(),
            label: label.to_owned(),
            effort_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
        }
    }
}

/// The models `provider_id` offers right now.
pub async fn list_models(
    provider_id: &str,
    config: &ProviderConfig,
) -> Result<Vec<ModelOption>, AgentError> {
    let levels = effort_levels(provider_id);
    match config.protocol {
        WireProtocol::CliHarness => {
            let harness = config
                .harness
                .ok_or_else(|| AgentError::MissingHarnessKind(provider_id.to_owned()))?;
            let binary = provider_binary(config).unwrap_or_default();
            match harness {
                HarnessKind::ClaudeCode => Ok(claude_code_models(levels)),
                HarnessKind::Agy => Ok(parse_agy(&output_of(&binary, &["models"]).await?)),
                HarnessKind::Codex => parse_codex(&output_of(&binary, &["debug", "models"]).await?),
                HarnessKind::Opencode => {
                    Ok(parse_opencode(&output_of(&binary, &["models"]).await?))
                }
                HarnessKind::Pi => {
                    let pi = PiRpcClient::new(binary).with_timeout(LIST_TIMEOUT);
                    Ok(pi_models(&pi.available_models().await?))
                }
            }
        }
        WireProtocol::Anthropic | WireProtocol::OpenAiCompatible => {
            let Some(key) = api_key(&config.api_key_env) else {
                return Err(AgentError::MissingApiKey(config.api_key_env.clone()));
            };
            let base = config.base_url.trim_end_matches('/');
            let http = reqwest::Client::new();
            let request = if config.protocol == WireProtocol::Anthropic {
                let messages = AnthropicClient::new(base.to_owned(), key.value.clone()).endpoint();
                let url = messages.replace("/messages", "/models?limit=1000");
                http.get(url)
                    .header("anthropic-version", "2023-06-01")
                    .header("x-api-key", key.value)
            } else {
                http.get(format!("{base}/models")).bearer_auth(key.value)
            };
            let response = request.timeout(LIST_TIMEOUT).send().await?;
            let status = response.status();
            if !status.is_success() {
                // The body could quote the key back.
                return Err(AgentError::ProviderHttp {
                    status: status.as_u16(),
                    body: "could not list its models".into(),
                });
            }
            parse_http(response.json().await?, levels)
        }
    }
}

/// What to offer when a provider cannot be asked: the presets this app knows.
pub fn preset_models(provider_id: &str) -> Vec<ModelOption> {
    suggested_models(provider_id)
        .iter()
        .map(|id| ModelOption::new(id, id, effort_levels(provider_id)))
        .collect()
}

async fn output_of(binary: &str, args: &[&str]) -> Result<String, AgentError> {
    let resolved = CliHarnessClient::resolve_binary(binary);
    let output = tokio::process::Command::new(&resolved)
        .args(args)
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(LIST_TIMEOUT, output)
        .await
        .map_err(|_| AgentError::HarnessTimeout {
            binary: resolved.clone(),
            secs: LIST_TIMEOUT.as_secs(),
        })?
        .map_err(|source| AgentError::HarnessIo {
            binary: resolved.clone(),
            source,
        })?;
    if !output.status.success() {
        return Err(AgentError::HarnessFailed {
            binary: resolved,
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn claude_code_models(levels: &[&str]) -> Vec<ModelOption> {
    [
        ("opus", "Opus"),
        ("sonnet", "Sonnet"),
        ("haiku", "Haiku"),
        ("fable", "Fable"),
    ]
    .map(|(id, label)| ModelOption::new(id, label, levels))
    .to_vec()
}

/// agy lists each model once per effort (`gemini-4-neon-low`, `gemini-4-neon-high`) but takes
/// the bare model with `--effort`, so those lines fold into one model and its levels.
fn parse_agy(output: &str) -> Vec<ModelOption> {
    const LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];
    fn split(id: &str) -> Option<(&str, &str)> {
        id.rsplit_once('-')
            .filter(|(_, level)| LEVELS.contains(level))
    }
    let rows: Vec<(&str, &str)> = output
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(id, label)| (id.trim(), label.trim()))
        .filter(|(id, _)| !id.is_empty())
        .collect();
    let mut models: Vec<ModelOption> = Vec::new();
    for (id, label) in &rows {
        let Some((base, level)) = split(id) else {
            models.push(ModelOption::new(id, label, &[]));
            continue;
        };
        if let Some(model) = models.iter_mut().find(|model| model.id == base) {
            model.effort_levels.push(level.to_owned());
        } else {
            // "Gemini 4 Neon (Low)" names the model and the level.
            let name = label.rsplit_once(" (").map_or(*label, |(name, _)| name);
            models.push(ModelOption::new(base, name, &[level]));
        }
    }
    for model in &mut models {
        model
            .effort_levels
            .sort_by_key(|level| LEVELS.iter().position(|known| known == level));
    }
    models
}

fn parse_codex(output: &str) -> Result<Vec<ModelOption>, AgentError> {
    let listing: Value = serde_json::from_str(output)?;
    let models = listing
        .get("models")
        .unwrap_or(&listing)
        .as_array()
        .ok_or_else(|| AgentError::Parse("codex listed no models".into()))?;
    Ok(models
        .iter()
        .filter(|model| {
            model["visibility"]
                .as_str()
                .is_none_or(|seen| seen == "list")
        })
        .filter_map(|model| {
            let id = model["slug"].as_str()?;
            let levels: Vec<&str> = model["supported_reasoning_levels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|level| level["effort"].as_str())
                .collect();
            let label = model["display_name"].as_str().unwrap_or(id);
            Some(ModelOption::new(id, label, &levels))
        })
        .collect())
}

fn parse_opencode(output: &str) -> Vec<ModelOption> {
    output
        .lines()
        .map(str::trim)
        .filter(|id| id.contains('/') && !id.contains(char::is_whitespace))
        .map(|id| ModelOption::new(id, id, &[]))
        .collect()
}

/// `thinkingLevelMap` refines what a reasoning model takes: a null level is unsupported, and
/// the two strongest exist only when it names them.
fn pi_models(models: &[Value]) -> Vec<ModelOption> {
    models
        .iter()
        .filter_map(|model| {
            let provider = model["provider"].as_str()?;
            let id = model["id"].as_str()?;
            let map = &model["thinkingLevelMap"];
            let supported = |level: &&str| match map.get(*level) {
                Some(mapped) => !mapped.is_null(),
                None => !matches!(*level, "xhigh" | "max"),
            };
            let levels: Vec<&str> = if model["reasoning"] == true {
                effort_levels("pi")
                    .iter()
                    .copied()
                    .filter(supported)
                    .collect()
            } else {
                Vec::new()
            };
            let name = model["name"].as_str().unwrap_or(id);
            Some(ModelOption::new(
                &format!("{provider}/{id}"),
                &format!("{name} · {provider}"),
                &levels,
            ))
        })
        .collect()
}

fn parse_http(listing: Value, levels: &[&str]) -> Result<Vec<ModelOption>, AgentError> {
    let models = listing["data"]
        .as_array()
        .ok_or_else(|| AgentError::Parse("the model list has no `data`".into()))?;
    Ok(models
        .iter()
        .filter_map(|model| {
            let id = model["id"].as_str()?;
            let label = model["display_name"]
                .as_str()
                .or_else(|| model["name"].as_str())
                .unwrap_or(id);
            Some(ModelOption::new(id, label, levels))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn agy_effort_variants_fold_into_one_model() {
        let models = parse_agy(
            "Fetching available models...\n\
             gemini-4-neon-high\tGemini 4 Neon (High)\n\
             gemini-4-neon-low\tGemini 4 Neon (Low)\n\
             gemini-pro-orchestrator\tGemini Pro Orchestrator\n",
        );
        assert_eq!(
            models,
            [
                ModelOption::new("gemini-4-neon", "Gemini 4 Neon", &["low", "high"]),
                ModelOption::new("gemini-pro-orchestrator", "Gemini Pro Orchestrator", &[]),
            ]
        );
    }

    #[test]
    fn codex_models_carry_their_own_levels_and_hidden_ones_are_left_out() {
        let listing = json!({"models": [
            {"slug": "gpt-x", "display_name": "GPT X", "visibility": "list",
             "supported_reasoning_levels": [{"effort": "low"}, {"effort": "ultra"}]},
            {"slug": "secret", "visibility": "hide"},
        ]});
        assert_eq!(
            parse_codex(&listing.to_string()).unwrap(),
            [ModelOption::new("gpt-x", "GPT X", &["low", "ultra"])]
        );
    }

    #[test]
    fn opencode_lines_are_ids() {
        assert_eq!(
            parse_opencode("a/b\n\nsome notice\nc/d[1m]\n"),
            [
                ModelOption::new("a/b", "a/b", &[]),
                ModelOption::new("c/d[1m]", "c/d[1m]", &[]),
            ]
        );
    }

    #[test]
    fn pi_models_take_the_thinking_levels_their_map_allows() {
        let models = pi_models(&[
            json!({"provider": "p", "id": "a/b", "name": "AB", "reasoning": true,
                   "thinkingLevelMap": {"off": null, "xhigh": "max"}}),
            json!({"provider": "p", "id": "plain", "reasoning": false}),
        ]);
        assert_eq!(
            models,
            [
                ModelOption::new(
                    "p/a/b",
                    "AB · p",
                    &["minimal", "low", "medium", "high", "xhigh"]
                ),
                ModelOption::new("p/plain", "plain · p", &[]),
            ]
        );
    }

    #[test]
    fn http_listings_use_the_providers_names() {
        let models = parse_http(
            json!({"data": [{"id": "m", "display_name": "M"}]}),
            &["low"],
        );
        assert_eq!(models.unwrap(), [ModelOption::new("m", "M", &["low"])]);
        assert!(parse_http(json!({}), &[]).is_err());
    }

    /// `cargo test -p intersect-agents live_ -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "runs the installed harnesses"]
    async fn live_listings() {
        let config = intersect_memory::VaultConfig::default();
        for id in ["agy", "claude-code", "codex", "opencode-cli", "pi"] {
            let models = list_models(id, &config.providers[id]).await.unwrap();
            println!("{id}: {} models, e.g. {:?}", models.len(), models.first());
            assert!(!models.is_empty(), "{id}");
            for model in models {
                for level in &model.effort_levels {
                    assert!(
                        effort_levels(id).contains(&level.as_str()),
                        "{id} {model:?}"
                    );
                }
            }
        }
    }
}
