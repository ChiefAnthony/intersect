//! Helpers shared by the M2 integration tests. Each test binary uses a different subset.
#![allow(dead_code)]

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Output, Stdio};
use std::time::{Duration as StdDuration, Instant};

use chrono::Duration;
use intersect_domain::{
    ActiveWorkspaceView, CodeSpan, Command, ConfidencePct, SemanticSurface, SessionStage,
    TrackPhase, UserSubmission,
};
use intersect_memory::VaultStore;
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, ObjectId, Stream, dictionary};
use serde_json::Value;

pub const BIN: &str = env!("CARGO_BIN_EXE_intersect");

/// The line the mock author's artifact is flawed on.
pub const MOCK_FLAW_LINE: u32 = 3;

pub fn confidence(pct: u8) -> ConfidencePct {
    ConfidencePct::new(pct).unwrap()
}

/// A confident answer the mock tutor grades Correct.
pub fn good_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum invariant and term monotonicity".into(),
            final_answer: "consistent quorum commit rule".into(),
            confidence_pct: confidence(85),
        },
    }
}

/// An answer the mock tutor grades Incorrect. Placement from these leaves every skill unmastered.
pub fn idk_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "baseline".into(),
            final_answer: "idk".into(),
            confidence_pct: confidence(20),
        },
    }
}

pub fn flaw_answer(line: u32) -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::FlawSpotter {
            selected_spans: vec![CodeSpan {
                start_line: line,
                end_line: line,
            }],
            explanation: "the inclusive range reads one element past the end".into(),
            confidence_pct: confidence(80),
        },
    }
}

/// What a diligent learner types next at `view`. Diagnostic answers are `idk` so placement
/// leaves work for the study blocks.
pub fn next_command(view: &ActiveWorkspaceView) -> Command {
    match &view.surface {
        SemanticSurface::SkillMapSurface {
            placement_review: true,
            ..
        } => Command::ConfirmPlacement {
            override_focus: None,
        },
        SemanticSurface::SessionDebriefSurface {
            track_completed: false,
            ..
        } => Command::StartNextBlock,
        SemanticSurface::FlawSpotterSurface { .. } => flaw_answer(MOCK_FLAW_LINE),
        _ if view.header.phase == TrackPhase::Diagnostic => idk_answer(),
        _ => good_answer(),
    }
}

pub fn surface_kind(view: &ActiveWorkspaceView) -> &'static str {
    match view.surface {
        SemanticSurface::PromptAndReasonSurface { .. } => "prompt",
        SemanticSurface::FlawSpotterSurface { .. } => "flaw_spotter",
        SemanticSurface::SkillMapSurface { .. } => "skill_map",
        SemanticSurface::SessionDebriefSurface { .. } => "debrief",
        _ => "other",
    }
}

pub fn is_block_debrief(view: &ActiveWorkspaceView) -> bool {
    matches!(
        view.surface,
        SemanticSurface::SessionDebriefSurface {
            track_completed: false,
            ..
        }
    ) && view.header.stage == SessionStage::Debrief
}

/// One frame printed by `--json`.
#[derive(Debug, Clone)]
pub struct Frame {
    pub raw: Value,
    pub view: ActiveWorkspaceView,
}

impl Frame {
    fn parse(line: &str) -> Self {
        assert!(
            !line.contains("grounding_rubric"),
            "rubric leaked into the JSON stream: {line}"
        );
        let raw: Value = serde_json::from_str(line.trim())
            .unwrap_or_else(|e| panic!("frame is not JSON ({e}): {line:?}"));
        assert!(raw.get("error").is_none(), "engine error frame: {raw}");
        let view = serde_json::from_value(raw["view"].clone())
            .unwrap_or_else(|e| panic!("frame has no view ({e}): {raw}"));
        Self { raw, view }
    }

    pub fn session_id(&self) -> String {
        self.raw["session_id"].as_str().unwrap().to_owned()
    }

    pub fn session_id_opt(&self) -> Option<String> {
        self.raw["session_id"].as_str().map(str::to_owned)
    }
}

/// A `--json` child process driven one frame at a time.
pub struct JsonSession {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
    pub first: Frame,
}

impl JsonSession {
    /// Runs `intersect --vault <vault> --mock --json --embedded <args>` and reads its first frame.
    pub fn spawn(vault: &Path, args: &[&str]) -> Self {
        let mut full = vec!["--mock"];
        full.extend_from_slice(args);
        Self::spawn_with_args(vault, &full)
    }

    /// Runs `intersect --vault <vault> --embedded --json <args>` and reads its first frame.
    pub fn spawn_with_args(vault: &Path, args: &[&str]) -> Self {
        let mut child = Process::new(BIN)
            .arg("--vault")
            .arg(vault)
            .args(["--embedded", "--json"])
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
        let first = Frame::parse(&line);
        Self {
            child,
            stdin,
            reader,
            first,
        }
    }

    /// Sends one command and reads the frame it produces.
    pub fn send(&mut self, cmd: &Command) -> Frame {
        self.send_timed(cmd).0
    }

    /// Sends one command, returning the settled frame and how long the turn took.
    pub fn send_timed(&mut self, cmd: &Command) -> (Frame, StdDuration) {
        let started = Instant::now();
        let stdin = self.stdin.as_mut().expect("session already closed");
        writeln!(stdin, "{}", serde_json::to_string(cmd).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).unwrap();
        assert!(n > 0, "intersect exited before answering {cmd:?}");
        (Frame::parse(&line), started.elapsed())
    }

    /// Closes stdin and waits for a clean exit.
    pub fn finish(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "intersect exited with {status}");
    }
}

pub fn run_cli(vault: &Path, args: &[&str]) -> Output {
    Process::new(BIN)
        .arg("--vault")
        .arg(vault)
        .args(args)
        .output()
        .unwrap()
}

pub fn parse_json_output(output: &Output, label: &str) -> Value {
    assert!(
        output.status.success(),
        "`{label}` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "`{label}` did not print one JSON value: {err}: {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

pub fn run_cli_ok(vault: &Path, args: &[&str]) -> Value {
    let output = run_cli(vault, args);
    parse_json_output(&output, &format!("intersect {}", args.join(" ")))
}

pub fn delete_index(vault: &VaultStore) {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = vault.index_path().into_os_string();
        path.push(suffix);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to delete index file: {err}"),
        }
    }
}

pub fn page_stream(text: &str) -> Stream {
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(text.as_bytes().to_vec())]),
            Operation::new("ET", vec![]),
        ],
    };
    Stream::new(dictionary! {}, content.encode().unwrap())
}

pub fn base_pdf_document(pages: &[&str]) -> (Document, ObjectId, Vec<ObjectId>) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut page_ids = Vec::new();
    for text in pages {
        let content_id = doc.add_object(page_stream(text));
        page_ids.push(doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        }));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::from(*id)).collect::<Vec<_>>(),
            "Count" => pages.len() as i64,
        }),
    );
    (doc, pages_id, page_ids)
}

pub fn build_pdf(pages: &[&str]) -> Vec<u8> {
    let (mut doc, pages_id, _) = base_pdf_document(pages);
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

pub fn wait_for_socket(path: &Path) {
    let deadline = Instant::now() + StdDuration::from_secs(10);
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "the daemon socket never appeared at {}",
            path.display()
        );
        std::thread::sleep(StdDuration::from_millis(50));
    }
    // The listener is bound just before the file is visible.
    std::thread::sleep(StdDuration::from_millis(100));
}

pub fn spawn_daemon(vault: &Path, socket: &Path) -> Child {
    let child = Process::new(BIN)
        .args([
            "daemon",
            "--vault",
            vault.to_str().unwrap(),
            "--socket",
            socket.to_str().unwrap(),
            "--mock",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    wait_for_socket(socket);
    child
}

pub fn kill_daemon(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Drives a session until its next block debrief (or completion), collecting every frame.
pub fn drive_to_debrief(session: &mut JsonSession, mut last: Frame, limit: usize) -> Vec<Frame> {
    let mut frames = vec![last.clone()];
    for _ in 0..limit {
        if is_block_debrief(&last.view) || last.view.header.phase == TrackPhase::Completed {
            return frames;
        }
        last = session.send(&next_command(&last.view));
        frames.push(last.clone());
    }
    panic!("no block debrief within {limit} steps");
}

/// Pushes every reviewed skill's FSRS clock `days` into the past so it is due and decayed.
pub fn backdate_fsrs(vault: &VaultStore, days: i64) {
    let shift = Duration::days(days);
    let dag = vault.load_dag().unwrap();
    for mut sub in dag.subskills.into_values() {
        if sub.fsrs.stability > 0.0 {
            sub.fsrs.last_reviewed = sub.fsrs.last_reviewed.map(|t| t - shift);
            sub.fsrs.due = sub.fsrs.due.map(|t| t - shift);
            vault.save_subskill(&sub).unwrap();
        }
    }
}
