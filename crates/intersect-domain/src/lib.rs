pub mod belief;
pub mod capture;
pub mod ids;
pub mod language;
pub mod protocol;
pub mod session;
pub mod skill;
pub mod source;
pub mod surface;

pub use belief::{BeliefRecord, BeliefStatus};
pub use capture::{CaptureItem, CaptureStatus, SourceRef};
pub use ids::{
    BeliefId, CaptureId, DomainError, EventSeq, SessionId, SourceId, SubskillId, TopicId,
    TurnNumber, slugify,
};
pub use language::StudyLanguage;
pub use protocol::{
    Command, DifficultyDirection, DomainEvent, EVENT_SCHEMA_VERSION, Effect, EventEnvelope,
    FinalExamItem, FinalExamPlan, MappedCurriculum, ProposedSubskill, RuntimeEvent, VaultMutation,
    validate_and_stamp_grounded_curriculum,
};
pub use session::{
    AssessmentVerdict, DifficultyBias, SessionStage, TrackPhase, TurnExchange, TurnMode,
    TutorTurnOutput, VerdictKind,
};
pub use skill::{
    CheckKind, ConfidencePct, EvidenceRecord, FSRS5_DEFAULT_WEIGHTS, FsrsRating, FsrsState,
    MasteryLevel, PrerequisiteWeight, ReviewCredit, SchedulerConfig, SkillDag, Subskill, Topic,
    is_topic_placed,
};
pub use source::{
    HASH_EMBEDDING_DIMS, PlannedChapter, ProposedSourceAnchor, SourceChunk, SourceChunkRef,
    SourceKind, SourceRecord, SourceScope, SourceSection, hash_embed, is_front_or_back_matter,
    plan_book_chapters, strip_chapter_word,
};
pub use surface::{
    ActiveWorkspaceView, CodeSpan, DebriefSummary, ExcerptInterrogationArtifact,
    FlawSpotterArtifact, SandboxExerciseArtifact, SandboxLanguage, SandboxRunResult,
    SemanticSurface, SkillMapEdge, SkillMapNode, TestSpec, TurnFeedback, UserSubmission,
    WorkspaceHeader, validate_excerpt_against_chunk, validate_excerpt_artifact_structure,
    validate_flaw_artifact, validate_sandbox_artifact,
};
