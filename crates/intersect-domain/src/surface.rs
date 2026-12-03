use serde::{Deserialize, Serialize};

use crate::ids::{SourceId, SubskillId, TopicId};
use crate::session::{DifficultyBias, SessionStage, TrackPhase, TurnMode};
use crate::skill::{ConfidencePct, MasteryLevel};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceHeader {
    pub topic_id: Option<TopicId>,
    pub phase: TrackPhase,
    pub stage: SessionStage,
    pub visible_focus: Option<SubskillId>,
    pub turn_mode: TurnMode,
    pub difficulty: DifficultyBias,
    pub paused: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveWorkspaceView {
    pub header: WorkspaceHeader,
    pub surface: SemanticSurface,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSpan {
    pub start_line: u32,
    pub end_line: u32,
}

/// Engine-held FlawSpotter exercise including the answer key. The key lives only in events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlawSpotterArtifact {
    pub numbered_artifact: String,
    pub language_or_domain: String,
    pub prompt_question: String,
    pub flaw_spans: Vec<CodeSpan>,
    pub answer_explanation: String,
}

/// Pure structural check of a [`FlawSpotterArtifact`].
///
/// `numbered_artifact` format: one line per source line, written `"{n}: code"` with `n`
/// counting from 1 and no gaps (a blank source line is `"{n}:"`), joined by `\n`. A single
/// trailing newline is tolerated. Flaw spans are inclusive 1-based ranges within `1..=n`.
pub fn validate_flaw_artifact(artifact: &FlawSpotterArtifact) -> Result<(), String> {
    let lines: Vec<&str> = artifact.numbered_artifact.lines().collect();
    if lines.iter().all(|l| l.trim().is_empty()) {
        return Err("numbered_artifact is empty".into());
    }
    for (idx, line) in lines.iter().enumerate() {
        let n = idx + 1;
        let ok = line
            .strip_prefix(&format!("{n}:"))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '));
        if !ok {
            return Err(format!("line {n} must start with `{n}: `, got `{line}`"));
        }
    }
    let total = lines.len() as u32;
    if artifact.flaw_spans.is_empty() {
        return Err("flaw_spans is empty".into());
    }
    for span in &artifact.flaw_spans {
        if span.start_line < 1 || span.end_line > total || span.start_line > span.end_line {
            return Err(format!(
                "flaw span {}..={} is invalid for an artifact of {total} lines",
                span.start_line, span.end_line
            ));
        }
    }
    if artifact.prompt_question.trim().is_empty() {
        return Err("prompt_question is empty".into());
    }
    if artifact.answer_explanation.trim().is_empty() {
        return Err("answer_explanation is empty".into());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestSpec {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillMapNode {
    pub id: SubskillId,
    pub title: String,
    pub mastery_level: MasteryLevel,
    pub target_level: MasteryLevel,
    pub retrievability: f64,
    pub on_frontier: bool,
    pub active_misconceptions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillMapEdge {
    pub from: SubskillId,
    pub to: SubskillId,
    pub weight: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DebriefSummary {
    pub frontier_gains: Vec<String>,
    pub implicit_fire_refreshes: Vec<SubskillId>,
    pub newly_recorded_misconceptions: Vec<String>,
    pub summary_markdown: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SemanticSurface {
    PromptAndReasonSurface {
        prompt_markdown: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scaffold_card: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        explanation_card: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timer_seconds: Option<u32>,
        hint_locked: bool,
    },
    FlawSpotterSurface {
        numbered_artifact: String,
        language_or_domain: String,
        prompt_question: String,
    },
    SandboxExerciseSurface {
        starter_artifact: String,
        language: String,
        exercise_prompt: String,
        test_specs: Vec<TestSpec>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_runner_output: Option<String>,
    },
    ExcerptInterrogationSurface {
        source_id: SourceId,
        citation: String,
        excerpt_markdown: String,
        highlighted_anchor: String,
        question: String,
    },
    TeachBackSurface {
        target_concept: String,
        evaluation_criteria: Vec<String>,
    },
    SkillMapSurface {
        nodes: Vec<SkillMapNode>,
        edges: Vec<SkillMapEdge>,
        proposed_focus: Option<SubskillId>,
        placement_review: bool,
    },
    SessionDebriefSurface {
        debrief: DebriefSummary,
        track_completed: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UserSubmission {
    PromptAndReason {
        reasoning_scratchpad: String,
        final_answer: String,
        confidence_pct: ConfidencePct,
    },
    FlawSpotter {
        selected_spans: Vec<CodeSpan>,
        explanation: String,
        confidence_pct: ConfidencePct,
    },
    SandboxExercise {
        submitted_artifact: String,
        submit_final: bool,
        confidence_pct: ConfidencePct,
    },
    ExcerptInterrogation {
        reasoning_scratchpad: String,
        final_answer: String,
        confidence_pct: ConfidencePct,
    },
    TeachBack {
        structured_explanation: String,
        confidence_pct: ConfidencePct,
    },
}

impl UserSubmission {
    pub fn confidence_pct(&self) -> ConfidencePct {
        match self {
            Self::PromptAndReason { confidence_pct, .. }
            | Self::FlawSpotter { confidence_pct, .. }
            | Self::SandboxExercise { confidence_pct, .. }
            | Self::ExcerptInterrogation { confidence_pct, .. }
            | Self::TeachBack { confidence_pct, .. } => *confidence_pct,
        }
    }

    pub fn reasoning_and_answer(&self) -> (String, String) {
        match self {
            Self::PromptAndReason {
                reasoning_scratchpad,
                final_answer,
                ..
            }
            | Self::ExcerptInterrogation {
                reasoning_scratchpad,
                final_answer,
                ..
            } => (reasoning_scratchpad.clone(), final_answer.clone()),
            Self::FlawSpotter {
                selected_spans,
                explanation,
                ..
            } => (
                format!("spans: {:?}", selected_spans),
                explanation.clone(),
            ),
            Self::SandboxExercise {
                submitted_artifact, ..
            } => (String::new(), submitted_artifact.clone()),
            Self::TeachBack {
                structured_explanation,
                ..
            } => (String::new(), structured_explanation.clone()),
        }
    }
}
