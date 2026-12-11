pub mod embedder;
pub mod models;
pub mod pi;
pub mod prompt;
pub mod provider;
pub mod roles;

pub use embedder::{
    EMBEDDING_BATCH_SIZE, Embedder, EmbedderRegistry, HashEmbedder, OpenAiCompatibleEmbedder,
    batch_texts,
};
pub use prompt::{
    CLOSED_SOURCE_RULE, GroundingPolicy, LANGUAGE_RULE, MATH_RULE, TutorPromptParams,
    assemble_architect_prompt, assemble_author_prompt, assemble_excerpt_author_prompt,
    assemble_extractor_prompt, assemble_final_exam_prompt, assemble_sandbox_author_prompt,
    assemble_tutor_prompt,
};
pub use provider::{
    AgentError, AnthropicClient, CliHarnessClient, CompletionRequest, CompletionResponse,
    LlmProvider, MockLlmProvider, OpenAiCompatibleClient, ProviderRegistry, ResolvedProvider,
    SwappableProvider, UnavailableProvider, mock_flaw_artifact_json,
};
pub use roles::{
    BeliefExtraction, CurriculumArchitect, ExerciseAuthor, ExtractedBelief, LiveSocraticTutor,
    MemoryBeliefExtractor, format_chunk_excerpt_markdown, strip_json_fence,
};
// The artifact validators live in the domain so the engine can use them without agents.
pub use intersect_domain::{validate_flaw_artifact, validate_sandbox_artifact};
