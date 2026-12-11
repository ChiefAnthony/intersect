//! `PiRpcClient` against a fake `pi` that speaks the RPC protocol from a shell script.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use intersect_agents::pi::PiRpcClient;
use intersect_agents::{AgentError, CompletionRequest, LlmProvider};
use tempfile::TempDir;

/// Replies with how many prompts this session has seen, plus the model and thinking level.
/// Words in the prompt pick a behaviour: CRASH (once), HANG, FAIL, RETRY, DIALOG.
const FAKE_PI: &str = r##"#!/bin/sh
dir=$(dirname "$0")
echo start >> "$dir/starts"
echo "$@" > "$dir/args"
turns=0; model=home/default; level=off
say() { printf '%s\n' "$1"; }
message() { say "{\"type\":\"message_end\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"thinking\",\"thinking\":\"secret\"},{\"type\":\"text\",\"text\":\"$1\"}],\"stopReason\":\"stop\"}}"; }
failure() { say '{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"529 overloaded"}}'; }
field() { printf '%s' "$line" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$dir/log"
  id=$(field id); type=$(field type)
  ok="{\"id\":\"$id\",\"type\":\"response\",\"success\":true,\"data\":{}}"
  case "$type" in
    get_state) say "{\"id\":\"$id\",\"type\":\"response\",\"success\":true,\"data\":{\"model\":{\"provider\":\"home\",\"id\":\"default\"},\"thinkingLevel\":\"off\"}}" ;;
    get_available_models) say "{\"id\":\"$id\",\"type\":\"response\",\"success\":true,\"data\":{\"models\":[{\"provider\":\"a\",\"id\":\"b/c\"}]}}" ;;
    new_session) turns=0; say "not json"; say "$ok" ;;
    set_model)
      model="$(field provider)/$(field modelId)"
      if [ "$model" = bogus/x ]; then say "{\"id\":\"$id\",\"type\":\"response\",\"success\":false,\"error\":\"Model not found: bogus/x\"}"
      else say "$ok"; fi ;;
    set_thinking_level) level=$(field level); say "$ok" ;;
    prompt)
      turns=$((turns + 1))
      case "$line" in
        *CRASH*) if [ ! -e "$dir/crashed" ]; then touch "$dir/crashed"; echo "boom" >&2; exit 3; fi ;;
      esac
      case "$line" in *HANG*) sleep 30 ;; esac
      printf '%s\r\n' "$ok"
      say '{"type":"message_end","message":{"role":"user","content":[{"type":"text","text":"echo"}]}}'
      case "$line" in
        *DIALOG*) say '{"type":"extension_ui_request","id":"ui-1","method":"confirm","title":"?"}'
          IFS= read -r line; printf '%s\n' "$line" >> "$dir/log" ;;
      esac
      case "$line" in
        *FAIL*) failure ;;
        *RETRY*) failure; say '{"type":"agent_end"}'; message "second try" ;;
        *) message "turns=$turns model=$model level=$level $(printf 'a\342\200\250b')" ;;
      esac
      say '{"type":"agent_end"}'
      say '{"type":"agent_settled"}' ;;
  esac
done
touch "$dir/closed"
"##;

struct Fake {
    dir: TempDir,
    binary: PathBuf,
}

impl Fake {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let binary = dir.path().join("pi");
        fs::write(&binary, FAKE_PI).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir, binary }
    }

    fn client(&self) -> PiRpcClient {
        PiRpcClient::new(self.binary.to_string_lossy())
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.dir.path().join(name)).unwrap_or_default()
    }

    fn starts(&self) -> usize {
        self.read("starts").lines().count()
    }
}

fn request(prompt: &str, model: &str, effort: Option<&str>) -> CompletionRequest {
    CompletionRequest {
        model: model.into(),
        static_system_prefix: "ROLE".into(),
        dynamic_prompt: prompt.into(),
        max_tokens: 100,
        effort: effort.map(str::to_owned),
    }
}

async fn ask(client: &PiRpcClient, req: CompletionRequest) -> Result<String, AgentError> {
    client.complete(&req).await.map(|reply| reply.content)
}

#[tokio::test]
async fn a_call_returns_only_the_assistant_text_and_turns_the_coding_agent_off() {
    let fake = Fake::new();
    let reply = ask(&fake.client(), request("hi", "", None)).await.unwrap();
    assert_eq!(reply, "turns=1 model=home/default level=off a\u{2028}b");
    let args = fake.read("args");
    for flag in ["--mode rpc", "--no-session", "--no-tools", "--no-approve"] {
        assert!(args.contains(flag), "{flag}: {args}");
    }
    assert!(fake.read("log").contains(r#"ROLE\n\n---\n\nhi"#));
}

#[tokio::test]
async fn calls_share_one_process_but_never_a_conversation_model_or_effort() {
    let fake = Fake::new();
    let client = fake.client();
    let first = ask(&client, request("one", "anthropic/opus/5", Some("high"))).await;
    assert!(
        first
            .unwrap()
            .starts_with("turns=1 model=anthropic/opus/5 level=high")
    );
    let second = ask(&client, request("two", "", None)).await;
    assert!(
        second
            .unwrap()
            .starts_with("turns=1 model=home/default level=off")
    );
    assert_eq!(fake.starts(), 1);
}

#[tokio::test]
async fn concurrent_calls_take_turns() {
    let fake = Fake::new();
    let client = Arc::new(fake.client());
    let calls = ["a/1", "b/2", "c/3"].map(|model| {
        let client = Arc::clone(&client);
        tokio::spawn(async move { (model, ask(&client, request("x", model, None)).await) })
    });
    for call in calls {
        let (model, reply) = call.await.unwrap();
        let reply = reply.unwrap();
        assert!(
            reply.starts_with(&format!("turns=1 model={model} ")),
            "{reply}"
        );
    }
    assert_eq!(fake.starts(), 1);
}

#[tokio::test]
async fn a_process_that_dies_between_calls_is_restarted_for_the_call_that_finds_out() {
    let fake = Fake::new();
    let client = fake.client();
    ask(&client, request("warm up", "", None)).await.unwrap();
    let reply = ask(&client, request("CRASH", "", None)).await.unwrap();
    assert!(reply.starts_with("turns=1"));
    assert_eq!(fake.starts(), 2);
}

#[tokio::test]
async fn a_fresh_process_that_dies_is_an_error_and_the_next_call_recovers() {
    let fake = Fake::new();
    let client = fake.client();
    match ask(&client, request("CRASH", "", None)).await.unwrap_err() {
        AgentError::HarnessFailed { status, stderr, .. } => {
            assert_eq!(status, Some(3));
            assert_eq!(stderr, "boom");
        }
        other => panic!("{other}"),
    }
    assert!(ask(&client, request("again", "", None)).await.is_ok());
    assert_eq!(fake.starts(), 2);
}

#[tokio::test]
async fn a_call_that_hangs_times_out_and_does_not_poison_the_next() {
    let fake = Fake::new();
    let client = fake.client().with_timeout(Duration::from_secs(1));
    let error = ask(&client, request("HANG", "", None)).await.unwrap_err();
    assert!(
        matches!(error, AgentError::HarnessTimeout { .. }),
        "{error}"
    );
    let reply = ask(&client, request("next", "", None)).await.unwrap();
    assert!(reply.starts_with("turns=1"));
}

#[tokio::test]
async fn errors_are_reported_and_leave_the_process_usable() {
    let fake = Fake::new();
    let client = fake.client();
    let error = ask(&client, request("hi", "bogus/x", None)).await;
    assert!(error.unwrap_err().to_string().contains("Model not found"));
    let error = ask(&client, request("hi", "no-slash", None)).await;
    assert!(error.unwrap_err().to_string().contains("provider/model"));
    match ask(&client, request("FAIL", "", None)).await.unwrap_err() {
        AgentError::HarnessReported(reason) => assert_eq!(reason, "529 overloaded"),
        other => panic!("{other}"),
    }
    let reply = ask(&client, request("RETRY", "", None)).await.unwrap();
    assert_eq!(reply, "second try", "the answer is the one it settles on");
    assert_eq!(fake.starts(), 1);
}

#[tokio::test]
async fn an_extension_dialog_is_dismissed() {
    let fake = Fake::new();
    ask(&fake.client(), request("DIALOG", "", None))
        .await
        .unwrap();
    assert!(fake.read("log").contains(r#""cancelled":true"#));
}

#[tokio::test]
async fn dropping_the_client_lets_the_process_exit() {
    let fake = Fake::new();
    let client = fake.client();
    ask(&client, request("hi", "", None)).await.unwrap();
    drop(client);
    for _ in 0..100 {
        if fake.dir.path().join("closed").exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the process outlived its client");
}

#[tokio::test]
async fn it_lists_the_models_pi_can_use() {
    let fake = Fake::new();
    let models = fake.client().available_models().await.unwrap();
    assert_eq!(models[0]["id"], "b/c");
}

/// `cargo test -p intersect-agents --test pi_rpc_tests -- --ignored`: needs a signed-in `pi`.
#[tokio::test]
#[ignore = "calls the installed pi"]
async fn live_smoke() {
    let client = PiRpcClient::new("pi");
    for word in ["PONG", "PING"] {
        let prompt = format!("Reply with exactly the word {word}.");
        let reply = ask(&client, request(&prompt, "", Some("low")))
            .await
            .unwrap();
        assert_eq!(reply.trim(), word);
    }
}
