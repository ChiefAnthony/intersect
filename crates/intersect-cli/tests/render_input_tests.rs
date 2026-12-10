use std::path::{Path, PathBuf};

use clap::Parser;
use intersect_cli::capture::parse_source;
use intersect_cli::input::{
    BookCommand, Cli, Commands, DebriefChoice, SandboxAction, SourcesCommand, VaultAction,
    parse_debrief_choice, parse_page_range, parse_sandbox_action, parse_spans,
    resolve_chapter_selectors,
};
use intersect_cli::render::{
    render_header, render_plan_book, render_source_outline, render_sources, render_topics,
    render_view,
};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, CaptureStatus, CodeSpan, Command, DebriefSummary,
    DifficultyBias, MasteryLevel, SemanticSurface, SessionStage, SourceId, SourceKind,
    SourceRecord, SourceSection, SubskillId, TestSpec, TopicId, TrackPhase, TurnFeedback, TurnMode,
    UserSubmission, VerdictKind, WorkspaceHeader,
};
use intersect_memory::{SqliteIndex, VaultStore};
use intersect_protocol::{
    GetSourceOutlineResult, ListSourcesResult, PlanBookResult, SourceSummary, TopicSummary,
};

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
        last_feedback: None,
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
fn feedback_prints_before_the_surface() {
    let mut v = view(
        SessionStage::FrontierClimb,
        TurnMode::Normal,
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: "Why does the borrow end here?".into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: false,
        },
    );
    v.last_feedback = Some(TurnFeedback {
        verdict: VerdictKind::Partial,
        summary: "You named the symptom, not the cause.".into(),
    });
    let text = render_view(&v, &[]);
    let feedback = text
        .find("[Feedback: Partial] You named the symptom, not the cause.")
        .expect("the verdict and gap line are rendered");
    let prompt = text.find("[Prompt]").expect("the prompt is rendered");
    assert!(feedback < prompt, "feedback comes before the prompt");
}

#[test]
fn teach_back_surface_renders_headings_not_raw_json() {
    let v = view(
        SessionStage::CompressedSynthesis,
        TurnMode::TeachBack,
        SemanticSurface::TeachBackSurface {
            target_concept: "Leader Election".into(),
            evaluation_criteria: vec!["Define a term.".into(), "Explain a split vote.".into()],
        },
    );
    let text = render_view(&v, &[]);
    assert!(text.contains("[Teach Back] Leader Election"));
    assert!(text.contains("  * Define a term."));
    assert!(text.contains("  * Explain a split vote."));
    assert!(!text.contains("\"target_concept\""));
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

#[test]
fn cli_parses_sources_book_plan_and_scoped_start() {
    let cli = Cli::try_parse_from(["intersect", "sources"]).unwrap();
    assert!(matches!(cli.command, Commands::Sources { action: None }));

    let cli = Cli::try_parse_from(["intersect", "sources", "list"]).unwrap();
    assert!(matches!(
        cli.command,
        Commands::Sources {
            action: Some(SourcesCommand::List)
        }
    ));

    let cli = Cli::try_parse_from(["intersect", "sources", "outline", "raft-book"]).unwrap();
    match cli.command {
        Commands::Sources {
            action: Some(SourcesCommand::Outline { source_id }),
        } => assert_eq!(source_id, "raft-book"),
        other => panic!("expected sources outline, got {other:?}"),
    }

    let cli = Cli::try_parse_from([
        "intersect",
        "book",
        "plan",
        "raft-book",
        "--title",
        "Raft Book",
        "--target-level",
        "3",
        "--chapter",
        "1",
        "--chapter",
        "Consensus",
        "--language",
        "sv",
    ])
    .unwrap();
    match cli.command {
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
            assert_eq!(language.as_deref(), Some("sv"));
            assert_eq!(source_id, "raft-book");
            assert_eq!(title.as_deref(), Some("Raft Book"));
            assert_eq!(target_level, Some(3));
            assert_eq!(chapter, vec!["1".to_owned(), "Consensus".to_owned()]);
        }
        other => panic!("expected book plan, got {other:?}"),
    }

    let cli =
        Cli::try_parse_from(["intersect", "start", "--topic-id", "raft-book-ch01-intro"]).unwrap();
    match cli.command {
        Commands::Start {
            topic,
            topic_id,
            chapter,
            pages,
            ..
        } => {
            assert!(topic.is_none());
            assert_eq!(topic_id.as_deref(), Some("raft-book-ch01-intro"));
            assert!(chapter.is_empty());
            assert!(pages.is_none());
        }
        other => panic!("expected start, got {other:?}"),
    }

    let cli = Cli::try_parse_from([
        "intersect",
        "start",
        "Ch 2",
        "--source",
        "book",
        "--chapter",
        "2",
        "--pages",
        "15-22",
    ])
    .unwrap();
    match cli.command {
        Commands::Start {
            topic,
            sources,
            chapter,
            pages,
            ..
        } => {
            assert_eq!(topic.as_deref(), Some("Ch 2"));
            assert_eq!(sources, vec!["book".to_owned()]);
            assert_eq!(chapter, vec!["2".to_owned()]);
            assert_eq!(pages.as_deref(), Some("15-22"));
        }
        other => panic!("expected scoped start, got {other:?}"),
    }

    assert!(Cli::try_parse_from(["intersect", "start"]).is_err());
    assert!(
        Cli::try_parse_from([
            "intersect",
            "book",
            "plan",
            "raft-book",
            "--target-level",
            "0"
        ])
        .is_err()
    );
}

#[test]
fn page_ranges_accept_ranges_and_single_pages() {
    assert_eq!(parse_page_range("12-25").unwrap(), (12, 25));
    assert_eq!(parse_page_range("12").unwrap(), (12, 12));
    assert_eq!(parse_page_range(" 7 - 9 ").unwrap(), (7, 9));
    for bad in [
        "", "  ", "0", "0-5", "20-10", "a", "1-a", "1.5", "-3", "12-",
    ] {
        assert!(
            parse_page_range(bad).is_err(),
            "`{bad}` should not parse as a page range"
        );
    }
    assert!(parse_page_range("20-10").unwrap_err().contains("backwards"));
}

fn section(
    index: u32,
    title: &str,
    level: u8,
    pages: (u32, u32),
    chunks: (u32, u32),
) -> SourceSection {
    SourceSection {
        source_id: SourceId::new("raft-book").unwrap(),
        section_index: index,
        title: title.into(),
        level,
        page_start: Some(pages.0),
        page_end: Some(pages.1),
        chunk_start: chunks.0,
        chunk_end: chunks.1,
    }
}

fn chapter_sections() -> Vec<SourceSection> {
    vec![
        section(10, "Foundations", 1, (1, 10), (0, 4)),
        section(20, "Consensus", 2, (11, 20), (5, 9)),
        section(30, "Consensus and Replication", 2, (21, 30), (10, 14)),
        section(40, "Replication", 2, (31, 40), (15, 19)),
    ]
}

#[test]
fn chapter_selectors_resolve_numbers_exact_titles_and_unique_substrings() {
    let sections = chapter_sections();
    let resolve = |selectors: &[&str]| {
        resolve_chapter_selectors(
            &selectors.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            &sections,
        )
    };

    assert_eq!(resolve(&["2"]).unwrap(), vec![20]);
    assert_eq!(resolve(&["consensus"]).unwrap(), vec![20]);
    assert_eq!(resolve(&["REPLICATION"]).unwrap(), vec![40]);
    assert_eq!(resolve(&["found"]).unwrap(), vec![10]);
    assert_eq!(resolve(&["1", "foundations", "2"]).unwrap(), vec![10, 20]);
}

#[test]
fn chapter_selectors_report_ambiguous_unknown_and_out_of_range() {
    let sections = chapter_sections();
    let resolve =
        |selector: &str| resolve_chapter_selectors(&[selector.to_owned()], &sections).unwrap_err();

    let ambiguous = resolve("cons");
    assert!(ambiguous.contains("ambiguous"), "{ambiguous}");
    assert!(ambiguous.contains("2. Consensus"), "{ambiguous}");
    assert!(
        ambiguous.contains("3. Consensus and Replication"),
        "{ambiguous}"
    );

    let unknown = resolve("zebra");
    assert!(unknown.contains("no chapter matches"), "{unknown}");
    assert!(unknown.contains("Foundations"), "{unknown}");

    assert!(resolve("9").contains("out of range"));
    assert!(resolve("0").contains("out of range"));
    assert!(resolve_chapter_selectors(&[], &sections).is_err());
}

fn source_summary(id: &str, title: &str) -> SourceSummary {
    SourceSummary {
        source_id: SourceId::new(id).unwrap(),
        title: title.into(),
        kind: SourceKind::Pdf,
        origin_path: "/tmp/raft.pdf".into(),
        chunk_count: 42,
        ingested_at: chrono::Utc::now(),
        topics: Vec::new(),
    }
}

fn topic_summary(id: &str, title: &str, subskill_count: usize) -> TopicSummary {
    TopicSummary {
        topic_id: TopicId::new(id).unwrap(),
        title: title.into(),
        target_level: MasteryLevel::new(4).unwrap(),
        subskill_count,
        parent_topic: None,
        sources: Vec::new(),
        is_book_container: false,
    }
}

fn child_topic(id: &str, title: &str, parent: &str, subskill_count: usize) -> TopicSummary {
    TopicSummary {
        parent_topic: Some(TopicId::new(parent).unwrap()),
        ..topic_summary(id, title, subskill_count)
    }
}

#[test]
fn source_outline_renders_numbers_pages_levels_and_chunk_counts() {
    let outline = GetSourceOutlineResult {
        source: source_summary("raft-book", "Raft Book"),
        sections: vec![
            section(10, "Part I: Elections", 0, (1, 12), (0, 7)),
            section(20, "Chapter 1: Consensus", 1, (13, 25), (8, 19)),
        ],
    };
    let text = render_source_outline(&outline);
    for needle in [
        "Raft Book (raft-book)",
        "Pdf, 42 chunks",
        "1. Part I: Elections",
        "p. 1–12",
        "8 chunks",
        "2. Chapter 1: Consensus",
        "p. 13–25",
        "12 chunks",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    let part_line = text.lines().find(|line| line.contains("Part I")).unwrap();
    let chapter_line = text
        .lines()
        .find(|line| line.contains("Chapter 1"))
        .unwrap();
    let part_indent = part_line.len() - part_line.trim_start().len();
    let chapter_indent = chapter_line.len() - chapter_line.trim_start().len();
    assert!(
        chapter_indent > part_indent,
        "level 2 should indent deeper:\n{text}"
    );

    let one_based = render_source_outline(&GetSourceOutlineResult {
        source: source_summary("raft-book", "Raft Book"),
        sections: vec![
            section(10, "Part I: Elections", 1, (1, 12), (0, 7)),
            section(20, "Chapter 1: Consensus", 2, (13, 25), (8, 19)),
        ],
    });
    let part_line = one_based
        .lines()
        .find(|line| line.contains("Part I"))
        .unwrap();
    let chapter_line = one_based
        .lines()
        .find(|line| line.contains("Chapter 1"))
        .unwrap();
    assert!(
        chapter_line.len() - chapter_line.trim_start().len()
            > part_line.len() - part_line.trim_start().len(),
        "1-based levels should also nest relative to the outline base:\n{one_based}"
    );

    let empty = render_source_outline(&GetSourceOutlineResult {
        source: source_summary("raft-book", "Raft Book"),
        sections: Vec::new(),
    });
    assert!(empty.contains("No chapter outline"));
}

#[test]
fn plan_book_renders_parent_and_child_topic_ids() {
    let plan = PlanBookResult {
        parent_topic: TopicSummary {
            is_book_container: true,
            ..topic_summary("raft-book", "Raft Book", 0)
        },
        chapter_topics: vec![
            topic_summary("raft-book-ch01-consensus", "Chapter 1: Consensus", 0),
            topic_summary("raft-book-ch02-replication", "Chapter 2: Replication", 0),
        ],
    };
    let text = render_plan_book(&plan);
    for needle in [
        "Planned book: Raft Book (raft-book)",
        "Independent (L4)",
        "1. Chapter 1: Consensus  (topic: raft-book-ch01-consensus)",
        "2. Chapter 2: Replication  (topic: raft-book-ch02-replication)",
        "intersect start --topic-id <topic-id>",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
}

#[test]
fn topic_list_groups_chapters_under_books_and_marks_unmapped_chapters() {
    let book = TopicSummary {
        is_book_container: true,
        ..topic_summary("raft-book", "Raft Book", 0)
    };
    let started = child_topic(
        "raft-book-ch01-consensus",
        "Chapter 1: Consensus",
        "raft-book",
        5,
    );
    let planned = child_topic(
        "raft-book-ch02-replication",
        "Chapter 2: Replication",
        "raft-book",
        0,
    );
    let standalone = topic_summary("sql", "SQL", 3);
    let text = render_topics(&[standalone, book, planned, started]);

    for needle in [
        "Raft Book (raft-book)  [book, 2 chapters]",
        "5 skills",
        "Not started",
        "3 skills",
        "Chapter 1: Consensus (raft-book-ch01-consensus)",
        "Chapter 2: Replication (raft-book-ch02-replication)",
    ] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
    }
    assert!(
        !text.contains("0 skills"),
        "unmapped chapters and containers must not say `0 skills`:\n{text}"
    );
    let book_position = text.find("Raft Book (raft-book)").unwrap();
    let chapter_position = text.find("Chapter 1: Consensus").unwrap();
    assert!(
        book_position < chapter_position,
        "the container should precede its chapters:\n{text}"
    );
}

#[test]
fn source_list_renders_ids_titles_and_chunk_counts() {
    let text = render_sources(&ListSourcesResult {
        sources: vec![source_summary("raft-book", "Raft Book")],
    });
    for needle in ["raft-book", "Raft Book", "42 chunks"] {
        assert!(text.contains(needle), "missing `{needle}` in:\n{text}");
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
        detected_language: Default::default(),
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
