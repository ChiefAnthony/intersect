use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use clap::Parser;
use intersect_agents::{LlmProvider, MockLlmProvider, ProviderRegistry, UnavailableProvider};
use intersect_cli::capture::{create_capture, parse_source};
use intersect_cli::client::{DaemonClient, SpawnOptions};
use intersect_cli::input::{
    BookCommand, Cli, Commands, ConfigAction, DebriefChoice, DeleteTarget, ModelRole,
    SandboxAction, SourcesCommand, UiAction, VaultAction, parse_debrief_choice, parse_page_range,
    parse_sandbox_action, parse_spans, resolve_chapter_selectors,
};
use intersect_cli::render::{
    render_plan_book, render_removal_preview, render_removal_result, render_settings,
    render_source_outline, render_sources, render_topics, render_view,
};
#[cfg(unix)]
use intersect_daemon::maintenance;
use intersect_daemon::serve_unix;
use intersect_daemon::{Daemon, DaemonOptions, serve_mcp_stdio, serve_stdio};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, Command, ConfidencePct, DebriefSummary, DifficultyBias,
    DifficultyDirection, MasteryLevel, SemanticSurface, SessionId, SessionStage, SourceId,
    SourceScope, SubskillId, TopicId, TrackPhase, TurnMode, UserSubmission, WorkspaceHeader,
};
use intersect_memory::{SqliteIndex, VaultStore, VaultWatcher};
use intersect_protocol::{
    IngestSourceParams, InspectWorkspaceParams, PartialRoleEfforts, PartialRoleModels,
    PlanBookParams, RemovalTarget, ResumeSessionParams, SessionKind, StartReviewParams,
    StartTrackParams, UpdateSettingsParams, default_socket_path,
};
use serde_json::json;

type BoxError = Box<dyn std::error::Error>;

#[derive(Debug, Clone)]
struct ClientConfig {
    embedded: bool,
    json: bool,
    mock: bool,
    provider: Option<String>,
    model: Option<String>,
    daemon_socket: Option<PathBuf>,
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

fn socket_for(config: &ClientConfig, vault_path: &Path) -> PathBuf {
    config
        .daemon_socket
        .clone()
        .unwrap_or_else(|| default_socket_path(vault_path))
}

async fn client_for(config: &ClientConfig, vault_path: &Path) -> Result<DaemonClient, BoxError> {
    let socket = socket_for(config, vault_path);
    if config.embedded {
        // Read the provider config without reconciling: the daemon core decides whether
        // reconciliation is safe (it is skipped while a live daemon holds the vault).
        let vault = VaultStore::open_without_reconcile(vault_path)?;
        let provider = build_provider(&vault, config.provider.as_deref(), config.mock)?;
        drop(vault);
        Ok(DaemonClient::connect_embedded(
            vault_path,
            socket,
            provider,
            config.provider.clone(),
            config.model.clone(),
            !config.json,
            config.mock,
        )
        .await?)
    } else {
        #[cfg(unix)]
        {
            Ok(DaemonClient::connect_or_spawn(
                vault_path,
                &socket,
                &SpawnOptions {
                    mock: config.mock,
                    provider: config.provider.clone(),
                    model: config.model.clone(),
                },
            )
            .await?)
        }
        #[cfg(not(unix))]
        {
            let _ = socket;
            Err("the daemon's Unix socket transport is not available on this platform".into())
        }
    }
}

/// Connects the way `config` commands should: a running daemon when one answers, so an open
/// desktop app sees the change, otherwise a short-lived in-process daemon. The per-invocation
/// `--provider` / `--model` overrides are ignored here, and a provider that cannot be built
/// (for example a missing API key) does not block repairing the configuration.
async fn settings_client(
    config: &ClientConfig,
    vault_path: &Path,
) -> Result<DaemonClient, BoxError> {
    let socket = socket_for(config, vault_path);
    #[cfg(unix)]
    if let Some(client) = DaemonClient::connect_existing(&socket).await? {
        return Ok(client);
    }
    let vault = VaultStore::open_without_reconcile(vault_path)?;
    let provider: Arc<dyn LlmProvider> = if config.mock {
        Arc::new(MockLlmProvider::new())
    } else {
        let cfg = vault.load_config()?;
        match ProviderRegistry::build_shared_client(&cfg, None) {
            Ok(provider) => provider,
            Err(err) => Arc::new(UnavailableProvider::new(err.to_string())),
        }
    };
    drop(vault);
    Ok(
        DaemonClient::connect_embedded(
            vault_path,
            socket,
            provider,
            None,
            None,
            false,
            config.mock,
        )
        .await?,
    )
}

/// Whether to go ahead: `--yes`, or a yes at the prompt when a person is typing. Piped input
/// never counts as agreement.
fn confirmed(yes: bool, json: bool) -> Result<bool, BoxError> {
    use std::io::IsTerminal;
    if yes {
        return Ok(true);
    }
    if json || !io::stdin().is_terminal() {
        return Ok(false);
    }
    print!("Go ahead? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// Shows what would change, then runs the removal through the daemon (or an in-process one
/// when none is running), so the CLI and the desktop app share one implementation.
async fn run_removal(
    config: &ClientConfig,
    vault_path: &Path,
    target: RemovalTarget,
    yes: bool,
) -> Result<(), BoxError> {
    let mut client = client_for(config, vault_path).await?;
    let preview = client.preview_removal(&target).await?;
    if config.json {
        println!("{}", serde_json::to_string(&preview)?);
    } else {
        print!("{}", render_removal_preview(&preview));
    }
    if !confirmed(yes, config.json)? {
        client.shutdown().await?;
        return Err("Nothing was changed. Run it again with --yes to go ahead.".into());
    }
    let result = client.remove(&target).await?;
    if config.json {
        println!("{}", serde_json::to_string(&result)?);
    } else {
        print!("{}", render_removal_result(&result));
    }
    client.shutdown().await?;
    Ok(())
}

/// An effort for one role, or for every role that has one. `default` (or empty) clears it.
/// `ingestion` makes no model call, so it has no effort.
fn partial_efforts(level: &str, role: Option<ModelRole>) -> Result<PartialRoleEfforts, BoxError> {
    let level = match level.trim() {
        "default" => String::new(),
        other => other.to_owned(),
    };
    let mut efforts = PartialRoleEfforts::default();
    match role {
        None => {
            efforts.tutor = Some(level.clone());
            efforts.architect = Some(level.clone());
            efforts.extractor = Some(level.clone());
            efforts.author = Some(level);
        }
        Some(ModelRole::Tutor) => efforts.tutor = Some(level),
        Some(ModelRole::Architect) => efforts.architect = Some(level),
        Some(ModelRole::Extractor) => efforts.extractor = Some(level),
        Some(ModelRole::Author) => efforts.author = Some(level),
        Some(ModelRole::Ingestion) => {
            return Err("ingestion makes no model call, so it has no effort to set".into());
        }
    }
    Ok(efforts)
}

async fn run_config(
    config: &ClientConfig,
    vault_path: &Path,
    action: ConfigAction,
) -> Result<(), BoxError> {
    let mut client = settings_client(config, vault_path).await?;
    let (result, selected) = match action {
        ConfigAction::Show => (client.get_settings().await?, None),
        ConfigAction::Use { provider } => {
            // `--model` is global, so `config use <provider> --model M` arrives as config.model.
            let params = UpdateSettingsParams {
                default_provider: Some(provider.clone()),
                model: config.model.clone(),
                models: None,
                efforts: None,
            };
            (client.update_settings(params).await?, Some(provider))
        }
        ConfigAction::Model {
            model,
            role,
            effort,
        } => {
            let mut params = UpdateSettingsParams::default();
            match role {
                None => params.model = Some(model),
                Some(role) => {
                    let mut models = PartialRoleModels::default();
                    let slot = match role {
                        ModelRole::Tutor => &mut models.tutor,
                        ModelRole::Architect => &mut models.architect,
                        ModelRole::Extractor => &mut models.extractor,
                        ModelRole::Ingestion => &mut models.ingestion,
                        ModelRole::Author => &mut models.author,
                    };
                    *slot = Some(model);
                    params.models = Some(models);
                }
            }
            if let Some(level) = effort {
                params.efforts = Some(partial_efforts(&level, role)?);
            }
            (client.update_settings(params).await?, None)
        }
        ConfigAction::Effort { level, role } => {
            let params = UpdateSettingsParams {
                efforts: Some(partial_efforts(&level, role)?),
                ..UpdateSettingsParams::default()
            };
            (client.update_settings(params).await?, None)
        }
        ConfigAction::Recommended => {
            let current = client.get_settings().await?;
            let provider = current
                .providers
                .iter()
                .find(|info| info.id == current.default_provider);
            let models = provider.and_then(|info| info.recommended_models.clone());
            let efforts = provider.and_then(|info| info.recommended_efforts.clone());
            if models.is_none() && efforts.is_none() {
                client.shutdown().await?;
                return Err(format!(
                    "no recommended split for `{}`: it has no known models and takes no effort setting",
                    current.default_provider
                )
                .into());
            }
            let params = UpdateSettingsParams {
                models: models.map(|models| PartialRoleModels {
                    tutor: Some(models.tutor),
                    architect: Some(models.architect),
                    extractor: Some(models.extractor),
                    ingestion: Some(models.ingestion),
                    author: Some(models.author),
                }),
                efforts: efforts.map(|efforts| PartialRoleEfforts {
                    tutor: Some(efforts.tutor),
                    architect: Some(efforts.architect),
                    extractor: Some(efforts.extractor),
                    author: Some(efforts.author),
                }),
                ..UpdateSettingsParams::default()
            };
            (client.update_settings(params).await?, None)
        }
    };
    client.shutdown().await?;

    if config.json {
        println!("{}", serde_json::to_string(&result)?);
    } else {
        print!("{}", render_settings(&result));
    }
    if let Some(provider) = selected
        && let Some(info) = result.providers.iter().find(|info| info.id == provider)
        && !info.available
    {
        eprintln!(
            "warning: `{}` is not available: {}",
            info.id,
            info.unavailable_reason
                .as_deref()
                .unwrap_or("unknown reason")
        );
    }
    Ok(())
}

fn is_debrief(view: &ActiveWorkspaceView) -> bool {
    matches!(view.surface, SemanticSurface::SessionDebriefSurface { .. })
}

async fn print_json_frame(client: &mut DaemonClient) -> Result<(), BoxError> {
    let view = client
        .view()
        .cloned()
        .ok_or("the daemon returned no view")?;
    let mut frame = json!({
        "session_id": client.session_id().map(|id| id.as_str().to_owned()),
        "view": view,
    });
    if is_debrief(&view) {
        frame["pending_captures"] = json!(client.pending_captures().await?);
    }
    println!("{}", serde_json::to_string(&frame)?);
    let _ = io::stdout().flush();
    Ok(())
}

fn print_json_error(err: &dyn std::fmt::Display) {
    println!("{}", json!({ "error": err.to_string() }));
    let _ = io::stdout().flush();
}

async fn render_interactive_view(client: &mut DaemonClient) -> Result<(), BoxError> {
    let view = client
        .view()
        .cloned()
        .ok_or("the daemon returned no view")?;
    let captures = if is_debrief(&view) {
        client.pending_captures().await?
    } else {
        Vec::new()
    };
    println!("{}", render_view(&view, &captures));
    Ok(())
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

async fn dispatch_or_report(client: &mut DaemonClient, cmd: Command) -> bool {
    let expected_seq = client.view_seq();
    match client.dispatch(cmd, Some(expected_seq)).await {
        Ok(_) => true,
        Err(err) => {
            eprintln!("Error: {err}");
            false
        }
    }
}

/// Resolves one `start --source` entry: an existing path is ingested and yields its new id, and
/// anything else must already be a valid source slug.
async fn ingest_source_entry(
    client: &mut DaemonClient,
    entry: &str,
    embedder: Option<String>,
) -> Result<SourceId, BoxError> {
    if Path::new(entry).exists() {
        let canonical = std::fs::canonicalize(entry)
            .map_err(|err| format!("--source `{entry}` could not be resolved: {err}"))?;
        let result = client
            .ingest_source(IngestSourceParams {
                path: canonical.to_string_lossy().into_owned(),
                source_id: None,
                title: None,
                embedder,
            })
            .await?;
        Ok(result.source.source_id)
    } else {
        match SourceId::new(entry) {
            Ok(id) => Ok(id),
            Err(err) => Err(format!(
                "--source `{entry}` is neither an existing path nor a valid source id: {err}"
            )
            .into()),
        }
    }
}

async fn run_json_loop(client: &mut DaemonClient) -> Result<(), BoxError> {
    print_json_frame(client).await?;
    if client.is_finished() {
        return Ok(());
    }
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if is_retry_request(trimmed) {
            print_json_error(&"retry is not available over the daemon protocol");
            continue;
        }
        let cmd: Command = match serde_json::from_str(trimmed) {
            Ok(cmd) => cmd,
            Err(err) => {
                print_json_error(&err);
                continue;
            }
        };
        let parks = matches!(cmd, Command::PauseSession | Command::EndBlock);
        let expected_seq = client.view_seq();
        match client.dispatch(cmd, Some(expected_seq)).await {
            Ok(_) => {
                print_json_frame(client).await?;
                if parks || client.is_finished() {
                    break;
                }
            }
            Err(err) => print_json_error(&err),
        }
    }
    Ok(())
}

const COMMAND_HELP: &str = "Commands at any prompt: `show progress`, `return`, `harder`, `easier`, `just tell me`, `pause`, `quit`";

async fn pause_and_report(client: &mut DaemonClient) -> bool {
    if !dispatch_or_report(client, Command::PauseSession).await {
        return false;
    }
    println!(
        "Session paused. Resume with: intersect resume {}",
        client.session_id().map(|id| id.as_str()).unwrap_or("-")
    );
    true
}

async fn run_interactive_loop(client: &mut DaemonClient) -> Result<(), BoxError> {
    println!(
        "Session ID: {}",
        client.session_id().map(|id| id.as_str()).unwrap_or("-")
    );
    println!("{COMMAND_HELP}");

    loop {
        render_interactive_view(client).await?;
        if client.is_finished() {
            break;
        }
        let view = client
            .view()
            .cloned()
            .ok_or("the daemon returned no view")?;

        match view.header.phase {
            TrackPhase::IntentGuard => {
                let Some(input) = read_line("Start full mastery track? [y/n]: ")? else {
                    break;
                };
                let mastery_track =
                    !matches!(input.to_ascii_lowercase().as_str(), "n" | "no" | "quick");
                if let Err(err) = client
                    .dispatch(
                        Command::ConfirmIntent { mastery_track },
                        Some(client.view_seq()),
                    )
                    .await
                {
                    eprintln!("Error: {err}");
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
                if let Err(err) = client
                    .dispatch(
                        Command::ConfirmPlacement { override_focus },
                        Some(client.view_seq()),
                    )
                    .await
                {
                    eprintln!("Error: {err}");
                }
            }
            _ => match view.surface {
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
                        dispatch_or_report(client, Command::ReturnToStudy).await;
                    } else if input.eq_ignore_ascii_case("pause") {
                        if pause_and_report(client).await {
                            break;
                        }
                    } else {
                        match SubskillId::new(input) {
                            Ok(subskill_id) => {
                                dispatch_or_report(client, Command::OverrideFocus { subskill_id })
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
                            dispatch_or_report(client, Command::StartNextBlock).await;
                        }
                        Some(DebriefChoice::EndBlock) => {
                            if dispatch_or_report(client, Command::EndBlock).await {
                                println!(
                                    "Block ended. Resume with: intersect resume {}",
                                    client.session_id().map(|id| id.as_str()).unwrap_or("-")
                                );
                                break;
                            }
                        }
                        None => eprintln!("Type `next` or `end`."),
                    }
                }
                SemanticSurface::FlawSpotterSurface { .. } => {
                    if !flaw_spotter_step(client).await? {
                        break;
                    }
                }
                SemanticSurface::SandboxExerciseSurface { .. } => {
                    if !sandbox_step(client).await? {
                        break;
                    }
                }
                SemanticSurface::ExcerptInterrogationSurface { .. } => {
                    if !excerpt_interrogation_step(client).await? {
                        break;
                    }
                }
                SemanticSurface::TeachBackSurface { .. } => {
                    if !teach_back_step(client).await? {
                        break;
                    }
                }
                _ => {
                    if !prompt_step(client).await? {
                        break;
                    }
                }
            },
        }
    }

    Ok(())
}

async fn flaw_spotter_step(client: &mut DaemonClient) -> Result<bool, BoxError> {
    let Some(raw) =
        read_line("Flawed line(s), e.g. `3` or `3-4,7` (or a command such as `pause`): ")?
    else {
        return Ok(false);
    };
    if let Some(keep_going) = handle_command_word(client, &raw).await {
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
        client,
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

async fn sandbox_step(client: &mut DaemonClient) -> Result<bool, BoxError> {
    let Some(first) = read_line(
        "Enter code (`@path` to load file, single-line solution, or `<<` for multiline, or a command): ",
    )?
    else {
        return Ok(false);
    };
    if let Some(keep_going) = handle_command_word(client, &first).await {
        return Ok(keep_going);
    }
    let submitted_artifact = if let Some(path) = first.strip_prefix('@') {
        match std::fs::read_to_string(path.trim()) {
            Ok(text) => text,
            Err(err) => {
                eprintln!("Could not read `{}`: {err}", path.trim());
                return Ok(true);
            }
        }
    } else if first == "<<" {
        println!("Enter code lines; finish with a line containing only `END`:");
        let mut lines = Vec::new();
        loop {
            let Some(line) = read_line("")? else {
                return Ok(false);
            };
            if line == "END" {
                break;
            }
            lines.push(line);
        }
        lines.join("\n")
    } else {
        first
    };
    if submitted_artifact.trim().is_empty() {
        eprintln!("Submission cannot be empty.");
        return Ok(true);
    }
    let Some(raw_action) = read_line("Action (`run` to test, `submit` for final grading) [run]: ")?
    else {
        return Ok(false);
    };
    let Some(action) = parse_sandbox_action(&raw_action) else {
        eprintln!("Type `run` or `submit`.");
        return Ok(true);
    };
    let submit_final = action == SandboxAction::SubmitFinal;
    let confidence_pct = if submit_final {
        let Some(c) = read_confidence()? else {
            return Ok(false);
        };
        c
    } else {
        ConfidencePct::new(70).expect("70 <= 100")
    };
    dispatch_or_report(
        client,
        Command::SubmitAnswer {
            submission: UserSubmission::SandboxExercise {
                submitted_artifact,
                submit_final,
                confidence_pct,
            },
        },
    )
    .await;
    Ok(true)
}

async fn prompt_step(client: &mut DaemonClient) -> Result<bool, BoxError> {
    let Some(reasoning) = read_line("Reasoning scratchpad (or command): ")? else {
        return Ok(false);
    };
    if let Some(keep_going) = handle_command_word(client, &reasoning).await {
        return Ok(keep_going);
    }
    let Some(final_answer) = read_line("Final answer: ")? else {
        return Ok(false);
    };
    let Some(confidence_pct) = read_confidence()? else {
        return Ok(false);
    };
    dispatch_or_report(
        client,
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

async fn excerpt_interrogation_step(client: &mut DaemonClient) -> Result<bool, BoxError> {
    let Some(reasoning) = read_line("Reasoning scratchpad (optional, or command): ")? else {
        return Ok(false);
    };
    if let Some(keep_going) = handle_command_word(client, &reasoning).await {
        return Ok(keep_going);
    }
    let Some(final_answer) = read_line("Final answer: ")? else {
        return Ok(false);
    };
    if final_answer.trim().is_empty() {
        eprintln!("Final answer cannot be empty.");
        return Ok(true);
    }
    let Some(confidence_pct) = read_confidence()? else {
        return Ok(false);
    };
    dispatch_or_report(
        client,
        Command::SubmitAnswer {
            submission: UserSubmission::ExcerptInterrogation {
                reasoning_scratchpad: reasoning,
                final_answer,
                confidence_pct,
            },
        },
    )
    .await;
    Ok(true)
}

async fn teach_back_step(client: &mut DaemonClient) -> Result<bool, BoxError> {
    let Some(explanation) = read_line("Structured explanation (or command): ")? else {
        return Ok(false);
    };
    if let Some(keep_going) = handle_command_word(client, &explanation).await {
        return Ok(keep_going);
    }
    if explanation.trim().is_empty() {
        eprintln!("Explanation cannot be empty.");
        return Ok(true);
    }
    let Some(confidence_pct) = read_confidence()? else {
        return Ok(false);
    };
    dispatch_or_report(
        client,
        Command::SubmitAnswer {
            submission: UserSubmission::TeachBack {
                structured_explanation: explanation,
                confidence_pct,
            },
        },
    )
    .await;
    Ok(true)
}

async fn handle_command_word(client: &mut DaemonClient, input: &str) -> Option<bool> {
    match input.to_ascii_lowercase().as_str() {
        "quit" | "exit" => Some(false),
        "pause" => Some(!pause_and_report(client).await),
        "retry" => {
            eprintln!("retry is not available over the daemon protocol");
            Some(true)
        }
        "show progress" => {
            dispatch_or_report(client, Command::ShowProgress).await;
            Some(true)
        }
        "return" => {
            dispatch_or_report(client, Command::ReturnToStudy).await;
            Some(true)
        }
        "harder" => {
            dispatch_or_report(
                client,
                Command::SetDifficulty {
                    direction: DifficultyDirection::Harder,
                },
            )
            .await;
            Some(true)
        }
        "easier" => {
            dispatch_or_report(
                client,
                Command::SetDifficulty {
                    direction: DifficultyDirection::Easier,
                },
            )
            .await;
            Some(true)
        }
        "just tell me" => {
            dispatch_or_report(client, Command::JustTellMe).await;
            Some(true)
        }
        _ => None,
    }
}

async fn run_review_interactive(client: &mut DaemonClient) -> Result<(), BoxError> {
    println!(
        "Review session: {}",
        client.session_id().map(|id| id.as_str()).unwrap_or("-")
    );
    println!("Commands at any prompt: `pause`, `quit`");
    loop {
        render_interactive_view(client).await?;
        if client.is_finished() {
            break;
        }
        let Some(reasoning) = read_line("Reasoning scratchpad (or command): ")? else {
            break;
        };
        match reasoning.to_ascii_lowercase().as_str() {
            "quit" | "exit" => break,
            "pause" => {
                if dispatch_or_report(client, Command::PauseSession).await {
                    println!(
                        "Review paused. Resume with: intersect resume {}",
                        client.session_id().map(|id| id.as_str()).unwrap_or("-")
                    );
                }
                break;
            }
            "retry" => {
                eprintln!("retry is not available over the daemon protocol");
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
            client,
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

async fn drive_session(mut client: DaemonClient, json: bool) -> Result<(), BoxError> {
    let result = if json {
        run_json_loop(&mut client).await
    } else {
        run_interactive_loop(&mut client).await
    };
    let shutdown = client.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

async fn drive_review_session(mut client: DaemonClient, json: bool) -> Result<(), BoxError> {
    let result = if json {
        run_json_loop(&mut client).await
    } else {
        run_review_interactive(&mut client).await
    };
    let shutdown = client.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

async fn find_session(
    client: &mut DaemonClient,
    topic: Option<&str>,
    only_study: bool,
) -> Result<Option<SessionId>, BoxError> {
    let sessions = client.list_sessions().await?;
    let filter = topic.map(TopicId::from_title).transpose()?;
    let mut candidates: Vec<_> = sessions
        .sessions
        .into_iter()
        .filter(|session| {
            session.phase != TrackPhase::Completed
                && (!only_study || session.kind == SessionKind::Study)
                && filter
                    .as_ref()
                    .is_none_or(|topic| session.topic.as_ref() == Some(topic))
        })
        .collect();
    candidates.sort_by_key(|session| session.last_activity_at);
    Ok(candidates.pop().map(|session| session.session_id))
}

/// The open study session already learning `topic_id`, if any.
async fn find_session_for_topic(
    client: &mut DaemonClient,
    topic_id: &TopicId,
) -> Result<Option<SessionId>, BoxError> {
    let sessions = client.list_sessions().await?;
    let mut candidates: Vec<_> = sessions
        .sessions
        .into_iter()
        .filter(|session| {
            session.phase != TrackPhase::Completed
                && session.kind == SessionKind::Study
                && session.topic.as_ref() == Some(topic_id)
        })
        .collect();
    candidates.sort_by_key(|session| session.last_activity_at);
    Ok(candidates.pop().map(|session| session.session_id))
}

#[derive(Debug, Clone)]
struct StudyTopic {
    id: TopicId,
    title: String,
}

/// Resolves a `study` argument against the vault's existing topics: an explicit `--topic-id`
/// wins, else an exact id, a case-insensitive title, or the slug derived from the title.
fn resolve_study_topic(
    topics: &[intersect_protocol::TopicSummary],
    topic: Option<&str>,
    topic_id: Option<&str>,
) -> Result<Option<StudyTopic>, BoxError> {
    if let Some(raw) = topic_id {
        let id = TopicId::new(raw)?;
        let title = topics
            .iter()
            .find(|existing| existing.topic_id == id)
            .map(|existing| existing.title.clone())
            .unwrap_or_else(|| raw.to_owned());
        return Ok(Some(StudyTopic { id, title }));
    }
    let Some(raw) = topic.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let by_id = topics
        .iter()
        .find(|existing| existing.topic_id.as_str() == raw);
    let by_title = topics
        .iter()
        .find(|existing| existing.title.eq_ignore_ascii_case(raw));
    let derived = TopicId::from_title(raw).ok();
    let by_slug = derived
        .as_ref()
        .and_then(|id| topics.iter().find(|existing| &existing.topic_id == id));
    Ok(by_id.or(by_title).or(by_slug).map(|existing| StudyTopic {
        id: existing.topic_id.clone(),
        title: existing.title.clone(),
    }))
}

fn nothing_due_view() -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: None,
            phase: TrackPhase::Completed,
            stage: SessionStage::Debrief,
            visible_focus: None,
            turn_mode: TurnMode::Normal,
            difficulty: DifficultyBias::Standard,
            paused: false,
        },
        surface: SemanticSurface::SessionDebriefSurface {
            debrief: DebriefSummary {
                frontier_gains: Vec::new(),
                implicit_fire_refreshes: Vec::new(),
                newly_recorded_misconceptions: Vec::new(),
                summary_markdown: "Nothing is due for review right now.".into(),
            },
            track_completed: false,
        },
        last_feedback: None,
    }
}

fn print_nothing_due(json_mode: bool) -> Result<(), BoxError> {
    let view = nothing_due_view();
    if json_mode {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "session_id": "rev-00000000",
                "view": view,
            }))?
        );
    } else {
        println!("{}", render_view(&view, &[]));
    }
    Ok(())
}

async fn resolve_session(
    client: &mut DaemonClient,
    explicit: Option<String>,
) -> Result<SessionId, BoxError> {
    if let Some(raw) = explicit {
        return Ok(SessionId::new(raw)?);
    }
    let sessions = client.list_sessions().await?;
    match sessions.sessions.len() {
        0 => Err("no open sessions; start one with `intersect start`".into()),
        1 => Ok(sessions.sessions[0].session_id.clone()),
        _ => {
            let list = sessions
                .sessions
                .iter()
                .map(|session| {
                    format!(
                        "  {} ({:?}, {:?})",
                        session.session_id, session.kind, session.phase
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Err(format!("several sessions are open; pass --session <id>:\n{list}").into())
        }
    }
}

async fn run_ui(
    config: &ClientConfig,
    vault_path: &Path,
    action: UiAction,
) -> Result<(), BoxError> {
    let mut client = client_for(config, vault_path).await?;
    let result: Result<(), BoxError> = match action {
        UiAction::Inspect { session } => {
            let session_id = resolve_session(&mut client, session).await?;
            let inspected = client
                .inspect_workspace(InspectWorkspaceParams {
                    session_id: Some(session_id),
                })
                .await?;
            if config.json {
                println!("{}", serde_json::to_string_pretty(&inspected)?);
            } else {
                println!("Session: {}", inspected.session_id);
                println!("Kind: {:?}", inspected.kind);
                println!(
                    "Topic: {}",
                    inspected
                        .topic
                        .as_ref()
                        .map(|topic| topic.as_str())
                        .unwrap_or("-")
                );
                println!("Phase: {:?}", inspected.phase);
                println!("Stage: {:?}", inspected.stage);
                println!("View seq: {}", inspected.view_seq);
                println!("Paused: {}", inspected.paused);
                println!("Attached clients: {}", inspected.attached_clients);
                println!("Busy: {}", inspected.busy);
                println!("{}", render_view(&inspected.view, &[]));
            }
            Ok(())
        }
        UiAction::Dispatch {
            payload,
            session,
            expected_seq,
        } => {
            let raw = std::fs::read_to_string(&payload)?;
            let command: Command = serde_json::from_str(&raw)
                .map_err(|err| format!("invalid command JSON in {}: {err}", payload.display()))?;
            let session_id = resolve_session(&mut client, session).await?;
            client.attach_session(session_id.clone()).await?;
            let accepted = client.dispatch(command, expected_seq).await?;
            let view = client
                .view()
                .cloned()
                .ok_or("the daemon returned no view")?;
            if config.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "session_id": session_id,
                        "accepted": accepted,
                        "view": view,
                    }))?
                );
            } else {
                println!("Accepted (view_seq {}).", accepted.view_seq);
                println!("{}", render_view(&view, &[]));
            }
            Ok(())
        }
    };
    let shutdown = client.shutdown().await;
    result?;
    shutdown?;
    Ok(())
}

async fn run_daemon(
    config: &ClientConfig,
    vault_path: PathBuf,
    socket: Option<PathBuf>,
    stdio: bool,
    mcp: bool,
    idle_timeout: Option<u64>,
) -> Result<(), BoxError> {
    if mcp {
        let mut mcp_config = config.clone();
        if socket.is_some() {
            mcp_config.daemon_socket = socket;
        }
        let mut client = client_for(&mcp_config, &vault_path).await?;
        let serve_res = serve_mcp_stdio(&mut client).await;
        let shutdown_res = client.shutdown().await;
        serve_res?;
        shutdown_res?;
        return Ok(());
    }

    // Read the provider config without reconciling; Daemon::start takes the vault lock
    // before it opens (and reconciles) the vault.
    let vault = VaultStore::open_without_reconcile(&vault_path)?;
    let provider = match build_provider(&vault, config.provider.as_deref(), config.mock) {
        Ok(provider) => provider,
        // An explicit `--provider` that cannot run is an error. The vault's own choice is not:
        // the app has to open for its settings to fix it (a missing API key, say).
        Err(err) if config.provider.is_none() => {
            eprintln!("intersect daemon: {err}; choose a provider or add its API key in settings");
            Arc::new(UnavailableProvider::new(err.to_string()))
        }
        Err(err) => return Err(err),
    };
    drop(vault);

    let socket_path = socket.unwrap_or_else(|| default_socket_path(&vault_path));
    let mut options = DaemonOptions::new(&vault_path, provider);
    options.socket_path = socket_path;
    options.provider_id = config.provider.clone();
    options.model_override = config.model.clone();
    options.start_watcher = true;
    options.acquire_vault_lock = true;
    options.mock = config.mock;

    if stdio {
        let daemon = Daemon::start(options).await?;
        serve_stdio(daemon).await?;
        return Ok(());
    }

    #[cfg(unix)]
    {
        let daemon = Daemon::start(options).await?;
        let grace = Some(Duration::from_secs(idle_timeout.unwrap_or(1800)));
        let (tx, rx) = tokio::sync::watch::channel(false);
        let mut server = tokio::spawn(serve_unix(daemon, grace, rx));
        tokio::select! {
            result = &mut server => {
                result??;
            }
            _ = tokio::signal::ctrl_c() => {
                let _ = tx.send(true);
                server.await??;
            }
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = (options, idle_timeout);
        Err("the daemon's Unix socket transport is not available on this platform".into())
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("Error: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), BoxError> {
    let cli = Cli::parse();
    let vault_path = cli.vault.clone().unwrap_or_else(default_vault_path);
    let config = ClientConfig {
        embedded: cli.embedded,
        json: cli.json,
        mock: cli.mock,
        provider: cli.provider.clone(),
        model: cli.model.clone(),
        daemon_socket: cli.daemon_socket.clone(),
    };

    match cli.command {
        Commands::Vault {
            action: VaultAction::Rebuild { embedder },
        } => {
            let vault = VaultStore::open(&vault_path)?;
            let mut idx = SqliteIndex::open_or_rebuild(&vault)?;
            let rebuilt = maintenance::rebuild_index(&vault, &mut idx)?;
            let backfilled = maintenance::backfill_embeddings(
                &vault,
                &mut idx,
                config.mock,
                embedder.as_deref(),
            )
            .await?;
            let (sources, vectors) = (rebuilt.sources, backfilled.vectors);
            let backfilled = backfilled.backfilled;
            if config.json {
                println!(
                    "{}",
                    serde_json::to_string(&json!({
                        "status": "rebuilt",
                        "topics": rebuilt.topics,
                        "subskills": rebuilt.subskills,
                        "dag_edges": rebuilt.dag_edges,
                        "sources": sources,
                        "vectors": vectors,
                        "backfilled": backfilled,
                    }))?
                );
            } else {
                println!(
                    "Rebuilt {} ({} topics, {} subskills, {} DAG edges).",
                    idx.path().display(),
                    rebuilt.topics,
                    rebuilt.subskills,
                    rebuilt.dag_edges
                );
                println!("Sources: {sources} | Vectors: {vectors} (backfilled {backfilled}).");
            }
        }
        Commands::Vault {
            action: VaultAction::Watch,
        } => {
            let mut watcher = VaultWatcher::spawn(vault_path.clone())?;
            if config.json {
                println!(
                    "{}",
                    json!({ "status": "watching", "vault": vault_path.display().to_string() })
                );
            } else {
                println!(
                    "Watching {} for edits. Press Ctrl-C to stop.",
                    vault_path.display()
                );
            }
            io::stdout().flush()?;
            tokio::signal::ctrl_c().await?;
            watcher.stop();
        }
        Commands::Capture { concept, source } => {
            let vault = VaultStore::open(&vault_path)?;
            let mut idx = SqliteIndex::open_or_rebuild(&vault)?;
            let item = create_capture(
                &vault,
                &mut idx,
                &concept,
                source.as_deref().map(parse_source),
                Utc::now(),
            )?;
            if config.json {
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
        Commands::Ingest {
            path,
            id,
            title,
            embedder,
        } => {
            let source_id = id
                .map(SourceId::new)
                .transpose()
                .map_err(|err| format!("invalid --id: {err}"))?;
            let canonical = std::fs::canonicalize(&path).map_err(|err| {
                format!(
                    "path `{}` does not exist or is unreadable: {err}",
                    path.display()
                )
            })?;
            let mut client = client_for(&config, &vault_path).await?;
            let result = client
                .ingest_source(IngestSourceParams {
                    path: canonical.to_string_lossy().into_owned(),
                    source_id,
                    title,
                    embedder,
                })
                .await?;
            if config.json {
                println!("{}", serde_json::to_string(&result)?);
            } else {
                let note = vault_path
                    .join("sources")
                    .join(format!("{}.md", result.source.source_id));
                println!(
                    "{} source {} ({:?}, {} chunks) -> {}",
                    if result.reused_existing {
                        "Reused"
                    } else {
                        "Ingested"
                    },
                    result.source.source_id,
                    result.source.kind,
                    result.chunk_count,
                    note.display()
                );
                for skipped in &result.skipped {
                    println!("Skipped {skipped}");
                }
            }
            client.shutdown().await?;
        }
        Commands::Sources { action } => match action.unwrap_or(SourcesCommand::List) {
            SourcesCommand::List => {
                let mut client = client_for(&config, &vault_path).await?;
                let result = client.list_sources().await?;
                if config.json {
                    println!("{}", serde_json::to_string(&result)?);
                } else {
                    print!("{}", render_sources(&result));
                }
                client.shutdown().await?;
            }
            SourcesCommand::Outline { source_id } => {
                let source_id = SourceId::new(source_id)?;
                let mut client = client_for(&config, &vault_path).await?;
                let outline = client.get_source_outline(&source_id).await?;
                if config.json {
                    println!("{}", serde_json::to_string(&outline)?);
                } else {
                    print!("{}", render_source_outline(&outline));
                }
                client.shutdown().await?;
            }
        },
        Commands::Delete { target } => {
            let (target, yes) = match target {
                DeleteTarget::Topic {
                    topic_id,
                    sources,
                    yes,
                } => (
                    RemovalTarget::Topic {
                        topic_id: TopicId::new(topic_id)?,
                        delete_sources: sources,
                    },
                    yes,
                ),
                DeleteTarget::Session { session_id, yes } => (
                    RemovalTarget::Session {
                        session_id: SessionId::new(session_id)?,
                    },
                    yes,
                ),
                DeleteTarget::Source { source_id, yes } => (
                    RemovalTarget::Source {
                        source_id: SourceId::new(source_id)?,
                    },
                    yes,
                ),
                DeleteTarget::Capture { capture_id, yes } => (
                    RemovalTarget::Capture {
                        capture_id: CaptureId::new(capture_id)?,
                    },
                    yes,
                ),
            };
            run_removal(&config, &vault_path, target, yes).await?;
        }
        Commands::Reset { topic_id, yes } => {
            let target = RemovalTarget::ResetTopic {
                topic_id: TopicId::new(topic_id)?,
            };
            run_removal(&config, &vault_path, target, yes).await?;
        }
        Commands::Book {
            action:
                BookCommand::Plan {
                    source_id,
                    title,
                    target_level,
                    chapter,
                    language,
                },
        } => {
            let source_id = SourceId::new(source_id)?;
            let target_level = target_level.map(MasteryLevel::new).transpose()?;
            let mut client = client_for(&config, &vault_path).await?;
            let section_indices = if chapter.is_empty() {
                Vec::new()
            } else {
                let outline = client.get_source_outline(&source_id).await?;
                resolve_chapter_selectors(&chapter, &outline.sections)?
            };
            let plan = client
                .plan_book(PlanBookParams {
                    source_id,
                    title,
                    target_level,
                    section_indices,
                    study_language: language,
                })
                .await?;
            if config.json {
                println!("{}", serde_json::to_string(&plan)?);
            } else {
                print!("{}", render_plan_book(&plan));
            }
            client.shutdown().await?;
        }
        Commands::Topics => {
            let mut client = client_for(&config, &vault_path).await?;
            let result = client.list_topics().await?;
            if config.json {
                println!("{}", serde_json::to_string(&result)?);
            } else {
                print!("{}", render_topics(&result.topics));
            }
            client.shutdown().await?;
        }
        Commands::Start {
            topic,
            target,
            ambiguous,
            capture,
            sources,
            embedder,
            topic_id,
            chapter,
            pages,
        } => {
            if topic.is_none() && capture.is_none() && topic_id.is_none() {
                return Err("give a topic, --topic-id <id>, or --capture <id>".into());
            }
            if (!chapter.is_empty() || pages.is_some()) && sources.len() != 1 {
                return Err(format!(
                    "--chapter and --pages need exactly one --source, but {} were given",
                    sources.len()
                )
                .into());
            }
            let capture_id = capture.map(CaptureId::new).transpose()?;
            let topic_id = topic_id.map(TopicId::new).transpose()?;
            let target_level = MasteryLevel::new(target)?;
            let page_range = pages.as_deref().map(parse_page_range).transpose()?;
            let mut client = client_for(&config, &vault_path).await?;
            let mut source_ids = Vec::new();
            let mut seen = BTreeSet::new();
            for entry in &sources {
                let source_id = ingest_source_entry(&mut client, entry, embedder.clone()).await?;
                if seen.insert(source_id.clone()) {
                    source_ids.push(source_id);
                }
            }
            let source_scopes = if chapter.is_empty() && page_range.is_none() {
                Vec::new()
            } else {
                let scoped_source = source_ids
                    .first()
                    .ok_or("--chapter and --pages need exactly one --source")?;
                let section_indices = if chapter.is_empty() {
                    Vec::new()
                } else {
                    let outline = client.get_source_outline(scoped_source).await?;
                    resolve_chapter_selectors(&chapter, &outline.sections)?
                };
                let (page_start, page_end) = match page_range {
                    Some((start, end)) => (Some(start), Some(end)),
                    None => (None, None),
                };
                vec![SourceScope {
                    source_id: scoped_source.clone(),
                    source_content_hash: String::new(),
                    section_indices,
                    page_start,
                    page_end,
                }]
            };
            client
                .start_track(StartTrackParams {
                    topic,
                    capture_id,
                    target_level: Some(target_level),
                    ambiguous,
                    source_ids,
                    topic_id,
                    source_scopes,
                    parent_topic: None,
                })
                .await?;
            drive_session(client, config.json).await?;
        }
        Commands::Study { topic, topic_id } => {
            let mut client = client_for(&config, &vault_path).await?;
            let topics = client.list_topics().await?;
            let resolved =
                resolve_study_topic(&topics.topics, topic.as_deref(), topic_id.as_deref())?;
            let existing = match &resolved {
                Some(topic) => find_session_for_topic(&mut client, &topic.id).await?,
                None if topic.is_none() && topic_id.is_none() => {
                    find_session(&mut client, None, true).await?
                }
                None => None,
            };
            match (existing, resolved) {
                (Some(session_id), _) => {
                    client.attach_session(session_id).await?;
                    if client.is_paused() {
                        client
                            .dispatch(Command::ResumeSession, Some(client.view_seq()))
                            .await?;
                    }
                }
                (None, Some(topic)) => {
                    client
                        .start_track(StartTrackParams {
                            topic: Some(topic.title),
                            capture_id: None,
                            target_level: None,
                            ambiguous: false,
                            source_ids: Vec::new(),
                            topic_id: Some(topic.id),
                            source_scopes: Vec::new(),
                            parent_topic: None,
                        })
                        .await?;
                }
                (None, None) => {
                    let topic_prompt = topic
                        .filter(|raw| !raw.trim().is_empty())
                        .unwrap_or_else(|| "General Study".into());
                    client
                        .start_track(StartTrackParams {
                            topic: Some(topic_prompt),
                            capture_id: None,
                            target_level: None,
                            ambiguous: false,
                            source_ids: Vec::new(),
                            topic_id: None,
                            source_scopes: Vec::new(),
                            parent_topic: None,
                        })
                        .await?;
                }
            }
            drive_session(client, config.json).await?;
        }
        Commands::Resume { session_id } => {
            let mut client = client_for(&config, &vault_path).await?;
            let session_id = match session_id {
                Some(raw) => SessionId::new(raw)?,
                None => find_session(&mut client, None, true)
                    .await?
                    .ok_or("no active sessions found in vault")?,
            };
            let is_open = client
                .list_sessions()
                .await?
                .sessions
                .iter()
                .any(|session| session.session_id == session_id);
            if is_open {
                client.attach_session(session_id.clone()).await?;
            } else {
                client
                    .resume_session(ResumeSessionParams {
                        session_id: Some(session_id.clone()),
                    })
                    .await?;
            }
            if client.is_paused() {
                client
                    .dispatch(Command::ResumeSession, Some(client.view_seq()))
                    .await?;
            }
            if session_id.as_str().starts_with("rev-") {
                drive_review_session(client, config.json).await?;
            } else {
                drive_session(client, config.json).await?;
            }
        }
        Commands::Review { quick } => {
            let mut client = client_for(&config, &vault_path).await?;
            match client.start_review(StartReviewParams { quick }).await {
                Ok(_) => drive_review_session(client, config.json).await?,
                Err(error) if error.data_kind() == Some("nothing_due") => {
                    print_nothing_due(config.json)?;
                    client.shutdown().await?;
                }
                Err(error) => return Err(error.into()),
            }
        }
        Commands::Config { action } => {
            run_config(&config, &vault_path, action).await?;
        }
        Commands::Daemon {
            socket,
            stdio,
            mcp,
            idle_timeout,
        } => {
            run_daemon(&config, vault_path, socket, stdio, mcp, idle_timeout).await?;
        }
        Commands::Ui { action } => {
            run_ui(&config, &vault_path, action).await?;
        }
    }

    Ok(())
}
