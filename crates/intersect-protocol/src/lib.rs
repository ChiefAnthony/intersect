//! Versioned wire contract for the Intersect local daemon.
//!
//! The crate is the single source of truth for request, result, notification, and error
//! shapes shared by `intersect-daemon`, `intersect-cli`, and the Rune desktop client. It
//! depends only on `intersect-domain` and serde, so a client can depend on it by path
//! without pulling in the engine, memory, agents, or an async runtime.
//!
//! Wire changes after [`PROTOCOL_VERSION`] 1 are additive only and must keep existing golden
//! fixtures in `tests/fixtures/` round-tripping byte-for-byte.

pub mod error;
pub mod rpc;
pub mod socket;
pub mod wire;

pub use error::{
    BUSY, ENGINE_ERROR, INTERNAL_ERROR, INVALID_PARAMS, INVALID_REQUEST, METHOD_NOT_FOUND,
    NOT_ATTACHED, NOT_FOUND, NOTHING_DUE, PARSE_ERROR, PROTOCOL_MISMATCH, RpcError, SESSION_HELD,
    STALE_VIEW,
};
pub use rpc::{
    JSONRPC_VERSION, JsonRpcError, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse, RequestId,
};
pub use socket::{SocketEnv, default_socket_path, socket_path};
pub use wire::*;

/// Wire protocol version. A client that sends a different version in `hello` gets a typed
/// `ProtocolMismatch` error.
pub const PROTOCOL_VERSION: u32 = 1;

/// JSON-RPC method names. The values are part of the frozen contract.
pub mod methods {
    pub const HELLO: &str = "hello";
    pub const DISPATCH_COMMAND: &str = "dispatch_command";
    pub const LIST_TOPICS: &str = "list_topics";
    pub const LIST_SESSIONS: &str = "list_sessions";
    pub const LIST_CAPTURES: &str = "list_captures";
    pub const START_TRACK: &str = "start_track";
    pub const RESUME_SESSION: &str = "resume_session";
    pub const START_REVIEW: &str = "start_review";
    pub const ATTACH_SESSION: &str = "attach_session";
    pub const DETACH_SESSION: &str = "detach_session";
    pub const INSPECT_WORKSPACE: &str = "inspect_workspace";
    pub const GET_KNOWLEDGE_FRONTIER: &str = "get_knowledge_frontier";
    pub const LOG_MISCONCEPTION: &str = "log_misconception";
    pub const CREATE_CAPTURE: &str = "create_capture";
    pub const OPEN_SURFACE: &str = "open_surface";
    pub const INGEST_SOURCE: &str = "ingest_source";
    pub const LIST_SOURCES: &str = "list_sources";
    pub const GET_SOURCE_OUTLINE: &str = "get_source_outline";
    pub const PLAN_BOOK: &str = "plan_book";
    pub const GET_SETTINGS: &str = "get_settings";
    pub const UPDATE_SETTINGS: &str = "update_settings";
    pub const LIST_MODELS: &str = "list_models";
    pub const SET_API_KEY: &str = "set_api_key";
    pub const REBUILD_VAULT: &str = "rebuild_vault";
    pub const BACKFILL_EMBEDDINGS: &str = "backfill_embeddings";
    pub const PREVIEW_REMOVAL: &str = "preview_removal";
    pub const DELETE_TOPIC: &str = "delete_topic";
    pub const RESET_TOPIC: &str = "reset_topic";
    pub const DELETE_SESSION: &str = "delete_session";
    pub const DELETE_SOURCE: &str = "delete_source";
    pub const DELETE_CAPTURE: &str = "delete_capture";

    /// Id-less notification carrying a full `ActiveWorkspaceView` snapshot.
    pub const VIEW_UPDATED: &str = "view_updated";
    /// Id-less notification carrying the busy/idle state of a session actor.
    pub const SESSION_STATUS: &str = "session_status";
    /// Id-less notification: the session this connection viewed was removed or reset.
    pub const SESSION_CLOSED: &str = "session_closed";
}
