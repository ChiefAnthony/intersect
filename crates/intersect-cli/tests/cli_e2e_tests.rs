use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command as ProcessCommand, Stdio};
use std::sync::{Arc, Mutex};

use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_cli::{RuntimeError, SessionRuntime};
use intersect_domain::{
    Command, ConfidencePct, MasteryLevel, SemanticSurface, TrackPhase, TurnMode, TutorTurnOutput,
    UserSubmission,
};
use intersect_engine::{EngineError, SessionState};
use intersect_memory::VaultStore;
use serde_json::Value;
use tempfile::TempDir;

/// Requests addressed to the tutor role, in call order.
fn tutor_requests(recorded: &Arc<Mutex<Vec<CompletionRequest>>>) -> Vec<CompletionRequest> {
    recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.dynamic_prompt.contains("ROLE=tutor"))
        .cloned()
        .collect()
}

fn bad_multi_question_json() -> String {
    let bad_output = TutorTurnOutput {
        verdict: None,
        scaffold_markdown: None,
        explanation_markdown: None,
        question: "What is a term? And what is a quorum?".into(),
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: "bad".into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: true,
        },
    };
    serde_json::to_string(&bad_output).unwrap()
}

#[tokio::test]
async fn runtime_retries_validation_failure_with_feedback_and_recovers() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();

    let mock = MockLlmProvider::new();
    let mut rt = SessionRuntime::start_track(
        vault,
        Box::new(mock),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();
    assert_eq!(rt.state().phase, TrackPhase::Diagnostic);

    let sid = rt.session_id().clone();
    rt.dispatch(Command::PauseSession).await.unwrap();
    drop(rt);

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let retry_mock = MockLlmProvider::with_recorder(Arc::clone(&recorded));
    retry_mock.push_response(bad_multi_question_json());
    // Second call falls through to valid default MockLlmProvider response.

    let vault2 = VaultStore::open(tmp.path()).unwrap();
    let mut resumed = SessionRuntime::resume_session(vault2, Box::new(retry_mock), sid)
        .await
        .unwrap();
    let view = resumed
        .dispatch(Command::SubmitAnswer {
            submission: UserSubmission::PromptAndReason {
                reasoning_scratchpad: "monotonic counter".into(),
                final_answer: "logical clock for elections".into(),
                confidence_pct: ConfidencePct::new(80).unwrap(),
            },
        })
        .await
        .unwrap();
    assert_eq!(view.header.phase, TrackPhase::Diagnostic);

    // The belief worker also records its extractor calls; only tutor calls count here.
    let reqs = tutor_requests(&recorded);
    assert_eq!(
        reqs.len(),
        2,
        "expected initial attempt + 1 validation retry"
    );
    assert!(
        reqs[1].dynamic_prompt.contains("VALIDATION_RETRY_FEEDBACK"),
        "retry prompt must include structural validation feedback"
    );
}

#[tokio::test]
async fn runtime_exhausts_validation_retries_and_session_remains_replayable() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut rt = SessionRuntime::start_track(
        vault,
        Box::new(MockLlmProvider::new()),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();
    let sid = rt.session_id().clone();
    rt.dispatch(Command::PauseSession).await.unwrap();
    drop(rt);

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let failing_mock = MockLlmProvider::with_recorder(Arc::clone(&recorded));
    for _ in 0..3 {
        failing_mock.push_response(bad_multi_question_json());
    }

    let vault2 = VaultStore::open(tmp.path()).unwrap();
    let mut resumed = SessionRuntime::resume_session(vault2, Box::new(failing_mock), sid.clone())
        .await
        .unwrap();
    let err = resumed
        .dispatch(Command::SubmitAnswer {
            submission: UserSubmission::PromptAndReason {
                reasoning_scratchpad: "attempt".into(),
                final_answer: "answer".into(),
                confidence_pct: ConfidencePct::new(75).unwrap(),
            },
        })
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        RuntimeError::Engine(EngineError::ValidationRetriesExhausted { attempts: 2, .. })
    ));
    assert_eq!(tutor_requests(&recorded).len(), 3);
    drop(resumed);

    // Event log remains intact and replayable; resuming with a healthy provider finishes the pending turn.
    let vault3 = VaultStore::open(tmp.path()).unwrap();
    let events = vault3.load_session_events(&sid).unwrap();
    let replayed = SessionState::replay(&events).unwrap();
    assert!(replayed.pending_submission.is_some());

    let recovered = SessionRuntime::resume_session(vault3, Box::new(MockLlmProvider::new()), sid)
        .await
        .unwrap();
    assert!(recovered.state().pending_submission.is_none());
    assert_eq!(recovered.state().diagnostic_completed_turns, 1);
}

fn submit_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum invariant and term monotonicity".into(),
            final_answer: "consistent quorum commit rule".into(),
            confidence_pct: ConfidencePct::new(85).unwrap(),
        },
    }
}

/// Starts a session, pauses it, and returns the vault dir plus session id so a test can
/// resume it with a scripted provider.
async fn paused_diagnostic_session() -> (TempDir, intersect_domain::SessionId) {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut rt = SessionRuntime::start_track(
        vault,
        Box::new(MockLlmProvider::new()),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();
    let sid = rt.session_id().clone();
    rt.dispatch(Command::PauseSession).await.unwrap();
    (tmp, sid)
}

#[tokio::test]
async fn runtime_retries_tutor_non_json_reply_and_recovers() {
    let (tmp, sid) = paused_diagnostic_session().await;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let mock = MockLlmProvider::with_recorder(Arc::clone(&recorded));
    mock.push_response("Great question! Let me think about that for a moment.");
    // Second call falls through to the valid default MockLlmProvider response.

    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut resumed = SessionRuntime::resume_session(vault, Box::new(mock), sid)
        .await
        .unwrap();
    let view = resumed.dispatch(submit_answer()).await.unwrap();
    assert_eq!(view.header.phase, TrackPhase::Diagnostic);
    assert_eq!(resumed.state().diagnostic_completed_turns, 1);

    let reqs = tutor_requests(&recorded);
    assert_eq!(reqs.len(), 2, "expected initial attempt + 1 parse retry");
    assert!(
        reqs[1].dynamic_prompt.contains("VALIDATION_RETRY_FEEDBACK"),
        "retry prompt must carry the parse failure as feedback"
    );
}

#[tokio::test]
async fn runtime_exhausts_tutor_parse_retries_and_session_remains_replayable() {
    let (tmp, sid) = paused_diagnostic_session().await;

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let mock = MockLlmProvider::with_recorder(Arc::clone(&recorded));
    for _ in 0..4 {
        mock.push_response("I'm sorry, I can only reply in prose.");
    }

    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut resumed = SessionRuntime::resume_session(vault, Box::new(mock), sid.clone())
        .await
        .unwrap();
    let err = resumed.dispatch(submit_answer()).await.unwrap_err();
    assert!(
        matches!(
            err,
            RuntimeError::Engine(EngineError::ValidationRetriesExhausted { attempts: 2, .. })
        ),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        tutor_requests(&recorded).len(),
        3,
        "initial attempt + 2 retries only"
    );
    drop(resumed);

    let vault = VaultStore::open(tmp.path()).unwrap();
    let events = vault.load_session_events(&sid).unwrap();
    let replayed = SessionState::replay(&events).unwrap();
    assert!(replayed.pending_submission.is_some());
}

/// Delegates to the mock provider, except that the first `bad_exam_replies` final-exam
/// calls get prose instead of JSON. Records how many final-exam calls were made.
struct FlakyFinalExam {
    inner: MockLlmProvider,
    bad_exam_replies: Mutex<usize>,
    exam_calls: Arc<Mutex<usize>>,
}

impl LlmProvider for FlakyFinalExam {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        if req.dynamic_prompt.contains("ROLE=final_exam") {
            *self.exam_calls.lock().unwrap() += 1;
            let mut remaining = self.bad_exam_replies.lock().unwrap();
            if *remaining > 0 {
                *remaining -= 1;
                return Box::pin(async {
                    Ok(CompletionResponse {
                        content: "Here is your exam, good luck!".into(),
                    })
                });
            }
        }
        self.inner.complete(req)
    }
}

/// Submits answers until the runtime either reaches FinalAssessment or errors.
async fn drive_until_final_exam(rt: &mut SessionRuntime) -> Result<(), RuntimeError> {
    for _ in 0..60 {
        if rt.state().phase == TrackPhase::PlacementReview {
            rt.dispatch(Command::ConfirmPlacement {
                override_focus: None,
            })
            .await?;
            continue;
        }
        rt.dispatch(submit_answer()).await?;
        if rt.state().phase == TrackPhase::FinalAssessment {
            return Ok(());
        }
    }
    panic!("never reached final assessment");
}

async fn start_with_flaky_exam(bad: usize) -> (SessionRuntime, Arc<Mutex<usize>>, TempDir) {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let exam_calls = Arc::new(Mutex::new(0));
    let provider = FlakyFinalExam {
        inner: MockLlmProvider::new(),
        bad_exam_replies: Mutex::new(bad),
        exam_calls: Arc::clone(&exam_calls),
    };
    let rt = SessionRuntime::start_track(
        vault,
        Box::new(provider),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();
    (rt, exam_calls, tmp)
}

#[tokio::test]
async fn runtime_retries_final_exam_non_json_reply_and_recovers() {
    let (mut rt, exam_calls, _tmp) = start_with_flaky_exam(1).await;
    drive_until_final_exam(&mut rt).await.unwrap();
    assert_eq!(*exam_calls.lock().unwrap(), 2, "initial attempt + 1 retry");
}

#[tokio::test]
async fn runtime_exhausts_final_exam_retries_with_clean_error() {
    let (mut rt, exam_calls, _tmp) = start_with_flaky_exam(usize::MAX).await;
    let err = drive_until_final_exam(&mut rt).await.unwrap_err();
    assert!(
        matches!(err, RuntimeError::Agent(AgentError::Parse(_))),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        *exam_calls.lock().unwrap(),
        3,
        "initial attempt + 2 retries only"
    );
}

#[tokio::test]
async fn architect_failure_on_start_recovers_cleanly_on_resume() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();

    // Fail all 3 architect attempts (initial + 2 bounded retries) with malformed JSON.
    let failing_arch = MockLlmProvider::new();
    failing_arch.push_response("not valid json");
    failing_arch.push_response("still not json");
    failing_arch.push_response("third failure");

    let start_res = SessionRuntime::start_track(
        vault,
        Box::new(failing_arch),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await;
    assert!(start_res.is_err());

    // Session exists in CurriculumMapping and resumes cleanly with a working provider.
    let vault2 = VaultStore::open(tmp.path()).unwrap();
    let sid = SessionRuntime::find_latest_session(&vault2, None).unwrap();
    let recovered = SessionRuntime::resume_session(vault2, Box::new(MockLlmProvider::new()), sid)
        .await
        .unwrap();
    assert_eq!(recovered.state().phase, TrackPhase::Diagnostic);
    assert_eq!(recovered.state().topic_subskills.len(), 4);
}

#[test]
fn cli_json_mock_end_to_end_with_pause_sqlite_delete_resume_and_final_assessment() {
    let tmp = TempDir::new().unwrap();
    let bin = env!("CARGO_BIN_EXE_intersect");

    // Step 1: Start track, complete 4 diagnostic turns, confirm placement, check progress,
    // trigger just_tell_me (locking ForcedRetest), then pause.
    let mut cmds_phase1 = Vec::new();
    for _ in 0..4 {
        cmds_phase1.push(
            serde_json::to_string(&Command::SubmitAnswer {
                submission: UserSubmission::PromptAndReason {
                    reasoning_scratchpad: "baseline".into(),
                    final_answer: "idk".into(),
                    confidence_pct: ConfidencePct::new(20).unwrap(),
                },
            })
            .unwrap(),
        );
    }
    cmds_phase1.push(
        serde_json::to_string(&Command::ConfirmPlacement {
            override_focus: None,
        })
        .unwrap(),
    );
    cmds_phase1.push(serde_json::to_string(&Command::ShowProgress).unwrap());
    cmds_phase1.push(serde_json::to_string(&Command::ReturnToStudy).unwrap());
    cmds_phase1.push(serde_json::to_string(&Command::JustTellMe).unwrap());
    cmds_phase1.push(serde_json::to_string(&Command::PauseSession).unwrap());

    let mut child = ProcessCommand::new(bin)
        .args([
            "--vault",
            tmp.path().to_str().unwrap(),
            "--mock",
            "--json",
            "--embedded",
            "start",
            "Raft Consensus",
            "--target",
            "4",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    {
        let stdin = child.stdin.as_mut().unwrap();
        for line in &cmds_phase1 {
            writeln!(stdin, "{line}").unwrap();
        }
    }

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "phase1 failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let frames: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let session_id = frames[0]["session_id"].as_str().unwrap().to_owned();
    let last_frame = frames.last().unwrap();
    assert_eq!(last_frame["view"]["header"]["paused"], true);
    assert_eq!(
        serde_json::from_value::<TurnMode>(last_frame["view"]["header"]["turn_mode"].clone())
            .unwrap(),
        TurnMode::ForcedRetest
    );

    // Step 2: Delete .intersect-index.sqlite while paused and resume!
    let sqlite_path = tmp.path().join(".intersect-index.sqlite");
    assert!(sqlite_path.exists());
    fs::remove_file(&sqlite_path).unwrap();
    assert!(!sqlite_path.exists());

    // Drive the resumed session interactively: answer every question confidently and start the
    // next block whenever a block debrief surfaces, until the track completes. A bounded number
    // of steps keeps a regression from hanging the test.
    let mut child2 = ProcessCommand::new(bin)
        .args([
            "--vault",
            tmp.path().to_str().unwrap(),
            "--mock",
            "--json",
            "--embedded",
            "resume",
            &session_id,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin2 = child2.stdin.take().unwrap();
    let mut reader = BufReader::new(child2.stdout.take().unwrap());
    let mut frames2: Vec<Value> = Vec::new();
    let mut blocks_started = 0;
    let read_frame = |reader: &mut BufReader<_>| -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };
    frames2.push(read_frame(&mut reader));
    for _ in 0..400 {
        let last = frames2.last().unwrap();
        let phase: TrackPhase =
            serde_json::from_value(last["view"]["header"]["phase"].clone()).unwrap();
        if phase == TrackPhase::Completed {
            break;
        }
        let at_debrief = last["view"]["surface"]["type"] == "session_debrief_surface";
        let cmd = if at_debrief {
            blocks_started += 1;
            Command::StartNextBlock
        } else {
            Command::SubmitAnswer {
                submission: UserSubmission::PromptAndReason {
                    reasoning_scratchpad: "quorum invariant and term monotonicity".into(),
                    final_answer: "consistent quorum commit rule".into(),
                    confidence_pct: ConfidencePct::new(85).unwrap(),
                },
            }
        };
        writeln!(stdin2, "{}", serde_json::to_string(&cmd).unwrap()).unwrap();
        stdin2.flush().unwrap();
        let frame = read_frame(&mut reader);
        assert!(frame.get("error").is_none(), "engine error: {frame}");
        frames2.push(frame);
    }
    drop(stdin2);
    let output2 = child2.wait_with_output().unwrap();
    assert!(
        output2.status.success(),
        "phase2 failed: {}",
        String::from_utf8_lossy(&output2.stderr)
    );
    assert!(
        sqlite_path.exists(),
        "SQLite index must be rebuilt on resume"
    );
    assert!(
        blocks_started >= 1,
        "pacer must pause for a block debrief between blocks"
    );

    // First frame after resume must still be in ForcedRetest!
    assert_eq!(
        serde_json::from_value::<TurnMode>(frames2[0]["view"]["header"]["turn_mode"].clone())
            .unwrap(),
        TurnMode::ForcedRetest
    );

    // Must reach FinalAssessment and finish at TrackPhase::Completed.
    let saw_final_exam = frames2.iter().any(|f| {
        serde_json::from_value::<TrackPhase>(f["view"]["header"]["phase"].clone()).ok()
            == Some(TrackPhase::FinalAssessment)
    });
    assert!(saw_final_exam, "expected to pass through FinalAssessment");
    let final_frame = frames2.last().unwrap();
    assert_eq!(
        serde_json::from_value::<TrackPhase>(final_frame["view"]["header"]["phase"].clone())
            .unwrap(),
        TrackPhase::Completed
    );

    // Verify human-readable session debrief Markdown was written to vault.
    let debrief_md = tmp.path().join("sessions").join(format!("{session_id}.md"));
    assert!(debrief_md.exists());
}
