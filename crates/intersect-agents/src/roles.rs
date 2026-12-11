use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, DifficultyBias, ExcerptInterrogationArtifact,
    FinalExamPlan, FlawSpotterArtifact, MappedCurriculum, MasteryLevel, SandboxExerciseArtifact,
    SkillDag, SourceChunk, SourceId, StudyLanguage, SubskillId, TopicId, TurnExchange,
    TutorTurnOutput, validate_and_stamp_grounded_curriculum, validate_excerpt_against_chunk,
};

use crate::prompt::{
    GroundingPolicy, TutorPromptParams,
    assemble_architect_prompt_with_rendered_sources_with_language,
    assemble_author_prompt_with_grounding_and_feedback_and_language,
    assemble_excerpt_author_prompt_with_feedback_and_language,
    assemble_extractor_prompt_with_language,
    assemble_final_exam_prompt_with_grounding_and_language,
    assemble_sandbox_author_prompt_with_grounding_and_feedback_and_language,
    assemble_tutor_prompt_with_language,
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

/// The first complete JSON object in a model's reply, with its LaTeX escapes repaired.
pub fn strip_json_fence(raw: &str) -> String {
    let repaired = repair_latex_escapes(raw);
    let trimmed = repaired.trim();
    // Take the first complete JSON object that starts at any `{`, ignoring fences and
    // any prose (including stray braces) before or after it.
    for (start, _) in trimmed.match_indices('{') {
        let mut stream =
            serde_json::Deserializer::from_str(&trimmed[start..]).into_iter::<serde_json::Value>();
        if let Some(Ok(_)) = stream.next() {
            return trimmed[start..start + stream.byte_offset()].to_owned();
        }
    }
    trimmed.to_owned()
}

/// Doubles the backslashes a model forgot to. `"$\sqrt{x}$"` is not JSON, and worse,
/// `"$\frac{a}{b}$"` is: `\f` is a form feed, so the fraction would silently lose its name.
/// An escape that is valid JSON is left alone unless it spells a LaTeX command.
fn repair_latex_escapes(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    let mut in_math = false;
    while let Some(at) = rest.find(['\\', '$', '"']) {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        if !tail.starts_with('\\') {
            // A quote ends any string, and so any math in it.
            in_math = tail.starts_with('$') && !in_math;
            out.push_str(&tail[..1]);
            rest = &tail[1..];
            continue;
        }
        let after = &tail[1..];
        let word_len = after
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(after.len());
        let word = &after[..word_len];
        let keep = match after.chars().next() {
            Some('"' | '\\' | '/') => true,
            Some('u') => {
                after.len() >= 5 && after.as_bytes()[1..5].iter().all(u8::is_ascii_hexdigit)
            }
            Some('b' | 'f' | 'r' | 't') => !LATEX_COMMANDS.contains(&word),
            // `\n` is common in prose, where a word starting "e" or "u" may follow it.
            Some('n') => !(in_math && LATEX_N_COMMANDS.contains(&word)),
            _ => false,
        };
        if keep {
            let len = 1 + after.chars().next().map_or(0, char::len_utf8);
            out.push_str(&tail[..len]);
            rest = &tail[len..];
        } else {
            out.push_str("\\\\");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// LaTeX commands that begin like a JSON escape other than `\n`.
const LATEX_COMMANDS: &[&str] = &[
    "bar",
    "because",
    "begin",
    "beta",
    "big",
    "bigcap",
    "bigcup",
    "bigg",
    "bigl",
    "bigr",
    "binom",
    "bmod",
    "boldsymbol",
    "bot",
    "boxed",
    "bullet",
    "flat",
    "forall",
    "frac",
    "rangle",
    "rbrace",
    "rceil",
    "rfloor",
    "rho",
    "right",
    "rightarrow",
    "rightleftharpoons",
    "rm",
    "tan",
    "tanh",
    "tau",
    "text",
    "textbf",
    "textit",
    "tfrac",
    "therefore",
    "theta",
    "tilde",
    "times",
    "to",
    "top",
    "triangle",
];
const LATEX_N_COMMANDS: &[&str] = &[
    "nabla",
    "natural",
    "ne",
    "nearrow",
    "neg",
    "neq",
    "ngeq",
    "ni",
    "nleq",
    "nmid",
    "not",
    "notin",
    "nparallel",
    "nu",
];

pub struct CurriculumArchitect<'a> {
    provider: &'a dyn LlmProvider,
    model: String,
    effort: Option<String>,
    study_language: StudyLanguage,
}

impl<'a> CurriculumArchitect<'a> {
    /// Reasoning effort for every call this role makes; blank leaves the provider default.
    pub fn with_effort(mut self, effort: &str) -> Self {
        let effort = effort.trim();
        self.effort = (!effort.is_empty()).then(|| effort.to_owned());
        self
    }

    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            effort: None,
            study_language: StudyLanguage::English,
        }
    }

    pub fn with_study_language(mut self, study_language: StudyLanguage) -> Self {
        self.study_language = study_language;
        self
    }

    pub async fn map_curriculum(
        &self,
        topic_id: &TopicId,
        topic_prompt: &str,
        target_level: MasteryLevel,
        validation_feedback: Option<&str>,
    ) -> Result<MappedCurriculum, AgentError> {
        self.map_curriculum_with_grounding(
            topic_id,
            topic_prompt,
            target_level,
            GroundingPolicy::Unsourced,
            validation_feedback,
        )
        .await
    }

    /// Maps the curriculum while grounding every subskill in the retrieved source excerpts.
    /// An empty excerpt list fails closed instead of degrading to pretrained knowledge.
    pub async fn map_curriculum_with_sources(
        &self,
        topic_id: &TopicId,
        topic_prompt: &str,
        target_level: MasteryLevel,
        source_excerpts: &[SourceChunk],
        validation_feedback: Option<&str>,
    ) -> Result<MappedCurriculum, AgentError> {
        self.map_curriculum_with_grounding(
            topic_id,
            topic_prompt,
            target_level,
            GroundingPolicy::ClosedSource {
                passages: source_excerpts,
            },
            validation_feedback,
        )
        .await
    }

    pub async fn map_curriculum_with_grounding(
        &self,
        topic_id: &TopicId,
        topic_prompt: &str,
        target_level: MasteryLevel,
        grounding: GroundingPolicy<'_>,
        validation_feedback: Option<&str>,
    ) -> Result<MappedCurriculum, AgentError> {
        let source_excerpts = match grounding {
            GroundingPolicy::Unsourced => &[][..],
            GroundingPolicy::ClosedSource { passages } => {
                if passages.is_empty() {
                    return Err(AgentError::Config(
                        "closed-source curriculum mapping requires at least one verified source passage"
                            .into(),
                    ));
                }
                passages
            }
        };
        let (static_system_prefix, dynamic_prompt, rendered_excerpts) =
            assemble_architect_prompt_with_rendered_sources_with_language(
                topic_id,
                topic_prompt,
                target_level,
                source_excerpts,
                validation_feedback,
                self.study_language,
            );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        let curriculum: MappedCurriculum = serde_json::from_str(&cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid MappedCurriculum JSON: {e} (raw: {cleaned})"
            ))
        })?;
        if source_excerpts.is_empty() {
            return Ok(curriculum);
        }
        validate_and_stamp_grounded_curriculum(curriculum, &rendered_excerpts).map_err(|error| {
            AgentError::Parse(format!(
                "grounded curriculum failed source-anchor validation: {error}"
            ))
        })
    }

    pub async fn generate_final_exam(
        &self,
        topic_id: &TopicId,
        subskills: &[SubskillId],
    ) -> Result<FinalExamPlan, AgentError> {
        self.generate_final_exam_with_grounding(topic_id, subskills, GroundingPolicy::Unsourced)
            .await
    }

    pub async fn generate_final_exam_with_grounding(
        &self,
        topic_id: &TopicId,
        subskills: &[SubskillId],
        grounding: GroundingPolicy<'_>,
    ) -> Result<FinalExamPlan, AgentError> {
        if let GroundingPolicy::ClosedSource { passages } = grounding
            && passages.is_empty()
        {
            return Err(AgentError::Config(
                "closed-source final exam generation requires at least one verified source passage"
                    .into(),
            ));
        }
        let (static_system_prefix, dynamic_prompt) =
            assemble_final_exam_prompt_with_grounding_and_language(
                topic_id,
                subskills,
                grounding,
                self.study_language,
            );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(&cleaned).map_err(|e| {
            AgentError::Parse(format!("invalid FinalExamPlan JSON: {e} (raw: {cleaned})"))
        })
    }
}

pub struct LiveSocraticTutor<'a> {
    provider: &'a dyn LlmProvider,
    model: String,
    effort: Option<String>,
    study_language: StudyLanguage,
}

impl<'a> LiveSocraticTutor<'a> {
    /// Reasoning effort for every call this role makes; blank leaves the provider default.
    pub fn with_effort(mut self, effort: &str) -> Self {
        let effort = effort.trim();
        self.effort = (!effort.is_empty()).then(|| effort.to_owned());
        self
    }

    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            effort: None,
            study_language: StudyLanguage::English,
        }
    }

    pub fn with_study_language(mut self, study_language: StudyLanguage) -> Self {
        self.study_language = study_language;
        self
    }

    pub async fn next_turn(
        &self,
        dag: &SkillDag,
        beliefs: &[BeliefRecord],
        exchanges: &VecDeque<TurnExchange>,
        params: &TutorPromptParams<'_>,
    ) -> Result<TutorTurnOutput, AgentError> {
        if let GroundingPolicy::ClosedSource { passages } = params.grounding
            && passages.is_empty()
        {
            return Err(AgentError::Config(
                "closed-source tutoring requires at least one verified source passage".into(),
            ));
        }
        let (static_system_prefix, dynamic_prompt) = assemble_tutor_prompt_with_language(
            dag,
            beliefs,
            exchanges,
            params,
            self.study_language,
        );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 1024,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(&cleaned).map_err(|e| {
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
    effort: Option<String>,
    study_language: StudyLanguage,
}

impl<'a> MemoryBeliefExtractor<'a> {
    /// Reasoning effort for every call this role makes; blank leaves the provider default.
    pub fn with_effort(mut self, effort: &str) -> Self {
        let effort = effort.trim();
        self.effort = (!effort.is_empty()).then(|| effort.to_owned());
        self
    }

    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            effort: None,
            study_language: StudyLanguage::English,
        }
    }

    pub fn with_study_language(mut self, study_language: StudyLanguage) -> Self {
        self.study_language = study_language;
        self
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
        let (static_system_prefix, dynamic_prompt) = assemble_extractor_prompt_with_language(
            subskill_id,
            question,
            scratchpad,
            final_answer,
            verdict_misconceptions,
            existing_beliefs,
            self.study_language,
        );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 1024,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        let mut extraction: BeliefExtraction = serde_json::from_str(&cleaned).map_err(|e| {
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
    effort: Option<String>,
    study_language: StudyLanguage,
}

impl<'a> ExerciseAuthor<'a> {
    /// Reasoning effort for every call this role makes; blank leaves the provider default.
    pub fn with_effort(mut self, effort: &str) -> Self {
        let effort = effort.trim();
        self.effort = (!effort.is_empty()).then(|| effort.to_owned());
        self
    }

    pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            effort: None,
            study_language: StudyLanguage::English,
        }
    }

    pub fn with_study_language(mut self, study_language: StudyLanguage) -> Self {
        self.study_language = study_language;
        self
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
        self.author_flaw_spotter_with_grounding_and_feedback(
            dag,
            subskill_id,
            difficulty,
            GroundingPolicy::Unsourced,
            validation_feedback,
        )
        .await
    }

    pub async fn author_flaw_spotter_with_grounding(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        grounding: GroundingPolicy<'_>,
    ) -> Result<FlawSpotterArtifact, AgentError> {
        self.author_flaw_spotter_with_grounding_and_feedback(
            dag,
            subskill_id,
            difficulty,
            grounding,
            None,
        )
        .await
    }

    pub async fn author_flaw_spotter_with_grounding_and_feedback(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        grounding: GroundingPolicy<'_>,
        validation_feedback: Option<&str>,
    ) -> Result<FlawSpotterArtifact, AgentError> {
        if let GroundingPolicy::ClosedSource { passages } = grounding
            && passages.is_empty()
        {
            return Err(AgentError::Config(
                "closed-source FlawSpotter authoring requires at least one verified source passage"
                    .into(),
            ));
        }
        let (static_system_prefix, dynamic_prompt) =
            assemble_author_prompt_with_grounding_and_feedback_and_language(
                dag,
                subskill_id,
                difficulty,
                grounding,
                validation_feedback,
                self.study_language,
            );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(&cleaned).map_err(|e| {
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
        self.author_sandbox_exercise_with_grounding_and_feedback(
            dag,
            subskill_id,
            difficulty,
            GroundingPolicy::Unsourced,
            validation_feedback,
        )
        .await
    }

    pub async fn author_sandbox_exercise_with_grounding(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        grounding: GroundingPolicy<'_>,
    ) -> Result<SandboxExerciseArtifact, AgentError> {
        self.author_sandbox_exercise_with_grounding_and_feedback(
            dag,
            subskill_id,
            difficulty,
            grounding,
            None,
        )
        .await
    }

    pub async fn author_sandbox_exercise_with_grounding_and_feedback(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        grounding: GroundingPolicy<'_>,
        validation_feedback: Option<&str>,
    ) -> Result<SandboxExerciseArtifact, AgentError> {
        if let GroundingPolicy::ClosedSource { passages } = grounding
            && passages.is_empty()
        {
            return Err(AgentError::Config(
                "closed-source sandbox authoring requires at least one verified source passage"
                    .into(),
            ));
        }
        let (static_system_prefix, dynamic_prompt) =
            assemble_sandbox_author_prompt_with_grounding_and_feedback_and_language(
                dag,
                subskill_id,
                difficulty,
                grounding,
                validation_feedback,
                self.study_language,
            );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 2048,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(&cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid SandboxExerciseArtifact JSON: {e} (raw: {cleaned})"
            ))
        })
    }

    /// Authors one excerpt interrogation against the supplied authoritative chunks.
    pub async fn author_excerpt_interrogation(
        &self,
        topic_id: &TopicId,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        candidates: &[SourceChunk],
    ) -> Result<ExcerptInterrogationArtifact, AgentError> {
        self.author_excerpt_interrogation_with_feedback(
            topic_id,
            subskill_id,
            difficulty,
            candidates,
            None,
        )
        .await
    }

    /// The LLM picks a candidate and writes the anchor, question, and rubric. Rust then stamps
    /// `source_id`, `citation`, and `excerpt_markdown` from that chunk and rejects any artifact
    /// whose anchor is not verbatim in it.
    pub async fn author_excerpt_interrogation_with_feedback(
        &self,
        topic_id: &TopicId,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        candidates: &[SourceChunk],
        validation_feedback: Option<&str>,
    ) -> Result<ExcerptInterrogationArtifact, AgentError> {
        if candidates.is_empty() {
            return Err(AgentError::Parse(
                "cannot author an ExcerptInterrogation without candidate source chunks".into(),
            ));
        }
        let (static_system_prefix, dynamic_prompt) =
            assemble_excerpt_author_prompt_with_feedback_and_language(
                topic_id,
                subskill_id,
                difficulty,
                candidates,
                validation_feedback,
                self.study_language,
            );
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens: 1024,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        let proposal: ExcerptAuthorProposal = serde_json::from_str(&cleaned).map_err(|e| {
            AgentError::Parse(format!(
                "invalid ExcerptInterrogation proposal JSON: {e} (raw: {cleaned})"
            ))
        })?;
        let chunk = {
            let mut matches = candidates.iter().filter(|chunk| {
                chunk.chunk_index == proposal.chunk_index
                    && proposal
                        .source_id
                        .as_ref()
                        .is_none_or(|source_id| &chunk.source_id == source_id)
            });
            let selected = match &proposal.source_id {
                Some(source_id) => {
                    format!(
                        "source_id `{source_id}` chunk_index {}",
                        proposal.chunk_index
                    )
                }
                None => format!("chunk_index {} with no source_id", proposal.chunk_index),
            };
            match (matches.next(), matches.next()) {
                (Some(chunk), None) => chunk,
                (Some(_), Some(_)) => {
                    return Err(AgentError::Parse(format!(
                        "excerpt_author selected {selected}, which is ambiguous across candidates; \
                         include the candidate's source_id"
                    )));
                }
                (None, _) => {
                    return Err(AgentError::Parse(format!(
                        "excerpt_author selected {selected}, which is not among the {} candidate chunks",
                        candidates.len()
                    )));
                }
            }
        };
        let artifact = ExcerptInterrogationArtifact {
            source_id: chunk.source_id.clone(),
            chunk_index: chunk.chunk_index,
            citation: chunk.citation.clone(),
            excerpt_markdown: format_chunk_excerpt_markdown(chunk),
            highlighted_anchor: proposal.highlighted_anchor.trim().to_owned(),
            question: proposal.question.trim().to_owned(),
            grounding_rubric: proposal.grounding_rubric.trim().to_owned(),
        };
        validate_excerpt_against_chunk(&artifact, chunk).map_err(|error| {
            AgentError::Parse(format!(
                "excerpt_author produced an invalid interrogation: {error}"
            ))
        })?;
        Ok(artifact)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ExcerptAuthorProposal {
    #[serde(default)]
    source_id: Option<SourceId>,
    chunk_index: u32,
    highlighted_anchor: String,
    question: String,
    grounding_rubric: String,
}
