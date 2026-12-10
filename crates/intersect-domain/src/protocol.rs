use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{EventSeq, SessionId, SourceId, SubskillId, TopicId, TurnNumber};
use crate::session::{DifficultyBias, SessionStage, TrackPhase, TurnMode, TutorTurnOutput};
use crate::skill::{
    EvidenceRecord, FsrsState, MasteryLevel, PrerequisiteWeight, ReviewCredit, SchedulerConfig,
};
use crate::source::{ProposedSourceAnchor, SourceChunk, SourceChunkRef, SourceScope};
use crate::surface::{
    ActiveWorkspaceView, DebriefSummary, ExcerptInterrogationArtifact, FlawSpotterArtifact,
    SandboxExerciseArtifact, SandboxRunResult, SemanticSurface, UserSubmission,
};

pub const EVENT_SCHEMA_VERSION: u16 = 1;

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposedSubskill {
    pub id: SubskillId,
    pub title: String,
    pub prerequisites: Vec<SubskillId>,
    pub prerequisite_weights: BTreeMap<SubskillId, PrerequisiteWeight>,
    #[serde(default)]
    pub initial_notes: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_anchors: Vec<ProposedSourceAnchor>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolved_anchors: Vec<SourceChunkRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MappedCurriculum {
    pub topic_id: TopicId,
    pub title: String,
    pub subskills: Vec<ProposedSubskill>,
    #[serde(default)]
    pub overview_markdown: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_scopes: Vec<SourceScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_topic: Option<TopicId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalExamItem {
    pub target_subskills: Vec<SubskillId>,
    pub prompt: String,
    pub integrative: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinalExamPlan {
    pub items: Vec<FinalExamItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub schema_version: u16,
    pub seq: EventSeq,
    pub at: DateTime<Utc>,
    pub event: DomainEvent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DomainEvent {
    SessionStarted {
        session_id: SessionId,
        topic_id: TopicId,
        topic_title: String,
        target_level: MasteryLevel,
        reveal_threshold: u8,
        initial_prompt: String,
        ambiguous_intent: bool,
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        allow_code_exercises: bool,
        #[serde(default, skip_serializing_if = "SchedulerConfig::is_default")]
        scheduler: SchedulerConfig,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        source_ids: Vec<SourceId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        source_scopes: Vec<SourceScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_topic: Option<TopicId>,
        /// Subskills of an already-placed topic entered directly in `DeepStudySession`.
        /// Legacy logs omit it and replay with an empty list.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        topic_subskills: Vec<SubskillId>,
        view: ActiveWorkspaceView,
    },
    IntentResolved {
        chosen_mastery_track: bool,
        next_phase: TrackPhase,
        view: ActiveWorkspaceView,
    },
    CurriculumMapped {
        topic_id: TopicId,
        subskill_ids: Vec<SubskillId>,
        initial_frontier: Vec<SubskillId>,
        diagnostic_target_turns: u8,
        active_subskill: SubskillId,
        view: ActiveWorkspaceView,
    },
    DiagnosticTurnRecorded {
        turn: TurnNumber,
        subskill_id: SubskillId,
        completed_diagnostic_turns: u8,
        estimates: BTreeMap<SubskillId, MasteryLevel>,
        next_phase: TrackPhase,
        view: ActiveWorkspaceView,
    },
    PlacementConfirmed {
        focus_subskill: SubskillId,
        overridden: bool,
        next_phase: TrackPhase,
        next_mode: TurnMode,
        view: ActiveWorkspaceView,
    },
    LearnerSubmitted {
        turn: TurnNumber,
        subskill_id: Option<SubskillId>,
        submission: UserSubmission,
    },
    TutorTurnCommitted {
        turn: TurnNumber,
        subskill_id: Option<SubskillId>,
        output: Box<TutorTurnOutput>,
        next_phase: TrackPhase,
        next_stage: SessionStage,
        next_mode: TurnMode,
        failed_attempts: u8,
        scaffolds_used_on_subskill: u8,
        recent_hint_turn: Option<TurnNumber>,
        view: ActiveWorkspaceView,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        awaiting_opener: bool,
    },
    DevilsAdvocateHeld {
        subskill_id: SubskillId,
        held_evidence: EvidenceRecord,
        next_mode: TurnMode,
    },
    DevilsAdvocateResolved {
        subskill_id: SubskillId,
        passed: bool,
        failed_attempts: u8,
        next_mode: TurnMode,
    },
    MasteryUpdated {
        subskill_id: SubskillId,
        before_level: MasteryLevel,
        after_level: MasteryLevel,
        evidence_added: Option<EvidenceRecord>,
        evidence_cleared: bool,
    },
    ProgressViewed {
        view: ActiveWorkspaceView,
    },
    ReturnedToStudy {
        view: ActiveWorkspaceView,
    },
    DifficultyChanged {
        difficulty: DifficultyBias,
    },
    JustTellMeInvoked {
        subskill_id: SubskillId,
        next_mode: TurnMode,
    },
    SessionPaused {
        view: ActiveWorkspaceView,
    },
    SessionResumed {
        view: ActiveWorkspaceView,
    },
    FinalAssessmentQueued {
        items: Vec<FinalExamItem>,
        next_phase: TrackPhase,
        view: ActiveWorkspaceView,
    },
    FinalAssessmentItemScored {
        item_index: usize,
        passed: bool,
        missed_subskills: Vec<SubskillId>,
    },
    TrackCompleted {
        debrief: DebriefSummary,
        view: ActiveWorkspaceView,
    },
    /// One event per touched node, explicit and implicit (FIRe) alike.
    FsrsUpdated {
        subskill_id: SubskillId,
        credit: ReviewCredit,
        before: FsrsState,
        after: FsrsState,
    },
    StudyBlockStarted {
        block: u32,
        cold_recall_queue: Vec<SubskillId>,
        frontier_targets: Vec<SubskillId>,
        view: ActiveWorkspaceView,
    },
    StageAdvanced {
        next_stage: SessionStage,
        synthesis_items: Vec<Vec<SubskillId>>,
        view: ActiveWorkspaceView,
    },
    SurpriseReviewStarted {
        target: SubskillId,
        return_mode: TurnMode,
    },
    SurpriseReviewResolved {
        target: SubskillId,
        passed: bool,
    },
    RepairPushed {
        origin: SubskillId,
        repair: SubskillId,
        restore_level: MasteryLevel,
    },
    RepairPopped {
        origin: SubskillId,
    },
    FlawSpotterPresented {
        artifact: FlawSpotterArtifact,
        view: ActiveWorkspaceView,
    },
    ExcerptInterrogationPresented {
        artifact: ExcerptInterrogationArtifact,
        view: ActiveWorkspaceView,
    },
    BlockDebriefed {
        debrief: DebriefSummary,
        view: ActiveWorkspaceView,
    },
    /// First event of a standalone review log. Deep-study replay rejects it.
    ReviewSessionStarted {
        session_id: SessionId,
        quick: bool,
        queue: Vec<SubskillId>,
        scheduler: SchedulerConfig,
        view: ActiveWorkspaceView,
    },
    ReviewItemScored {
        subskill_id: SubskillId,
        passed: bool,
    },
    ReviewSessionCompleted {
        debrief: DebriefSummary,
        view: ActiveWorkspaceView,
    },
    /// A queued review item was dropped because this session already updated its FSRS state
    /// (FIRe credit or a prerequisite check), so asking it again would record nothing.
    ReviewItemSkipped {
        subskill_id: SubskillId,
    },
    /// A stealth surprise review ended without a grade because the learner changed focus.
    /// The target keeps its FSRS schedule, so a later review picks it up.
    SurpriseReviewDeferred {
        target: SubskillId,
    },
    SandboxExercisePresented {
        artifact: SandboxExerciseArtifact,
        view: ActiveWorkspaceView,
    },
    SandboxRunRecorded {
        result: SandboxRunResult,
        submit_final: bool,
        view: ActiveWorkspaceView,
    },
    ExternalSurfaceOpened {
        surface: SemanticSurface,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sandbox_artifact: Option<SandboxExerciseArtifact>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flaw_artifact: Option<FlawSpotterArtifact>,
        view: ActiveWorkspaceView,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    StartTrack {
        session_id: SessionId,
        topic_prompt: String,
        target_level: MasteryLevel,
        reveal_threshold: u8,
        ambiguous_intent: bool,
        #[serde(default = "default_true", skip_serializing_if = "is_true")]
        allow_code_exercises: bool,
        #[serde(default, skip_serializing_if = "SchedulerConfig::is_default")]
        scheduler: SchedulerConfig,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        source_ids: Vec<SourceId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        topic_id: Option<TopicId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        source_scopes: Vec<SourceScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_topic: Option<TopicId>,
    },
    ConfirmIntent {
        mastery_track: bool,
    },
    ConfirmPlacement {
        override_focus: Option<SubskillId>,
    },
    OverrideFocus {
        subskill_id: SubskillId,
    },
    SubmitAnswer {
        submission: UserSubmission,
    },
    ShowProgress,
    ReturnToStudy,
    SetDifficulty {
        direction: DifficultyDirection,
    },
    JustTellMe,
    PauseSession,
    ResumeSession,
    StartNextBlock,
    EndBlock,
    /// Starts a standalone vault-wide review session.
    StartReview {
        session_id: SessionId,
        quick: bool,
        scheduler: SchedulerConfig,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DifficultyDirection {
    Harder,
    Easier,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuntimeEvent {
    CurriculumMapped {
        curriculum: MappedCurriculum,
    },
    TutorTurnGenerated {
        output: Box<TutorTurnOutput>,
    },
    TutorValidationFailed {
        reason: String,
        attempt: u8,
    },
    FinalExamGenerated {
        plan: FinalExamPlan,
    },
    ArtifactAuthored {
        artifact: FlawSpotterArtifact,
    },
    SandboxExerciseAuthored {
        artifact: SandboxExerciseArtifact,
    },
    ExcerptInterrogationAuthored {
        artifact: ExcerptInterrogationArtifact,
    },
    SandboxCheckCompleted {
        result: SandboxRunResult,
        submit_final: bool,
    },
    ExternalSurfaceRequested {
        surface: Box<SemanticSurface>,
        sandbox_artifact: Option<Box<SandboxExerciseArtifact>>,
        flaw_artifact: Option<Box<FlawSpotterArtifact>>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum VaultMutation {
    MergeCurriculum(MappedCurriculum),
    ApplyMasteryUpdate {
        session_id: SessionId,
        seq: EventSeq,
        subskill_id: SubskillId,
        before_level: MasteryLevel,
        after_level: MasteryLevel,
        evidence_added: Option<EvidenceRecord>,
        evidence_cleared: bool,
    },
    WriteSessionDebrief {
        session_id: SessionId,
        debrief: DebriefSummary,
    },
    ApplyFsrsUpdate {
        session_id: SessionId,
        seq: EventSeq,
        subskill_id: SubskillId,
        before: FsrsState,
        after: FsrsState,
    },
    /// Marks a topic as explicitly placed so later sessions skip CurriculumMapping and
    /// Diagnostic. Idempotent: re-applying to an already placed topic rewrites the same value.
    MarkTopicPlaced {
        topic_id: TopicId,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Effect {
    GenerateCurriculum {
        topic_id: TopicId,
        topic_prompt: String,
        target_level: MasteryLevel,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        source_ids: Vec<SourceId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        source_scopes: Vec<SourceScope>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent_topic: Option<TopicId>,
    },
    InvokeTutorAgent {
        topic_id: TopicId,
        subskill_id: Option<SubskillId>,
        phase: TrackPhase,
        turn_mode: TurnMode,
        /// Pacer stage the turn belongs to.
        stage: SessionStage,
        /// The multi-skill item during `CompressedSynthesis`, lead skill first. Empty otherwise.
        #[serde(default)]
        synthesis_targets: Vec<SubskillId>,
        /// The next diagnostic subskill, so a Diagnostic grading turn can write its question for
        /// the target the engine will ask about next.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_subskill: Option<SubskillId>,
        difficulty: DifficultyBias,
        failed_attempts: u8,
        reveal_threshold: u8,
        scaffolds_used: u8,
        validation_feedback: Option<String>,
        attempt: u8,
    },
    GenerateFinalExam {
        topic_id: TopicId,
        subskills: Vec<SubskillId>,
    },
    UpdateUiSurface {
        view: ActiveWorkspaceView,
    },
    PersistVaultMutation {
        mutation: VaultMutation,
    },
    ExtractBeliefs {
        session_id: SessionId,
        turn: TurnNumber,
        subskill_id: SubskillId,
        scratchpad: String,
        answer: String,
        misconceptions: Vec<String>,
    },
    AuthorArtifact {
        subskill_id: SubskillId,
        difficulty: DifficultyBias,
    },
    AuthorSandboxExercise {
        subskill_id: SubskillId,
        difficulty: DifficultyBias,
    },
    AuthorExcerptInterrogation {
        subskill_id: SubskillId,
        source_ids: Vec<SourceId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        source_scopes: Vec<SourceScope>,
        difficulty: DifficultyBias,
    },
    RunSandboxCheck {
        artifact: SandboxExerciseArtifact,
        submitted_artifact: String,
        submit_final: bool,
    },
}

/// Verifies that every proposed subskill binds to a candidate chunk and stamps the
/// authoritative citation and content hash from that candidate.
pub fn validate_and_stamp_grounded_curriculum(
    mut curriculum: MappedCurriculum,
    candidates: &[SourceChunk],
) -> Result<MappedCurriculum, String> {
    if candidates.is_empty() {
        return Err("cannot ground curriculum: no candidate source chunks".to_owned());
    }

    let candidate_map: BTreeMap<(SourceId, u32), &SourceChunk> = candidates
        .iter()
        .map(|chunk| ((chunk.source_id.clone(), chunk.chunk_index), chunk))
        .collect();

    let mut authoritative_sources: Vec<SourceId> = Vec::new();
    for subskill in &mut curriculum.subskills {
        if subskill.source_anchors.is_empty() {
            return Err(format!("subskill `{}` has no source anchors", subskill.id));
        }

        let mut seen = BTreeSet::new();
        let mut resolved = Vec::with_capacity(subskill.source_anchors.len());
        for anchor in &subskill.source_anchors {
            let key = (anchor.source_id.clone(), anchor.chunk_index);
            if !seen.insert(key.clone()) {
                continue;
            }
            let Some(chunk) = candidate_map.get(&key) else {
                return Err(format!(
                    "subskill `{}` anchors missing chunk {} of source `{}`",
                    subskill.id, anchor.chunk_index, anchor.source_id
                ));
            };
            if !authoritative_sources.contains(&chunk.source_id) {
                authoritative_sources.push(chunk.source_id.clone());
            }
            resolved.push(SourceChunkRef {
                source_id: chunk.source_id.clone(),
                chunk_index: chunk.chunk_index,
                citation: chunk.citation.clone(),
                content_hash: chunk.content_hash.clone(),
            });
        }
        subskill.resolved_anchors = resolved;
    }

    // Sources, scopes, and the parent book are Rust's to decide. Never trust LLM metadata.
    curriculum.sources = authoritative_sources;
    curriculum.source_scopes.clear();
    curriculum.parent_topic = None;

    Ok(curriculum)
}
