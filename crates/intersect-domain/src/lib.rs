pub mod belief;
pub mod capture;
pub mod ids;
pub mod protocol;
pub mod session;
pub mod skill;
pub mod surface;

pub use belief::{BeliefRecord, BeliefStatus};
pub use capture::{CaptureItem, CaptureStatus, SourceRef};
pub use ids::{
    BeliefId, CaptureId, DomainError, EventSeq, SessionId, SourceId, SubskillId, TopicId,
    TurnNumber, slugify,
};
pub use protocol::{
    Command, DifficultyDirection, DomainEvent, EVENT_SCHEMA_VERSION, Effect, EventEnvelope,
    FinalExamItem, FinalExamPlan, MappedCurriculum, ProposedSubskill, RuntimeEvent, VaultMutation,
};
pub use session::{
    AssessmentVerdict, DifficultyBias, SessionStage, TrackPhase, TurnExchange, TurnMode,
    TutorTurnOutput, VerdictKind,
};
pub use skill::{
    CheckKind, ConfidencePct, EvidenceRecord, FSRS5_DEFAULT_WEIGHTS, FsrsRating, FsrsState,
    MasteryLevel, PrerequisiteWeight, ReviewCredit, SchedulerConfig, SkillDag, Subskill, Topic,
};
pub use surface::{
    ActiveWorkspaceView, CodeSpan, DebriefSummary, FlawSpotterArtifact, SandboxExerciseArtifact,
    SandboxLanguage, SandboxRunResult, SemanticSurface, SkillMapEdge, SkillMapNode, TestSpec,
    UserSubmission, WorkspaceHeader, validate_flaw_artifact, validate_sandbox_artifact,
};
