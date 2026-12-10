use std::path::{Path, PathBuf};

use clap::Parser;
use intersect_cli::capture::parse_source;
use intersect_cli::input::{
    Cli, Commands, DebriefChoice, SandboxAction, VaultAction, parse_debrief_choice,
    parse_sandbox_action, parse_spans,
};
use intersect_cli::render::{render_header, render_view};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, CaptureStatus, CodeSpan, Command, DebriefSummary,
    DifficultyBias, SemanticSurface, SessionStage, SourceId, SourceKind, SourceRecord, SubskillId,
    TestSpec, TopicId, TrackPhase, TurnMode, UserSubmission, WorkspaceHeader,
};
use intersect_memory::{SqliteIndex, VaultStore};

fn span(a: u32, b: u32) -> CodeSpan {
    CodeSpan {
        start_line: a,
        end_line: b,
    }
}

#[test]
fn spans_parse_singles_ranges_and_lists() {
    assert_eq!(parse_spans("3").unwrap(), vec![span(3, 3)]);
    assert_eq!(parse_spans("3-4,7").unwrap(), vec![span(3, 4), span(7, 7)]);
    assert_eq!(
        parse_spans(" 2 , 5 - 6 ").unwrap(),
        vec![span(2, 2), span(5, 6)]
    );
    assert_eq!(parse_spans("4,").unwrap(), vec![span(4, 4)]);
}

#[test]
fn spans_reject_nonsense() {
    for bad in ["", "  ", "0", "a", "4-2", "1-", "-3", "1.5", "3;4"] {
        assert!(parse_spans(bad).is_err(), "`{bad}` should not parse");
    }
}

#[test]
fn debrief_choices() {
    assert_eq!(parse_debrief_choice("next"), Some(DebriefChoice::NextBlock));
    assert_eq!(parse_debrief_choice(""), Some(DebriefChoice::NextBlock));
    assert_eq!(parse_debrief_choice("END"), Some(DebriefChoice::EndBlock));
    assert_eq!(parse_debrief_choice("maybe"), None);
}

#[test]
fn source_refs_split_path_and_line() {
    let with_line = parse_source("notes/raft.md:12");
    assert_eq!(
        (with_line.path.as_str(), with_line.line),
        ("notes/raft.md", Some(12))
    );
    let bare = parse_source("notes/raft.md");
    assert_eq!((bare.path.as_str(), bare.line), ("notes/raft.md", None));
    let odd = parse_source("https://example.com/page");
    assert_eq!(
        (odd.path.as_str(), odd.line),
        ("https://example.com/page", None)
    );
}

fn view(stage: SessionStage, mode: TurnMode, surface: SemanticSurface) -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: Some(TopicId::new("raft").unwrap()),
            phase: TrackPhase::DeepStudySession,
            stage,
            visible_focus: Some(SubskillId::new("log-matching").unwrap()),
            turn_mode: mode,
            difficulty: DifficultyBias::Standard,
            paused: false,
        },
        surface,
    }
}

#[test]
fn header_shows_stage_focus_and_mode_from_the_masked_view_only() {
    let v = view(
        SessionStage::ColdRecall,
        TurnMode::Normal,
        SemanticSurface::FlawSpotterSurface {
            numbered_artifact: "1: x".into(),
            language_or_domain: "rust".into(),
            prompt_question: "What is wrong?".into(),
        },
    );
    let text = render_header(&v);
    assert!(text.contains("Stage: ColdRecall"));
    assert!(text.contains("Focus: log-matching"));
    assert!(text.contains("Mode: Normal"));
    assert!(!text.to_lowercase().contains("surprise"));
}

#[test]
fn flaw_spotter_surface_shows_the_numbered_artifact_and_the_question() {
    let v = view(
        SessionStage::FrontierClimb,
        TurnMode::Normal,
        SemanticSurface::FlawSpotterSurface {
            numbered_artifact: "1: let a = 1;\n2: a += 1;".into(),
            language_or_domain: "rust".into(),
            prompt_question: "What is wrong with this code, and where?".into(),
        },
    );
    let text = render_view(&v, &[]);
    assert!(text.contains("1: let a = 1;\n2: a += 1;"));
    assert!(text.contains("What is wrong with this code, and where?"));
}

#[test]
fn block_debrief_lists_gains_refreshes_misconceptions_and_pending_captures() {
    let debrief = DebriefSummary {
        frontier_gains: vec!["a: Novice -> Guided".into()],
        implicit_fire_refreshes: vec![SubskillId::new("prereq-one").unwrap()],
        newly_recorded_misconceptions: vec!["terms can repeat".into()],
        summary_markdown: "Block 2 complete.".into(),
    };
    let capture = CaptureItem {
        id: CaptureId::new("paxos-20261203120000").unwrap(),
        concept: "Paxos quorums".into(),
        source: None,
        captured_at: chrono::Utc::now(),
        status: CaptureStatus::Pending,
    };
    let v = view(
        SessionStage::Debrief,
        TurnMode::Normal,
        SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed: false,
        },
    );
    let text = render_view(&v, &[capture]);
    for needle in [
        "Session Debrief",
        "Block 2 complete.",
        "a: Novice -> Guided",
        "prereq-one",
        "terms can repeat",
        "paxos-20261203120000: Paxos quorums",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
}

#[test]
fn json_mode_accepts_block_commands_and_flaw_spotter_submissions() {
    assert_eq!(
        serde_json::from_str::<Command>(r#"{"type":"start_next_block"}"#).unwrap(),
        Command::StartNextBlock
    );
    assert_eq!(
        serde_json::from_str::<Command>(r#"{"type":"end_block"}"#).unwrap(),
        Command::EndBlock
    );
    let cmd: Command = serde_json::from_str(
        r#"{"type":"submit_answer","submission":{"type":"flaw_spotter",
            "selected_spans":[{"start_line":3,"end_line":4},{"start_line":7,"end_line":7}],
            "explanation":"off by one","confidence_pct":65}}"#,
    )
    .unwrap();
    let Command::SubmitAnswer {
        submission:
            UserSubmission::FlawSpotter {
                selected_spans,
                explanation,
                confidence_pct,
            },
    } = cmd
    else {
        panic!("wrong command shape");
    };
    assert_eq!(selected_spans, vec![span(3, 4), span(7, 7)]);
    assert_eq!(explanation, "off by one");
    assert_eq!(confidence_pct.as_u8(), 65);
}

#[test]
fn sandbox_surface_renders_specs_starter_and_runner_output_and_parses_actions() {
    assert_eq!(parse_sandbox_action(""), Some(SandboxAction::RunTests));
    assert_eq!(parse_sandbox_action("RUN"), Some(SandboxAction::RunTests));
    assert_eq!(
        parse_sandbox_action("submit"),
        Some(SandboxAction::SubmitFinal)
    );
    assert_eq!(parse_sandbox_action("invalid"), None);

    let v = view(
        SessionStage::FrontierClimb,
        TurnMode::Normal,
        SemanticSurface::SandboxExerciseSurface {
            starter_artifact: "SELECT 0;".into(),
            language: "sql".into(),
            exercise_prompt: "Count granted votes.".into(),
            test_specs: vec![TestSpec {
                name: "counts_granted".into(),
                description: "Counts rows where granted = 1.".into(),
            }],
            last_runner_output: Some("FAIL: expected [[2]], got [[0]]".into()),
        },
    );
    let text = render_view(&v, &[]);
    for needle in [
        "[Sandbox Exercise: sql]",
        "Count granted votes.",
        "counts_granted: Counts rows where granted = 1.",
        "SELECT 0;",
        "[Runner Output]",
        "FAIL: expected [[2]], got [[0]]",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
}

#[test]
fn excerpt_interrogation_surface_renders_source_citation_highlighted_excerpt_and_question() {
    let excerpt =
        "Raft leader election uses randomized timeouts.\nA candidate that times out retries.";
    let v = view(
        SessionStage::FrontierClimb,
        TurnMode::Normal,
        SemanticSurface::ExcerptInterrogationSurface {
            source_id: SourceId::new("raft-notes").unwrap(),
            citation: "notes.md:1-2 (# Elections)".into(),
            excerpt_markdown: excerpt.into(),
            highlighted_anchor: "randomized timeouts".into(),
            question: "Why does randomization prevent split votes?".into(),
        },
    );
    let text = render_view(&v, &[]);
    for needle in [
        "[Excerpt Interrogation]",
        "Source: raft-notes",
        "notes.md:1-2 (# Elections)",
        "Raft leader election uses ",
        "A candidate that times out retries.",
        "**randomized timeouts**",
        "Anchor: randomized timeouts",
        "Why does randomization prevent split votes?",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    assert!(
        !text.contains("\"type\": \"excerpt_interrogation_surface\""),
        "must not fall through to raw JSON:\n{text}"
    );
}

#[test]
fn cli_parses_ingest_start_sources_and_rebuild_embedder() {
    let cli = Cli::try_parse_from([
        "intersect",
        "ingest",
        "/tmp/doc.pdf",
        "--id",
        "my-doc",
        "--title",
        "My Doc",
        "--embedder",
        "hash",
    ])
    .unwrap();
    match cli.command {
        Commands::Ingest {
            path,
            id,
            title,
            embedder,
        } => {
            assert_eq!(path, PathBuf::from("/tmp/doc.pdf"));
            assert_eq!(id.as_deref(), Some("my-doc"));
            assert_eq!(title.as_deref(), Some("My Doc"));
            assert_eq!(embedder.as_deref(), Some("hash"));
        }
        other => panic!("expected ingest, got {other:?}"),
    }

    let cli = Cli::try_parse_from([
        "intersect",
        "start",
        "Raft",
        "--source",
        "./repo",
        "--source",
        "./raft.pdf",
        "--embedder",
        "hash",
    ])
    .unwrap();
    match cli.command {
        Commands::Start {
            topic,
            sources,
            embedder,
            ..
        } => {
            assert_eq!(topic.as_deref(), Some("Raft"));
            assert_eq!(sources, vec!["./repo".to_owned(), "./raft.pdf".to_owned()]);
            assert_eq!(embedder.as_deref(), Some("hash"));
        }
        other => panic!("expected start, got {other:?}"),
    }

    let cli = Cli::try_parse_from(["intersect", "vault", "rebuild", "--embedder", "hash"]).unwrap();
    match cli.command {
        Commands::Vault {
            action: VaultAction::Rebuild { embedder },
        } => assert_eq!(embedder.as_deref(), Some("hash")),
        other => panic!("expected vault rebuild, got {other:?}"),
    }

    let cli = Cli::try_parse_from(["intersect", "vault", "rebuild"]).unwrap();
    match cli.command {
        Commands::Vault {
            action: VaultAction::Rebuild { embedder },
        } => assert!(embedder.is_none()),
        other => panic!("expected vault rebuild, got {other:?}"),
    }
}

fn run_cli(vault: &Path, args: &[&str]) -> std::process::Output {
    std::process::Command::new(env!("CARGO_BIN_EXE_intersect"))
        .arg("--vault")
        .arg(vault)
        .args(args)
        .output()
        .unwrap()
}

fn setup_rebuild_vault(dir: &Path) -> PathBuf {
    let vault_path = dir.join("vault");
    let origin = dir.join("raft-notes.md");
    std::fs::write(
        &origin,
        "# Raft\n\nRaft leader election uses randomized timeouts.\n\nA candidate retries on timeout.\n",
    )
    .unwrap();
    let vault = VaultStore::open(&vault_path).unwrap();
    let record = SourceRecord {
        id: SourceId::new("raft-notes").unwrap(),
        title: "Raft Notes".into(),
        kind: SourceKind::Markdown,
        origin_path: std::fs::canonicalize(&origin)
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        content_hash: "abc123".into(),
        ingested_at: chrono::Utc::now(),
        chunk_count: 1,
        topics: Vec::new(),
        summary_markdown: "# Raft".into(),
    };
    vault.save_source(&record).unwrap();
    vault_path
}

fn assert_rebuild_fails_then_backfills(leading: &[&str], rebuild_args: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let vault_path = setup_rebuild_vault(dir.path());

    let failed = run_cli(&vault_path, &["vault", "rebuild"]);
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        !failed.status.success(),
        "missing embedder should fail fast"
    );
    assert!(
        stderr.contains("embedding configuration error"),
        "unexpected failure: {stderr}"
    );

    let mut args = leading.to_vec();
    args.extend(["vault", "rebuild"]);
    args.extend(rebuild_args);
    let ok = run_cli(&vault_path, &args);
    let stdout = String::from_utf8_lossy(&ok.stdout);
    let stderr = String::from_utf8_lossy(&ok.stderr);
    assert!(ok.status.success(), "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stdout.contains("Vectors:") && stdout.contains("backfilled"),
        "missing restore counts: {stdout}"
    );

    let vault = VaultStore::open(&vault_path).unwrap();
    let idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert!(
        idx.chunks_missing_embeddings().unwrap().is_empty(),
        "rebuild left chunks without vectors"
    );
    assert!(idx.source_vector_count().unwrap() > 0);
}

#[test]
fn vault_rebuild_fails_fast_without_embedder_and_backfills_with_hash() {
    assert_rebuild_fails_then_backfills(&[], &["--embedder", "hash"]);
}

#[test]
fn vault_rebuild_backfills_with_mock() {
    assert_rebuild_fails_then_backfills(&["--mock"], &[]);
}
