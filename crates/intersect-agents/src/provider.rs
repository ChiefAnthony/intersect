use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use intersect_domain::{
    AssessmentVerdict, CheckKind, FinalExamItem, FinalExamPlan, MappedCurriculum,
    PrerequisiteWeight, ProposedSourceAnchor, ProposedSubskill, SemanticSurface, SourceId,
    SubskillId, TopicId, TutorTurnOutput, VerdictKind,
};
use intersect_memory::{HarnessKind, ProviderConfig, VaultConfig, WireProtocol};
use reqwest::Client;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::process::Command;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("unknown provider `{0}` in config.toml")]
    UnknownProvider(String),
    #[error("missing API key in environment variable `{0}`")]
    MissingApiKey(String),
    #[error("http request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider returned HTTP {status}: {body}")]
    ProviderHttp { status: u16, body: String },
    #[error("failed to parse provider response: {0}")]
    Parse(String),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("cli harness `{binary}` failed (status {status:?}): {stderr}")]
    HarnessFailed {
        binary: String,
        status: Option<i32>,
        stderr: String,
    },
    #[error("cli harness io error for `{binary}`: {source}")]
    HarnessIo {
        binary: String,
        #[source]
        source: std::io::Error,
    },
    #[error("cli harness `{binary}` timed out after {secs}s (is it waiting on login?)")]
    HarnessTimeout { binary: String, secs: u64 },
    #[error(
        "no model configured for endpoint `{0}`; set `[models]` in config.toml or pass --model"
    )]
    MissingModel(String),
    #[error("cli harness provider `{0}` is missing `harness` kind in config.toml")]
    MissingHarnessKind(String),
    #[error("embedding configuration error: {0}")]
    Config(String),
    #[error("the model reported an error: {0}")]
    HarnessReported(String),
    #[error("no usable LLM provider: {0}")]
    ProviderUnavailable(String),
}

/// Used when the configured model is empty ("provider default").
pub const DEFAULT_OPENCODE_MODEL: &str = "opencode/deepseek-v4.1-flash-free";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-sonnet-5-5";

/// Deadline for one generation, for both HTTP requests and CLI harness runs.
pub const GENERATION_TIMEOUT: Duration = Duration::from_secs(180);

pub(crate) fn http_client() -> Client {
    Client::builder()
        .timeout(GENERATION_TIMEOUT)
        .build()
        .expect("reqwest client with static configuration")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionRequest {
    pub model: String,
    pub static_system_prefix: String,
    pub dynamic_prompt: String,
    pub max_tokens: u32,
    /// Reasoning effort for this call, for example `high`. `None` leaves the provider's own
    /// default, and the request is then exactly what it was before effort existed.
    pub effort: Option<String>,
}

impl CompletionRequest {
    /// The effort to send: set and not blank.
    pub fn effort_level(&self) -> Option<&str> {
        self.effort
            .as_deref()
            .map(str::trim)
            .filter(|effort| !effort.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionResponse {
    pub content: String,
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait LlmProvider: Send + Sync {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>>;
}

#[derive(Debug, Clone)]
pub struct AnthropicClient {
    http: Client,
    base_url: String,
    api_key: String,
    use_bearer_auth: bool,
}

impl AnthropicClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let use_bearer_auth = base_url.contains("opencode.ai");
        Self {
            http: http_client(),
            base_url,
            api_key: api_key.into(),
            use_bearer_auth,
        }
    }

    pub fn endpoint(&self) -> String {
        if self.base_url.ends_with("/v1") {
            format!("{}/messages", self.base_url)
        } else {
            format!("{}/v1/messages", self.base_url)
        }
    }

    pub fn build_request_body(req: &CompletionRequest) -> Value {
        let model = if req.model.trim().is_empty() {
            DEFAULT_ANTHROPIC_MODEL
        } else {
            req.model.as_str()
        };
        let mut body = json!({
            "model": model,
            "max_tokens": req.max_tokens,
            "system": [
                {
                    "type": "text",
                    "text": req.static_system_prefix,
                    "cache_control": { "type": "ephemeral" }
                }
            ],
            "messages": [
                {
                    "role": "user",
                    "content": req.dynamic_prompt
                }
            ]
        });
        if let Some(effort) = req.effort_level() {
            // Messages API: `output_config.effort` (low, medium, high, xhigh, max).
            body["output_config"] = json!({ "effort": effort });
        }
        body
    }
}

impl LlmProvider for AnthropicClient {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            let body = Self::build_request_body(req);
            let mut builder = self
                .http
                .post(self.endpoint())
                .header("anthropic-version", "2023-06-01")
                .json(&body);
            if self.use_bearer_auth {
                builder = builder.bearer_auth(&self.api_key);
            } else {
                builder = builder.header("x-api-key", &self.api_key);
            }
            let resp = builder.send().await?;
            let status = resp.status();
            let text = resp.text().await?;
            if !status.is_success() {
                return Err(AgentError::ProviderHttp {
                    status: status.as_u16(),
                    body: text,
                });
            }
            let parsed: Value = serde_json::from_str(&text)?;
            let content = parsed
                .get("content")
                .and_then(|c| c.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find_map(|block| block.get("text").and_then(|t| t.as_str()))
                })
                .ok_or_else(|| {
                    AgentError::Parse("missing content[0].text in Anthropic response".into())
                })?;
            Ok(CompletionResponse {
                content: content.to_owned(),
            })
        })
    }
}

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleClient {
    http: Client,
    base_url: String,
    api_key: String,
}

impl OpenAiCompatibleClient {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Self {
        Self {
            http: http_client(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key: api_key.into(),
        }
    }

    pub fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    pub fn build_request_body(req: &CompletionRequest) -> Value {
        let mut body = json!({
            "model": req.model,
            "max_tokens": req.max_tokens,
            "response_format": { "type": "json_object" },
            "messages": [
                { "role": "system", "content": req.static_system_prefix },
                { "role": "user", "content": req.dynamic_prompt }
            ]
        });
        if let Some(effort) = req.effort_level() {
            body["reasoning_effort"] = json!(effort);
        }
        body
    }
}

impl LlmProvider for OpenAiCompatibleClient {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            if req.model.trim().is_empty() {
                return Err(AgentError::MissingModel(self.base_url.clone()));
            }
            let body = Self::build_request_body(req);
            let resp = self
                .http
                .post(self.endpoint())
                .bearer_auth(&self.api_key)
                .json(&body)
                .send()
                .await?;
            let status = resp.status();
            let text = resp.text().await?;
            if !status.is_success() {
                return Err(AgentError::ProviderHttp {
                    status: status.as_u16(),
                    body: text,
                });
            }
            let parsed: Value = serde_json::from_str(&text)?;
            let content = parsed
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    AgentError::Parse(
                        "missing choices[0].message.content in OpenAI-compatible response".into(),
                    )
                })?;
            Ok(CompletionResponse {
                content: content.to_owned(),
            })
        })
    }
}

#[derive(Debug, Clone)]
pub struct CliHarnessClient {
    harness: HarnessKind,
    binary: String,
    timeout: Duration,
}

impl CliHarnessClient {
    pub fn new(harness: HarnessKind, binary: impl Into<String>) -> Self {
        Self {
            harness,
            binary: binary.into(),
            timeout: GENERATION_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn resolve_binary(binary: &str) -> String {
        if binary.contains('/') {
            return binary.to_owned();
        }
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            for dir in [
                home.join(".opencode").join("bin"),
                home.join(".local").join("bin"),
                PathBuf::from("/opt/homebrew/bin"),
            ] {
                let candidate = dir.join(binary);
                if candidate.is_file() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
        binary.to_owned()
    }

    pub fn build_command_args(harness: HarnessKind, req: &CompletionRequest) -> Vec<String> {
        let combined = format!(
            "{}\n\n---\n\n{}",
            req.static_system_prefix, req.dynamic_prompt
        );
        match harness {
            HarnessKind::Opencode => {
                let mut args = vec![
                    "run".into(),
                    "--archived".into(),
                    "--format".into(),
                    "json".into(),
                ];
                let model = if req.model.trim().is_empty() {
                    DEFAULT_OPENCODE_MODEL
                } else {
                    req.model.as_str()
                };
                args.push("-m".into());
                args.push(model.to_owned());
                args.push(combined);
                args
            }
            HarnessKind::Agy => {
                let mut args = vec![
                    "--output-format".into(),
                    "json".into(),
                    "--disable-slash-commands".into(),
                ];
                if !req.model.trim().is_empty() {
                    args.push("--model".into());
                    args.push(req.model.clone());
                }
                if let Some(effort) = req.effort_level() {
                    args.push("--effort".into());
                    args.push(effort.to_owned());
                }
                // agy's `-p` takes the next argument as its prompt, so the prompt rides on the flag.
                args.push(format!("-p={combined}"));
                args
            }
            HarnessKind::ClaudeCode => {
                let mut args = vec![
                    "-p".into(),
                    "--output-format".into(),
                    "json".into(),
                    "--tools".into(),
                    "".into(),
                    "--no-session-persistence".into(),
                    "--setting-sources".into(),
                    "".into(),
                    "--strict-mcp-config".into(),
                    "--disable-slash-commands".into(),
                    "--system-prompt".into(),
                    req.static_system_prefix.clone(),
                ];
                if !req.model.trim().is_empty() {
                    args.push("--model".into());
                    args.push(req.model.clone());
                }
                if let Some(effort) = req.effort_level() {
                    args.push("--effort".into());
                    args.push(effort.to_owned());
                }
                args.push(req.dynamic_prompt.clone());
                args
            }
            HarnessKind::Codex => {
                let mut args = vec![
                    "exec".into(),
                    "--ephemeral".into(),
                    "--skip-git-repo-check".into(),
                    "--sandbox".into(),
                    "read-only".into(),
                    "--json".into(),
                ];
                if !req.model.trim().is_empty() {
                    args.push("-m".into());
                    args.push(req.model.clone());
                }
                if let Some(effort) = req.effort_level() {
                    args.push("-c".into());
                    args.push(format!("model_reasoning_effort=\"{effort}\""));
                }
                args.push(combined);
                args
            }
            // Pi runs as a persistent RPC process (`PiRpcClient`) and reads its prompts there.
            HarnessKind::Pi => crate::pi::rpc_args(),
        }
    }

    /// Why a harness run failed: its stderr, else what it printed on stdout (claude reports API
    /// errors, such as a model that rejects an effort level, as JSON there).
    pub fn failure_detail(stderr: &str, stdout: &str) -> String {
        let stderr = stderr.trim();
        if !stderr.is_empty() {
            return stderr.to_owned();
        }
        let stdout = stdout.trim();
        serde_json::from_str::<Value>(stdout)
            .ok()
            .and_then(|val| {
                ["/result", "/error", "/message"]
                    .iter()
                    .find_map(|ptr| val.pointer(ptr).and_then(Value::as_str).map(str::to_owned))
            })
            .unwrap_or_else(|| stdout.to_owned())
    }

    pub fn parse_harness_output(harness: HarnessKind, stdout: &str) -> Result<String, AgentError> {
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            return Err(AgentError::Parse(
                "cli harness returned empty stdout".into(),
            ));
        }

        match harness {
            HarnessKind::Opencode => {
                let mut chunks = Vec::new();
                for line in trimmed.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if let Ok(val) = serde_json::from_str::<Value>(line)
                        && val.get("type").and_then(|v| v.as_str()) == Some("text")
                        && let Some(txt) = val.pointer("/part/text").and_then(|v| v.as_str())
                    {
                        chunks.push(txt.to_owned());
                    }
                }
                if !chunks.is_empty() {
                    return Ok(chunks.join(""));
                }
                Ok(trimmed.to_owned())
            }
            HarnessKind::Agy | HarnessKind::ClaudeCode => {
                if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                    if val.get("is_error").and_then(Value::as_bool) == Some(true) {
                        let reason = Self::failure_detail("", trimmed);
                        return Err(AgentError::HarnessReported(reason));
                    }
                    for ptr in ["/result", "/text", "/content", "/response"] {
                        if let Some(s) = val.pointer(ptr).and_then(|v| v.as_str()) {
                            return Ok(s.to_owned());
                        }
                    }
                }
                Ok(trimmed.to_owned())
            }
            HarnessKind::Codex => {
                let mut last_text: Option<String> = None;
                for line in trimmed.lines() {
                    if let Ok(val) = serde_json::from_str::<Value>(line.trim()) {
                        for ptr in [
                            "/item/text",
                            "/item/content/0/text",
                            "/msg/text",
                            "/message/content",
                        ] {
                            if let Some(s) = val.pointer(ptr).and_then(|v| v.as_str()) {
                                last_text = Some(s.to_owned());
                            }
                        }
                    }
                }
                Ok(last_text.unwrap_or_else(|| trimmed.to_owned()))
            }
            HarnessKind::Pi => Ok(trimmed.to_owned()),
        }
    }
}

impl LlmProvider for CliHarnessClient {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            let bin = Self::resolve_binary(&self.binary);
            let args = Self::build_command_args(self.harness, req);
            let bin_for_err = bin.clone();
            let mut command = Command::new(&bin);
            command.args(&args).stdin(Stdio::null()).kill_on_drop(true);
            let output = tokio::time::timeout(self.timeout, command.output())
                .await
                .map_err(|_| AgentError::HarnessTimeout {
                    binary: bin_for_err.clone(),
                    secs: self.timeout.as_secs(),
                })?
                .map_err(|source| AgentError::HarnessIo {
                    binary: bin_for_err.clone(),
                    source,
                })?;

            if !output.status.success() {
                return Err(AgentError::HarnessFailed {
                    binary: bin_for_err,
                    status: output.status.code(),
                    stderr: Self::failure_detail(
                        &String::from_utf8_lossy(&output.stderr),
                        &String::from_utf8_lossy(&output.stdout),
                    ),
                });
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            let content = Self::parse_harness_output(self.harness, &stdout)?;
            Ok(CompletionResponse { content })
        })
    }
}

/// A provider whose backing client can be replaced at runtime. Every clone of the `Arc`
/// delegates to the current client, so a swap reaches every open session on its next call.
/// A call already in flight finishes on the client it started with.
pub struct SwappableProvider {
    current: std::sync::RwLock<Arc<dyn LlmProvider>>,
}

impl SwappableProvider {
    pub fn new(inner: Arc<dyn LlmProvider>) -> Self {
        Self {
            current: std::sync::RwLock::new(inner),
        }
    }

    pub fn swap(&self, next: Arc<dyn LlmProvider>) {
        match self.current.write() {
            Ok(mut slot) => *slot = next,
            Err(poisoned) => *poisoned.into_inner() = next,
        }
    }

    fn snapshot(&self) -> Arc<dyn LlmProvider> {
        match self.current.read() {
            Ok(slot) => Arc::clone(&slot),
            Err(poisoned) => Arc::clone(&poisoned.into_inner()),
        }
    }
}

impl LlmProvider for SwappableProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        let current = self.snapshot();
        Box::pin(async move { current.complete(req).await })
    }
}

/// Stands in when the configured provider cannot be built (for example a missing API key), so
/// settings commands can still run and repair the configuration. Every completion fails.
pub struct UnavailableProvider {
    reason: String,
}

impl UnavailableProvider {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl LlmProvider for UnavailableProvider {
    fn complete<'a>(
        &'a self,
        _req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move { Err(AgentError::ProviderUnavailable(self.reason.clone())) })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProvider {
    pub name: String,
    pub config: ProviderConfig,
}

fn provider_api_key(config: &ProviderConfig) -> Result<String, AgentError> {
    intersect_memory::api_key(&config.api_key_env)
        .map(|key| key.value)
        .ok_or_else(|| AgentError::MissingApiKey(config.api_key_env.clone()))
}

pub struct ProviderRegistry;

impl ProviderRegistry {
    pub fn resolve_config(
        config: &VaultConfig,
        provider_override: Option<&str>,
    ) -> Result<ResolvedProvider, AgentError> {
        let name = provider_override.unwrap_or(&config.default_provider);
        let cfg = config
            .providers
            .get(name)
            .cloned()
            .ok_or_else(|| AgentError::UnknownProvider(name.to_owned()))?;
        Ok(ResolvedProvider {
            name: name.to_owned(),
            config: cfg,
        })
    }

    /// Like [`Self::build_client`], but shareable across tokio tasks.
    pub fn build_shared_client(
        config: &VaultConfig,
        provider_override: Option<&str>,
    ) -> Result<Arc<dyn LlmProvider>, AgentError> {
        Self::build_client(config, provider_override).map(Arc::from)
    }

    pub fn build_client(
        config: &VaultConfig,
        provider_override: Option<&str>,
    ) -> Result<Box<dyn LlmProvider>, AgentError> {
        let resolved = Self::resolve_config(config, provider_override)?;
        match resolved.config.protocol {
            WireProtocol::CliHarness => {
                let harness = resolved
                    .config
                    .harness
                    .ok_or_else(|| AgentError::MissingHarnessKind(resolved.name.clone()))?;
                let default_bin = match harness {
                    HarnessKind::Opencode => "opencode",
                    HarnessKind::Agy => "agy",
                    HarnessKind::ClaudeCode => "claude",
                    HarnessKind::Codex => "codex",
                    HarnessKind::Pi => "pi",
                };
                let binary = resolved
                    .config
                    .binary
                    .unwrap_or_else(|| default_bin.to_owned());
                if harness == HarnessKind::Pi {
                    return Ok(Box::new(crate::pi::PiRpcClient::new(binary)));
                }
                Ok(Box::new(CliHarnessClient::new(harness, binary)))
            }
            WireProtocol::Anthropic => {
                let api_key = provider_api_key(&resolved.config)?;
                Ok(Box::new(AnthropicClient::new(
                    resolved.config.base_url,
                    api_key,
                )))
            }
            WireProtocol::OpenAiCompatible => {
                let api_key = provider_api_key(&resolved.config)?;
                Ok(Box::new(OpenAiCompatibleClient::new(
                    resolved.config.base_url,
                    api_key,
                )))
            }
        }
    }
}

#[derive(Default)]
pub struct MockLlmProvider {
    scripted: Mutex<VecDeque<String>>,
    turn_counter: Mutex<u32>,
    recorded: Arc<Mutex<Vec<CompletionRequest>>>,
}

impl MockLlmProvider {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_recorder(recorded: Arc<Mutex<Vec<CompletionRequest>>>) -> Self {
        Self {
            scripted: Mutex::new(VecDeque::new()),
            turn_counter: Mutex::new(0),
            recorded,
        }
    }

    pub fn recorder(&self) -> Arc<Mutex<Vec<CompletionRequest>>> {
        Arc::clone(&self.recorded)
    }

    pub fn push_response(&self, content: impl Into<String>) {
        self.scripted.lock().unwrap().push_back(content.into());
    }

    fn extract_marker<'a>(prompt: &'a str, key: &str) -> Option<&'a str> {
        for line in prompt.lines() {
            if let Some(rest) = line.strip_prefix(key) {
                return Some(rest.trim());
            }
        }
        None
    }

    fn has_role(prompt: &str, role: &str) -> bool {
        prompt
            .lines()
            .next()
            .is_some_and(|l| l.trim() == format!("ROLE={role}"))
    }

    /// Returns `(source_id, chunk_index, formatted body)` for the first candidate in an
    /// `ROLE=excerpt_author` prompt.
    fn first_candidate(prompt: &str) -> Option<(SourceId, u32, String)> {
        let mut lines = prompt.lines();
        let mut in_block = false;
        while let Some(line) = lines.next() {
            if line.trim() == "CANDIDATE_CHUNKS:" {
                in_block = true;
                continue;
            }
            if !in_block {
                continue;
            }
            if line.trim() == "END_CANDIDATE_CHUNKS" {
                return None;
            }
            let Some(rest) = line.strip_prefix("[chunk_index=") else {
                continue;
            };
            let (index, tail) = rest.split_once(']')?;
            let Ok(index) = index.parse::<u32>() else {
                continue;
            };
            let tail = tail.trim_start();
            let Some(tail) = tail.strip_prefix("source_id=") else {
                continue;
            };
            let (source_id, tail) = tail.split_once(char::is_whitespace)?;
            let source_id = SourceId::new(source_id).ok()?;
            if !tail.trim_start().starts_with("citation=") {
                continue;
            }
            let mut body = Vec::new();
            for next in lines.by_ref() {
                if next.starts_with("[chunk_index=") || next.trim() == "END_CANDIDATE_CHUNKS" {
                    break;
                }
                body.push(next);
            }
            return Some((source_id, index, body.join("\n")));
        }
        None
    }

    /// Picks a verbatim phrase from the candidate body for the mock anchor.
    fn mock_anchor(body: &str) -> Option<String> {
        let mut fallback = None;
        for line in body.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with("```") {
                continue;
            }
            let words: Vec<&str> = trimmed.split_whitespace().collect();
            if words.len() >= 4 {
                return Some(words[..words.len().min(8)].join(" "));
            }
            fallback.get_or_insert_with(|| words.join(" "));
        }
        fallback
    }

    /// The first `[chunk_index=N] citation=...` line in the architect prompt.
    fn first_source_citation(prompt: &str) -> Option<&str> {
        prompt
            .lines()
            .find_map(|line| line.strip_prefix("[chunk_index="))
            .and_then(|rest| rest.split_once("citation="))
            .map(|(_, citation)| citation.trim())
    }

    /// The `(source_id, chunk_index)` pairs listed in an architect `SOURCE_EXCERPTS:` block.
    fn source_candidates(prompt: &str) -> Vec<ProposedSourceAnchor> {
        let mut candidates = Vec::new();
        let mut in_block = false;
        for line in prompt.lines() {
            let trimmed = line.trim();
            if trimmed == "SOURCE_EXCERPTS:" {
                in_block = true;
                continue;
            }
            if !in_block {
                continue;
            }
            if trimmed.starts_with("CLOSED_SOURCE_RULE:") || trimmed.starts_with("Ground the 4-10")
            {
                break;
            }
            let Some(rest) = trimmed.strip_prefix("[chunk_index=") else {
                continue;
            };
            let Some((index, tail)) = rest.split_once(']') else {
                continue;
            };
            let Ok(chunk_index) = index.parse::<u32>() else {
                continue;
            };
            let Some(tail) = tail.trim_start().strip_prefix("source_id=") else {
                continue;
            };
            let Some((source_id, _)) = tail.split_once(char::is_whitespace) else {
                continue;
            };
            let Ok(source_id) = SourceId::new(source_id) else {
                continue;
            };
            candidates.push(ProposedSourceAnchor {
                source_id,
                chunk_index,
            });
        }
        candidates
    }

    fn anchor_for(
        candidates: &[ProposedSourceAnchor],
        position: usize,
    ) -> Vec<ProposedSourceAnchor> {
        if candidates.is_empty() {
            return Vec::new();
        }
        vec![candidates[position % candidates.len()].clone()]
    }

    /// Deterministic responses for the extractor and author roles (first-line `ROLE=` marker).
    fn role_response(req: &CompletionRequest) -> Option<String> {
        let prompt = &req.dynamic_prompt;
        if Self::has_role(prompt, "extractor") {
            let sub = Self::extract_marker(prompt, "SUBSKILL=").unwrap_or("unknown-subskill");
            let has_misconception = prompt
                .lines()
                .any(|l| l.starts_with("VERDICT_MISCONCEPTION="));
            let belief = if has_misconception {
                json!({
                    "proposition": format!("The learner holds a misconception about {sub}"),
                    "reasoning_pattern": "Applied a plausible but incorrect rule",
                    "status": "active_misconception"
                })
            } else {
                json!({
                    "proposition": format!("The learner correctly understands {sub}"),
                    "reasoning_pattern": "Reasoned from first principles to the right answer",
                    "status": "verified_mental_model"
                })
            };
            return Some(json!({ "beliefs": [belief], "resolves": [] }).to_string());
        }
        if Self::has_role(prompt, "author") {
            return Some(mock_flaw_artifact_json());
        }
        if Self::has_role(prompt, "excerpt_author") {
            return Some(mock_excerpt_interrogation_json(prompt));
        }
        if Self::has_role(prompt, "sandbox_author") {
            let sub = Self::extract_marker(prompt, "SUBSKILL=").unwrap_or("core");
            return Some(mock_sandbox_artifact_for(sub));
        }
        None
    }

    fn default_response(&self, req: &CompletionRequest) -> String {
        if let Some(resp) = Self::role_response(req) {
            return resp;
        }
        let mut count = self.turn_counter.lock().unwrap();
        *count += 1;
        let turn_idx = *count;

        if req.dynamic_prompt.contains("ROLE=architect") {
            let topic_slug =
                Self::extract_marker(&req.dynamic_prompt, "TOPIC_ID=").unwrap_or("study-topic");
            let topic_title =
                Self::extract_marker(&req.dynamic_prompt, "TOPIC_TITLE=").unwrap_or("Study Topic");
            let source_citation = Self::first_source_citation(&req.dynamic_prompt);
            let candidates = Self::source_candidates(&req.dynamic_prompt);
            let grounding = source_citation
                .map(|citation| format!(" Grounded in {citation}."))
                .unwrap_or_default();
            let overview = match source_citation {
                Some(citation) => {
                    format!("# {topic_title}\n\nStructured mastery DAG grounded in {citation}.\n")
                }
                None => format!("# {topic_title}\n\nStructured mastery DAG.\n"),
            };
            let w = PrerequisiteWeight::new(0.7).unwrap();
            let s1 = SubskillId::new(format!("{topic_slug}-foundations")).unwrap();
            let s2 = SubskillId::new(format!("{topic_slug}-mechanics")).unwrap();
            let s3 = SubskillId::new(format!("{topic_slug}-edge-cases")).unwrap();
            let s4 = SubskillId::new(format!("{topic_slug}-synthesis")).unwrap();

            let curr = MappedCurriculum {
                topic_id: TopicId::new(topic_slug).unwrap(),
                title: topic_title.to_owned(),
                subskills: vec![
                    ProposedSubskill {
                        id: s1.clone(),
                        title: format!("{topic_title} Foundations"),
                        prerequisites: vec![],
                        prerequisite_weights: BTreeMap::new(),
                        initial_notes: format!(
                            "Core mental models for {topic_title}.{grounding}\n"
                        ),
                        source_anchors: Self::anchor_for(&candidates, 0),
                        resolved_anchors: Vec::new(),
                    },
                    ProposedSubskill {
                        id: s2.clone(),
                        title: format!("{topic_title} Core Mechanics"),
                        prerequisites: vec![s1.clone()],
                        prerequisite_weights: BTreeMap::from([(s1.clone(), w)]),
                        initial_notes: format!(
                            "Primary state transitions in {topic_title}.{grounding}\n"
                        ),
                        source_anchors: Self::anchor_for(&candidates, 1),
                        resolved_anchors: Vec::new(),
                    },
                    ProposedSubskill {
                        id: s3.clone(),
                        title: format!("{topic_title} Failure Modes"),
                        prerequisites: vec![s2.clone()],
                        prerequisite_weights: BTreeMap::from([(s2.clone(), w)]),
                        initial_notes: format!(
                            "Edge cases and invariants in {topic_title}.{grounding}\n"
                        ),
                        source_anchors: Self::anchor_for(&candidates, 2),
                        resolved_anchors: Vec::new(),
                    },
                    ProposedSubskill {
                        id: s4,
                        title: format!("{topic_title} Integrative Synthesis"),
                        prerequisites: vec![s3.clone()],
                        prerequisite_weights: BTreeMap::from([(s3, w)]),
                        initial_notes: format!(
                            "End-to-end reasoning across {topic_title}.{grounding}\n"
                        ),
                        source_anchors: Self::anchor_for(&candidates, 3),
                        resolved_anchors: Vec::new(),
                    },
                ],
                overview_markdown: overview,
                sources: Vec::new(),
                source_scopes: Vec::new(),
                parent_topic: None,
            };
            return serde_json::to_string(&curr).unwrap();
        }

        if req.dynamic_prompt.contains("ROLE=final_exam") {
            let subskills_raw = Self::extract_marker(&req.dynamic_prompt, "SUBSKILLS=")
                .unwrap_or("study-topic-foundations");
            let ids: Vec<SubskillId> = subskills_raw
                .split(',')
                .filter_map(|s| SubskillId::new(s.trim()).ok())
                .collect();
            let mut items: Vec<FinalExamItem> = ids
                .iter()
                .map(|id| FinalExamItem {
                    target_subskills: vec![id.clone()],
                    prompt: format!(
                        "Without notes, explain the key invariant governing `{}`.",
                        id
                    ),
                    integrative: false,
                })
                .collect();
            items.push(FinalExamItem {
                target_subskills: ids,
                prompt:
                    "Trace a multi-step failure scenario that combines all subskills in this track."
                        .into(),
                integrative: true,
            });
            return serde_json::to_string(&FinalExamPlan { items }).unwrap();
        }

        let phase = Self::extract_marker(&req.dynamic_prompt, "PHASE=").unwrap_or("deep_study");
        let mode = Self::extract_marker(&req.dynamic_prompt, "MODE=").unwrap_or("normal");
        let subskill = Self::extract_marker(&req.dynamic_prompt, "SUBSKILL=").unwrap_or("core");
        let diagnostic_target = Self::extract_marker(&req.dynamic_prompt, "NEXT_SUBSKILL=")
            .filter(|_| phase == "diagnostic")
            .unwrap_or(subskill);
        let has_answer = req.dynamic_prompt.contains("HAS_SUBMISSION=true");
        let answer_text = Self::extract_marker(&req.dynamic_prompt, "FINAL_ANSWER=").unwrap_or("");
        let scaffolds_used: u8 = Self::extract_marker(&req.dynamic_prompt, "SCAFFOLDS_USED=")
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);

        let verdict = if has_answer {
            let lower = answer_text.to_ascii_lowercase();
            let kind =
                if lower.contains("wrong") || lower.contains("idk") || lower.trim().is_empty() {
                    VerdictKind::Incorrect
                } else if lower.contains("vague") {
                    VerdictKind::Vague
                } else {
                    VerdictKind::Correct
                };
            let check_kind = match mode {
                "edge_case_probe" => CheckKind::EdgeCase,
                "teach_back" => CheckKind::TeachBack,
                _ => CheckKind::Prediction,
            };
            Some(AssessmentVerdict {
                verdict: kind,
                check_kind,
                explanation_of_gap: if phase == "diagnostic" {
                    None
                } else if kind != VerdictKind::Correct {
                    Some("Pinpoint the exact invariant being violated.".into())
                } else {
                    None
                },
                suspected_weak_prereq: None,
                detected_misconceptions: vec![],
            })
        } else {
            None
        };

        let scaffold_markdown = if phase == "deep_study_session"
            && mode == "micro_scaffold"
            && scaffolds_used == 0
        {
            Some(format!(
                "Foothold for `{subskill}`: focus on the single invariant that prevents inconsistent state."
            ))
        } else {
            None
        };

        let explanation_markdown = if mode == "just_tell_me" {
            Some(format!(
                "Direct explanation for `{subskill}`: the invariant holds because each transition validates preconditions before committing."
            ))
        } else {
            None
        };

        let question = match (phase, mode) {
            ("diagnostic", _) => {
                format!(
                    "Diagnostic probe #{turn_idx} on `{diagnostic_target}`: predict what breaks first under stress?"
                )
            }
            (_, "just_tell_me") => {
                format!(
                    "Fresh-angle retest for `{subskill}`: apply that rule to a brand-new boundary case."
                )
            }
            (_, "devils_advocate") => {
                format!(
                    "Challenge on `{subskill}`: could an adversary still violate your claim if timing shifts?"
                )
            }
            (_, "teach_back") => {
                format!("Teach `{subskill}` from scratch so a peer could apply it without notes.")
            }
            (_, "edge_case_probe") => {
                format!(
                    "Identify the nastiest boundary condition in `{subskill}` and justify how it holds."
                )
            }
            _ => {
                format!(
                    "Probe #{turn_idx} on `{subskill}`: why does this invariant hold under failure?"
                )
            }
        };

        let output = TutorTurnOutput {
            verdict,
            scaffold_markdown: scaffold_markdown.clone(),
            explanation_markdown: explanation_markdown.clone(),
            question: question.clone(),
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: question,
                scaffold_card: scaffold_markdown,
                explanation_card: explanation_markdown,
                timer_seconds: None,
                hint_locked: phase == "diagnostic" || phase == "final_assessment",
            },
        };
        serde_json::to_string(&output).unwrap()
    }
}

impl LlmProvider for MockLlmProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            self.recorded.lock().unwrap().push(req.clone());
            if let Some(next) = self.scripted.lock().unwrap().pop_front() {
                return Ok(CompletionResponse { content: next });
            }
            Ok(CompletionResponse {
                content: self.default_response(req),
            })
        })
    }
}

fn mock_excerpt_interrogation_json(prompt: &str) -> String {
    let (source_id, chunk_index, body) =
        MockLlmProvider::first_candidate(prompt).unwrap_or_else(|| {
            (
                SourceId::new("candidate").expect("static mock slug is valid"),
                0,
                String::new(),
            )
        });
    let anchor =
        MockLlmProvider::mock_anchor(&body).unwrap_or_else(|| "candidate excerpt".to_owned());
    json!({
        "source_id": source_id,
        "chunk_index": chunk_index,
        "highlighted_anchor": anchor,
        "question": format!("What does \"{anchor}\" imply about the author's claim?"),
        "grounding_rubric": "The answer must explain the quoted passage in its own words and connect it to the cited section."
    })
    .to_string()
}

/// The deterministic artifact returned for `ROLE=author`: an off-by-one on line 3.
pub fn mock_flaw_artifact_json() -> String {
    json!({
        "numbered_artifact": "1: fn sum_first(xs: &[i32], n: usize) -> i32 {\n2:     let mut total = 0;\n3:     for i in 0..=n {\n4:         total += xs[i];\n5:     }\n6:     total\n7: }",
        "language_or_domain": "rust",
        "prompt_question": "What is wrong with this function, and where?",
        "flaw_spans": [{"start_line": 3, "end_line": 3}],
        "answer_explanation": "The range 0..=n is inclusive, so it sums n + 1 elements and can index out of bounds; it should be 0..n."
    })
    .to_string()
}

/// The deterministic SQL sandbox exercise returned for `ROLE=sandbox_author`.
pub fn mock_sandbox_artifact_json() -> String {
    mock_sandbox_artifact_for("core")
}

fn mock_sandbox_artifact_for(subskill: &str) -> String {
    json!({
        "language": "sql",
        "starter_artifact": "SELECT 0;",
        "exercise_prompt": format!("For `{subskill}`, write a SQL query that counts rows in `votes` where `granted = 1`."),
        "test_specs": [
            {
                "name": "counts_granted_votes",
                "description": "Returns the exact count of granted votes."
            }
        ],
        "test_code": "{\"setup\":\"CREATE TABLE votes(id INT, granted INT); INSERT INTO votes VALUES (1,1),(2,0),(3,1);\",\"expected\":[[2]]}",
        "reference_solution": "SELECT COUNT(*) FROM votes WHERE granted = 1;"
    })
    .to_string()
}
