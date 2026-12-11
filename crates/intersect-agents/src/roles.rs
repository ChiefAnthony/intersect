use std::collections::{BTreeSet, VecDeque};

use serde::{Deserialize, Serialize};

use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, DifficultyBias, ExcerptInterrogationArtifact,
    FinalExamPlan, FlawSpotterArtifact, MappedCurriculum, MasteryLevel, SandboxExerciseArtifact,
    SkillDag, SourceChunk, SourceId, StudyLanguage, SubskillId, TopicId, TurnExchange,
    TutorTurnOutput, validate_and_stamp_grounded_curriculum, validate_excerpt_against_chunk,
};

use crate::prompt::{
    GroundingPolicy, TutorPromptParams, assemble_architect_prompt, assemble_author_prompt,
    assemble_excerpt_author_prompt, assemble_extractor_prompt, assemble_final_exam_prompt,
    assemble_sandbox_author_prompt, assemble_tutor_prompt,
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
    let Some(lang) = code_language(&extension) else {
        return content.to_owned();
    };
    format!("```{lang}\n{content}\n```")
}

fn code_language(extension: &str) -> Option<&str> {
    Some(match extension {
        "rs" => "rust",
        "py" => "python",
        "ts" => "typescript",
        "js" | "mjs" | "cjs" => "javascript",
        "kt" | "kts" => "kotlin",
        "cs" => "csharp",
        "cc" | "cpp" | "cxx" | "hpp" | "hxx" => "cpp",
        "c" | "h" => "c",
        "sh" | "bash" | "zsh" => "bash",
        "yml" => "yaml",
        "tsx" | "jsx" | "go" | "java" | "rb" | "php" | "swift" | "scala" | "lua" | "sql"
        | "toml" | "yaml" | "json" | "ex" | "exs" | "hs" | "ml" | "clj" | "zig" => extension,
        _ => return None,
    })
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

struct RoleClient<'a> {
    provider: &'a dyn LlmProvider,
    model: String,
    effort: Option<String>,
    study_language: StudyLanguage,
}

impl<'a> RoleClient<'a> {
    fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
        Self {
            provider,
            model: model.into(),
            effort: None,
            study_language: StudyLanguage::English,
        }
    }

    fn set_effort(&mut self, effort: &str) {
        let effort = effort.trim();
        self.effort = (!effort.is_empty()).then(|| effort.to_owned());
    }

    async fn complete_json<T: serde::de::DeserializeOwned>(
        &self,
        static_system_prefix: String,
        dynamic_prompt: String,
        max_tokens: u32,
        label: &str,
    ) -> Result<T, AgentError> {
        let resp = self
            .provider
            .complete(&CompletionRequest {
                model: self.model.clone(),
                static_system_prefix,
                dynamic_prompt,
                max_tokens,
                effort: self.effort.clone(),
            })
            .await?;
        let cleaned = strip_json_fence(&resp.content);
        serde_json::from_str(&cleaned)
            .map_err(|e| AgentError::Parse(format!("invalid {label} JSON: {e} (raw: {cleaned})")))
    }
}

fn closed_source_passages<'a>(
    grounding: GroundingPolicy<'a>,
    context: &str,
) -> Result<&'a [SourceChunk], AgentError> {
    match grounding {
        GroundingPolicy::Unsourced => Ok(&[]),
        GroundingPolicy::ClosedSource { passages: [] } => Err(AgentError::Config(format!(
            "closed-source {context} requires at least one verified source passage"
        ))),
        GroundingPolicy::ClosedSource { passages } => Ok(passages),
    }
}

macro_rules! define_role {
    ($name:ident) => {
        pub struct $name<'a> {
            client: RoleClient<'a>,
        }

        impl<'a> $name<'a> {
            pub fn new(provider: &'a dyn LlmProvider, model: impl Into<String>) -> Self {
                Self {
                    client: RoleClient::new(provider, model),
                }
            }

            /// Reasoning effort for every call this role makes; blank leaves the provider default.
            pub fn with_effort(mut self, effort: &str) -> Self {
                self.client.set_effort(effort);
                self
            }

            pub fn with_study_language(mut self, study_language: StudyLanguage) -> Self {
                self.client.study_language = study_language;
                self
            }
        }
    };
}

define_role!(CurriculumArchitect);

impl<'a> CurriculumArchitect<'a> {
    /// Maps a curriculum, optionally grounding every subskill in verified source excerpts.
    /// An empty `ClosedSource` slice fails closed instead of degrading to pretrained knowledge.
    pub async fn map_curriculum_with_grounding(
        &self,
        topic_id: &TopicId,
        topic_prompt: &str,
        target_level: MasteryLevel,
        grounding: GroundingPolicy<'_>,
        validation_feedback: Option<&str>,
    ) -> Result<MappedCurriculum, AgentError> {
        let source_excerpts = closed_source_passages(grounding, "curriculum mapping")?;
        let (static_system_prefix, dynamic_prompt, rendered_excerpts) = assemble_architect_prompt(
            topic_id,
            topic_prompt,
            target_level,
            source_excerpts,
            validation_feedback,
            self.client.study_language,
        );
        let curriculum: MappedCurriculum = self
            .client
            .complete_json(
                static_system_prefix,
                dynamic_prompt,
                2048,
                "MappedCurriculum",
            )
            .await?;
        if source_excerpts.is_empty() {
            return Ok(curriculum);
        }
        validate_and_stamp_grounded_curriculum(curriculum, &rendered_excerpts).map_err(|error| {
            AgentError::Parse(format!(
                "grounded curriculum failed source-anchor validation: {error}"
            ))
        })
    }

    pub async fn generate_final_exam_with_grounding(
        &self,
        topic_id: &TopicId,
        subskills: &[SubskillId],
        grounding: GroundingPolicy<'_>,
    ) -> Result<FinalExamPlan, AgentError> {
        closed_source_passages(grounding, "final exam generation")?;
        let (static_system_prefix, dynamic_prompt) =
            assemble_final_exam_prompt(topic_id, subskills, grounding, self.client.study_language);
        self.client
            .complete_json(static_system_prefix, dynamic_prompt, 2048, "FinalExamPlan")
            .await
    }
}

define_role!(LiveSocraticTutor);

impl<'a> LiveSocraticTutor<'a> {
    pub async fn next_turn(
        &self,
        dag: &SkillDag,
        beliefs: &[BeliefRecord],
        exchanges: &VecDeque<TurnExchange>,
        params: &TutorPromptParams<'_>,
    ) -> Result<TutorTurnOutput, AgentError> {
        closed_source_passages(params.grounding, "tutoring")?;
        let (static_system_prefix, dynamic_prompt) =
            assemble_tutor_prompt(dag, beliefs, exchanges, params, self.client.study_language);
        self.client
            .complete_json(
                static_system_prefix,
                dynamic_prompt,
                1024,
                "TutorTurnOutput",
            )
            .await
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

define_role!(MemoryBeliefExtractor);

impl<'a> MemoryBeliefExtractor<'a> {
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
            self.client.study_language,
        );
        let mut extraction: BeliefExtraction = self
            .client
            .complete_json(
                static_system_prefix,
                dynamic_prompt,
                1024,
                "BeliefExtraction",
            )
            .await?;
        let known: BTreeSet<&BeliefId> = existing_beliefs.iter().map(|b| &b.id).collect();
        extraction.resolves.retain(|id| known.contains(id));
        extraction.resolves.dedup();
        Ok(extraction)
    }
}

define_role!(ExerciseAuthor);

impl<'a> ExerciseAuthor<'a> {
    /// Authors one artifact. Does not validate it; callers retry using [`intersect_domain::validate_flaw_artifact`].
    pub async fn author_flaw_spotter_with_grounding_and_feedback(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        grounding: GroundingPolicy<'_>,
        validation_feedback: Option<&str>,
    ) -> Result<FlawSpotterArtifact, AgentError> {
        closed_source_passages(grounding, "FlawSpotter authoring")?;
        let (static_system_prefix, dynamic_prompt) = assemble_author_prompt(
            dag,
            subskill_id,
            difficulty,
            grounding,
            validation_feedback,
            self.client.study_language,
        );
        self.client
            .complete_json(
                static_system_prefix,
                dynamic_prompt,
                2048,
                "FlawSpotterArtifact",
            )
            .await
    }

    /// Authors one sandbox exercise. Callers validate with [`intersect_domain::validate_sandbox_artifact`].
    pub async fn author_sandbox_exercise_with_grounding_and_feedback(
        &self,
        dag: &SkillDag,
        subskill_id: &SubskillId,
        difficulty: DifficultyBias,
        grounding: GroundingPolicy<'_>,
        validation_feedback: Option<&str>,
    ) -> Result<SandboxExerciseArtifact, AgentError> {
        closed_source_passages(grounding, "sandbox authoring")?;
        let (static_system_prefix, dynamic_prompt) = assemble_sandbox_author_prompt(
            dag,
            subskill_id,
            difficulty,
            grounding,
            validation_feedback,
            self.client.study_language,
        );
        self.client
            .complete_json(
                static_system_prefix,
                dynamic_prompt,
                2048,
                "SandboxExerciseArtifact",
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
        let (static_system_prefix, dynamic_prompt) = assemble_excerpt_author_prompt(
            topic_id,
            subskill_id,
            difficulty,
            candidates,
            validation_feedback,
            self.client.study_language,
        );
        let proposal: ExcerptAuthorProposal = self
            .client
            .complete_json(
                static_system_prefix,
                dynamic_prompt,
                1024,
                "ExcerptInterrogation proposal",
            )
            .await?;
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
