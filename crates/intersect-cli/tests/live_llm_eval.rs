//! Opt-in live-LLM Socratic evaluation against the real `intersect` binary.
//!
//! The ignored test drives a real prose book through ingest, book planning, a fresh
//! diagnostic placement, a placed-topic deep-study block, and the placed-topic re-entry path.
//! It defaults to the zero-key `claude-code` harness with `--embedder hash`, so a live run needs
//! no paid API key. The non-ignored fixture test keeps this file exercised by every plain
//! `cargo test --workspace` run.
//!
//! Run the live eval with:
//!
//! ```sh
//! INTERSECT_LIVE_EVAL=1 cargo test -p intersect-cli --test live_llm_eval -- --ignored --nocapture
//! ```

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Output, Stdio};
use std::time::{Duration, Instant};

use intersect_domain::{
    ActiveWorkspaceView, Command, ConfidencePct, DomainEvent, EventEnvelope, HASH_EMBEDDING_DIMS,
    SemanticSurface, SessionStage, SourceId, SourceKind, TrackPhase, TurnMode, UserSubmission,
    is_front_or_back_matter,
};
use intersect_engine::{SessionState, validate_single_question};
use intersect_memory::{EmbeddingConfig, VaultStore, chunk_source_path};
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_intersect");
const LIVE_FLAG: &str = "INTERSECT_LIVE_EVAL";
const DEFAULT_PROVIDER: &str = "claude-code";
const DEFAULT_MODEL: &str = "sonnet";
const RUN_HINT: &str = "INTERSECT_LIVE_EVAL=1 cargo test -p intersect-cli --test live_llm_eval -- --ignored --nocapture";

/// A realistic two-chapter technical book about storage engines, written as one Markdown source.
///
/// Only level-1 headings are used, because `plan_book` maps every extracted outline section to a
/// chapter. Sub-points are bold labels inside a chapter body, not headings.
fn storage_engines_book_markdown() -> String {
    r#"# Chapter 1: Write-Ahead Logs and Crash Recovery

**The write-ahead rule.** A storage engine may not write a modified data page to its final
location until the log record describing that change is durable. The log is an append-only
sequence of records ordered by a monotonically increasing log sequence number (LSN). Every record
carries the transaction id, the page id, the before-image, the after-image, and the LSN. Durability
comes from forcing the log to stable storage before acknowledging a commit, not from writing the
page itself.

**Recovery invariant.** After a crash, recovery replays every durable log record whose LSN is
greater than the last checkpoint LSN, then undoes transactions that have no commit record.
Replay must be idempotent: a page stores its applied LSN, so a redo record whose LSN is not
greater than the page LSN is skipped. Checkpoints bound how far back recovery must scan, and a
checkpoint is only valid once the corresponding dirty pages are durable.

**Failure modes.** Three failure modes break naive implementations. First, a torn 4 KiB sector can
leave half a log record on disk, so records need checksums and recovery must discard an
incomplete trailing record. Second, a lying fsync or a write-back cache can acknowledge a record
that is not durable, which is why the log must be forced in order. Third, a checkpoint that
advances past pages which are still only in memory silently loses the redo work, because recovery
starts after the checkpoint and never replays those changes.

**Crash windows.** If the process dies after the log force but before the data page write, recovery
redoes the change. If it dies after the page write but before the commit record, recovery undoes
the change using the before-images. The invariant is that the log, not the page file, is the
authority for what survived, so a page file may be stale or torn as long as every committed change
is replayed from the log.

# Chapter 2: LSM-Trees, SSTables, and Compaction

**Write path.** An LSM-tree buffers writes in a mutable memtable, typically a sorted in-memory
structure, and appends each write to a write-ahead log for durability. When the memtable exceeds a
size threshold it becomes immutable, is flushed to disk as a sorted string table (SSTable), and a
new memtable plus log are started. An SSTable stores keys in sorted order with a sparse index and a
Bloom filter, so a point lookup probes the memtable, then each level from newest to oldest, and
stops at the first matching key.

**Compaction invariant.** Compaction merges several SSTables into a new sorted run and discards
obsolete versions. For a key that appears in several inputs, the newest version must survive. A
tombstone may only be dropped when no older level below the compaction can still hold a value for
that key, because dropping it too early resurrects a deleted key on the next read.

**Amplification tradeoffs.** Size-tiered compaction rewrites large runs rarely, which keeps write
amplification low but read and space amplification high. Leveled compaction keeps each level sorted
and disjoint with a small size ratio, which keeps reads and space bounded but rewrites overlapping
files many times. The three costs trade against each other; no layout minimizes all three at once.

**Failure modes.** A compaction that crashes midway must not publish a half-written table. The
manifest update that installs the new SSTables and removes the old ones has to be atomic, otherwise
a restart can reference files that were deleted or ignore files that were created. A lost manifest
edit leaks disk space, and a stale manifest pointer can make a reader miss the newest version of a
key. Flushing the memtable without first syncing its log record can also lose acknowledged writes.
"#
    .to_owned()
}

/// Writes the synthetic book into `dir` and returns its path.
fn write_synthetic_book(dir: &Path) -> PathBuf {
    let path = dir.join("storage-engines.md");
    fs::write(&path, storage_engines_book_markdown()).unwrap();
    path
}

/// The fixture must always parse as a multi-section Markdown source so `cargo test` exercises
/// this file even when the live model is not available.
#[test]
fn eval_fixture_markdown_is_multi_chapter_and_non_empty() {
    let tmp = TempDir::new().unwrap();
    let path = write_synthetic_book(tmp.path());
    let source_id = SourceId::new("storage-engines-fixture").unwrap();
    let chunked = chunk_source_path(&source_id, &path).unwrap();

    assert_eq!(chunked.kind, SourceKind::Markdown);
    assert!(!chunked.chunks.is_empty(), "fixture produced no chunks");
    assert!(
        chunked
            .chunks
            .iter()
            .all(|chunk| !chunk.content.trim().is_empty()),
        "fixture produced an empty chunk"
    );
    assert_eq!(
        chunked.sections.len(),
        2,
        "fixture should be exactly two chapters"
    );
    let titles: Vec<&str> = chunked
        .sections
        .iter()
        .map(|section| section.title.as_str())
        .collect();
    assert_eq!(titles[0], "Chapter 1: Write-Ahead Logs and Crash Recovery");
    assert_eq!(titles[1], "Chapter 2: LSM-Trees, SSTables, and Compaction");
    for chapter in ["Chapter 1:", "Chapter 2:"] {
        assert!(
            chunked.outline_markdown.contains(chapter),
            "outline is missing {chapter}: {}",
            chunked.outline_markdown
        );
    }
    let all_text: String = chunked
        .chunks
        .iter()
        .map(|chunk| chunk.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for invariant in [
        "write-ahead rule",
        "Recovery invariant",
        "Compaction invariant",
        "tombstone",
    ] {
        assert!(
            all_text.contains(invariant),
            "fixture lost `{invariant}` when chunked"
        );
    }
}

fn env_or(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

fn confidence(pct: u8) -> ConfidencePct {
    ConfidencePct::new(pct).unwrap()
}

/// Writes a vault config that embeds retrieval queries with the offline hash embedder, matching
/// the chunks ingested with `--embedder hash`. No API key is involved.
fn write_hash_embedding_config(vault: &Path) {
    let store = VaultStore::open(vault).unwrap();
    let mut config = store.load_config().unwrap();
    config.embeddings = EmbeddingConfig {
        provider: "hash".into(),
        model: "hash".into(),
        dimensions: HASH_EMBEDDING_DIMS,
    };
    store.save_config(&config).unwrap();
}

fn run_cli(vault: &Path, args: &[&str]) -> Output {
    Process::new(BIN)
        .arg("--vault")
        .arg(vault)
        .args(args)
        .output()
        .unwrap()
}

fn run_cli_ok(vault: &Path, args: &[&str]) -> Value {
    let output = run_cli(vault, args);
    assert!(
        output.status.success(),
        "`intersect {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "`intersect {}` did not print one JSON value: {err}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

/// One `--json` frame printed by the CLI.
struct Frame {
    session_id: Option<String>,
    view: ActiveWorkspaceView,
}

impl Frame {
    fn parse(line: &str) -> Self {
        let raw: Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|err| panic!("frame is not JSON ({err}): {line:?}"));
        assert!(raw.get("error").is_none(), "engine error frame: {raw}");
        let session_id = raw["session_id"].as_str().map(str::to_owned);
        let view = serde_json::from_value(raw["view"].clone())
            .unwrap_or_else(|err| panic!("frame has no view ({err}): {raw}"));
        Self { session_id, view }
    }
}

/// A live `intersect --provider <provider> --model <model> --embedded --json` session.
struct LiveSession {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
    first: Frame,
}

impl LiveSession {
    fn spawn(vault: &Path, provider: &str, model: &str, args: &[&str]) -> Self {
        let mut child = Process::new(BIN)
            .arg("--vault")
            .arg(vault)
            .args([
                "--provider",
                provider,
                "--model",
                model,
                "--embedded",
                "--json",
            ])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(
            n > 0,
            "intersect closed stdout before its first frame: {}",
            args.join(" ")
        );
        Self {
            child,
            stdin,
            reader,
            first: Frame::parse(&line),
        }
    }

    /// Sends one command, returning the settled view and how long the turn took.
    fn send(&mut self, command: &Command) -> (Frame, Duration) {
        let started = Instant::now();
        let stdin = self.stdin.as_mut().expect("session already closed");
        writeln!(stdin, "{}", serde_json::to_string(command).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).unwrap();
        assert!(n > 0, "intersect exited before answering {command:?}");
        let frame = Frame::parse(&line);
        (frame, started.elapsed())
    }

    fn finish(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "intersect exited with {status}");
    }
}

struct Answer {
    scratchpad: String,
    final_answer: String,
    confidence: u8,
}

impl Answer {
    fn new(scratchpad: &str, final_answer: &str, confidence: u8) -> Self {
        Self {
            scratchpad: scratchpad.into(),
            final_answer: final_answer.into(),
            confidence,
        }
    }

    fn submission(&self) -> Command {
        Command::SubmitAnswer {
            submission: UserSubmission::PromptAndReason {
                reasoning_scratchpad: self.scratchpad.clone(),
                final_answer: self.final_answer.clone(),
                confidence_pct: confidence(self.confidence),
            },
        }
    }
}

struct TurnLog {
    label: String,
    phase: TrackPhase,
    stage: SessionStage,
    mode: TurnMode,
    question: String,
    scaffold: Option<String>,
    feedback: Option<String>,
    latency: Duration,
}

fn feedback_text(view: &ActiveWorkspaceView) -> Option<String> {
    view.last_feedback
        .as_ref()
        .map(|feedback| format!("{:?} — {}", feedback.verdict, feedback.summary))
}

fn scaffold_text(view: &ActiveWorkspaceView) -> Option<String> {
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface { scaffold_card, .. } => {
            scaffold_card.as_ref().map(|card| card.trim().to_owned())
        }
        _ => None,
    }
}

fn question_text(view: &ActiveWorkspaceView) -> String {
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } => prompt_markdown.clone(),
        SemanticSurface::TeachBackSurface { target_concept, .. } => {
            format!("Teach back: {target_concept}")
        }
        SemanticSurface::ExcerptInterrogationSurface { question, .. } => question.clone(),
        other => format!("{other:?}"),
    }
}

fn format_latency(latency: Duration) -> String {
    format!("{:.0} ms", latency.as_secs_f64() * 1000.0)
}

fn log_turn(label: impl Into<String>, view: &ActiveWorkspaceView, latency: Duration) -> TurnLog {
    let scaffold = scaffold_text(view);
    let feedback = feedback_text(view);
    TurnLog {
        label: label.into(),
        phase: view.header.phase,
        stage: view.header.stage,
        mode: view.header.turn_mode,
        question: question_text(view),
        scaffold,
        feedback,
        latency,
    }
}

fn print_turn(turn: &TurnLog) {
    println!(
        "\n[{}] {} · phase={:?} stage={:?} mode={:?}",
        turn.label,
        format_latency(turn.latency),
        turn.phase,
        turn.stage,
        turn.mode
    );
    println!("  Q: {}", turn.question.trim());
    if let Some(scaffold) = &turn.scaffold {
        println!("  Foothold: {scaffold}");
    }
    if let Some(feedback) = &turn.feedback {
        println!("  Feedback: {feedback}");
    }
}

/// Structural single-question hygiene, using the engine's own gate. It rejects empty questions,
/// more than one question mark outside code and quotes (including `??`), multi-part lists, and
/// two-clause compounds while allowing zero-`?` imperatives and short tags such as "and why?".
fn assert_single_question(prompt: &str, context: &str) {
    let trimmed = prompt.trim();
    assert!(!trimmed.is_empty(), "{context}: prompt is empty");
    if let Err(error) = validate_single_question(trimmed) {
        panic!("{context}: prompt failed the engine single-question gate: {error}\n{trimmed}");
    }
}

fn assert_diagnostic_view(view: &ActiveWorkspaceView, index: usize) {
    assert_eq!(
        view.header.phase,
        TrackPhase::Diagnostic,
        "diagnostic turn {index} left the diagnostic phase"
    );
    assert!(
        view.last_feedback.is_none(),
        "diagnostic turn {index} carried feedback: {view:?}"
    );
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown,
            scaffold_card,
            ..
        } => {
            assert!(
                scaffold_card.is_none(),
                "diagnostic turn {index} surfaced a foothold: {scaffold_card:?}"
            );
            assert_single_question(prompt_markdown, &format!("diagnostic turn {index}"));
        }
        other => panic!("diagnostic turn {index} surfaced {other:?}"),
    }
}

fn assert_no_code_surface(view: &ActiveWorkspaceView, context: &str) {
    match &view.surface {
        SemanticSurface::SandboxExerciseSurface { .. } => {
            panic!("{context}: SandboxExerciseSurface appeared for a prose book")
        }
        SemanticSurface::FlawSpotterSurface { .. } => {
            panic!("{context}: FlawSpotterSurface appeared for a prose book")
        }
        _ => {}
    }
}

/// Every assessed deep-study turn carries feedback unless the engine committed a clean transition
/// (a mode or focus change, an authored card, or a phase change) whose opener is not an assessment.
fn assert_assessed_feedback(previous: &ActiveWorkspaceView, next: &ActiveWorkspaceView) {
    if next.header.phase != TrackPhase::DeepStudySession {
        return;
    }
    if next.header.turn_mode != previous.header.turn_mode
        || next.header.visible_focus != previous.header.visible_focus
    {
        return;
    }
    if !matches!(next.surface, SemanticSurface::PromptAndReasonSurface { .. }) {
        return;
    }
    assert!(
        next.last_feedback.is_some(),
        "assessed turn produced no last_feedback: mode={:?} prompt={}",
        next.header.turn_mode,
        question_text(next)
    );
}

fn select_eval_chapter<'a>(chapters: &'a [Value], selector: Option<&str>) -> &'a Value {
    assert!(!chapters.is_empty(), "book plan produced no chapters");
    let chosen = match selector.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            if let Ok(one_based) = raw.parse::<usize>() {
                assert!(
                    one_based >= 1 && one_based <= chapters.len(),
                    "INTERSECT_EVAL_CHAPTER={one_based} is out of range 1..={}",
                    chapters.len()
                );
                &chapters[one_based - 1]
            } else {
                let needle = raw.to_ascii_lowercase();
                chapters
                    .iter()
                    .find(|chapter| {
                        chapter["title"]
                            .as_str()
                            .is_some_and(|title| title.to_ascii_lowercase().contains(&needle))
                    })
                    .unwrap_or_else(|| {
                        let available: Vec<&str> = chapters
                            .iter()
                            .filter_map(|chapter| chapter["title"].as_str())
                            .collect();
                        panic!(
                            "INTERSECT_EVAL_CHAPTER=`{raw}` matched no planned chapter; available: {available:?}"
                        )
                    })
            }
        }
        None => chapters
            .iter()
            .find(|chapter| {
                chapter["title"].as_str().is_some_and(|title| {
                    title
                        .trim_start()
                        .to_ascii_lowercase()
                        .starts_with("chapter")
                })
            })
            .unwrap_or(&chapters[0]),
    };
    let title = chosen["title"].as_str().unwrap_or("<untitled>");
    assert!(
        !is_front_or_back_matter(title),
        "selected chapter `{title}` is front or back matter; book planning must exclude it"
    );
    chosen
}

fn explanation_text(view: &ActiveWorkspaceView) -> Option<String> {
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            explanation_card, ..
        } => explanation_card.as_ref().map(|card| card.trim().to_owned()),
        _ => None,
    }
}

/// Replays the persisted session log to verify that every visible deep-study question on a
/// specialized mode turn came from a prompt built with the matching `MODE` (no 1-turn lag),
/// and returns every `(prompt_mode, shown_mode)` pair observed during `DeepStudySession`.
fn verify_session_log_mode_alignment(vault: &Path, session_id: &str) -> Vec<(TurnMode, TurnMode)> {
    let path = vault
        .join("sessions")
        .join(format!("{session_id}.events.jsonl"));
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("session log {} is unreadable: {err}", path.display()));
    let events: Vec<EventEnvelope> = raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(!events.is_empty(), "session log is empty");

    let mut deep_study_modes = Vec::new();
    for i in 1..events.len() {
        let pre_state = SessionState::replay(&events[..i]).unwrap();
        let env = &events[i];
        let pre_phase = pre_state.phase;
        let pre_mode = pre_state.turn_mode;
        if let DomainEvent::TutorTurnCommitted {
            view,
            awaiting_opener,
            ..
        } = &env.event
            && pre_phase == TrackPhase::DeepStudySession
            && !awaiting_opener
        {
            let shown_mode = view.header.turn_mode;
            deep_study_modes.push((pre_mode, shown_mode));
            if matches!(
                shown_mode,
                TurnMode::DevilsAdvocate | TurnMode::EdgeCaseProbe | TurnMode::TeachBack
            ) {
                assert_eq!(
                    pre_mode,
                    shown_mode,
                    "mode lag detected in event log: prompt ran with MODE={pre_mode:?} but displayed {shown_mode:?} (seq {})",
                    env.seq.as_u64()
                );
            }
            if pre_mode == TurnMode::JustTellMe {
                assert_eq!(
                    shown_mode,
                    TurnMode::ForcedRetest,
                    "JustTellMe turn must lock ForcedRetest immediately"
                );
                assert!(
                    explanation_text(view).is_some(),
                    "JustTellMe turn must carry a non-empty explanation_card"
                );
            }
        }
    }
    deep_study_modes
}

#[test]
fn select_eval_chapter_prefers_chapter_headings_and_rejects_front_matter() {
    let chapters = vec![
        serde_json::json!({ "topic_id": "t-1", "title": "Chapter 1. Trade-Offs" }),
        serde_json::json!({ "topic_id": "t-2", "title": "Chapter 2. Nonfunctional Requirements" }),
    ];
    assert_eq!(
        select_eval_chapter(&chapters, None)["topic_id"],
        serde_json::json!("t-1")
    );
    assert_eq!(
        select_eval_chapter(&chapters, Some("2"))["topic_id"],
        serde_json::json!("t-2")
    );
    assert_eq!(
        select_eval_chapter(&chapters, Some("nonfunctional"))["topic_id"],
        serde_json::json!("t-2")
    );

    let with_front = vec![
        serde_json::json!({ "topic_id": "t-0", "title": "Cover" }),
        serde_json::json!({ "topic_id": "t-1", "title": "Chapter 1. Trade-Offs" }),
    ];
    assert_eq!(
        select_eval_chapter(&with_front, None)["topic_id"],
        serde_json::json!("t-1")
    );
}

#[test]
#[should_panic(expected = "front or back matter")]
fn select_eval_chapter_panics_on_front_matter() {
    let chapters = vec![serde_json::json!({ "topic_id": "t-0", "title": "Cover" })];
    let _ = select_eval_chapter(&chapters, None);
}

#[test]
#[ignore = "live LLM eval; run with INTERSECT_LIVE_EVAL=1 cargo test -p intersect-cli --test live_llm_eval -- --ignored --nocapture"]
fn live_book_socratic_eval() {
    if env::var(LIVE_FLAG).as_deref() != Ok("1") {
        println!("SKIP live LLM eval: set {LIVE_FLAG}=1 to run it ({RUN_HINT}).");
        return;
    }

    let provider = env_or("INTERSECT_EVAL_PROVIDER", DEFAULT_PROVIDER);
    let model = env_or("INTERSECT_EVAL_MODEL", DEFAULT_MODEL);
    let eval_started = Instant::now();
    let tmp = TempDir::new().unwrap();
    let vault = tmp.path().join("vault");
    fs::create_dir_all(&vault).unwrap();
    write_hash_embedding_config(&vault);

    let custom_pdf = env::var("INTERSECT_EVAL_PDF")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty());
    let source_path = match &custom_pdf {
        Some(raw) => {
            let path = PathBuf::from(raw);
            assert!(
                path.is_file(),
                "INTERSECT_EVAL_PDF `{}` is not a file",
                path.display()
            );
            path
        }
        None => write_synthetic_book(tmp.path()),
    };

    println!(
        "LIVE EVAL: provider={provider} model={model} source={}",
        source_path.display()
    );

    // 1. Ingest with the offline hash embedder.
    let ingest = run_cli_ok(
        &vault,
        &[
            "--provider",
            &provider,
            "--model",
            &model,
            "--embedded",
            "--json",
            "ingest",
            source_path.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    let source_id = ingest["source"]["source_id"]
        .as_str()
        .expect("ingest result has no source_id")
        .to_owned();
    let chunk_count = ingest["chunk_count"].as_u64().unwrap_or(0);
    assert!(chunk_count > 0, "ingest produced no chunks");
    println!("Ingested {source_id}: {chunk_count} chunks");

    // 2. Plan the book using INTERSECT_EVAL_TITLE when provided, "Storage Engines" for the
    //    synthetic fixture, or the source's own title for a real PDF.
    let eval_title = env::var("INTERSECT_EVAL_TITLE")
        .ok()
        .map(|raw| raw.trim().to_owned())
        .filter(|raw| !raw.is_empty())
        .or_else(|| custom_pdf.is_none().then(|| "Storage Engines".to_owned()));
    let mut plan_args: Vec<&str> = vec![
        "--provider",
        &provider,
        "--model",
        &model,
        "--embedded",
        "--json",
        "book",
        "plan",
        &source_id,
    ];
    if let Some(title) = eval_title.as_deref() {
        plan_args.push("--title");
        plan_args.push(title);
    }
    let plan = run_cli_ok(&vault, &plan_args);
    let chapters = plan["chapter_topics"]
        .as_array()
        .expect("plan result has no chapter_topics");
    let eval_chapter = env::var("INTERSECT_EVAL_CHAPTER").ok();
    let chapter = select_eval_chapter(chapters, eval_chapter.as_deref());
    let chapter_topic_id = chapter["topic_id"]
        .as_str()
        .expect("chapter has no topic_id")
        .to_owned();
    let chapter_title = chapter["title"].as_str().unwrap_or("<untitled>").to_owned();
    println!(
        "Planned {} chapter(s); studying `{chapter_title}` ({chapter_topic_id})",
        chapters.len()
    );

    // 3. Fresh session on the unmapped chapter: curriculum mapping then placement diagnostic.
    let mut session = LiveSession::spawn(
        &vault,
        &provider,
        &model,
        &["start", "--topic-id", &chapter_topic_id],
    );
    let session_id = session
        .first
        .session_id
        .clone()
        .expect("first frame has no session_id");
    let first_view = session.first.view.clone();
    assert_no_code_surface(&first_view, "first frame");
    assert_eq!(
        first_view.header.phase,
        TrackPhase::Diagnostic,
        "a fresh chapter should reach the placement diagnostic first"
    );

    // Book-agnostic diagnostic responses anchored to the chapter title so the eval works cleanly
    // on DDIA or any other book without off-topic storage-engine scripts.
    let diagnostic_answers = [
        Answer::new(
            &format!(
                "Thinking through the core trade-offs and causal mechanism in {chapter_title}: separating responsibilities changes latency, consistency, and failure boundaries."
            ),
            &format!(
                "In {chapter_title}, the design trades consistency or coordination cost against latency and fault isolation, so skipping the required invariant breaks correctness under failure."
            ),
            70,
        ),
        Answer::new(
            "Not completely sure of the exact mechanism here.",
            "It mostly just depends on the workload and how the system is configured.",
            55,
        ),
        Answer::new(
            &format!("Focusing on the boundary condition in {chapter_title}."),
            "One component can observe stale or partial state if ordering and durability guarantees are not enforced across the boundary.",
            60,
        ),
        Answer::new(
            &format!("Checking the failure mode in {chapter_title}."),
            "If a node crashes or messages are delayed before state is synchronized, recovery must reconcile conflicting or incomplete state to preserve the invariant.",
            65,
        ),
    ];

    let mut turns = Vec::new();
    let mut view = first_view;
    let mut diagnostic_turns = 0usize;
    while view.header.phase != TrackPhase::PlacementReview {
        assert_diagnostic_view(&view, diagnostic_turns + 1);
        assert!(
            diagnostic_turns < diagnostic_answers.len() + 2,
            "diagnostic did not reach placement review in a bounded number of turns"
        );
        let answer = &diagnostic_answers[diagnostic_turns.min(diagnostic_answers.len() - 1)];
        let (next, latency) = session.send(&answer.submission());
        let turn = log_turn(
            format!("diagnostic {}", diagnostic_turns + 1),
            &view,
            latency,
        );
        print_turn(&turn);
        turns.push(turn);
        assert_no_code_surface(&next.view, "diagnostic answer");
        view = next.view;
        diagnostic_turns += 1;
    }
    assert!(
        (3..=5).contains(&diagnostic_turns),
        "diagnostic should take 3 to 5 turns, took {diagnostic_turns}"
    );

    // 5. Confirm placement and prove the vault persisted it.
    let (placed, latency) = session.send(&Command::ConfirmPlacement {
        override_focus: None,
    });
    let turn = log_turn("confirm placement", &view, latency);
    print_turn(&turn);
    turns.push(turn);
    view = placed.view;
    assert_eq!(
        view.header.phase,
        TrackPhase::DeepStudySession,
        "placement confirmation should enter deep study"
    );
    assert_no_code_surface(&view, "after placement");

    let topic_note = vault.join("topics").join(format!("{chapter_topic_id}.md"));
    let note = fs::read_to_string(&topic_note)
        .unwrap_or_else(|err| panic!("topic note {} is unreadable: {err}", topic_note.display()));
    assert!(
        note.contains("placement_completed: true"),
        "topic note did not persist placement_completed: true\n{note}"
    );

    // 6. Four frontier steps:
    //    - Turn 1: low-confidence (40%) conceptual attempt (invites Devil's Advocate if correct).
    //    - Turn 2: high-confidence (85%) vague hand-wave (tests calibrated feedback).
    //    - Turn 3: explicit `JustTellMe` request (guarantees a JustTellMe -> ForcedRetest mode switch).
    //    - Turn 4: answer the ForcedRetest prompt under MODE=ForcedRetest.
    let frontier_answers = [
        Answer::new(
            &format!(
                "I'm not fully certain, working from the mechanism in {chapter_title}: the trade-off depends on where state is stored, how updates propagate, and which failure mode dominates."
            ),
            &format!(
                "In {chapter_title}, changing that architectural choice shifts the bottleneck between throughput, latency, and correctness under partial failure, though I am only 40% sure of the exact boundary."
            ),
            40,
        ),
        Answer::new(
            "It probably just balances itself out.",
            "The system handles it automatically in the background.",
            85,
        ),
        Answer::new(
            &format!(
                "Re-applying the direct explanation from {chapter_title} to this new scenario."
            ),
            &format!(
                "Applying the core mechanism from {chapter_title} to this fresh scenario: the invariant fails when updates cross the boundary out of order or without isolation, so the system must enforce the constraint before exposing results."
            ),
            70,
        ),
    ];

    let mut frontier_turns = 0usize;
    let mut answer_idx = 0usize;
    let mut ran_just_tell_me = false;
    let mut saw_foothold = false;
    let mut saw_excerpt = false;
    while frontier_turns < 4 {
        assert_eq!(
            view.header.phase,
            TrackPhase::DeepStudySession,
            "frontier turn {} left deep study",
            frontier_turns + 1
        );
        assert_no_code_surface(&view, &format!("frontier turn {}", frontier_turns + 1));

        match &view.surface {
            SemanticSurface::PromptAndReasonSurface {
                prompt_markdown,
                scaffold_card,
                explanation_card,
                ..
            } => {
                assert_eq!(
                    view.header.stage,
                    SessionStage::FrontierClimb,
                    "frontier turn {} left the frontier",
                    frontier_turns + 1
                );
                assert_single_question(
                    prompt_markdown,
                    &format!("frontier turn {}", frontier_turns + 1),
                );
                saw_foothold |= scaffold_card.is_some();

                if frontier_turns == 2 && !ran_just_tell_me {
                    ran_just_tell_me = true;
                    let (next, latency) = session.send(&Command::JustTellMe);
                    let turn = log_turn(
                        format!("frontier {} (just_tell_me)", frontier_turns + 1),
                        &view,
                        latency,
                    );
                    print_turn(&turn);
                    turns.push(turn);
                    assert_no_code_surface(&next.view, "just_tell_me");
                    assert_eq!(
                        next.view.header.turn_mode,
                        TurnMode::ForcedRetest,
                        "JustTellMe must transition immediately into ForcedRetest"
                    );
                    assert!(
                        explanation_text(&next.view).is_some(),
                        "JustTellMe must present a direct explanation_card"
                    );
                    view = next.view;
                    frontier_turns += 1;
                    continue;
                }

                if let Some(expl) = explanation_card {
                    println!("  [Explanation card shown]: {}", expl.trim());
                }
                let answer = &frontier_answers[answer_idx.min(frontier_answers.len() - 1)];
                answer_idx += 1;
                let (next, latency) = session.send(&answer.submission());
                let turn = log_turn(format!("frontier {}", frontier_turns + 1), &view, latency);
                print_turn(&turn);
                turns.push(turn);
                assert_no_code_surface(&next.view, "frontier answer");
                assert_assessed_feedback(&view, &next.view);
                view = next.view;
                frontier_turns += 1;
            }
            SemanticSurface::TeachBackSurface { .. } => {
                assert_eq!(
                    view.header.stage,
                    SessionStage::FrontierClimb,
                    "frontier turn {} left the frontier",
                    frontier_turns + 1
                );
                let answer = &frontier_answers[answer_idx.min(frontier_answers.len() - 1)];
                answer_idx += 1;
                let (next, latency) = session.send(&Command::SubmitAnswer {
                    submission: UserSubmission::TeachBack {
                        structured_explanation: answer.final_answer.clone(),
                        confidence_pct: confidence(answer.confidence),
                    },
                });
                let turn = log_turn(
                    format!("frontier {} (teach back)", frontier_turns + 1),
                    &view,
                    latency,
                );
                print_turn(&turn);
                turns.push(turn);
                assert_no_code_surface(&next.view, "teach-back answer");
                assert_assessed_feedback(&view, &next.view);
                view = next.view;
                frontier_turns += 1;
            }
            SemanticSurface::ExcerptInterrogationSurface { question, .. } => {
                assert_eq!(
                    view.header.stage,
                    SessionStage::FrontierClimb,
                    "frontier turn {} left the frontier",
                    frontier_turns + 1
                );
                saw_excerpt = true;
                let answer = &frontier_answers[answer_idx.min(frontier_answers.len() - 1)];
                answer_idx += 1;
                let (next, latency) = session.send(&Command::SubmitAnswer {
                    submission: UserSubmission::ExcerptInterrogation {
                        reasoning_scratchpad: answer.scratchpad.clone(),
                        final_answer: answer.final_answer.clone(),
                        confidence_pct: confidence(answer.confidence),
                    },
                });
                let turn = log_turn(
                    format!("frontier {} (excerpt: {question})", frontier_turns + 1),
                    &view,
                    latency,
                );
                print_turn(&turn);
                turns.push(turn);
                assert_no_code_surface(&next.view, "excerpt answer");
                view = next.view;
                frontier_turns += 1;
            }
            SemanticSurface::SkillMapSurface {
                placement_review: false,
                ..
            } => {
                let (next, latency) = session.send(&Command::ReturnToStudy);
                let turn = log_turn("return to study", &view, latency);
                print_turn(&turn);
                turns.push(turn);
                view = next.view;
            }
            SemanticSurface::SessionDebriefSurface { .. } => {
                let (next, latency) = session.send(&Command::StartNextBlock);
                let turn = log_turn("start next block", &view, latency);
                print_turn(&turn);
                turns.push(turn);
                view = next.view;
            }
            other => panic!("unexpected frontier surface: {other:?}"),
        }
    }

    // 7. End the first session, verify event-log mode alignment (proving at least one mode switch
    //    landed with matching prompt MODE), then start the placed chapter again.
    session.finish();
    let mode_pairs = verify_session_log_mode_alignment(&vault, &session_id);
    let saw_mode_switch = mode_pairs.iter().any(|(prompt_mode, shown_mode)| {
        matches!(
            prompt_mode,
            TurnMode::DevilsAdvocate
                | TurnMode::EdgeCaseProbe
                | TurnMode::TeachBack
                | TurnMode::JustTellMe
                | TurnMode::ForcedRetest
        ) || matches!(
            shown_mode,
            TurnMode::DevilsAdvocate
                | TurnMode::EdgeCaseProbe
                | TurnMode::TeachBack
                | TurnMode::ForcedRetest
        )
    });
    assert!(
        saw_mode_switch,
        "live eval must exercise at least one specialized mode switch; observed: {mode_pairs:?}"
    );
    let reentry = LiveSession::spawn(
        &vault,
        &provider,
        &model,
        &["start", "--topic-id", &chapter_topic_id],
    );
    let reentry_view = reentry.first.view.clone();
    assert_eq!(
        reentry_view.header.phase,
        TrackPhase::DeepStudySession,
        "a placed chapter re-entered at {:?} instead of deep study",
        reentry_view.header.phase
    );
    assert_no_code_surface(&reentry_view, "placed-chapter re-entry");
    println!(
        "\nRe-entered `{chapter_title}` directly at phase={:?} stage={:?}",
        reentry_view.header.phase, reentry_view.header.stage
    );
    reentry.finish();

    // 8. Readable transcript summary.
    let total = eval_started.elapsed();
    println!("\n=== LIVE EVAL SUMMARY ===");
    println!("provider: {provider}  model: {model}  chapter: {chapter_title}");
    println!(
        "total wall-clock: {:.1} s  turns: {}  diagnostic turns: {diagnostic_turns}  frontier turns: {frontier_turns}",
        total.as_secs_f64(),
        turns.len()
    );
    for turn in &turns {
        println!(
            "  {:<28} {:>9}  {:?}/{:?}/{:?}",
            turn.label,
            format_latency(turn.latency),
            turn.phase,
            turn.stage,
            turn.mode
        );
    }
    println!("verified prompt_mode -> shown_mode pairs: {mode_pairs:?}");
    println!(
        "foothold appeared: {saw_foothold}  excerpt interrogation appeared: {saw_excerpt}  code surfaces: none"
    );
    println!("LIVE EVAL PASSED");
}
