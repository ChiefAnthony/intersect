pub mod prompt;
pub mod provider;
pub mod roles;

pub use prompt::{
    TutorPromptParams, assemble_architect_prompt, assemble_final_exam_prompt,
    assemble_tutor_prompt,
};
pub use provider::{
    AgentError, AnthropicClient, CliHarnessClient, CompletionRequest, CompletionResponse,
    LlmProvider, MockLlmProvider, OpenAiCompatibleClient, ProviderRegistry, ResolvedProvider,
};
pub use roles::{CurriculumArchitect, LiveSocraticTutor, strip_json_fence};
