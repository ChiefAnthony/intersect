use serde::{Deserialize, Serialize};

use crate::ids::{SourceId, SubskillId, TopicId};
use crate::session::{DifficultyBias, SessionStage, TrackPhase, TurnMode, VerdictKind};
use crate::skill::{ConfidencePct, MasteryLevel};
use crate::source::SourceChunk;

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

/// The verdict and gap line shown after an assessed answer. Omitted from views that carry no
/// assessment, so M1-M7 logs and protocol fixtures stay byte-identical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnFeedback {
    pub verdict: VerdictKind,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveWorkspaceView {
    pub header: WorkspaceHeader,
    pub surface: SemanticSurface,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_feedback: Option<TurnFeedback>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxLanguage {
    Rust,
    Python,
    Sql,
    Math,
}

impl SandboxLanguage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Sql => "sql",
            Self::Math => "math",
        }
    }
}

impl std::fmt::Display for SandboxLanguage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for SandboxLanguage {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "rust" | "rs" => Ok(Self::Rust),
            "python" | "py" => Ok(Self::Python),
            "sql" | "sqlite" => Ok(Self::Sql),
            "math" => Ok(Self::Math),
            other => Err(format!("unsupported sandbox language `{other}`")),
        }
    }
}

/// Engine-held sandbox exercise including hidden tests and reference solution.
/// Hidden fields live only in session events and state, never in `ActiveWorkspaceView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxExerciseArtifact {
    pub language: SandboxLanguage,
    pub starter_artifact: String,
    pub exercise_prompt: String,
    pub test_specs: Vec<TestSpec>,
    pub test_code: String,
    pub reference_solution: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRunResult {
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub summary: String,
}

/// Pure structural check of a [`SandboxExerciseArtifact`].
pub fn validate_sandbox_artifact(artifact: &SandboxExerciseArtifact) -> Result<(), String> {
    if artifact.starter_artifact.trim().is_empty() {
        return Err("starter_artifact is empty".into());
    }
    if artifact.exercise_prompt.trim().is_empty() {
        return Err("exercise_prompt is empty".into());
    }
    if artifact.test_specs.is_empty() {
        return Err("test_specs is empty".into());
    }
    for (idx, spec) in artifact.test_specs.iter().enumerate() {
        if spec.name.trim().is_empty() {
            return Err(format!("test_specs[{idx}].name is empty"));
        }
        if spec.description.trim().is_empty() {
            return Err(format!("test_specs[{idx}].description is empty"));
        }
    }
    if artifact.test_code.trim().is_empty() {
        return Err("test_code is empty".into());
    }
    if artifact.reference_solution.trim().is_empty() {
        return Err("reference_solution is empty".into());
    }
    Ok(())
}

/// Engine-held excerpt interrogation item including the hidden grading rubric.
/// `grounding_rubric` stays in session events and state, never in `ActiveWorkspaceView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcerptInterrogationArtifact {
    pub source_id: SourceId,
    pub chunk_index: u32,
    pub citation: String,
    pub excerpt_markdown: String,
    pub highlighted_anchor: String,
    pub question: String,
    pub grounding_rubric: String,
}

/// Where `anchor` sits in the Markdown `source`, as written. Runs of whitespace in the anchor
/// match any run in the source, so a line wrapped in the excerpt still matches.
fn find_anchor(source: &str, anchor: &str) -> Option<std::ops::Range<usize>> {
    let mut words = anchor.split_whitespace();
    let first = words.next()?;
    let rest: Vec<&str> = words.collect();
    source.match_indices(first).find_map(|(start, _)| {
        let mut end = start + first.len();
        for word in &rest {
            let tail = &source[end..];
            let gap = tail.len() - tail.trim_start().len();
            if gap == 0 || !tail[gap..].starts_with(word) {
                return None;
            }
            end += gap + word.len();
        }
        Some(start..end)
    })
}

/// Pure structural check of an [`ExcerptInterrogationArtifact`].
pub fn validate_excerpt_artifact_structure(
    artifact: &ExcerptInterrogationArtifact,
) -> Result<(), String> {
    if artifact.citation.trim().is_empty() {
        return Err("citation is empty".into());
    }
    if artifact.excerpt_markdown.trim().is_empty() {
        return Err("excerpt_markdown is empty".into());
    }
    if artifact.highlighted_anchor.trim().is_empty() {
        return Err("highlighted_anchor is empty".into());
    }
    if artifact.question.trim().is_empty() {
        return Err("question is empty".into());
    }
    if artifact.grounding_rubric.trim().is_empty() {
        return Err("grounding_rubric is empty".into());
    }
    if find_anchor(&artifact.excerpt_markdown, &artifact.highlighted_anchor).is_none() {
        return Err(format!(
            "highlighted_anchor `{}` does not occur in excerpt_markdown",
            artifact.highlighted_anchor
        ));
    }
    Ok(())
}

/// Check an artifact against the authoritative [`SourceChunk`] it claims to interrogate.
pub fn validate_excerpt_against_chunk(
    artifact: &ExcerptInterrogationArtifact,
    chunk: &SourceChunk,
) -> Result<(), String> {
    if artifact.source_id != chunk.source_id {
        return Err(format!(
            "artifact source_id `{}` does not match chunk source_id `{}`",
            artifact.source_id, chunk.source_id
        ));
    }
    if artifact.chunk_index != chunk.chunk_index {
        return Err(format!(
            "artifact chunk_index {} does not match chunk chunk_index {}",
            artifact.chunk_index, chunk.chunk_index
        ));
    }
    if artifact.citation != chunk.citation {
        return Err(format!(
            "artifact citation `{}` does not match chunk citation `{}`",
            artifact.citation, chunk.citation
        ));
    }
    validate_excerpt_artifact_structure(artifact)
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
            } => (format!("spans: {:?}", selected_spans), explanation.clone()),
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
