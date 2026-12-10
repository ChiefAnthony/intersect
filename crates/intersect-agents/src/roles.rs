use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, DifficultyBias, FinalExamPlan, FlawSpotterArtifact,
    MappedCurriculum, MasteryLevel, SandboxExerciseArtifact, SkillDag, SourceChunk, SubskillId,
    TopicId, TurnExchange, TutorTurnOutput,
};

use crate::prompt::{
    TutorPromptParams, assemble_architect_prompt, assemble_author_prompt_with_feedback,
    assemble_extractor_prompt, assemble_final_exam_prompt,
    assemble_sandbox_author_prompt_with_feedback, assemble_tutor_prompt,
};
use crate::provider::{AgentError, CompletionRequest, LlmProvider};

/// Renders a chunk for the excerpt artifact. Code chunks get a fenced block tagged by
/// extension; Markdown and PDF chunks are already readable as-is.
pub fn format_chunk_excerpt_markdown(chunk: &SourceChunk) -> String {
    let content = chunk.content.trim_end();
    let Some(extension) = chunk
        .file_path
        .as_deref()
        .and_then(|path| std::path::Path::new(path).extension())
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
    else {
        return content.to_owned();
    };
    if !is_code_extension(&extension) {
        return content.to_owned();
    }
    format!("```{}\n{content}\n```", code_language(&extension))
}

fn is_code_extension(extension: &str) -> bool {
    matches!(
        extension,
        "rs" | "py"
            | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "go"
            | "java"
            | "kt"
            | "kts"
            | "c"
            | "h"
            | "cc"
            | "cpp"
            | "cxx"
            | "hpp"
            | "hxx"
            | "cs"
            | "rb"
            | "php"
            | "swift"
            | "scala"
            | "lua"
            | "sh"
            | "bash"
            | "zsh"
            | "sql"
            | "toml"
            | "yaml"
            | "yml"
            | "json"
            | "ex"
            | "exs"
            | "hs"
            | "ml"
            | "clj"
            | "zig"
    )
}

fn code_language(extension: &str) -> &str {
    match extension {
        "rs" => "rust",
        "py" => "python",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "jsx",
        "kt" | "kts" => "kotlin",
        "cs" => "csharp",
        "cc" | "cpp" | "cxx" | "hpp" | "hxx" => "cpp",
        "c" | "h" => "c",
        "sh" | "bash" | "zsh" => "bash",
        "yml" => "yaml",
        other => other,
    }
}

pub fn strip_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    // Take the first complete JSON object that starts at any `{`, ignoring fences and
    // any prose (including stray braces) before or after it.
    for (start, _) in trimmed.match_indices('{') {
        let mut stream =
            serde_json::Deserializer::from_str(&trimmed[start..]).into_iter::<serde_json::Value>();
        if let Some(Ok(_)) = stream.next() {
            return &trimmed[start..start + stream.byte_offset()];
        }
    }
    trimmed
}

pub struct CurriculumArchitect<'a> {
    provider: &'a dyn LlmProvider,
    model: String,
}

impl<'a> CurriculumArchitect<'a> {
    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
        }
    }

    pub async fn map_curriculum(
        &self,
        topic_id: &TopicId,
        topic_prompt: &str,
        target_level: MasteryLevel,
        validation_feedback: Option<&str>,
    ) -> Result<MappedCurriculum, AgentError> {
        let (static_system_prefix, dynamic_prompt) =
            assemble_architect_prompt(topic_id, topic_prompt, target_level, validation_feedback);
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid MappedCurriculum JSON: {e} (raw: {cleaned})"
            ))
        })
    }

    pub async fn generate_final_exam(
        &self,
        topic_id: &TopicId,
        subskills: &[SubskillId],
    ) -> Result<FinalExamPlan, AgentError> {
        let (static_system_prefix, dynamic_prompt) =
            assemble_final_exam_prompt(topic_id, subskills);
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(cleaned).map_err(|e| {
            AgentError::Parse(format!("invalid FinalExamPlan JSON: {e} (raw: {cleaned})"))
        })
    }
}

pub struct LiveSocraticTutor<'a> {
    provider: &'a dyn LlmProvider,
    model: String,
}

impl<'a> LiveSocraticTutor<'a> {
    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
        }
    }

    pub async fn next_turn(
        &self,
        dag: &SkillDag,
        beliefs: &[BeliefRecord],
        exchanges: &VecDeque<TurnExchange>,
        params: &TutorPromptParams<'_>,
    ) -> Result<TutorTurnOutput, AgentError> {
        let (static_system_prefix, dynamic_prompt) =
            assemble_tutor_prompt(dag, beliefs, exchanges, params);
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 1024,
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid TutorTurnOutput JSON: {e} (raw: {cleaned})"
            ))
        })
    }
}

/// A belief proposed by the extractor. The caller assigns the deterministic id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedBelief {
    pub proposition: String,
    pub reasoning_pattern: String,
    pub status: BeliefStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BeliefExtraction {
    #[serde(default)]
    pub beliefs: Vec<ExtractedBelief>,
    /// Ids of existing beliefs this answer resolves; unknown ids are dropped by the extractor.
    #[serde(default)]
    pub resolves: Vec<BeliefId>,
}

pub struct MemoryBeliefExtractor<'a> {
    provider: &'a dyn LlmProvider,
    model: String,
}

impl<'a> MemoryBeliefExtractor<'a> {
    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
        }
    }

    pub async fn extract(
        &self,
        subskill_id: &SubskillId,
        question: &str,
        scratchpad: &str,
        final_answer: &str,
        verdict_misconceptions: &[String],
        existing_beliefs: &[BeliefRecord],
    ) -> Result<BeliefExtraction, AgentError> {
        let (static_system_prefix, dynamic_prompt) = assemble_extractor_prompt(
            subskill_id,
            question,
            scratchpad,
            final_answer,
            verdict_misconceptions,
            existing_beliefs,
        );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 1024,
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        let mut extraction: BeliefExtraction = serde_json::from_str(cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid BeliefExtraction JSON: {e} (raw: {cleaned})"
            ))
        })?;
        let known: BTreeSet<&BeliefId> = existing_beliefs.iter().map(|b| &b.id).collect();
        extraction.resolves.retain(|id| known.contains(id));
        extraction.resolves.dedup();
        Ok(extraction)
    }
}

pub struct ExerciseAuthor<'a> {
    provider: &'a dyn LlmProvider,
    model: String,
}

impl<'a> ExerciseAuthor<'a> {
    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
        }
    }

    /// Authors one artifact. Does not validate it; callers retry using [`intersect_domain::validate_flaw_artifact`].
    pub async fn author_flaw_spotter(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
    ) -> Result<FlawSpotterArtifact, AgentError> {
        self.author_flaw_spotter_with_feedback(dag, subskill_id, difficulty, None)
            .await
    }

    pub async fn author_flaw_spotter_with_feedback(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        validation_feedback: Option<&str>,
    ) -> Result<FlawSpotterArtifact, AgentError> {
        let (static_system_prefix, dynamic_prompt) =
            assemble_author_prompt_with_feedback(dag, subskill_id, difficulty, validation_feedback);
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid FlawSpotterArtifact JSON: {e} (raw: {cleaned})"
            ))
        })
    }

    /// Authors one sandbox exercise. Callers validate with [`intersect_domain::validate_sandbox_artifact`].
    pub async fn author_sandbox_exercise(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
    ) -> Result<SandboxExerciseArtifact, AgentError> {
        self.author_sandbox_exercise_with_feedback(dag, subskill_id, difficulty, None)
            .await
    }

    pub async fn author_sandbox_exercise_with_feedback(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        validation_feedback: Option<&str>,
    ) -> Result<SandboxExerciseArtifact, AgentError> {
        let (static_system_prefix, dynamic_prompt) = assemble_sandbox_author_prompt_with_feedback(
            dag,
            subskill_id,
            difficulty,
            validation_feedback,
        );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid SandboxExerciseArtifact JSON: {e} (raw: {cleaned})"
            ))
        })
    }
}
