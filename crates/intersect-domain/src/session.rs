use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::ids::{SubskillId, TurnNumber};
use crate::skill::{CheckKind, ConfidencePct};
use crate::surface::SemanticSurface;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackPhase {
    IntentGuard,
    CurriculumMapping,
    Diagnostic,
    PlacementReview,
    DeepStudySession,
    FinalAssessment,
    Completed,
    /// Standalone vault-wide review session.
    Review,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStage {
    ColdRecall,
    FrontierClimb,
    CompressedSynthesis,
    Debrief,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnMode {
    Normal,
    MicroScaffold,
    DevilsAdvocate,
    ForcedRetest,
    SurpriseReview,
    PrereqCheck,
    TeachBack,
    EdgeCaseProbe,
    JustTellMe,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DifficultyBias {
    Easier,
    #[default]
    Standard,
    Harder,
}

impl DifficultyBias {
    pub const fn harder(self) -> Self {
        match self {
            Self::Easier => Self::Standard,
            Self::Standard | Self::Harder => Self::Harder,
        }
    }

    pub const fn easier(self) -> Self {
        match self {
            Self::Harder => Self::Standard,
            Self::Standard | Self::Easier => Self::Easier,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictKind {
    Correct,
    Partial,
    Vague,
    Incorrect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssessmentVerdict {
    pub verdict: VerdictKind,
    pub check_kind: CheckKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation_of_gap: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspected_weak_prereq: Option<SubskillId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub detected_misconceptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TutorTurnOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<AssessmentVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaffold_markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explanation_markdown: Option<String>,
    pub question: String,
    pub surface: SemanticSurface,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnExchange {
    pub turn: TurnNumber,
    pub subskill_id: Option<SubskillId>,
    pub question: String,
    pub reasoning_scratchpad: String,
    pub final_answer: String,
    pub confidence_pct: ConfidencePct,
    pub verdict: Option<VerdictKind>,
    pub at: DateTime<Utc>,
}
