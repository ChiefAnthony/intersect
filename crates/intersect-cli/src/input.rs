//! Parsing of learner input typed at the interactive prompts, and the CLI argument surface.

use std::path::PathBuf;

use clap::{Parser, Subcommand};
use intersect_domain::CodeSpan;

#[derive(Debug, Parser)]
#[command(name = "intersect", about = "Local-first Socratic deep-study engine")]
pub struct Cli {
    /// Vault directory path (default: ~/.intersect/vault)
    #[arg(long, env = "INTERSECT_VAULT", global = true)]
    pub vault: Option<PathBuf>,

    /// Provider preset from config.toml
    #[arg(long, global = true)]
    pub provider: Option<String>,

    /// Override the model passed to the provider or CLI harness
    #[arg(long, global = true)]
    pub model: Option<String>,

    /// Run with the deterministic MockLlmProvider (no API keys required)
    #[arg(long, global = true)]
    pub mock: bool,

    /// Machine-readable newline-delimited JSON mode
    #[arg(long, global = true)]
    pub json: bool,

    /// Run the daemon core in-process over the in-memory transport
    #[arg(long, global = true)]
    pub embedded: bool,

    /// Daemon socket for client commands (default: the protocol socket for the vault)
    #[arg(long, env = "INTERSECT_SOCKET", global = true)]
    pub daemon_socket: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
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
        /// Start from a pending capture: its concept becomes the topic
        #[arg(long)]
        capture: Option<String>,
        /// Attach a source by path (ingested first) or by existing source id
        #[arg(long = "source")]
        sources: Vec<String>,
        /// Embedder for newly ingested sources (`hash` or a configured provider)
        #[arg(long)]
        embedder: Option<String>,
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
    /// Ingest a PDF, Markdown file/folder, or codebase into the vault
    Ingest {
        /// File or directory to ingest
        path: PathBuf,
        /// Explicit source id (validated as a slug)
        #[arg(long)]
        id: Option<String>,
        /// Human-readable source title
        #[arg(long)]
        title: Option<String>,
        /// Embedder for the new chunks (`hash` or a configured provider)
        #[arg(long)]
        embedder: Option<String>,
    },
    /// Vault maintenance commands
    Vault {
        #[command(subcommand)]
        action: VaultAction,
    },
    /// Run the local daemon (Unix socket by default, --stdio, or --mcp)
    Daemon {
        /// Socket path (default: the protocol socket for the vault)
        #[arg(long, env = "INTERSECT_SOCKET")]
        socket: Option<PathBuf>,
        /// Serve one NDJSON connection on stdin/stdout and exit on EOF
        #[arg(long, conflicts_with = "mcp")]
        stdio: bool,
        /// Serve Model Context Protocol (MCP) JSON-RPC 2.0 tools on stdin/stdout, bridged to the vault daemon
        #[arg(long, conflicts_with = "stdio")]
        mcp: bool,
        /// Idle-exit grace in seconds for the Unix socket server
        #[arg(long)]
        idle_timeout: Option<u64>,
    },
    /// Inspect or command an open daemon session
    Ui {
        #[command(subcommand)]
        action: UiAction,
    },
}

#[derive(Debug, Subcommand)]
pub enum UiAction {
    /// Print the authoritative view and session metadata
    Inspect {
        #[arg(long)]
        session: Option<String>,
    },
    /// Dispatch a typed Command JSON file to an open session
    Dispatch {
        payload: PathBuf,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        expected_seq: Option<u64>,
    },
}

#[derive(Debug, Subcommand)]
pub enum VaultAction {
    /// Rebuild .intersect-index.sqlite strictly from Markdown vault and .events.jsonl
    Rebuild {
        /// Backfill missing chunk vectors with this embedder (`hash` or a configured provider)
        #[arg(long)]
        embedder: Option<String>,
    },
    /// Keep the SQLite index in sync with edits made in Obsidian, until Ctrl-C
    Watch,
}

/// Parses line selections such as `3`, `3-4,7` or `2, 5-6` into inclusive 1-based spans.
pub fn parse_spans(raw: &str) -> Result<Vec<CodeSpan>, String> {
    let mut spans = Vec::new();
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (parse_line(a)?, parse_line(b)?),
            None => {
                let n = parse_line(part)?;
                (n, n)
            }
        };
        if start > end {
            return Err(format!("`{part}` runs backwards"));
        }
        spans.push(CodeSpan {
            start_line: start,
            end_line: end,
        });
    }
    if spans.is_empty() {
        return Err("select at least one line, e.g. `3` or `3-4,7`".into());
    }
    Ok(spans)
}

fn parse_line(raw: &str) -> Result<u32, String> {
    let n: u32 = raw
        .trim()
        .parse()
        .map_err(|_| format!("`{}` is not a line number", raw.trim()))?;
    if n == 0 {
        return Err("lines are numbered from 1".into());
    }
    Ok(n)
}

/// The choices at a block debrief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebriefChoice {
    NextBlock,
    EndBlock,
}

pub fn parse_debrief_choice(raw: &str) -> Option<DebriefChoice> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "next" | "n" | "" => Some(DebriefChoice::NextBlock),
        "end" | "e" | "quit" | "exit" => Some(DebriefChoice::EndBlock),
        _ => None,
    }
}

/// The submission actions available on a `SandboxExerciseSurface`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxAction {
    RunTests,
    SubmitFinal,
}

pub fn parse_sandbox_action(raw: &str) -> Option<SandboxAction> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "run" | "r" | "test" | "tests" => Some(SandboxAction::RunTests),
        "submit" | "s" | "final" => Some(SandboxAction::SubmitFinal),
        _ => None,
    }
}
