//! Helpers shared by the M2 integration tests. Each test binary uses a different subset.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Stdio};

use chrono::Duration;
use intersect_domain::{
    ActiveWorkspaceView, CodeSpan, Command, ConfidencePct, SemanticSurface, SessionStage,
    TrackPhase, UserSubmission,
};
use intersect_memory::VaultStore;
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
}

/// A `--json` child process driven one frame at a time.
pub struct JsonSession {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: BufReader<ChildStdout>,
    pub first: Frame,
}

impl JsonSession {
    /// Runs `intersect --vault <vault> --mock --json <args>` and reads its first frame.
    pub fn spawn(vault: &Path, args: &[&str]) -> Self {
        let mut child = Process::new(BIN)
            .arg("--vault")
            .arg(vault)
            .args(["--mock", "--json", "--embedded"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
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
        let stdin = self.stdin.as_mut().expect("session already closed");
        writeln!(stdin, "{}", serde_json::to_string(cmd).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).unwrap();
        assert!(n > 0, "intersect exited before answering {cmd:?}");
        Frame::parse(&line)
    }

    /// Closes stdin and waits for a clean exit.
    pub fn finish(mut self) {
        drop(self.stdin.take());
        let status = self.child.wait().unwrap();
        assert!(status.success(), "intersect exited with {status}");
    }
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
