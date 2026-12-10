//! Minimal Model Context Protocol (MCP) JSON-RPC 2.0 server over stdio.
//!
//! Exposes four tools (`get_knowledge_frontier`, `log_misconception`, `queue_study_item`,
//! `open_surface`) backed by [`McpBackend`]. In production, `intersect daemon --mcp` bridges
//! to the vault's live Unix-socket daemon so `open_surface` updates open desktop windows and
//! never contends for `VaultDaemonLock`.

use std::future::Future;
use std::pin::Pin;

use intersect_domain::SourceRef;
use intersect_protocol::{
    CreateCaptureParams, CreateCaptureResult, GetKnowledgeFrontierParams,
    GetKnowledgeFrontierResult, INVALID_PARAMS, INVALID_REQUEST, LogMisconceptionParams,
    LogMisconceptionResult, METHOD_NOT_FOUND, OpenSurfaceParams, OpenSurfaceResult, PARSE_ERROR,
    RpcError,
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

use crate::session::DaemonHandle;

pub const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2024-11-05";

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait McpBackend: Send {
    fn get_knowledge_frontier<'a>(
        &'a mut self,
        params: GetKnowledgeFrontierParams,
    ) -> BoxFuture<'a, Result<GetKnowledgeFrontierResult, RpcError>>;

    fn log_misconception<'a>(
        &'a mut self,
        params: LogMisconceptionParams,
    ) -> BoxFuture<'a, Result<LogMisconceptionResult, RpcError>>;

    fn create_capture<'a>(
        &'a mut self,
        params: CreateCaptureParams,
    ) -> BoxFuture<'a, Result<CreateCaptureResult, RpcError>>;

    fn open_surface<'a>(
        &'a mut self,
        params: OpenSurfaceParams,
    ) -> BoxFuture<'a, Result<OpenSurfaceResult, RpcError>>;
}

impl<B: McpBackend + ?Sized> McpBackend for &mut B {
    fn get_knowledge_frontier<'a>(
        &'a mut self,
        params: GetKnowledgeFrontierParams,
    ) -> BoxFuture<'a, Result<GetKnowledgeFrontierResult, RpcError>> {
        (**self).get_knowledge_frontier(params)
    }

    fn log_misconception<'a>(
        &'a mut self,
        params: LogMisconceptionParams,
    ) -> BoxFuture<'a, Result<LogMisconceptionResult, RpcError>> {
        (**self).log_misconception(params)
    }

    fn create_capture<'a>(
        &'a mut self,
        params: CreateCaptureParams,
    ) -> BoxFuture<'a, Result<CreateCaptureResult, RpcError>> {
        (**self).create_capture(params)
    }

    fn open_surface<'a>(
        &'a mut self,
        params: OpenSurfaceParams,
    ) -> BoxFuture<'a, Result<OpenSurfaceResult, RpcError>> {
        (**self).open_surface(params)
    }
}

/// Direct in-process backend over a [`DaemonHandle`], useful for embedded tests.
pub struct DaemonHandleMcpBackend {
    handle: DaemonHandle,
}

impl DaemonHandleMcpBackend {
    pub fn new(handle: DaemonHandle) -> Self {
        Self { handle }
    }
}

impl McpBackend for DaemonHandleMcpBackend {
    fn get_knowledge_frontier<'a>(
        &'a mut self,
        params: GetKnowledgeFrontierParams,
    ) -> BoxFuture<'a, Result<GetKnowledgeFrontierResult, RpcError>> {
        Box::pin(async move { self.handle.get_knowledge_frontier(params) })
    }

    fn log_misconception<'a>(
        &'a mut self,
        params: LogMisconceptionParams,
    ) -> BoxFuture<'a, Result<LogMisconceptionResult, RpcError>> {
        Box::pin(async move { self.handle.log_misconception(params).await })
    }

    fn create_capture<'a>(
        &'a mut self,
        params: CreateCaptureParams,
    ) -> BoxFuture<'a, Result<CreateCaptureResult, RpcError>> {
        Box::pin(async move { self.handle.create_capture(params) })
    }

    fn open_surface<'a>(
        &'a mut self,
        params: OpenSurfaceParams,
    ) -> BoxFuture<'a, Result<OpenSurfaceResult, RpcError>> {
        Box::pin(async move { self.handle.open_surface(params).await })
    }
}

/// Serves MCP JSON-RPC 2.0 over process stdin and stdout until stdin EOF.
pub async fn serve_mcp_stdio<B: McpBackend>(backend: B) -> std::io::Result<()> {
    serve_mcp_io(tokio::io::stdin(), tokio::io::stdout(), backend).await
}

/// Serves MCP JSON-RPC 2.0 over arbitrary async byte streams (NDJSON, one message per line).
pub async fn serve_mcp_io<R, W, B>(reader: R, mut writer: W, mut backend: B) -> std::io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    B: McpBackend,
{
    let mut lines = BufReader::new(reader).lines();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(response) = handle_mcp_line(trimmed, &mut backend).await else {
            continue;
        };
        let encoded = serde_json::to_string(&response)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        writer.write_all(encoded.as_bytes()).await?;
        writer.write_all(b"\n").await?;
        writer.flush().await?;
    }
    Ok(())
}

async fn handle_mcp_line<B: McpBackend>(line: &str, backend: &mut B) -> Option<Value> {
    let msg: Value = match serde_json::from_str(line) {
        Ok(val) => val,
        Err(err) => {
            return Some(jsonrpc_error(
                Value::Null,
                PARSE_ERROR,
                format!("parse error: {err}"),
            ));
        }
    };

    // Notifications carry no `id` and expect no reply.
    let id = msg.get("id").cloned()?;
    let method = match msg.get("method").and_then(Value::as_str) {
        Some(m) => m,
        None => {
            return Some(jsonrpc_error(
                id,
                INVALID_REQUEST,
                "missing `method` string".into(),
            ));
        }
    };
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_MCP_PROTOCOL_VERSION);
            Some(jsonrpc_result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": {}
                    },
                    "serverInfo": {
                        "name": "intersect-daemon",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            ))
        }
        "ping" => Some(jsonrpc_result(id, json!({}))),
        "tools/list" => Some(jsonrpc_result(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => {
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                return Some(jsonrpc_error(
                    id,
                    INVALID_PARAMS,
                    "tools/call requires a `name` string".into(),
                ));
            };
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let tool_result = call_tool(name, args, backend).await;
            Some(jsonrpc_result(id, tool_result))
        }
        other => Some(jsonrpc_error(
            id,
            METHOD_NOT_FOUND,
            format!("method `{other}` not found"),
        )),
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SourceInput {
    Text(String),
    Structured(SourceRef),
}

#[derive(Debug, Deserialize)]
struct QueueStudyItemArgs {
    concept: String,
    #[serde(default)]
    source: Option<SourceInput>,
}

fn parse_source_str(raw: &str) -> SourceRef {
    if let Some((path, line)) = raw.rsplit_once(':')
        && !path.is_empty()
        && let Ok(line) = line.parse::<u32>()
    {
        return SourceRef {
            path: path.to_owned(),
            line: Some(line),
        };
    }
    SourceRef {
        path: raw.to_owned(),
        line: None,
    }
}

async fn call_tool<B: McpBackend>(name: &str, args: Value, backend: &mut B) -> Value {
    match name {
        "get_knowledge_frontier" => {
            let params: GetKnowledgeFrontierParams = match serde_json::from_value(args) {
                Ok(p) => p,
                Err(err) => return mcp_tool_error(format!("invalid arguments: {err}")),
            };
            match backend.get_knowledge_frontier(params).await {
                Ok(res) => mcp_tool_json(&res),
                Err(err) => mcp_tool_error(err.to_string()),
            }
        }
        "log_misconception" => {
            let params: LogMisconceptionParams = match serde_json::from_value(args) {
                Ok(p) => p,
                Err(err) => return mcp_tool_error(format!("invalid arguments: {err}")),
            };
            match backend.log_misconception(params).await {
                Ok(res) => mcp_tool_json(&res),
                Err(err) => mcp_tool_error(err.to_string()),
            }
        }
        "queue_study_item" => {
            let parsed: QueueStudyItemArgs = match serde_json::from_value(args) {
                Ok(p) => p,
                Err(err) => return mcp_tool_error(format!("invalid arguments: {err}")),
            };
            let source = parsed.source.map(|src| match src {
                SourceInput::Text(raw) => parse_source_str(&raw),
                SourceInput::Structured(s) => s,
            });
            match backend
                .create_capture(CreateCaptureParams {
                    concept: parsed.concept,
                    source,
                })
                .await
            {
                Ok(res) => mcp_tool_json(&res),
                Err(err) => mcp_tool_error(err.to_string()),
            }
        }
        "open_surface" => {
            let params: OpenSurfaceParams = match serde_json::from_value(args) {
                Ok(p) => p,
                Err(err) => return mcp_tool_error(format!("invalid arguments: {err}")),
            };
            match backend.open_surface(params).await {
                Ok(res) => mcp_tool_json(&res),
                Err(err) => mcp_tool_error(err.to_string()),
            }
        }
        other => mcp_tool_error(format!("unknown tool `{other}`")),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "get_knowledge_frontier",
            "description": "Return the learner's knowledge frontier, mastery levels, FSRS retrievability, due counts, and active misconceptions across all topics or a single topic.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "topic_id": {
                        "type": "string",
                        "description": "Optional topic slug to filter by."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "log_misconception",
            "description": "Record an active misconception for a subskill into the learner's Obsidian vault and SQLite index (idempotent per subskill and proposition).",
            "inputSchema": {
                "type": "object",
                "required": ["subskill_id", "proposition", "reasoning_pattern"],
                "properties": {
                    "subskill_id": { "type": "string" },
                    "proposition": { "type": "string" },
                    "reasoning_pattern": { "type": "string" }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "queue_study_item",
            "description": "Queue a confusing concept or code excerpt into the learner's capture list for upcoming deep study.",
            "inputSchema": {
                "type": "object",
                "required": ["concept"],
                "properties": {
                    "concept": { "type": "string" },
                    "source": {
                        "description": "Optional source path or `path:line` string, or `{path, line}` object."
                    }
                },
                "additionalProperties": false
            }
        },
        {
            "name": "open_surface",
            "description": "Open a typed SemanticSurface (such as SandboxExerciseSurface or FlawSpotterSurface) on an active study session and broadcast the update to connected desktop and CLI clients.",
            "inputSchema": {
                "type": "object",
                "required": ["surface"],
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Optional open session ID; defaults to the sole open study session."
                    },
                    "surface": { "type": "object" },
                    "sandbox_artifact": { "type": "object" },
                    "flaw_artifact": { "type": "object" }
                },
                "additionalProperties": false
            }
        }
    ])
}

fn jsonrpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result,
    })
}

fn jsonrpc_error(id: Value, code: i64, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn mcp_tool_json<T: serde::Serialize>(payload: &T) -> Value {
    let text = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false,
    })
}

fn mcp_tool_error(message: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true,
    })
}
