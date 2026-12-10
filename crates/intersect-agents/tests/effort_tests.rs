//! Reasoning effort per request: how each provider receives it, and that an empty effort leaves
//! every request exactly as it was before effort existed.

use intersect_agents::{
    AnthropicClient, CliHarnessClient, CompletionRequest, OpenAiCompatibleClient,
};
use intersect_memory::HarnessKind;
use serde_json::json;

fn request(model: &str, effort: Option<&str>) -> CompletionRequest {
    CompletionRequest {
        model: model.into(),
        static_system_prefix: "SYSTEM".into(),
        dynamic_prompt: "PROMPT".into(),
        max_tokens: 64,
        effort: effort.map(str::to_owned),
    }
}

fn strings(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

#[test]
fn claude_code_args_without_effort_are_unchanged() {
    for effort in [None, Some("")] {
        let req = request("opus", effort);
        assert_eq!(
            CliHarnessClient::build_command_args(HarnessKind::ClaudeCode, &req),
            strings(&[
                "-p",
                "--output-format",
                "json",
                "--tools",
                "",
                "--no-session-persistence",
                "--setting-sources",
                "",
                "--strict-mcp-config",
                "--disable-slash-commands",
                "--system-prompt",
                "SYSTEM",
                "--model",
                "opus",
                "PROMPT",
            ])
        );
    }
}

#[test]
fn claude_code_passes_effort_before_the_prompt() {
    let args = CliHarnessClient::build_command_args(
        HarnessKind::ClaudeCode,
        &request("haiku", Some("low")),
    );
    assert_eq!(
        args[args.len() - 5..],
        strings(&["--model", "haiku", "--effort", "low", "PROMPT"])
    );
}

#[test]
fn agy_args_without_effort_are_unchanged_and_with_effort_gain_the_flag() {
    assert_eq!(
        CliHarnessClient::build_command_args(HarnessKind::Agy, &request("m", None)),
        strings(&[
            "-p",
            "--output-format",
            "json",
            "--disable-slash-commands",
            "--model",
            "m",
            "SYSTEM\n\n---\n\nPROMPT",
        ])
    );
    assert_eq!(
        CliHarnessClient::build_command_args(HarnessKind::Agy, &request("m", Some("high"))),
        strings(&[
            "-p",
            "--output-format",
            "json",
            "--disable-slash-commands",
            "--model",
            "m",
            "--effort",
            "high",
            "SYSTEM\n\n---\n\nPROMPT",
        ])
    );
}

#[test]
fn codex_args_without_effort_are_unchanged_and_with_effort_set_the_reasoning_key() {
    assert_eq!(
        CliHarnessClient::build_command_args(HarnessKind::Codex, &request("m", None)),
        strings(&[
            "exec",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--json",
            "-m",
            "m",
            "SYSTEM\n\n---\n\nPROMPT",
        ])
    );
    assert_eq!(
        CliHarnessClient::build_command_args(HarnessKind::Codex, &request("m", Some("medium"))),
        strings(&[
            "exec",
            "--ephemeral",
            "--skip-git-repo-check",
            "--sandbox",
            "read-only",
            "--json",
            "-m",
            "m",
            "-c",
            "model_reasoning_effort=\"medium\"",
            "SYSTEM\n\n---\n\nPROMPT",
        ])
    );
}

#[test]
fn opencode_args_ignore_effort() {
    assert_eq!(
        CliHarnessClient::build_command_args(HarnessKind::Opencode, &request("a/b", None)),
        CliHarnessClient::build_command_args(HarnessKind::Opencode, &request("a/b", Some("high")))
    );
}

#[test]
fn anthropic_body_carries_effort_in_output_config_only_when_set() {
    let plain = AnthropicClient::build_request_body(&request("claude-opus-5-5", None));
    assert!(plain.get("output_config").is_none(), "{plain}");
    let with = AnthropicClient::build_request_body(&request("claude-opus-5-5", Some("high")));
    assert_eq!(with["output_config"], json!({ "effort": "high" }));
}

#[test]
fn openai_compatible_body_carries_reasoning_effort_only_when_set() {
    let plain = OpenAiCompatibleClient::build_request_body(&request("gpt", None));
    assert!(plain.get("reasoning_effort").is_none(), "{plain}");
    let with = OpenAiCompatibleClient::build_request_body(&request("gpt", Some("low")));
    assert_eq!(with["reasoning_effort"], "low");
}

#[test]
fn claude_reporting_an_error_in_its_json_is_an_error_not_an_answer() {
    let raw = r#"{"type":"result","is_error":true,"result":"This model does not support the effort parameter."}"#;
    let err = CliHarnessClient::parse_harness_output(HarnessKind::ClaudeCode, raw).unwrap_err();
    assert!(
        err.to_string()
            .contains("This model does not support the effort parameter."),
        "{err}"
    );
    let fine = r#"{"type":"result","is_error":false,"result":"hi"}"#;
    assert_eq!(
        CliHarnessClient::parse_harness_output(HarnessKind::ClaudeCode, fine).unwrap(),
        "hi"
    );
}

#[test]
fn a_failed_harness_run_explains_itself_from_stderr_or_else_stdout() {
    assert_eq!(
        CliHarnessClient::failure_detail("bad flag\n", "ignored"),
        "bad flag"
    );
    assert_eq!(
        CliHarnessClient::failure_detail(
            "  ",
            r#"{"is_error":true,"result":"effort is not supported by this model"}"#
        ),
        "effort is not supported by this model"
    );
    assert_eq!(
        CliHarnessClient::failure_detail("", "plain words\n"),
        "plain words"
    );
    assert_eq!(CliHarnessClient::failure_detail("", ""), "");
}
