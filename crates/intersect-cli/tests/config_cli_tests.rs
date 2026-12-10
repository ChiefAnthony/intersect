//! End-to-end tests for `intersect config show|use|model`.

use std::fs;
use std::path::Path;
use std::process::{Child, Command as Process, Output, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_intersect");

/// An older vault: only HTTP providers, so `claude-code` can only come from the preset merge.
const OLD_CONFIG: &str = r#"
default_target_level = 4
desired_retention = 0.9
reveal_threshold = 2
default_provider = "anthropic"

[providers.anthropic]
protocol = "anthropic"
base_url = "https://api.anthropic.com"
api_key_env = "ANTHROPIC_API_KEY"

[models]
tutor = ""
architect = ""
extractor = ""
ingestion = ""
author = ""
"#;

fn old_vault(tmp: &TempDir) -> std::path::PathBuf {
    let vault = tmp.path().join("vault");
    fs::create_dir_all(&vault).unwrap();
    fs::write(vault.join("config.toml"), OLD_CONFIG).unwrap();
    vault
}

fn intersect(vault: &Path, args: &[&str]) -> Output {
    Process::new(BIN)
        .arg("--vault")
        .arg(vault)
        // A socket nothing listens on, so these runs use the in-process daemon.
        .arg("--daemon-socket")
        .arg(vault.join("no-daemon.sock"))
        .args(args)
        .output()
        .unwrap()
}

fn json_of(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "not json ({err}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn provider<'a>(settings: &'a Value, id: &str) -> &'a Value {
    settings["providers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap_or_else(|| panic!("provider {id} missing in {settings}"))
}

#[test]
fn config_use_then_show_json_reports_the_new_provider_and_models() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);

    let before = json_of(&intersect(&vault, &["--json", "config", "show"]));
    assert_eq!(before["default_provider"], "anthropic");
    // The old config has no claude-code entry; the preset merge supplies it.
    assert_eq!(provider(&before, "claude-code")["kind"], "cli_harness");
    assert_eq!(
        provider(&before, "claude-code")["suggested_models"],
        serde_json::json!(["sonnet", "opus", "haiku", "fable"])
    );

    let used = json_of(&intersect(
        &vault,
        &[
            "--json",
            "config",
            "use",
            "claude-code",
            "--model",
            "sonnet",
        ],
    ));
    assert_eq!(used["default_provider"], "claude-code");

    let after = json_of(&intersect(&vault, &["--json", "config", "show"]));
    assert_eq!(after["default_provider"], "claude-code");
    for role in ["tutor", "architect", "extractor", "ingestion", "author"] {
        assert_eq!(after["models"][role], "sonnet", "{role}");
    }
    let raw = fs::read_to_string(vault.join("config.toml")).unwrap();
    assert!(raw.contains("default_provider = \"claude-code\""), "{raw}");

    let one_role = json_of(&intersect(
        &vault,
        &["--json", "config", "model", "opus", "--role", "architect"],
    ));
    assert_eq!(one_role["models"]["architect"], "opus");
    assert_eq!(one_role["models"]["tutor"], "sonnet");

    let all_roles = json_of(&intersect(&vault, &["--json", "config", "model", "haiku"]));
    for role in ["tutor", "architect", "extractor", "ingestion", "author"] {
        assert_eq!(all_roles["models"][role], "haiku", "{role}");
    }
}

#[test]
fn config_use_rejects_an_unknown_provider_and_leaves_the_file_alone() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let output = intersect(&vault, &["config", "use", "no-such-provider"]);
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("unknown provider"),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(vault.join("config.toml")).unwrap(),
        OLD_CONFIG
    );
}

#[test]
fn config_show_human_output_lists_models_and_providers() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let output = intersect(&vault, &["config", "show"]);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("Default provider: anthropic"), "{text}");
    assert!(text.contains("claude-code"), "{text}");
    assert!(
        text.contains("unavailable: ANTHROPIC_API_KEY is not set")
            || std::env::var("ANTHROPIC_API_KEY").is_ok(),
        "{text}"
    );
}

fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "the daemon socket never appeared"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(100));
}

#[test]
fn config_use_goes_through_a_running_daemon() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    let socket = tmp.path().join("d.sock");
    let mut daemon: Child = Process::new(BIN)
        .args(["daemon", "--vault"])
        .arg(&vault)
        .arg("--socket")
        .arg(&socket)
        .arg("--mock")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    wait_for_socket(&socket);

    let run = |args: &[&str]| {
        Process::new(BIN)
            .arg("--daemon-socket")
            .arg(&socket)
            .args(["--mock", "--json"])
            .args(args)
            .output()
            .unwrap()
    };
    let used = json_of(&run(&["config", "use", "claude-code", "--model", "sonnet"]));
    assert_eq!(used["default_provider"], "claude-code");
    // A second client of the same daemon sees the change, and so does the file.
    let seen = json_of(&run(&["config", "show"]));
    assert_eq!(seen["default_provider"], "claude-code");
    assert_eq!(seen["models"]["tutor"], "sonnet");
    let raw = fs::read_to_string(vault.join("config.toml")).unwrap();
    assert!(raw.contains("default_provider = \"claude-code\""), "{raw}");

    let _ = daemon.kill();
    let _ = daemon.wait();
}
