//! Request params, results, and notification payloads for every daemon method.
//!
//! Nothing here carries engine state. Results and notifications expose only an
//! `ActiveWorkspaceView` plus purpose-built metadata, so a hidden surprise-review target,
//! raw `DomainEvent`s, or a FlawSpotter answer key cannot cross the wire.

use chrono::{DateTime, Utc};
use intersect_domain::{
    ActiveWorkspaceView, BeliefRecord, CaptureId, CaptureItem, Command, FlawSpotterArtifact,
    MasteryLevel, SandboxExerciseArtifact, SemanticSurface, SessionId, SessionStage, SourceId,
    SourceKind, SourceRef, SourceScope, SourceSection, SubskillId, TopicId, TrackPhase,
};
use serde::{Deserialize, Serialize};

use crate::rpc::JsonRpcNotification;

/// Serde helper: an absent optional field deserializes to `None` without requiring the
/// payload type to implement `Default`.
fn none<T>() -> Option<T> {
    None
}

// ---------------------------------------------------------------------------------------------
// hello
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloParams {
    pub protocol_version: u32,
    pub client_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol_version: u32,
    pub daemon_version: String,
    pub vault: String,
}

// ---------------------------------------------------------------------------------------------
// dispatch_command
// ---------------------------------------------------------------------------------------------

/// `dispatch_command` accepts two params shapes.
///
/// The bare form is exactly what the v1 Rune client sends:
/// `{"jsonrpc":"2.0","id":7,"method":"dispatch_command","params":{"type":"submit_answer",...}}`.
/// The envelope form adds an optimistic-concurrency guard:
/// `{"command":{"type":"submit_answer",...},"expected_seq":42}`.
///
/// The forms are unambiguous because a `Command` is an internally tagged enum (`type`), while
/// the envelope is a plain object with no `type` field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DispatchCommandParams {
    Bare(Command),
    Envelope(DispatchCommandEnvelope),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DispatchCommandEnvelope {
    pub command: Command,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub expected_seq: Option<u64>,
}

impl DispatchCommandParams {
    pub fn command(&self) -> &Command {
        match self {
            Self::Bare(command) => command,
            Self::Envelope(envelope) => &envelope.command,
        }
    }

    pub fn expected_seq(&self) -> Option<u64> {
        match self {
            Self::Bare(_) => None,
            Self::Envelope(envelope) => envelope.expected_seq,
        }
    }

    pub fn into_parts(self) -> (Command, Option<u64>) {
        match self {
            Self::Bare(command) => (command, None),
            Self::Envelope(envelope) => (envelope.command, envelope.expected_seq),
        }
    }
}

/// Returned as soon as the command is accepted. The effect cascade continues in the session
/// actor and its views arrive as `view_updated` notifications.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchCommandResult {
    pub accepted: bool,
    pub view_seq: u64,
}

// ---------------------------------------------------------------------------------------------
// Session lifecycle
// ---------------------------------------------------------------------------------------------

/// Result shared by `start_track`, `resume_session`, `start_review`, and `attach_session`.
/// These methods bind the connection to the session and return before the cascade finishes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAccepted {
    pub session_id: SessionId,
    pub view_seq: u64,
}

pub type StartTrackResult = SessionAccepted;
pub type ResumeSessionResult = SessionAccepted;
pub type StartReviewResult = SessionAccepted;
pub type AttachSessionResult = SessionAccepted;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartTrackParams {
    /// Topic prompt, matching `intersect start "<topic>"`.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    /// Pending capture to start from, matching `intersect start --capture <id>`.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub capture_id: Option<CaptureId>,
    /// Falls back to the vault's `default_target_level` when omitted.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub target_level: Option<MasteryLevel>,
    /// Trigger the Intent Guard disambiguation before mapping, matching `start --ambiguous`.
    #[serde(default)]
    pub ambiguous: bool,
    /// Attached sources that ground curriculum mapping and excerpt interrogation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_ids: Vec<SourceId>,
    /// Existing topic to launch by exact id instead of deriving one from the prompt.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<TopicId>,
    /// Revision-pinned chapter or page scopes that ground this track.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_scopes: Vec<SourceScope>,
    /// Parent book container for a planned chapter topic.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub parent_topic: Option<TopicId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeSessionParams {
    /// Omitted resumes the latest open study session, matching `intersect resume`.
    /// Review sessions (`rev-…`) must be named explicitly.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartReviewParams {
    /// Cap the review at the quick queue size.
    #[serde(default)]
    pub quick: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachSessionParams {
    pub session_id: SessionId,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachSessionParams {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachSessionResult {
    pub session_id: SessionId,
}

// ---------------------------------------------------------------------------------------------
// Read methods
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListParams {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListTopicsResult {
    pub topics: Vec<TopicSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicSummary {
    pub topic_id: TopicId,
    pub title: String,
    pub target_level: MasteryLevel,
    pub subskill_count: usize,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub parent_topic: Option<TopicId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceId>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_book_container: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    Study,
    Review,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSessionsResult {
    pub sessions: Vec<SessionSummary>,
}

/// A safe per-session summary. It reports `visible_focus` only, never the engine's
/// `active_subskill` while a stealth surprise review runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: SessionId,
    pub kind: SessionKind,
    pub topic: Option<TopicId>,
    pub phase: TrackPhase,
    pub stage: SessionStage,
    pub paused: bool,
    pub last_activity_at: DateTime<Utc>,
    pub visible_focus: Option<SubskillId>,
    pub attached_clients: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListCapturesResult {
    pub captures: Vec<CaptureItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectWorkspaceParams {
    /// Omitted inspects the connection's attached session. A named session is read-only and
    /// does not change the attachment.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InspectWorkspaceResult {
    pub session_id: SessionId,
    pub kind: SessionKind,
    pub topic: Option<TopicId>,
    pub phase: TrackPhase,
    pub stage: SessionStage,
    pub view_seq: u64,
    pub paused: bool,
    pub attached_clients: usize,
    pub busy: bool,
    /// Authoritative, stealth-safe projection. Never raw engine state.
    pub view: ActiveWorkspaceView,
}

// ---------------------------------------------------------------------------------------------
// Additive M5 methods (MCP bridge and external surface opening)
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetKnowledgeFrontierParams {
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub topic_id: Option<TopicId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrontierSubskillSummary {
    pub id: SubskillId,
    pub title: String,
    pub mastery_level: MasteryLevel,
    pub target_level: MasteryLevel,
    pub retrievability: f64,
    pub on_frontier: bool,
    pub is_due: bool,
    pub active_misconceptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopicFrontierSummary {
    pub topic_id: TopicId,
    pub title: String,
    pub target_level: MasteryLevel,
    pub due_count: usize,
    pub frontier: Vec<SubskillId>,
    pub subskills: Vec<FrontierSubskillSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GetKnowledgeFrontierResult {
    pub topics: Vec<TopicFrontierSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogMisconceptionParams {
    pub subskill_id: SubskillId,
    pub proposition: String,
    pub reasoning_pattern: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogMisconceptionResult {
    pub belief: BeliefRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateCaptureParams {
    pub concept: String,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub source: Option<SourceRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateCaptureResult {
    pub capture: CaptureItem,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenSurfaceParams {
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    pub surface: SemanticSurface,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub sandbox_artifact: Option<SandboxExerciseArtifact>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub flaw_artifact: Option<FlawSpotterArtifact>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OpenSurfaceResult {
    pub session_id: SessionId,
    pub view_seq: u64,
    pub view: ActiveWorkspaceView,
}

// ---------------------------------------------------------------------------------------------
// Additive M6 source ingestion methods
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSummary {
    pub source_id: SourceId,
    pub title: String,
    pub kind: SourceKind,
    pub origin_path: String,
    pub chunk_count: usize,
    pub ingested_at: DateTime<Utc>,
    pub topics: Vec<TopicId>,
}

/// The `embedder` value that means "the vault's configured embedder, else offline hashing".
pub const AUTO_EMBEDDER: &str = "auto";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestSourceParams {
    pub path: String,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub source_id: Option<SourceId>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub embedder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestSourceResult {
    pub source: SourceSummary,
    pub chunk_count: usize,
    pub reused_existing: bool,
    /// Folder entries that were not ingested, each as `"<relative path>: <reason>"`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListSourcesResult {
    pub sources: Vec<SourceSummary>,
}

// ---------------------------------------------------------------------------------------------
// Additive M7 source outline and book planning methods
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSourceOutlineParams {
    pub source_id: SourceId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSourceOutlineResult {
    pub source: SourceSummary,
    pub sections: Vec<SourceSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanBookParams {
    pub source_id: SourceId,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub target_level: Option<MasteryLevel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_indices: Vec<u32>,
    /// `en` or `sv`: the language this book's topics are studied in. Omitted keeps the
    /// vault's `study_language` setting, then the language detected at ingest.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub study_language: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanBookResult {
    pub parent_topic: TopicSummary,
    pub chapter_topics: Vec<TopicSummary>,
}

// ---------------------------------------------------------------------------------------------
// Notifications
// ---------------------------------------------------------------------------------------------

/// Params of the id-less `view_updated` notification. `view` and `header_only` stay at the
/// top level of `params` so the unmodified v1 Rune client can read them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewUpdatedParams {
    pub session_id: SessionId,
    pub view_seq: u64,
    pub view: ActiveWorkspaceView,
    pub header_only: bool,
}

pub type ViewUpdatedNotification = JsonRpcNotification<ViewUpdatedParams>;

/// Params of the id-less `session_status` notification, emitted whenever a session actor
/// enters (`busy: true`) or leaves (`busy: false`) an effect cascade.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionStatusParams {
    pub session_id: SessionId,
    pub busy: bool,
    pub view_seq: u64,
    /// Why the last cascade failed, in words for the learner. Absent while busy and after a
    /// cascade that finished. `resume_session` retries the step.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub type SessionStatusNotification = JsonRpcNotification<SessionStatusParams>;

// ---------------------------------------------------------------------------------------------
// get_settings / update_settings
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    CliHarness,
    Http,
}

/// Where an HTTP provider's API key comes from. The key itself never travels back to a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiKeyStatus {
    Missing,
    /// Saved with `set_api_key`.
    Stored,
    Environment,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// Key in `config.providers`, for example `claude-code`.
    pub id: String,
    pub kind: ProviderKind,
    /// CLI harness: the binary resolves on PATH or a known install dir. HTTP: `api_key_env`
    /// is set and non-empty.
    pub available: bool,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
    #[serde(default)]
    pub suggested_models: Vec<String>,
    /// The tutor-strong, helpers-cheap split worth applying for this provider. Absent when the
    /// provider has no known models.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub recommended_models: Option<RoleModelsWire>,
    /// The reasoning effort worth setting per job. Absent when the provider takes no effort.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub recommended_efforts: Option<RoleEffortsWire>,
    /// Effort levels the provider accepts, weakest first; empty when it takes none. Any other
    /// value is refused as `InvalidParams`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
    /// Absent for a provider that takes no API key, and from older daemons.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub api_key: Option<ApiKeyStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListModelsParams {
    /// Key in `config.providers`.
    pub provider: String,
}

/// One model a provider offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// The value for a role's model setting.
    pub id: String,
    pub label: String,
    /// Effort levels this model accepts, weakest first; empty when it takes none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effort_levels: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListModelsResult {
    pub provider: String,
    pub models: Vec<ModelInfo>,
    /// Why the provider could not be asked; `models` then holds only the built-in presets.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetApiKeyParams {
    /// Key in `config.providers`.
    pub provider: String,
    /// An empty string removes the stored key.
    pub key: String,
}

impl std::fmt::Debug for SetApiKeyParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetApiKeyParams")
            .field("provider", &self.provider)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleModelsWire {
    pub tutor: String,
    pub architect: String,
    pub extractor: String,
    pub ingestion: String,
    pub author: String,
}

/// Reasoning effort per job; an empty string means the provider default. `ingestion` makes no
/// model call, so it has no effort.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleEffortsWire {
    #[serde(default)]
    pub tutor: String,
    #[serde(default)]
    pub architect: String,
    #[serde(default)]
    pub extractor: String,
    #[serde(default)]
    pub author: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetSettingsParams {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsResult {
    pub default_provider: String,
    pub models: RoleModelsWire,
    /// Reasoning effort per job; absent from older daemons, then all empty.
    #[serde(default)]
    pub efforts: RoleEffortsWire,
    /// Available providers first, then by id.
    pub providers: Vec<ProviderInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialRoleModels {
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub tutor: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub architect: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub extractor: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub ingestion: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialRoleEfforts {
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub tutor: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub architect: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub extractor: Option<String>,
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSettingsParams {
    /// Must name a configured provider, else `InvalidParams`.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub default_provider: Option<String>,
    /// Sets all five roles to this model.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Per-role overrides, applied after `model`.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub models: Option<PartialRoleModels>,
    /// Per-role effort; each value must be one of the provider's `effort_levels`, or empty for
    /// the provider default.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub efforts: Option<PartialRoleEfforts>,
}

// ---------------------------------------------------------------------------------------------
// Additive vault maintenance methods
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebuildVaultParams {}

/// What `rebuild_vault` found after rebuilding the SQLite index from the vault's files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RebuildVaultResult {
    pub topics: usize,
    pub subskills: usize,
    pub dag_edges: usize,
    pub sources: usize,
    /// Source-chunk vectors in the index afterwards. A rebuild drops them;
    /// `backfill_embeddings` restores them.
    pub vectors: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillEmbeddingsParams {
    /// Embedding provider override; the vault's `[embeddings]` config (default `hash`)
    /// applies when omitted.
    #[serde(default = "none", skip_serializing_if = "Option::is_none")]
    pub embedder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackfillEmbeddingsResult {
    /// Chunks that had no vector and received one.
    pub backfilled: usize,
    /// Vectors in the index afterwards.
    pub vectors: usize,
}

// ---------------------------------------------------------------------------------------------
// Additive delete and start-over methods
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemovalOperation {
    DeleteTopic,
    ResetTopic,
    DeleteSession,
    DeleteSource,
    DeleteCapture,
}

/// What `preview_removal` is asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemovalTarget {
    /// Delete a track, or a whole book with its chapters.
    Topic {
        topic_id: TopicId,
        /// Also remove sources no remaining track uses.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        delete_sources: bool,
    },
    /// Keep a track and its skill map; clear its sessions and progress.
    ResetTopic {
        topic_id: TopicId,
    },
    Session {
        session_id: SessionId,
    },
    Source {
        source_id: SourceId,
    },
    Capture {
        capture_id: CaptureId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewRemovalParams {
    pub target: RemovalTarget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteTopicParams {
    pub topic_id: TopicId,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete_sources: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetTopicParams {
    pub topic_id: TopicId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteSessionParams {
    pub session_id: SessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteSourceParams {
    pub source_id: SourceId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteCaptureParams {
    pub capture_id: CaptureId,
}

/// A track that still uses a source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicRef {
    pub topic_id: TopicId,
    pub title: String,
}

/// What a removal changes, counted from the same plan that executes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalPreview {
    pub operation: RemovalOperation,
    /// Id of the track, session, source or capture acted on.
    pub target: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_book: bool,
    /// Chapters under a book (0 for anything else).
    #[serde(default)]
    pub chapters: usize,
    /// Skills deleted (delete) or returned to new (start over).
    #[serde(default)]
    pub skills: usize,
    /// Skills another track also owns; they keep their progress.
    #[serde(default)]
    pub shared_skills_kept: usize,
    #[serde(default)]
    pub sessions: usize,
    #[serde(default)]
    pub beliefs: usize,
    /// Sources this operation removes.
    #[serde(default)]
    pub sources: usize,
    /// Sources only this track (or book) uses, whether or not they are being removed.
    #[serde(default)]
    pub removable_sources: usize,
    /// Tracks that still use a source; a non-empty list blocks `delete_source`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<TopicRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovalResult {
    pub preview: RemovalPreview,
    /// Where the removed and pre-edit files went, under `<vault>/.trash/`.
    pub trash_path: String,
}

/// Params of the id-less `session_closed` notification: the daemon closed a session because
/// its track was deleted or started over, or the session itself was deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionClosedParams {
    pub session_id: SessionId,
    pub reason: String,
}

pub type SessionClosedNotification = JsonRpcNotification<SessionClosedParams>;
