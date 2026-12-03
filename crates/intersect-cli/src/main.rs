use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use intersect_agents::{LlmProvider, MockLlmProvider, ProviderRegistry};
use intersect_cli::SessionRuntime;
use intersect_domain::{
    ActiveWorkspaceView, Command, ConfidencePct, DifficultyDirection, MasteryLevel,
    SemanticSurface, SessionId, SubskillId, TopicId, TrackPhase, UserSubmission,
};
use intersect_memory::{SqliteIndex, VaultStore};
use serde_json::json;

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
        topic: String,
        /// Target mastery level (4 = Independent, 5 = CanTeach)
        #[arg(long, default_value_t = 4)]
        target: u8,
        /// Trigger Intent Guard disambiguation before mapping curriculum
        #[arg(long)]
        ambiguous: bool,
    },
    /// Start or resume a deep-study session for a topic
    Study { topic: Option<String> },
    /// Resume a paused or prior session by ID (defaults to latest)
    Resume { session_id: Option<String> },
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
) -> Result<Box<dyn LlmProvider>, Box<dyn std::error::Error>> {
    if use_mock {
        return Ok(Box::new(MockLlmProvider::new()));
    }
    let cfg = vault.load_config()?;
    Ok(ProviderRegistry::build_client(&cfg, provider_override)?)
}

fn print_json_frame(rt: &SessionRuntime) {
    let frame = json!({
        "session_id": rt.session_id(),
        "view": rt.active_view(),
    });
    println!("{}", serde_json::to_string(&frame).unwrap());
    let _ = io::stdout().flush();
}

fn render_interactive_view(view: &ActiveWorkspaceView) {
    let h = &view.header;
    println!(
        "\n====================================================================\n\
         Topic: {} | Phase: {:?} | Focus: {} | Mode: {:?} | Difficulty: {:?}{}\n\
         ====================================================================",
        h.topic_id.as_ref().map(|t| t.as_str()).unwrap_or("-"),
        h.phase,
        h.visible_focus.as_ref().map(|s| s.as_str()).unwrap_or("-"),
        h.turn_mode,
        h.difficulty,
        if h.paused { " [PAUSED]" } else { "" }
    );

    match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown,
            scaffold_card,
            explanation_card,
            ..
        } => {
            if let Some(exp) = explanation_card {
                println!("\n[Direct Explanation]\n{exp}");
            }
            if let Some(scaf) = scaffold_card {
                println!("\n[Micro-Scaffold]\n{scaf}");
            }
            println!("\n[Prompt]\n{prompt_markdown}\n");
        }
        SemanticSurface::SkillMapSurface {
            nodes,
            proposed_focus,
            placement_review,
            ..
        } => {
            println!(
                "\n[{}]",
                if *placement_review {
                    "Placement Review - Skill Map"
                } else {
                    "Knowledge Frontier & Progress"
                }
            );
            for n in nodes {
                println!(
                    "  - {:<28} L{}/L{} {}",
                    n.id.as_str(),
                    n.mastery_level.as_u8(),
                    n.target_level.as_u8(),
                    if n.on_frontier { "[FRONTIER]" } else { "" }
                );
            }
            if let Some(focus) = proposed_focus {
                println!("Proposed starting focus: {focus}");
            }
            println!();
        }
        SemanticSurface::SessionDebriefSurface { debrief, .. } => {
            println!("\n[Session Debrief]\n{}\n", debrief.summary_markdown);
            for g in &debrief.frontier_gains {
                println!("  * {g}");
            }
        }
        other => {
            println!("\n{}\n", serde_json::to_string_pretty(other).unwrap());
        }
    }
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

fn is_retry_request(line: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(line)
        .is_ok_and(|v| v.get("type").and_then(|t| t.as_str()) == Some("retry"))
}

/// Printed after a failed step so the learner knows how to continue without restarting.
fn report_step_error(err: &dyn std::fmt::Display, rt: &SessionRuntime) {
    eprintln!("Error: {err}");
    if rt.state().awaiting_tutor_turn || rt.state().pending_submission.is_some() {
        eprintln!("The tutor's reply is still owed. Type `retry` to try again.");
    }
}

async fn run_json_loop(rt: &mut SessionRuntime) -> Result<(), Box<dyn std::error::Error>> {
    print_json_frame(rt);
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
            match rt.retry_pending().await {
                Ok(()) => print_json_frame(rt),
                Err(err) => {
                    println!("{}", serde_json::to_string(&json!({ "error": err.to_string() }))?);
                    let _ = io::stdout().flush();
                }
            }
            continue;
        }
        let cmd: Command = match serde_json::from_str(trimmed) {
            Ok(c) => c,
            Err(err) => {
                println!("{}", serde_json::to_string(&json!({ "error": err.to_string() }))?);
                let _ = io::stdout().flush();
                continue;
            }
        };
        let is_pause = matches!(cmd, Command::PauseSession);
        match rt.dispatch(cmd).await {
            Ok(_) => {
                print_json_frame(rt);
                if is_pause || rt.state().phase == TrackPhase::Completed {
                    break;
                }
            }
            Err(err) => {
                println!("{}", serde_json::to_string(&json!({ "error": err.to_string() }))?);
                let _ = io::stdout().flush();
            }
        }
    }
    Ok(())
}

async fn run_interactive_loop(rt: &mut SessionRuntime) -> Result<(), Box<dyn std::error::Error>> {
    println!("Session ID: {}", rt.session_id());
    println!("Commands at any prompt: `show progress`, `return`, `harder`, `easier`, `just tell me`, `pause`, `retry` (re-run a failed tutor step), `quit`");

    loop {
        render_interactive_view(rt.active_view());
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
            _ => {
                if matches!(
                    rt.active_view().surface,
                    SemanticSurface::SkillMapSurface {
                        placement_review: false,
                        ..
                    }
                ) {
                    let Some(input) = read_line(
                        "Type `return` (or Enter) to resume study, or a subskill slug to focus: ",
                    )?
                    else {
                        break;
                    };
                    if input.is_empty() || input.eq_ignore_ascii_case("return") {
                        if let Err(err) = rt.dispatch(Command::ReturnToStudy).await {
                            report_step_error(&err, rt);
                        }
                    } else if input.eq_ignore_ascii_case("pause") {
                        if let Err(err) = rt.dispatch(Command::PauseSession).await {
                            report_step_error(&err, rt);
                            continue;
                        }
                        println!(
                            "Session paused. Resume with: intersect resume {}",
                            rt.session_id()
                        );
                        break;
                    } else {
                        match SubskillId::new(input) {
                            Ok(subskill_id) => {
                                if let Err(err) =
                                    rt.dispatch(Command::OverrideFocus { subskill_id }).await
                                {
                                    report_step_error(&err, rt);
                                }
                            }
                            Err(err) => eprintln!("Invalid subskill slug: {err}"),
                        }
                    }
                    continue;
                }

                let Some(reasoning) = read_line("Reasoning scratchpad (or command): ")? else {
                    break;
                };
                match reasoning.to_ascii_lowercase().as_str() {
                    "quit" | "exit" => break,
                    "pause" => {
                        if let Err(err) = rt.dispatch(Command::PauseSession).await {
                            report_step_error(&err, rt);
                            continue;
                        }
                        println!(
                            "Session paused. Resume with: intersect resume {}",
                            rt.session_id()
                        );
                        break;
                    }
                    "retry" => {
                        match rt.retry_pending().await {
                            Ok(()) => {}
                            Err(err) => report_step_error(&err, rt),
                        }
                        continue;
                    }
                    "show progress" => {
                        if let Err(err) = rt.dispatch(Command::ShowProgress).await {
                            report_step_error(&err, rt);
                        }
                        continue;
                    }
                    "return" => {
                        if let Err(err) = rt.dispatch(Command::ReturnToStudy).await {
                            report_step_error(&err, rt);
                        }
                        continue;
                    }
                    "harder" => {
                        if let Err(err) = rt
                            .dispatch(Command::SetDifficulty {
                                direction: DifficultyDirection::Harder,
                            })
                            .await
                        {
                            report_step_error(&err, rt);
                        }
                        continue;
                    }
                    "easier" => {
                        if let Err(err) = rt
                            .dispatch(Command::SetDifficulty {
                                direction: DifficultyDirection::Easier,
                            })
                            .await
                        {
                            report_step_error(&err, rt);
                        }
                        continue;
                    }
                    "just tell me" => {
                        if let Err(err) = rt.dispatch(Command::JustTellMe).await {
                            report_step_error(&err, rt);
                        }
                        continue;
                    }
                    _ => {}
                }

                let Some(final_answer) = read_line("Final answer: ")? else {
                    break;
                };
                let Some(conf_raw) = read_line("Confidence (0-100) [70]: ")? else {
                    break;
                };
                let conf_val: u8 = if conf_raw.is_empty() {
                    70
                } else {
                    conf_raw.parse().unwrap_or(70).min(100)
                };

                if let Err(err) = rt
                    .dispatch(Command::SubmitAnswer {
                        submission: UserSubmission::PromptAndReason {
                            reasoning_scratchpad: reasoning,
                            final_answer,
                            confidence_pct: ConfidencePct::new(conf_val)?,
                        },
                    })
                    .await
                {
                    report_step_error(&err, rt);
                }
            }
        }
    }

    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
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
            return Ok(());
        }
        Commands::Start {
            topic,
            target,
            ambiguous,
        } => {
            let provider = build_provider(&vault, cli.provider.as_deref(), cli.mock)?;
            let target_level = MasteryLevel::new(target)?;
            let mut rt = SessionRuntime::start_track_with_model(
                vault,
                provider,
                topic,
                Some(target_level),
                ambiguous,
                cli.model,
            )
            .await?;
            if cli.json {
                run_json_loop(&mut rt).await?;
            } else {
                run_interactive_loop(&mut rt).await?;
            }
        }
        Commands::Study { topic } => {
            let provider = build_provider(&vault, cli.provider.as_deref(), cli.mock)?;
            let filter = topic
                .as_deref()
                .map(TopicId::from_title)
                .transpose()?;
            let mut rt = match SessionRuntime::find_latest_session(&vault, filter.as_ref()) {
                Ok(sid) => {
                    SessionRuntime::resume_session_with_model(vault, provider, sid, cli.model)
                        .await?
                }
                Err(_) => {
                    let topic_name = topic.unwrap_or_else(|| "General Study".into());
                    SessionRuntime::start_track_with_model(
                        vault,
                        provider,
                        topic_name,
                        None,
                        false,
                        cli.model,
                    )
                    .await?
                }
            };
            if cli.json {
                run_json_loop(&mut rt).await?;
            } else {
                run_interactive_loop(&mut rt).await?;
            }
        }
        Commands::Resume { session_id } => {
            let provider = build_provider(&vault, cli.provider.as_deref(), cli.mock)?;
            let sid = match session_id {
                Some(raw) => SessionId::new(raw)?,
                None => SessionRuntime::find_latest_session(&vault, None)?,
            };
            let mut rt =
                SessionRuntime::resume_session_with_model(vault, provider, sid, cli.model).await?;
            if cli.json {
                run_json_loop(&mut rt).await?;
            } else {
                run_interactive_loop(&mut rt).await?;
            }
        }
    }

    Ok(())
}
