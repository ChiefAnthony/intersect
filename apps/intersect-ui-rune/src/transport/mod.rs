pub mod daemon_rpc;
pub mod fixture;

use intersect_domain::{ActiveWorkspaceView, Command, SessionId, SourceId};
use intersect_protocol::{
    BackfillEmbeddingsResult, CreateCaptureParams, CreateCaptureResult, GetSourceOutlineResult,
    IngestSourceParams, IngestSourceResult, ListCapturesResult, ListModelsResult,
    ListSessionsResult, ListSourcesResult, ListTopicsResult, PlanBookParams, PlanBookResult,
    RebuildVaultResult, RemovalPreview, RemovalResult, RemovalTarget, RequestId, RpcError,
    SessionAccepted, SessionClosedParams, SetApiKeyParams, SettingsResult, StartTrackParams,
    UpdateSettingsParams,
};
use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TransportError {
    #[error("transport is disconnected: {0}")]
    Disconnected(String),
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("io error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionStatus {
    Fixture,
    Connecting,
    Connected,
    Reconnecting { attempt: u32, delay_ms: u64 },
    Disconnected { reason: String },
}

impl ConnectionStatus {
    /// Learner-facing text. It never includes a socket path, OS error, or command line.
    pub fn label(&self) -> String {
        match self {
            Self::Fixture => "Fixture".to_owned(),
            Self::Connecting => "Starting the study daemon…".to_owned(),
            Self::Connected => "Daemon connected".to_owned(),
            Self::Reconnecting { attempt, delay_ms } => format!(
                "Daemon not reachable, retrying in {} (attempt {attempt})…",
                human_delay(*delay_ms)
            ),
            Self::Disconnected { .. } => "Study daemon not reachable".to_owned(),
        }
    }

    /// Raw transport detail for a log or a future "details" affordance. Never rendered by default.
    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Disconnected { reason } => Some(reason),
            _ => None,
        }
    }
}

fn human_delay(delay_ms: u64) -> String {
    if delay_ms >= 1000 && delay_ms.is_multiple_of(1000) {
        format!("{} s", delay_ms / 1000)
    } else {
        format!("{delay_ms} ms")
    }
}

/// A JSON-RPC error response. The daemon types every protocol error, but framing-layer
/// errors may carry only a human-readable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResponseError {
    Typed(RpcError),
    Message(String),
}

/// The two vault maintenance actions, so a failure says which one was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaintenanceAction {
    RebuildIndex,
    BackfillEmbeddings,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TransportEvent {
    /// New workspace projection arrived from the daemon.
    /// When `is_header_only` is true, only `active_view.header` changed and
    /// ephemeral drafts should be preserved.
    ViewUpdated {
        view: ActiveWorkspaceView,
        is_header_only: bool,
        view_seq: u64,
    },
    /// The session actor entered or left an effect cascade. Drives the "thinking"
    /// indicator for every attached client. `error` says why the last cascade failed.
    SessionStatus {
        busy: bool,
        view_seq: u64,
        error: Option<String>,
    },
    /// The response to a request this client sent. `id` is the request id returned
    /// by `dispatch`.
    Response {
        id: RequestId,
        error: Option<ResponseError>,
    },
    /// A launcher list result, ready to store as an RPC result.
    SessionsListed(ListSessionsResult),
    CapturesListed(ListCapturesResult),
    TopicsListed(ListTopicsResult),
    SourcesListed(ListSourcesResult),
    /// A source outline arrived; its sections drive the new-track chapter chooser.
    SourceOutlineLoaded(GetSourceOutlineResult),
    /// The daemon rejected `get_source_outline` (older daemon, unknown or non-sectioned
    /// source). The chapter chooser stays hidden and the whole source still starts.
    SourceOutlineUnavailable(SourceId),
    /// A `get_settings` result: the provider, the role models and the provider list.
    SettingsLoaded(SettingsResult),
    /// An `update_settings` result: the state after the write.
    SettingsUpdated(SettingsResult),
    /// The daemon rejected `update_settings`; the panel shows the reason inline.
    SettingsUpdateFailed(ResponseError),
    /// The daemon rejected `get_settings` (an older daemon). The Study Desk shows no
    /// provider line.
    SettingsUnavailable,
    /// A `list_models` result: what one provider offers.
    ModelsListed(ListModelsResult),
    /// The daemon could not answer `list_models` for this provider (an older daemon).
    ModelsUnavailable(String),
    /// A `set_api_key` result: the settings after the key was saved or removed.
    ApiKeySaved(SettingsResult),
    ApiKeyFailed(ResponseError),
    /// `ingest_source` finished: the source, its chunk count and any skipped folder entries.
    SourceIngested(IngestSourceResult),
    SourceIngestFailed(ResponseError),
    /// `plan_book` finished: the book container and its chapter topics.
    BookPlanned(PlanBookResult),
    BookPlanFailed(ResponseError),
    CaptureCreated(CreateCaptureResult),
    CaptureFailed(ResponseError),
    VaultRebuilt(RebuildVaultResult),
    EmbeddingsBackfilled(BackfillEmbeddingsResult),
    MaintenanceFailed {
        action: MaintenanceAction,
        error: ResponseError,
    },
    /// A binding call (`start_track`, `resume_session`, `start_review`, or `attach_session`)
    /// succeeded. The transport has already recorded the session for reconnect.
    SessionBound(SessionAccepted),
    /// `detach_session` succeeded; the connection is unbound.
    SessionDetached(SessionId),
    /// A non-dispatch request failed. The UI maps the typed error the same way it maps
    /// a dispatch error.
    RequestFailed(ResponseError),
    /// The daemon and this client speak different protocol versions. Blocks dispatch.
    ProtocolMismatch {
        client_version: u32,
        server_version: u32,
    },
    ConnectionChanged(ConnectionStatus),
    Error(String),

    // ---- Delete and start over (additive, grouped) ----
    /// What a delete or start-over would change, counted by the daemon.
    RemovalPreviewed(RemovalPreview),
    RemovalPreviewFailed(ResponseError),
    /// A delete or start-over ran; `trash_path` says where the removed files went.
    RemovalDone(RemovalResult),
    RemovalFailed(ResponseError),
    /// The daemon closed a session because its track was deleted or started over.
    SessionClosed(SessionClosedParams),
}

fn unsupported() -> Result<RequestId, TransportError> {
    Err(TransportError::Disconnected(
        "this transport does not support daemon RPCs".to_owned(),
    ))
}

pub trait WorkspaceTransport: Send + Sync {
    /// Send `cmd` and return the request id whose response will resolve it.
    fn dispatch(&self, cmd: Command) -> Result<RequestId, TransportError>;

    /// Bind this connection to `session_id`; a reconnect re-attaches to the last bound id.
    fn attach_session(&self, _session_id: SessionId) -> Result<RequestId, TransportError> {
        unsupported()
    }

    fn list_sessions(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn list_captures(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn list_topics(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn list_sources(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn get_source_outline(&self, _source_id: SourceId) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn get_settings(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn list_models(&self, _provider: &str) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn set_api_key(&self, _params: SetApiKeyParams) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn update_settings(&self, _params: UpdateSettingsParams) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn ingest_source(&self, _params: IngestSourceParams) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn plan_book(&self, _params: PlanBookParams) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn create_capture(&self, _params: CreateCaptureParams) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn rebuild_vault(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }
    /// Embed every source chunk that has no vector, with the configured embedder.
    fn backfill_embeddings(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn start_track(&self, _params: StartTrackParams) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn resume_session(&self, _session_id: Option<SessionId>) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn start_review(&self, _quick: bool) -> Result<RequestId, TransportError> {
        unsupported()
    }
    fn detach_session(&self) -> Result<RequestId, TransportError> {
        unsupported()
    }

    // ---- Delete and start over (additive, grouped) ----
    /// Ask what deleting or starting over `target` would change.
    fn preview_removal(&self, _target: RemovalTarget) -> Result<RequestId, TransportError> {
        unsupported()
    }
    /// Delete or start over `target`; the daemon moves files to the vault's trash.
    fn remove(&self, _target: RemovalTarget) -> Result<RequestId, TransportError> {
        unsupported()
    }

    fn try_recv(&self) -> Option<TransportEvent>;
    fn set_waker(&self, waker: rune::Waker);
    fn status(&self) -> ConnectionStatus;
}
