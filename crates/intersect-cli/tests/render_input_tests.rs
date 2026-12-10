use intersect_cli::capture::parse_source;
use intersect_cli::input::{
    DebriefChoice, SandboxAction, parse_debrief_choice, parse_sandbox_action, parse_spans,
};
use intersect_cli::render::{render_header, render_view};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, CaptureStatus, CodeSpan, Command, DebriefSummary,
    DifficultyBias, SemanticSurface, SessionStage, SubskillId, TestSpec, TopicId, TrackPhase,
    TurnMode, UserSubmission, WorkspaceHeader,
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
