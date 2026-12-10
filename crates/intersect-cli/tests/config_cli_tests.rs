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

fn roles_of(settings: &Value, group: &str) -> Vec<String> {
    ["tutor", "architect", "author", "extractor"]
        .iter()
        .map(|role| settings[group][role].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn config_use_without_a_model_applies_the_recommended_split_or_clears() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);

    let used = json_of(&intersect(
        &vault,
        &["--json", "config", "use", "claude-code"],
    ));
    assert_eq!(
        roles_of(&used, "models"),
        ["opus", "opus", "sonnet", "haiku"]
    );
    assert_eq!(used["models"]["ingestion"], "haiku");
    assert_eq!(
        roles_of(&used, "efforts"),
        ["high", "high", "medium", "low"]
    );

    // opencode-cli recommends its one model everywhere and takes no effort.
    let used = json_of(&intersect(
        &vault,
        &["--json", "config", "use", "opencode-cli"],
    ));
    let one = "opencode/deepseek-v4.1-flash-free";
    assert_eq!(roles_of(&used, "models"), [one; 4]);
    assert_eq!(roles_of(&used, "efforts"), ["", "", "", ""]);

    // codex has no known models: they clear to its default.
    let used = json_of(&intersect(&vault, &["--json", "config", "use", "codex"]));
    assert_eq!(roles_of(&used, "models"), ["", "", "", ""]);

    // Naming a model keeps it for every role.
    let used = json_of(&intersect(
        &vault,
        &["--json", "config", "use", "claude-code", "--model", "haiku"],
    ));
    assert_eq!(roles_of(&used, "models"), ["haiku"; 4]);
    assert_eq!(roles_of(&used, "efforts"), ["", "", "", ""]);
}

#[test]
fn config_recommended_applies_the_split_for_the_current_provider() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    json_of(&intersect(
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
    let applied = json_of(&intersect(&vault, &["--json", "config", "recommended"]));
    assert_eq!(
        roles_of(&applied, "models"),
        ["opus", "opus", "sonnet", "haiku"]
    );
    assert_eq!(
        roles_of(&applied, "efforts"),
        ["high", "high", "medium", "low"]
    );

    // Anthropic (the old vault's provider) recommends models and efforts as well.
    // (--mock: these providers need API keys to build a client.)
    json_of(&intersect(
        &vault,
        &["--mock", "--json", "config", "use", "anthropic"],
    ));
    let applied = json_of(&intersect(
        &vault,
        &["--mock", "--json", "config", "recommended"],
    ));
    assert_eq!(applied["models"]["tutor"], "claude-opus-5-5");

    // A provider with no recommendation is refused and nothing changes.
    json_of(&intersect(
        &vault,
        &["--mock", "--json", "config", "use", "openai"],
    ));
    let before = fs::read_to_string(vault.join("config.toml")).unwrap();
    let refused = intersect(&vault, &["--mock", "config", "recommended"]);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("no recommended"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert_eq!(
        fs::read_to_string(vault.join("config.toml")).unwrap(),
        before
    );
}

#[test]
fn config_effort_sets_one_role_or_all_and_validates_against_the_provider() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    json_of(&intersect(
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

    let one = json_of(&intersect(
        &vault,
        &["--json", "config", "effort", "max", "--role", "tutor"],
    ));
    assert_eq!(roles_of(&one, "efforts"), ["max", "", "", ""]);
    let all = json_of(&intersect(&vault, &["--json", "config", "effort", "low"]));
    assert_eq!(roles_of(&all, "efforts"), ["low"; 4]);
    let cleared = json_of(&intersect(
        &vault,
        &["--json", "config", "effort", "default"],
    ));
    assert_eq!(roles_of(&cleared, "efforts"), ["", "", "", ""]);
    assert!(
        !fs::read_to_string(vault.join("config.toml"))
            .unwrap()
            .contains("efforts")
    );

    let refused = intersect(&vault, &["config", "effort", "turbo"]);
    assert!(!refused.status.success());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("low, medium, high, xhigh, max"), "{stderr}");

    let ingestion = intersect(&vault, &["config", "effort", "high", "--role", "ingestion"]);
    assert!(!ingestion.status.success());
    assert!(String::from_utf8_lossy(&ingestion.stderr).contains("no model call"));
}

#[test]
fn config_model_can_set_a_role_effort_in_the_same_call() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    json_of(&intersect(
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
    let set = json_of(&intersect(
        &vault,
        &[
            "--json", "config", "model", "opus", "--role", "tutor", "--effort", "high",
        ],
    ));
    assert_eq!(set["models"]["tutor"], "opus");
    assert_eq!(set["models"]["architect"], "sonnet");
    assert_eq!(roles_of(&set, "efforts"), ["high", "", "", ""]);
}

#[test]
fn config_show_lists_the_jobs_by_what_they_do_and_marks_ingestion_unused() {
    let tmp = TempDir::new().unwrap();
    let vault = old_vault(&tmp);
    json_of(&intersect(
        &vault,
        &["--json", "config", "use", "claude-code"],
    ));
    let output = intersect(&vault, &["config", "show"]);
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    for needle in [
        "Tutor",
        "asks the questions and judges your answers",
        "Course planner",
        "Exercise writer",
        "Note-taker",
        "tracks what you understand after each answer",
        "opus",
        "effort high",
        "Ingestion",
        "unused",
        "efforts: low, medium, high, xhigh, max",
    ] {
        assert!(text.contains(needle), "missing {needle:?} in\n{text}");
    }
}
