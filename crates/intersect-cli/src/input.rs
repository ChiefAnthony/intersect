//! Parsing of learner input typed at the interactive prompts, and the CLI argument surface.

use std::collections::BTreeSet;
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use intersect_domain::{CodeSpan, SourceSection};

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
        /// Topic to study. Omit it when starting from a capture or --topic-id.
        #[arg(
            required_unless_present_any = ["capture", "topic_id"],
            conflicts_with = "capture"
        )]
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
        /// Existing topic id to launch instead of deriving one from the prompt
        #[arg(long = "topic-id")]
        topic_id: Option<String>,
        /// Restrict a single --source to this chapter (1-based number or title)
        #[arg(long)]
        chapter: Vec<String>,
        /// Restrict a single --source to this page range (1-based, `15-22` or `7`)
        #[arg(long)]
        pages: Option<String>,
    },
    /// Start or resume a deep-study session for a topic
    Study {
        /// Topic title or id. Matches an existing topic when one fits, then resumes it.
        topic: Option<String>,
        /// Existing topic id to study (skips slug derivation)
        #[arg(long = "topic-id")]
        topic_id: Option<String>,
    },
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
    /// List ingested sources or print one source's chapter outline
    Sources {
        /// Omit to list sources, or choose `list` / `outline`
        #[command(subcommand)]
        action: Option<SourcesCommand>,
    },
    /// Plan a book as a parent container with per-chapter child topics
    Book {
        #[command(subcommand)]
        action: BookCommand,
    },
    /// List topics, grouping planned chapters under their book containers
    Topics,
    /// Delete a track, book, session, source or capture. Files go to the vault's .trash folder.
    Delete {
        #[command(subcommand)]
        target: DeleteTarget,
    },
    /// Start a track or book over: keep its skills and sources, clear sessions and progress
    Reset {
        /// Topic id of the track or book
        topic_id: String,
        /// Go ahead without asking
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Vault maintenance commands
    Vault {
        #[command(subcommand)]
        action: VaultAction,
    },
    /// Show or switch the LLM provider and models without editing config.toml
    Config {
        #[command(subcommand)]
        action: ConfigAction,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ModelRole {
    Tutor,
    Architect,
    Extractor,
    Ingestion,
    Author,
}

#[derive(Debug, Subcommand)]
pub enum ConfigAction {
    /// Show the default provider, the model per role, and which providers can run
    Show,
    /// Make a provider the default. Without --model its recommended split is applied (or the
    /// provider default when it has none); with --model, every role switches to that model.
    Use {
        /// Provider id from config.toml (see `intersect config show`)
        provider: String,
    },
    /// Set the model for every role, or for one role with --role
    Model {
        /// Model id, for example `sonnet`
        model: String,
        /// Change only this role
        #[arg(long, value_enum)]
        role: Option<ModelRole>,
        /// Also set the reasoning effort for that role (or every role); `default` clears it
        #[arg(long)]
        effort: Option<String>,
    },
    /// Set the reasoning effort for every role, or for one role with --role
    Effort {
        /// A level the provider accepts (see `config show`), or `default`
        level: String,
        /// Change only this role
        #[arg(long, value_enum)]
        role: Option<ModelRole>,
    },
    /// Apply the recommended split for the current provider: the strong model on the tutor
    /// and planner, cheaper ones on the rest
    Recommended,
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
pub enum DeleteTarget {
    /// Delete a track, or a book with all its chapters
    Topic {
        topic_id: String,
        /// Also remove sources no remaining track uses
        #[arg(long)]
        sources: bool,
        /// Go ahead without asking
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Delete one session. Progress it already earned stays.
    Session {
        session_id: String,
        /// Go ahead without asking
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Delete a source that no track uses. Your original file is never touched.
    Source {
        source_id: String,
        /// Go ahead without asking
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Delete a captured concept
    Capture {
        capture_id: String,
        /// Go ahead without asking
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SourcesCommand {
    /// List ingested sources
    List,
    /// Print a source's chapter and section outline
    Outline {
        /// Source id
        source_id: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BookCommand {
    /// Scaffold a book container and its chapter topics
    Plan {
        /// Source id
        source_id: String,
        /// Title for the parent book topic (defaults to the source title)
        #[arg(long)]
        title: Option<String>,
        /// Target mastery level for the planned chapters (1..=5)
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..=5))]
        target_level: Option<u8>,
        /// Chapter selector (1-based number or title substring); repeatable
        #[arg(long)]
        chapter: Vec<String>,
        /// Study language for this book's topics (`en` or `sv`); overrides detection
        #[arg(long)]
        language: Option<String>,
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

/// Parses `"12-25"` or a single page `"12"` into an inclusive 1-based page range.
pub fn parse_page_range(spec: &str) -> Result<(u32, u32), String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("page range cannot be empty; use `12` or `12-25`".into());
    }
    let (start, end) = match spec.split_once('-') {
        Some((start, end)) => (parse_page(start)?, parse_page(end)?),
        None => {
            let page = parse_page(spec)?;
            (page, page)
        }
    };
    if start > end {
        return Err(format!(
            "page range `{spec}` runs backwards; the start must not exceed the end"
        ));
    }
    Ok((start, end))
}

fn parse_page(raw: &str) -> Result<u32, String> {
    let raw = raw.trim();
    let page: u32 = raw
        .parse()
        .map_err(|_| format!("`{raw}` is not a page number"))?;
    if page == 0 {
        return Err("pages are numbered from 1".into());
    }
    Ok(page)
}

/// Resolves chapter selectors to the `section_index` values stored in a `SourceScope`.
///
/// A selector is either a 1-based position in the outline (the number printed by
/// `intersect sources outline`, so `sections[n - 1]` is matched) or a case-insensitive
/// title selector. Exact title matches win; otherwise a unique substring match is used.
/// Ambiguous and unknown selectors return an error that lists the choices.
pub fn resolve_chapter_selectors(
    selectors: &[String],
    sections: &[SourceSection],
) -> Result<Vec<u32>, String> {
    if selectors.is_empty() {
        return Err("select at least one chapter".into());
    }
    if sections.is_empty() {
        return Err(
            "this source has no chapter outline; omit --chapter to scope by page only".into(),
        );
    }

    let mut resolved = BTreeSet::new();
    for selector in selectors {
        let selector = selector.trim();
        if selector.is_empty() {
            return Err("chapter selectors cannot be empty".into());
        }

        if let Ok(position) = selector.parse::<usize>() {
            if position == 0 || position > sections.len() {
                return Err(format!(
                    "chapter `{selector}` is out of range; choose 1..={}",
                    sections.len()
                ));
            }
            resolved.insert(sections[position - 1].section_index);
            continue;
        }

        let needle = selector.to_lowercase();
        let exact: Vec<(usize, &SourceSection)> = sections
            .iter()
            .enumerate()
            .filter(|(_, section)| section.title.to_lowercase() == needle)
            .collect();
        let matches = if exact.is_empty() {
            sections
                .iter()
                .enumerate()
                .filter(|(_, section)| section.title.to_lowercase().contains(&needle))
                .collect::<Vec<_>>()
        } else {
            exact
        };

        match matches.as_slice() {
            [] => {
                return Err(format!(
                    "no chapter matches `{selector}`. Available chapters:\n{}",
                    section_choices(sections)
                ));
            }
            [(_, section)] => {
                resolved.insert(section.section_index);
            }
            ambiguous => {
                let choices = ambiguous
                    .iter()
                    .map(|(position, section)| format!("  {}. {}", position + 1, section.title))
                    .collect::<Vec<_>>()
                    .join("\n");
                return Err(format!(
                    "chapter `{selector}` is ambiguous; it matches:\n{choices}\nUse the chapter number or a fuller title."
                ));
            }
        }
    }
    Ok(resolved.into_iter().collect())
}

fn section_choices(sections: &[SourceSection]) -> String {
    sections
        .iter()
        .enumerate()
        .map(|(position, section)| format!("  {:>2}. {}", position + 1, section.title))
        .collect::<Vec<_>>()
        .join("\n")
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
