use std::collections::VecDeque;

use intersect_agents::{
    AnthropicClient, CliHarnessClient, CompletionRequest, CurriculumArchitect, GroundingPolicy,
    LiveSocraticTutor, LlmProvider, MockLlmProvider, OpenAiCompatibleClient, ProviderRegistry,
    TutorPromptParams, strip_json_fence,
};
use intersect_domain::{DifficultyBias, MasteryLevel, SkillDag, TopicId, TrackPhase, TurnMode};
use intersect_memory::{HarnessKind, VaultConfig, WireProtocol};

#[test]
fn resolves_all_harness_and_cloud_provider_presets() {
    let cfg = VaultConfig::default();
    assert_eq!(cfg.default_provider, "opencode-cli");

    let oc_cli = ProviderRegistry::resolve_config(&cfg, Some("opencode-cli")).unwrap();
    assert_eq!(oc_cli.config.protocol, WireProtocol::CliHarness);
    assert_eq!(oc_cli.config.harness, Some(HarnessKind::Opencode));

    let agy = ProviderRegistry::resolve_config(&cfg, Some("agy")).unwrap();
    assert_eq!(agy.config.protocol, WireProtocol::CliHarness);
    assert_eq!(agy.config.harness, Some(HarnessKind::Agy));

    let cc = ProviderRegistry::resolve_config(&cfg, Some("claude-code")).unwrap();
    assert_eq!(cc.config.protocol, WireProtocol::CliHarness);
    assert_eq!(cc.config.harness, Some(HarnessKind::ClaudeCode));

    let codex = ProviderRegistry::resolve_config(&cfg, Some("codex")).unwrap();
    assert_eq!(codex.config.protocol, WireProtocol::CliHarness);
    assert_eq!(codex.config.harness, Some(HarnessKind::Codex));

    let anthropic = ProviderRegistry::resolve_config(&cfg, Some("anthropic")).unwrap();
    assert_eq!(anthropic.config.protocol, WireProtocol::Anthropic);
    assert_eq!(anthropic.config.base_url, "https://api.anthropic.com");
    assert_eq!(anthropic.config.api_key_env, "ANTHROPIC_API_KEY");

    let openai = ProviderRegistry::resolve_config(&cfg, Some("openai")).unwrap();
    assert_eq!(openai.config.protocol, WireProtocol::OpenAiCompatible);
    assert_eq!(openai.config.base_url, "https://api.openai.com/v1");

    let opencode = ProviderRegistry::resolve_config(&cfg, Some("opencode")).unwrap();
    assert_eq!(opencode.config.base_url, "https://opencode.ai/zen/v1");
    assert_eq!(opencode.config.api_key_env, "OPENCODE_API_KEY");

    let openrouter = ProviderRegistry::resolve_config(&cfg, Some("openrouter")).unwrap();
    assert_eq!(openrouter.config.base_url, "https://openrouter.ai/api/v1");
    assert_eq!(openrouter.config.api_key_env, "OPENROUTER_API_KEY");
}

#[test]
fn builds_harness_args_and_parses_opencode_and_claude_json_output() {
    let req = CompletionRequest {
        model: "opencode/deepseek-v4.1-flash-free".into(),
        static_system_prefix: "System".into(),
        dynamic_prompt: "Prompt".into(),
        max_tokens: 512,
        effort: None,
    };

    let oc_args = CliHarnessClient::build_command_args(HarnessKind::Opencode, &req);
    assert_eq!(&oc_args[0..4], &["run", "--archived", "--format", "json"]);
    assert_eq!(&oc_args[4..6], &["-m", "opencode/deepseek-v4.1-flash-free"]);

    let cc_args = CliHarnessClient::build_command_args(HarnessKind::ClaudeCode, &req);
    assert!(cc_args.contains(&"--no-session-persistence".to_owned()));
    assert!(cc_args.contains(&"--system-prompt".to_owned()));

    let oc_ndjson = concat!(
        "{\"type\":\"step_start\",\"part\":{\"type\":\"step-start\"}}\n",
        "{\"type\":\"text\",\"part\":{\"type\":\"text\",\"text\":\"{\\\"ok\\\": true}\"}}\n",
        "{\"type\":\"step_finish\",\"part\":{\"type\":\"step-finish\"}}\n"
    );
    assert_eq!(
        CliHarnessClient::parse_harness_output(HarnessKind::Opencode, oc_ndjson).unwrap(),
        "{\"ok\": true}"
    );

    let claude_json = "{\"type\":\"result\",\"result\":\"{\\\"ok\\\": true}\"}";
    assert_eq!(
        CliHarnessClient::parse_harness_output(HarnessKind::ClaudeCode, claude_json).unwrap(),
        "{\"ok\": true}"
    );
}

#[test]
fn claude_code_headless_args_skip_local_settings_hooks_and_mcp() {
    let req = req_with_model("claude-sonnet-5-5");
    let cc = CliHarnessClient::build_command_args(HarnessKind::ClaudeCode, &req);

    assert!(
        cc.windows(2).any(|w| w == ["--setting-sources", ""]),
        "--setting-sources must be empty so local settings do not load: {cc:?}"
    );
    assert!(
        cc.iter().any(|a| a == "--strict-mcp-config"),
        "--strict-mcp-config must be present: {cc:?}"
    );
    assert!(
        cc.iter().any(|a| a == "--disable-slash-commands"),
        "--disable-slash-commands must be present: {cc:?}"
    );

    assert_eq!(&cc[0..2], &["-p", "--output-format"]);
    assert_eq!(&cc[2..4], &["json", "--tools"]);
    assert_eq!(&cc[4..5], &[""]);
    assert!(cc.windows(2).any(|w| w == ["--system-prompt", "System"]));
    assert!(cc.windows(2).any(|w| w == ["--model", "claude-sonnet-5-5"]));
    assert!(cc.iter().any(|a| a == "--no-session-persistence"), "{cc:?}");
    assert_eq!(cc.last().map(String::as_str), Some("Prompt"));

    for harness in [HarnessKind::Opencode, HarnessKind::Agy, HarnessKind::Codex] {
        let args = CliHarnessClient::build_command_args(harness, &req);
        assert!(
            !args.iter().any(|a| a == "--setting-sources"),
            "{harness:?} must not gain --setting-sources: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a == "--strict-mcp-config"),
            "{harness:?} must not gain --strict-mcp-config: {args:?}"
        );
    }

    let agy = CliHarnessClient::build_command_args(HarnessKind::Agy, &req);
    assert!(
        agy.iter().any(|a| a == "--disable-slash-commands"),
        "--disable-slash-commands pre-exists on Agy and must stay: {agy:?}"
    );
}

#[test]
fn formats_anthropic_cache_control_and_openai_payloads() {
    let req = CompletionRequest {
        model: "claude-sonnet-4-5".into(),
        static_system_prefix: "Socratic rules prefix".into(),
        dynamic_prompt: "Turn tail".into(),
        max_tokens: 512,
        effort: None,
    };

    let anth_body = AnthropicClient::build_request_body(&req);
    assert_eq!(
        anth_body
            .pointer("/system/0/cache_control/type")
            .and_then(|v| v.as_str()),
        Some("ephemeral")
    );
    assert_eq!(
        anth_body.pointer("/system/0/text").and_then(|v| v.as_str()),
        Some("Socratic rules prefix")
    );

    let oai_body = OpenAiCompatibleClient::build_request_body(&req);
    assert_eq!(
        oai_body
            .pointer("/response_format/type")
            .and_then(|v| v.as_str()),
        Some("json_object")
    );
    assert_eq!(
        oai_body
            .pointer("/messages/0/role")
            .and_then(|v| v.as_str()),
        Some("system")
    );
}

#[test]
fn strips_markdown_json_fences() {
    let fenced = "```json\n{\"ok\": true}\n```";
    assert_eq!(strip_json_fence(fenced), "{\"ok\": true}");
}

#[tokio::test]
async fn mock_architect_and_tutor_produce_valid_domain_payloads() {
    let mock = MockLlmProvider::new();
    let topic = TopicId::new("raft-consensus").unwrap();

    let arch = CurriculumArchitect::new(&mock, "mock-architect");
    let curr = arch
        .map_curriculum(&topic, "Raft Consensus", MasteryLevel::INDEPENDENT, None)
        .await
        .unwrap();
    assert_eq!(curr.subskills.len(), 4);

    let tutor = LiveSocraticTutor::new(&mock, "mock-tutor");
    let dag = SkillDag::new();
    let exchanges = VecDeque::new();
    let turn = tutor
        .next_turn(
            &dag,
            &[],
            &exchanges,
            &TutorPromptParams {
                topic_id: &topic,
                subskill_id: Some(&curr.subskills[0].id),
                phase: TrackPhase::Diagnostic,
                turn_mode: TurnMode::Normal,
                difficulty: DifficultyBias::Standard,
                failed_attempts: 0,
                reveal_threshold: 2,
                scaffolds_used: 0,
                latest_submission: None,
                validation_feedback: None,
                stage: intersect_domain::SessionStage::FrontierClimb,
                synthesis_targets: &[],
                flaw_key: None,
                sandbox_result: None,
                excerpt_context: None,
                current_question: None,
                next_subskill: None,
                grounding: GroundingPolicy::Unsourced,
            },
        )
        .await
        .unwrap();
    assert!(turn.scaffold_markdown.is_none());
    assert!(turn.explanation_markdown.is_none());
    assert!(!turn.question.is_empty());
}

fn req_with_model(model: &str) -> CompletionRequest {
    CompletionRequest {
        model: model.into(),
        static_system_prefix: "System".into(),
        dynamic_prompt: "Prompt".into(),
        max_tokens: 512,
        effort: None,
    }
}

#[test]
fn default_config_leaves_models_to_the_provider() {
    let cfg = VaultConfig::default();
    assert!(cfg.models.tutor.is_empty());
    assert!(cfg.models.architect.is_empty());
    assert!(cfg.models.extractor.is_empty());
    assert!(cfg.models.ingestion.is_empty());
    assert!(cfg.models.author.is_empty());
}

#[test]
fn default_model_is_resolved_per_provider() {
    let cfg = VaultConfig::default();
    let req = req_with_model(&cfg.models.tutor);

    let oc = CliHarnessClient::build_command_args(HarnessKind::Opencode, &req);
    assert_eq!(&oc[4..6], &["-m", "opencode/deepseek-v4.1-flash-free"]);

    for harness in [
        HarnessKind::ClaudeCode,
        HarnessKind::Codex,
        HarnessKind::Agy,
    ] {
        let args = CliHarnessClient::build_command_args(harness, &req);
        assert!(
            !args.iter().any(|a| a == "-m" || a == "--model"),
            "{harness:?} must not receive a model flag by default: {args:?}"
        );
    }

    let body = AnthropicClient::build_request_body(&req);
    assert_eq!(body["model"], "claude-sonnet-5-5");

    // An explicit model still wins everywhere.
    let explicit = req_with_model("custom-model");
    let args = CliHarnessClient::build_command_args(HarnessKind::ClaudeCode, &explicit);
    assert!(args.windows(2).any(|w| w == ["--model", "custom-model"]));
    assert_eq!(
        AnthropicClient::build_request_body(&explicit)["model"],
        "custom-model"
    );
}

#[tokio::test]
async fn openai_compatible_requires_a_model() {
    let client = OpenAiCompatibleClient::new("http://127.0.0.1:1", "key");
    let err = client.complete(&req_with_model("")).await.unwrap_err();
    assert!(err.to_string().contains("no model configured"), "{err}");
}

#[cfg(unix)]
#[tokio::test]
async fn hung_harness_times_out_with_a_clear_error() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-harness");
    std::fs::write(&script, "#!/bin/sh\nexec sleep 10\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let client = CliHarnessClient::new(HarnessKind::ClaudeCode, script.to_string_lossy())
        .with_timeout(Duration::from_millis(200));
    let started = Instant::now();
    let err = client.complete(&req_with_model("")).await.unwrap_err();

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "did not time out promptly"
    );
    let msg = err.to_string();
    assert!(msg.contains("timed out"), "{msg}");
    assert!(msg.contains("fake-harness"), "{msg}");
}
