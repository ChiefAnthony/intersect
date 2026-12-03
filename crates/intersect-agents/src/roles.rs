use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, DifficultyBias, FinalExamPlan, FlawSpotterArtifact,
    MappedCurriculum, MasteryLevel, SkillDag, SubskillId, TopicId, TurnExchange, TutorTurnOutput,
};

use crate::prompt::{
    TutorPromptParams, assemble_architect_prompt, assemble_author_prompt,
    assemble_extractor_prompt, assemble_final_exam_prompt, assemble_tutor_prompt,
};
use crate::provider::{AgentError, CompletionRequest, LlmProvider};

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

    /// Authors one artifact. Does not validate it; callers retry using [`validate_flaw_artifact`].
    pub async fn author_flaw_spotter(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
    ) -> Result<FlawSpotterArtifact, AgentError> {
        let (static_system_prefix, dynamic_prompt) =
            assemble_author_prompt(dag, subskill_id, difficulty);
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
