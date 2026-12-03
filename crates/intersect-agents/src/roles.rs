use std::collections::VecDeque;

use intersect_domain::{
    BeliefRecord, FinalExamPlan, MappedCurriculum, MasteryLevel, SkillDag, SubskillId, TopicId,
    TurnExchange, TutorTurnOutput,
};

use crate::prompt::{
    TutorPromptParams, assemble_architect_prompt, assemble_final_exam_prompt,
    assemble_tutor_prompt,
};
use crate::provider::{AgentError, CompletionRequest, LlmProvider};

pub fn strip_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```json")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```")
        && let Some(inner) = rest.strip_suffix("```")
    {
        return inner.trim();
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && start < end
    {
        return &trimmed[start..=end];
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
            AgentError::Parse(format!("invalid MappedCurriculum JSON: {e} (raw: {cleaned})"))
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
            AgentError::Parse(format!("invalid TutorTurnOutput JSON: {e} (raw: {cleaned})"))
        })
    }
}
