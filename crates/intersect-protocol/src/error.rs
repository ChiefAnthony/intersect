//! Typed daemon errors carried in the JSON-RPC `error` object.
//!
//! Every error has a stable JSON-RPC `code`, a human-readable `message` (the v1 Rune client
//! reads only that field), and a typed `data` payload so newer clients can branch on `kind`
//! instead of parsing text.

use serde::{Deserialize, Serialize};

use crate::rpc::JsonRpcError;

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

pub const BUSY: i64 = -32001;
pub const STALE_VIEW: i64 = -32002;
pub const NOT_ATTACHED: i64 = -32003;
pub const SESSION_HELD: i64 = -32004;
pub const PROTOCOL_MISMATCH: i64 = -32005;
pub const NOTHING_DUE: i64 = -32006;
pub const NOT_FOUND: i64 = -32007;
pub const ENGINE_ERROR: i64 = -32010;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RpcError {
    #[error("the session is busy with an in-flight command")]
    Busy,
    #[error("stale view: the current view_seq is {current_seq}")]
    StaleView { current_seq: u64 },
    #[error("no session is attached to this connection")]
    NotAttached,
    #[error("the session is held by another process at `{socket_path}`")]
    SessionHeld { socket_path: String },
    #[error("protocol version mismatch: client {client_version}, daemon {server_version}")]
    ProtocolMismatch {
        client_version: u32,
        server_version: u32,
    },
    #[error("nothing is due for review")]
    NothingDue,
    #[error("not found: {what}")]
    NotFound { what: String },
    #[error("invalid params: {message}")]
    InvalidParams { message: String },
    #[error("engine error: {message}")]
    Engine { message: String },
    #[error("internal error: {message}")]
    Internal { message: String },
}

impl RpcError {
    pub const fn code(&self) -> i64 {
        match self {
            Self::Busy => BUSY,
            Self::StaleView { .. } => STALE_VIEW,
            Self::NotAttached => NOT_ATTACHED,
            Self::SessionHeld { .. } => SESSION_HELD,
            Self::ProtocolMismatch { .. } => PROTOCOL_MISMATCH,
            Self::NothingDue => NOTHING_DUE,
            Self::NotFound { .. } => NOT_FOUND,
            Self::InvalidParams { .. } => INVALID_PARAMS,
            Self::Engine { .. } => ENGINE_ERROR,
            Self::Internal { .. } => INTERNAL_ERROR,
        }
    }
}

pub fn to_jsonrpc_error(error: &RpcError) -> JsonRpcError {
    JsonRpcError {
        code: error.code(),
        message: error.to_string(),
        data: Some(error.clone()),
    }
}
