use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use clap::{Parser, Subcommand};
use intersect_agents::{LlmProvider, MockLlmProvider, ProviderRegistry};
use intersect_cli::capture::{create_capture, parse_source};
use intersect_cli::input::{DebriefChoice, parse_debrief_choice, parse_spans};
use intersect_cli::render::render_view;
use intersect_cli::{ReviewRuntime, RuntimeError, SessionRuntime};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, Command, ConfidencePct, DifficultyDirection,
    MasteryLevel, SemanticSurface, SessionId, SubskillId, TopicId, TrackPhase, UserSubmission,
};
use intersect_memory::{SqliteIndex, VaultStore, VaultWatcher, WatcherHandle};
use serde_json::json;

type BoxError = Box<dyn std::error::Error>;

#[derive(Debug, Parser)]
#[command(name = "intersect", about = "Local-first Socratic deep-study engine")]
struct Cli {
    /// Vault directory path (default: ~/.intersect/vault)
    #[arg(long, env = "INTERSECT_VAULT", global = true)]
    vault: Option<PathBuf>,

    /// Provider preset from config.toml (opencode-cli, agy, claude-code, codex, anthropic, openai, opencode, openrouter)
    #[arg(long, global = true)]
    provider: Option<String>,

    /// Override the model passed to the provider or CLI harness (e.g. opencode/deepseek-v4.1-flash-free)
    #[arg(long, global = true)]
    model: Option<String>,

    /// Run with deterministic MockLlmProvider (no API keys required)
    #[arg(long, global = true)]
    mock: bool,

    /// Machine-readable newline-delimited JSON mode
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Start a new mastery track on a topic
    Start {
        /// Topic to study. Omit it when starting from a capture.
        #[arg(required_unless_present = "capture", conflicts_with = "capture")]
        topic: Option<String>,
        /// Target mastery level (4 = Independent, 5 = CanTeach)
        #[arg(long, default_value_t = 4)]
        target: u8,
        /// Trigger Intent Guard disambiguation before mapping curriculum
        #[arg(long)]
        ambiguous: bool,
        /// Start from a pending capture: its concept becomes the topic, and the capture is
        /// marked mapped once the track starts
        #[arg(long)]
        capture: Option<String>,
    },
    /// Start or resume a deep-study session for a topic
    Study { topic: Option<String> },
    /// Resume a paused or prior session by ID (defaults to latest)
    Resume { session_id: Option<String> },
    /// Review everything due across the vault (up to 20 skills, 5 with --quick)
    Review {
        /// Cap the review at 5 skills
        #[arg(long)]
        quick: bool,
    },
    /// Capture a concept to study later
    Capture {
        concept: String,
        /// Where the concept came from, as `path` or `path:line`
        #[arg(long)]
        source: Option<String>,
    },
    /// Vault maintenance commands
    Vault {
        #[command(subcommand)]
        action: VaultAction,
    },
}

#[derive(Debug, Subcommand)]
enum VaultAction {
    /// Rebuild .intersect-index.sqlite strictly from Markdown vault and .events.jsonl
    Rebuild,
    /// Keep the SQLite index in sync with edits made in Obsidian, until Ctrl-C
    Watch,
}

fn default_vault_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".intersect")
        .join("vault")
}

fn build_provider(
    vault: &VaultStore,
    provider_override: Option<&str>,
    use_mock: bool,
) -> Result<Arc<dyn LlmProvider>, BoxError> {
    if use_mock {
        return Ok(Arc::new(MockLlmProvider::new()));
    }
    let cfg = vault.load_config()?;
    Ok(ProviderRegistry::build_shared_client(
        &cfg,
        provider_override,
    )?)
}

/// What the input loops need from a running session, study or review.
trait Driver {
    fn session_id(&self) -> &SessionId;
    fn view(&self) -> &ActiveWorkspaceView;
    fn finished(&self) -> bool;
    fn pending_captures(&self) -> Vec<CaptureItem>;
    async fn dispatch(&mut self, cmd: Command) -> Result<(), RuntimeError>;
    async fn retry(&mut self) -> Result<(), RuntimeError>;
    /// A step is still owed by the tutor, so `retry` has something to do.
    fn tutor_owed(&self) -> bool;
}

impl Driver for SessionRuntime {
    fn session_id(&self) -> &SessionId {
        SessionRuntime::session_id(self)
    }
    fn view(&self) -> &ActiveWorkspaceView {
        self.active_view()
    }
    fn finished(&self) -> bool {
        self.state().phase == TrackPhase::Completed
    }
    fn pending_captures(&self) -> Vec<CaptureItem> {
        SessionRuntime::pending_captures(self).unwrap_or_default()
    }
    async fn dispatch(&mut self, cmd: Command) -> Result<(), RuntimeError> {
        SessionRuntime::dispatch(self, cmd).await.map(|_| ())
    }
    async fn retry(&mut self) -> Result<(), RuntimeError> {
        self.retry_pending().await
    }
    fn tutor_owed(&self) -> bool {
        self.state().awaiting_tutor_turn || self.state().pending_submission.is_some()
    }
}

impl Driver for ReviewRuntime {
    fn session_id(&self) -> &SessionId {
        ReviewRuntime::session_id(self)
    }
    fn view(&self) -> &ActiveWorkspaceView {
        self.active_view()
    }
    fn finished(&self) -> bool {
        self.is_complete()
    }
    fn pending_captures(&self) -> Vec<CaptureItem> {
        ReviewRuntime::pending_captures(self).unwrap_or_default()
    }
    async fn dispatch(&mut self, cmd: Command) -> Result<(), RuntimeError> {
        ReviewRuntime::dispatch(self, cmd).await.map(|_| ())
    }
    async fn retry(&mut self) -> Result<(), RuntimeError> {
        self.retry_pending().await
    }
    fn tutor_owed(&self) -> bool {
        self.state().awaiting_tutor_turn || self.state().pending_submission.is_some()
    }
}

fn is_debrief(view: &ActiveWorkspaceView) -> bool {
    matches!(view.surface, SemanticSurface::SessionDebriefSurface { .. })
}

fn print_json_frame(rt: &impl Driver) {
    let mut frame = json!({
        "session_id": rt.session_id(),
        "view": rt.view(),
    });
    if is_debrief(rt.view()) {
        frame["pending_captures"] = json!(rt.pending_captures());
    }
    println!("{}", serde_json::to_string(&frame).unwrap());
    let _ = io::stdout().flush();
}

fn print_json_error(err: &dyn std::fmt::Display) {
    println!("{}", json!({ "error": err.to_string() }));
    let _ = io::stdout().flush();
}

fn render_interactive_view(rt: &impl Driver) {
    let captures = if is_debrief(rt.view()) {
        rt.pending_captures()
    } else {
        Vec::new()
    };
    println!("{}", render_view(rt.view(), &captures));
}

fn read_line(prompt: &str) -> io::Result<Option<String>> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut line = String::new();
    let n = io::stdin().read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    Ok(Some(line.trim().to_owned()))
}

fn read_confidence() -> io::Result<Option<ConfidencePct>> {
    let Some(raw) = read_line("Confidence (0-100) [70]: ")? else {
        return Ok(None);
    };
    let value: u8 = if raw.is_empty() {
        70
    } else {
        raw.parse().unwrap_or(70).min(100)
    };
    Ok(ConfidencePct::new(value).ok())
}

fn is_retry_request(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .is_ok_and(|v| v.get("type").and_then(|t| t.as_str()) == Some("retry"))
}

/// Printed after a failed step so the learner knows how to continue without restarting.
fn report_step_error(err: &dyn std::fmt::Display, rt: &impl Driver) {
    eprintln!("Error: {err}");
    if rt.tutor_owed() {
        eprintln!("The tutor's reply is still owed. Type `retry` to try again.");
    }
}

/// Newline-delimited JSON on stdin and stdout. Works for study and review sessions alike.
async fn run_json_loop(rt: &mut impl Driver) -> Result<(), BoxError> {
    print_json_frame(rt);
    if rt.finished() {
        return Ok(());
    }
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // `{"type":"retry"}` re-runs the step a failed LLM call left owed. It is a runtime
        // request, not a domain command, so it is handled before Command deserialization.
        if is_retry_request(trimmed) {
            match rt.retry().await {
                Ok(()) => print_json_frame(rt),
                Err(err) => print_json_error(&err),
            }
            continue;
        }
        let cmd: Command = match serde_json::from_str(trimmed) {
            Ok(c) => c,
            Err(err) => {
                print_json_error(&err);
                continue;
            }
        };
        // Pausing and ending a block both park the session, so the loop stops after them.
        let parks = matches!(cmd, Command::PauseSession | Command::EndBlock);
        match rt.dispatch(cmd).await {
            Ok(()) => {
                print_json_frame(rt);
                if parks || rt.finished() {
                    break;
                }
            }
            Err(err) => print_json_error(&err),
        }
    }
    Ok(())
}

async fn dispatch_or_report(rt: &mut impl Driver, cmd: Command) -> bool {
    match rt.dispatch(cmd).await {
        Ok(()) => true,
        Err(err) => {
            report_step_error(&err, rt);
            false
        }
    }
}

async fn pause_and_report(rt: &mut impl Driver) -> bool {
    if !dispatch_or_report(rt, Command::PauseSession).await {
        return false;
    }
    println!(
        "Session paused. Resume with: intersect resume {}",
        rt.session_id()
    );
    true
}

const COMMAND_HELP: &str = "Commands at any prompt: `show progress`, `return`, `harder`, `easier`, `just tell me`, `pause`, `retry` (re-run a failed tutor step), `quit`";

async fn run_interactive_loop(rt: &mut SessionRuntime) -> Result<(), BoxError> {
    println!("Session ID: {}", rt.session_id());
    println!("{COMMAND_HELP}");

    loop {
        render_interactive_view(rt);
        if rt.state().phase == TrackPhase::Completed {
            break;
        }

        match rt.state().phase {
            TrackPhase::IntentGuard => {
                let Some(input) = read_line("Start full mastery track? [y/n]: ")? else {
                    break;
                };
                let mastery_track =
                    !matches!(input.to_ascii_lowercase().as_str(), "n" | "no" | "quick");
                if let Err(err) = rt.dispatch(Command::ConfirmIntent { mastery_track }).await {
                    report_step_error(&err, rt);
                }
            }
            TrackPhase::PlacementReview => {
                let Some(input) = read_line(
                    "Press Enter to accept proposed focus, or type a subskill slug to override: ",
                )?
                else {
                    break;
                };
                let override_focus = if input.is_empty() {
                    None
                } else {
                    match SubskillId::new(input) {
                        Ok(id) => Some(id),
                        Err(err) => {
                            eprintln!("Invalid subskill slug: {err}");
                            continue;
                        }
                    }
                };
                if let Err(err) = rt
                    .dispatch(Command::ConfirmPlacement { override_focus })
                    .await
                {
                    report_step_error(&err, rt);
                }
            }
            _ => match rt.active_view().surface.clone() {
                SemanticSurface::SkillMapSurface {
                    placement_review: false,
                    ..
                } => {
                    let Some(input) = read_line(
                        "Type `return` (or Enter) to resume study, or a subskill slug to focus: ",
                    )?
                    else {
                        break;
                    };
                    if input.is_empty() || input.eq_ignore_ascii_case("return") {
                        dispatch_or_report(rt, Command::ReturnToStudy).await;
                    } else if input.eq_ignore_ascii_case("pause") {
                        if pause_and_report(rt).await {
                            break;
                        }
                    } else {
                        match SubskillId::new(input) {
                            Ok(subskill_id) => {
                                dispatch_or_report(rt, Command::OverrideFocus { subskill_id })
                                    .await;
                            }
                            Err(err) => eprintln!("Invalid subskill slug: {err}"),
                        }
                    }
                }
                SemanticSurface::SessionDebriefSurface {
                    track_completed: false,
                    ..
                } => {
                    let Some(input) = read_line(
                        "Type `next` (or Enter) to start the next block, or `end` to stop here: ",
                    )?
                    else {
                        break;
                    };
                    match parse_debrief_choice(&input) {
                        Some(DebriefChoice::NextBlock) => {
                            dispatch_or_report(rt, Command::StartNextBlock).await;
                        }
                        Some(DebriefChoice::EndBlock) => {
                            if dispatch_or_report(rt, Command::EndBlock).await {
                                println!(
                                    "Block ended. Resume with: intersect resume {}",
                                    rt.session_id()
                                );
                                break;
                            }
                        }
                        None => eprintln!("Type `next` or `end`."),
                    }
                }
                SemanticSurface::FlawSpotterSurface { .. } => {
                    if !flaw_spotter_step(rt).await? {
                        break;
                    }
                }
                _ => {
                    if !prompt_step(rt).await? {
                        break;
                    }
                }
            },
        }
    }

    Ok(())
}

/// One FlawSpotter turn: the learner marks lines, explains the flaw, and states confidence.
/// Returns false when the session should stop.
async fn flaw_spotter_step(rt: &mut SessionRuntime) -> Result<bool, BoxError> {
    let Some(raw) =
        read_line("Flawed line(s), e.g. `3` or `3-4,7` (or a command such as `pause`): ")?
    else {
        return Ok(false);
    };
    if let Some(keep_going) = handle_command_word(rt, &raw).await {
        return Ok(keep_going);
    }
    let selected_spans = match parse_spans(&raw) {
        Ok(spans) => spans,
        Err(err) => {
            eprintln!("{err}");
            return Ok(true);
        }
    };
    let Some(explanation) = read_line("What is wrong, and why? ")? else {
        return Ok(false);
    };
    let Some(confidence_pct) = read_confidence()? else {
        return Ok(false);
    };
    dispatch_or_report(
        rt,
        Command::SubmitAnswer {
            submission: UserSubmission::FlawSpotter {
                selected_spans,
                explanation,
                confidence_pct,
            },
        },
    )
    .await;
    Ok(true)
}

/// One prompt-and-reason turn. Returns false when the session should stop.
async fn prompt_step(rt: &mut SessionRuntime) -> Result<bool, BoxError> {
    let Some(reasoning) = read_line("Reasoning scratchpad (or command): ")? else {
        return Ok(false);
    };
    if let Some(keep_going) = handle_command_word(rt, &reasoning).await {
        return Ok(keep_going);
    }
    let Some(final_answer) = read_line("Final answer: ")? else {
        return Ok(false);
    };
    let Some(confidence_pct) = read_confidence()? else {
        return Ok(false);
    };
    dispatch_or_report(
        rt,
        Command::SubmitAnswer {
            submission: UserSubmission::PromptAndReason {
                reasoning_scratchpad: reasoning,
                final_answer,
                confidence_pct,
            },
        },
    )
    .await;
    Ok(true)
}

/// Runs a slash-free command word typed at an answer prompt. `Some(keep_going)` when `input`
/// was a command, `None` when it is an ordinary answer.
async fn handle_command_word(rt: &mut SessionRuntime, input: &str) -> Option<bool> {
    match input.to_ascii_lowercase().as_str() {
        "quit" | "exit" => Some(false),
        "pause" => Some(!pause_and_report(rt).await),
        "retry" => {
            if let Err(err) = rt.retry_pending().await {
                report_step_error(&err, rt);
            }
            Some(true)
        }
        "show progress" => {
            dispatch_or_report(rt, Command::ShowProgress).await;
            Some(true)
        }
        "return" => {
            dispatch_or_report(rt, Command::ReturnToStudy).await;
            Some(true)
        }
        "harder" => {
            dispatch_or_report(
                rt,
                Command::SetDifficulty {
                    direction: DifficultyDirection::Harder,
                },
            )
            .await;
            Some(true)
        }
        "easier" => {
            dispatch_or_report(
                rt,
                Command::SetDifficulty {
                    direction: DifficultyDirection::Easier,
                },
            )
            .await;
            Some(true)
        }
        "just tell me" => {
            dispatch_or_report(rt, Command::JustTellMe).await;
            Some(true)
        }
        _ => None,
    }
}

async fn run_review_interactive(rt: &mut ReviewRuntime) -> Result<(), BoxError> {
    println!("Review session: {}", rt.session_id());
    println!("Commands at any prompt: `retry` (re-run a failed tutor step), `pause`, `quit`");
    loop {
        render_interactive_view(rt);
        if rt.is_complete() {
            break;
        }
        let Some(reasoning) = read_line("Reasoning scratchpad (or command): ")? else {
            break;
        };
        match reasoning.to_ascii_lowercase().as_str() {
            "quit" | "exit" => break,
            "pause" => {
                if dispatch_or_report(rt, Command::PauseSession).await {
                    println!(
                        "Review paused. Resume with: intersect resume {}",
                        rt.session_id()
                    );
                }
                break;
            }
            "retry" => {
                if let Err(err) = rt.retry_pending().await {
                    report_step_error(&err, rt);
                }
                continue;
            }
            _ => {}
        }
        let Some(final_answer) = read_line("Final answer: ")? else {
            break;
        };
        let Some(confidence_pct) = read_confidence()? else {
            break;
        };
        dispatch_or_report(
            rt,
            Command::SubmitAnswer {
                submission: UserSubmission::PromptAndReason {
                    reasoning_scratchpad: reasoning,
                    final_answer,
                    confidence_pct,
                },
            },
        )
        .await;
    }
    Ok(())
}

/// Keeps the SQLite index in step with Obsidian edits while an interactive session is open.
fn spawn_background_watcher(vault_path: &Path) -> Option<WatcherHandle> {
    match VaultWatcher::spawn(vault_path.to_path_buf()) {
        Ok(handle) => Some(handle),
        Err(err) => {
            eprintln!("intersect: vault watcher not started: {err}");
            None
        }
    }
}

/// Runs the input loop for a study session, then drains the belief queue and releases the lock.
async fn drive_study(
    mut rt: SessionRuntime,
    json: bool,
    vault_path: &Path,
) -> Result<(), BoxError> {
    let result = if json {
        run_json_loop(&mut rt).await
    } else {
        let _watcher = spawn_background_watcher(vault_path);
        run_interactive_loop(&mut rt).await
    };
    rt.shutdown().await;
    result
}

/// Runs the input loop for a standalone review session, then drains and releases the lock.
async fn drive_review(
    mut rt: ReviewRuntime,
    json: bool,
    vault_path: &Path,
) -> Result<(), BoxError> {
    let result = if json {
        run_json_loop(&mut rt).await
    } else {
        let _watcher = spawn_background_watcher(vault_path);
        run_review_interactive(&mut rt).await
    };
    rt.shutdown().await;
    result
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let cli = Cli::parse();
    let vault_path = cli.vault.unwrap_or_else(default_vault_path);
    let vault = VaultStore::open(&vault_path)?;

    match cli.command {
        Commands::Vault {
            action: VaultAction::Rebuild,
        } => {
            let mut idx = SqliteIndex::open_or_rebuild(&vault)?;
            idx.rebuild_from_vault(&vault)?;
            let dag = vault.load_dag()?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "status": "rebuilt",
                        "topics": dag.topics.len(),
                        "subskills": dag.subskills.len(),
                        "dag_edges": idx.dag_edge_count()?,
                    }))?
                );
            } else {
                println!(
                    "Rebuilt {} ({} topics, {} subskills, {} DAG edges).",
                    idx.path().display(),
                    dag.topics.len(),
                    dag.subskills.len(),
                    idx.dag_edge_count()?
                );
            }
        }
        Commands::Vault {
            action: VaultAction::Watch,
        } => {
            let mut watcher = VaultWatcher::spawn(vault_path.clone())?;
            if cli.json {
                println!(
                    "{}",
                    json!({ "status": "watching", "vault": vault.root().display().to_string() })
                );
            } else {
                println!(
                    "Watching {} for edits. Press Ctrl-C to stop.",
                    vault.root().display()
                );
            }
            io::stdout().flush()?;
            tokio::signal::ctrl_c().await?;
            watcher.stop();
        }
        Commands::Capture { concept, source } => {
            let mut idx = SqliteIndex::open_or_rebuild(&vault)?;
            let item = create_capture(
                &vault,
                &mut idx,
                &concept,
                source.as_deref().map(parse_source),
                Utc::now(),
            )?;
            if cli.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "status": "captured",
                        "id": item.id,
                        "concept": item.concept,
                    }))?
                );
            } else {
                println!("Captured {}", item.id);
            }
        }
        Commands::Start {
            topic,
            target,
            ambiguous,
            capture,
        } => {
            let capture_id = capture.map(CaptureId::new).transpose()?;
            let topic_prompt = match (&capture_id, topic) {
                (Some(id), _) => {
                    vault
                        .load_capture(id)
                        .map_err(|_| format!("no capture `{id}` in this vault"))?
                        .concept
                }
                (None, Some(topic)) => topic,
                (None, None) => return Err("give a topic or --capture <id>".into()),
            };
            let provider = build_provider(&vault, cli.provider.as_deref(), cli.mock)?;
            let target_level = MasteryLevel::new(target)?;
            let mut rt = SessionRuntime::start_track_with_model(
                vault,
                provider,
                topic_prompt,
                Some(target_level),
                ambiguous,
                cli.model,
            )
            .await?;
            if let Some(id) = &capture_id {
                rt.mark_capture_mapped(id)?;
            }
            drive_study(rt, cli.json, &vault_path).await?;
        }
        Commands::Study { topic } => {
            let provider = build_provider(&vault, cli.provider.as_deref(), cli.mock)?;
            let filter = topic.as_deref().map(TopicId::from_title).transpose()?;
            let rt = match SessionRuntime::find_latest_session(&vault, filter.as_ref()) {
                Ok(sid) => {
                    SessionRuntime::resume_session_with_model(vault, provider, sid, cli.model)
                        .await?
                }
                Err(_) => {
                    let topic_name = topic.unwrap_or_else(|| "General Study".into());
                    SessionRuntime::start_track_with_model(
                        vault, provider, topic_name, None, false, cli.model,
                    )
                    .await?
                }
            };
            drive_study(rt, cli.json, &vault_path).await?;
        }
        Commands::Resume { session_id } => {
            let provider = build_provider(&vault, cli.provider.as_deref(), cli.mock)?;
            let sid = match session_id {
                Some(raw) => SessionId::new(raw)?,
                None => SessionRuntime::find_latest_session(&vault, None)?,
            };
            if sid.as_str().starts_with("rev-") {
                let rt = ReviewRuntime::resume_with_model(vault, provider, sid, cli.model).await?;
                drive_review(rt, cli.json, &vault_path).await?;
            } else {
                let rt = SessionRuntime::resume_session_with_model(vault, provider, sid, cli.model)
                    .await?;
                drive_study(rt, cli.json, &vault_path).await?;
            }
        }
        Commands::Review { quick } => {
            let provider = build_provider(&vault, cli.provider.as_deref(), cli.mock)?;
            let rt = ReviewRuntime::start(vault, provider, quick, cli.model).await?;
            drive_review(rt, cli.json, &vault_path).await?;
        }
    }

    Ok(())
}
