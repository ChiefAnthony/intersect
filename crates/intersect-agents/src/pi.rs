//! Pi (`pi --mode rpc`) as a persistent model harness.
//!
//! One child process serves every call, so only the first pays Pi's startup. Calls are
//! stateless: each begins with `new_session`, then pins the model and thinking level it wants.
//! Calls take turns on the child. A call that times out, is cancelled or finds the pipe broken
//! discards the child, and the next call starts a fresh one.

use std::process::Stdio;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex;

use crate::provider::{
    AgentError, BoxFuture, CliHarnessClient, CompletionRequest, CompletionResponse,
    GENERATION_TIMEOUT, LlmProvider,
};

/// Replaces Pi's coding-agent prompt. The role's own instructions open each message, because
/// Pi fixes its system prompt when the process starts.
const SYSTEM_PROMPT: &str = "You are the language model behind Intersect, a study tool. Each \
     message is self-contained: follow its instructions exactly and reply with only what it \
     asks for. You have no tools and no files.";

const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const STDERR_TAIL: usize = 4096;

/// Tools, skills, prompt templates, context files, MCP and themes are off, so nothing of the
/// coding agent reaches a lesson. Extensions stay on: some supply model providers.
pub fn rpc_args() -> Vec<String> {
    [
        "--mode",
        "rpc",
        "--no-session",
        "--no-tools",
        "--no-approve",
        "--no-mcp",
        "--no-skills",
        "--no-prompt-templates",
        "--no-context-files",
        "--no-themes",
        "--system-prompt",
        SYSTEM_PROMPT,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Why an exchange stopped. After `Refused` the child is still in step with us; after `Broken`
/// it is not and must go.
enum Failure {
    Refused(AgentError),
    Broken(AgentError),
}

#[derive(Clone, Copy)]
enum Job<'a> {
    /// Returns the assistant message the run settled on, or null.
    Complete(&'a CompletionRequest),
    ListModels,
}

pub struct PiRpcClient {
    binary: String,
    timeout: Duration,
    child: Mutex<Option<PiProcess>>,
}

impl PiRpcClient {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            timeout: GENERATION_TIMEOUT,
            child: Mutex::new(None),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The models Pi can use right now, as its `get_available_models` reports them.
    pub async fn available_models(&self) -> Result<Vec<Value>, AgentError> {
        let data = self.run(Job::ListModels).await?;
        Ok(data
            .get("models")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Runs one exchange on the shared child, starting it when needed. A child that was left
    /// from an earlier call may have died since, so its first failure earns one fresh start.
    async fn run(&self, job: Job<'_>) -> Result<Value, AgentError> {
        let mut slot = self.child.lock().await;
        loop {
            // Taken out of the slot for the exchange: a cancelled call drops it, which stops it.
            let (mut process, reused) = match slot.take() {
                Some(process) => (process, true),
                None => (PiProcess::spawn(&self.binary)?, false),
            };
            let outcome = tokio::time::timeout(self.timeout, process.run(job)).await;
            match outcome {
                Ok(Ok(value)) => {
                    *slot = Some(process);
                    return Ok(value);
                }
                Ok(Err(Failure::Refused(error))) => {
                    *slot = Some(process);
                    return Err(error);
                }
                Ok(Err(Failure::Broken(_))) if reused => {}
                Ok(Err(Failure::Broken(error))) => return Err(error),
                Err(_) => {
                    return Err(AgentError::HarnessTimeout {
                        binary: self.binary.clone(),
                        secs: self.timeout.as_secs(),
                    });
                }
            }
        }
    }
}

impl LlmProvider for PiRpcClient {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            let reply = self.run(Job::Complete(req)).await?;
            let content = reply_text(&reply)?;
            Ok(CompletionResponse { content })
        })
    }
}

/// A model as Pi names it: the provider, then an id that may itself contain slashes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PiModel {
    provider: String,
    id: String,
}

impl PiModel {
    fn parse(model: &str) -> Option<Self> {
        let (provider, id) = model.trim().split_once('/')?;
        (!provider.is_empty() && !id.is_empty()).then(|| Self {
            provider: provider.to_owned(),
            id: id.to_owned(),
        })
    }
}

/// What Pi's own settings choose, restored for a call that names no model or effort.
#[derive(Debug, Clone, Default)]
struct PiDefaults {
    model: Option<PiModel>,
    thinking: Option<String>,
}

struct PiProcess {
    binary: String,
    /// `Some` until drop.
    child: Option<Child>,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<StdMutex<Vec<u8>>>,
    defaults: Option<PiDefaults>,
    next_id: u64,
}

impl PiProcess {
    fn spawn(binary: &str) -> Result<Self, AgentError> {
        let resolved = CliHarnessClient::resolve_binary(binary);
        let io_error = |source| AgentError::HarnessIo {
            binary: resolved.clone(),
            source,
        };
        // A neutral folder: Pi puts its working folder in the prompt and reads settings there.
        let cwd = std::env::temp_dir().join("intersect-pi");
        std::fs::create_dir_all(&cwd).map_err(io_error)?;
        let mut child = Command::new(&resolved)
            .args(rpc_args())
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(io_error)?;
        let missing_pipe = || io_error(std::io::Error::other("the child has no pipes"));
        let stdin = child.stdin.take().ok_or_else(missing_pipe)?;
        let stdout = child.stdout.take().ok_or_else(missing_pipe)?;
        let mut stderr_pipe = child.stderr.take().ok_or_else(missing_pipe)?;
        let stderr = Arc::new(StdMutex::new(Vec::new()));
        let tail = Arc::clone(&stderr);
        tokio::spawn(async move {
            let mut chunk = [0u8; 1024];
            while let Ok(read) = stderr_pipe.read(&mut chunk).await {
                if read == 0 {
                    break;
                }
                if let Ok(mut tail) = tail.lock() {
                    tail.extend_from_slice(&chunk[..read]);
                    let excess = tail.len().saturating_sub(STDERR_TAIL);
                    tail.drain(..excess);
                }
            }
        });
        Ok(Self {
            binary: resolved,
            child: Some(child),
            stdin: Some(stdin),
            stdout: BufReader::new(stdout),
            stderr,
            defaults: None,
            next_id: 1,
        })
    }

    async fn run(&mut self, job: Job<'_>) -> Result<Value, Failure> {
        match job {
            Job::Complete(req) => self.complete(req).await,
            Job::ListModels => self.request("get_available_models", json!({})).await,
        }
    }

    async fn complete(&mut self, req: &CompletionRequest) -> Result<Value, Failure> {
        let model = match req.model.trim() {
            "" => None,
            named => Some(PiModel::parse(named).ok_or_else(|| {
                Failure::Refused(self.harness_error(format!(
                    "`{named}` is not a Pi model; name it as provider/model"
                )))
            })?),
        };
        let defaults = self.defaults().await?;

        self.request("new_session", json!({})).await?;
        if let Some(model) = model.or(defaults.model) {
            self.request(
                "set_model",
                json!({ "provider": model.provider, "modelId": model.id }),
            )
            .await?;
        }
        if let Some(level) = req.effort_level().map(str::to_owned).or(defaults.thinking) {
            self.request("set_thinking_level", json!({ "level": level }))
                .await?;
        }

        let message = format!(
            "{}\n\n---\n\n{}",
            req.static_system_prefix, req.dynamic_prompt
        );
        let id = self.send("prompt", json!({ "message": message })).await?;
        let mut reply = Value::Null;
        loop {
            let record = self.read_record().await?;
            match record.get("type").and_then(Value::as_str) {
                Some("response") if record["id"] == id.as_str() => {
                    let data = self.accepted(record)?;
                    if data["disposition"] == "handled" {
                        return Err(Failure::Refused(
                            self.harness_error("an extension intercepted the prompt".into()),
                        ));
                    }
                }
                // Pi retries a failed run by itself, so only the last message before it
                // settles is the answer.
                Some("message_end") if record["message"]["role"] == "assistant" => {
                    reply = record["message"].clone();
                }
                Some("agent_settled") => break,
                _ => {}
            }
        }
        Ok(reply)
    }

    async fn defaults(&mut self) -> Result<PiDefaults, Failure> {
        if let Some(defaults) = &self.defaults {
            return Ok(defaults.clone());
        }
        let state = self.request("get_state", json!({})).await?;
        let text = |value: &Value| value.as_str().map(str::to_owned);
        let defaults = PiDefaults {
            model: text(&state["model"]["provider"])
                .zip(text(&state["model"]["id"]))
                .map(|(provider, id)| PiModel { provider, id }),
            thinking: text(&state["thinkingLevel"]),
        };
        self.defaults = Some(defaults.clone());
        Ok(defaults)
    }

    /// Sends a command and waits for its response, returning the response's `data`.
    async fn request(&mut self, command: &str, params: Value) -> Result<Value, Failure> {
        let id = self.send(command, params).await?;
        loop {
            let record = self.read_record().await?;
            if record["type"] == "response" && record["id"] == id.as_str() {
                return self.accepted(record);
            }
        }
    }

    fn accepted(&self, mut response: Value) -> Result<Value, Failure> {
        if response["success"] == true {
            return Ok(response["data"].take());
        }
        let error = response["error"].as_str().unwrap_or("the command failed");
        Err(Failure::Refused(self.harness_error(error.to_owned())))
    }

    async fn send(&mut self, command: &str, mut params: Value) -> Result<String, Failure> {
        let id = format!("intersect-{}", self.next_id);
        self.next_id += 1;
        params["id"] = json!(id);
        params["type"] = json!(command);
        self.write_record(&params).await?;
        Ok(id)
    }

    async fn write_record(&mut self, record: &Value) -> Result<(), Failure> {
        let mut line = record.to_string();
        line.push('\n');
        let written = match self.stdin.as_mut() {
            Some(stdin) => match stdin.write_all(line.as_bytes()).await {
                Ok(()) => stdin.flush().await,
                error => error,
            },
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        };
        if written.is_err() {
            return Err(self.broken().await);
        }
        Ok(())
    }

    /// The next record. Records end at LF only: Unicode line separators are ordinary text
    /// inside them. A dialog an extension opens is dismissed, or it would block the run.
    async fn read_record(&mut self) -> Result<Value, Failure> {
        loop {
            let mut line = Vec::new();
            match self.stdout.read_until(b'\n', &mut line).await {
                Ok(read) if read > 0 && line.ends_with(b"\n") => {}
                _ => return Err(self.broken().await),
            }
            let Ok(record) = serde_json::from_slice::<Value>(line.trim_ascii_end()) else {
                continue;
            };
            let dialog = record["type"] == "extension_ui_request"
                && matches!(
                    record["method"].as_str(),
                    Some("select" | "confirm" | "input" | "editor")
                );
            if !dialog {
                return Ok(record);
            }
            self.write_record(&json!({
                "type": "extension_ui_response",
                "id": record["id"],
                "cancelled": true,
            }))
            .await?;
        }
    }

    fn harness_error(&self, detail: String) -> AgentError {
        AgentError::HarnessFailed {
            binary: self.binary.clone(),
            status: None,
            stderr: detail,
        }
    }

    /// The pipe closed: collect the exit status and what the child said on stderr.
    async fn broken(&mut self) -> Failure {
        self.stdin = None;
        let status = match self.child.as_mut() {
            Some(child) => tokio::time::timeout(SHUTDOWN_GRACE, child.wait())
                .await
                .ok()
                .and_then(Result::ok)
                .and_then(|status| status.code()),
            None => None,
        };
        let stderr = self
            .stderr
            .lock()
            .map(|tail| String::from_utf8_lossy(&tail).trim().to_owned())
            .unwrap_or_default();
        Failure::Broken(AgentError::HarnessFailed {
            binary: self.binary.clone(),
            status,
            stderr,
        })
    }
}

impl Drop for PiProcess {
    /// Closing stdin asks Pi to exit; it is killed if it does not. With no runtime left to
    /// wait on, `kill_on_drop` ends it at once.
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let (Some(mut child), Ok(runtime)) =
            (self.child.take(), tokio::runtime::Handle::try_current())
        {
            runtime.spawn(async move {
                let _ = tokio::time::timeout(SHUTDOWN_GRACE, child.wait()).await;
            });
        }
    }
}

fn reply_text(message: &Value) -> Result<String, AgentError> {
    if message.is_null() {
        return Err(AgentError::Parse("pi settled without a reply".into()));
    }
    if let Some(reason @ ("error" | "aborted")) = message["stopReason"].as_str() {
        let detail = message["errorMessage"].as_str().unwrap_or(reason);
        return Err(AgentError::HarnessReported(detail.to_owned()));
    }
    let text: String = message["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect();
    if text.trim().is_empty() {
        return Err(AgentError::Parse("pi replied with no text".into()));
    }
    Ok(text)
}
