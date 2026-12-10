use std::sync::Arc;

use intersect_agents::MockLlmProvider;
use intersect_daemon::SessionRuntime;
use intersect_domain::{
    Command, ConfidencePct, DomainEvent, MasteryLevel, SemanticSurface, UserSubmission,
};
use intersect_memory::VaultStore;

#[tokio::test]
async fn daemon_executes_real_sql_before_tutor_and_keeps_hidden_tests_off_wire() {
    let dir = tempfile::tempdir().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let provider = Arc::new(MockLlmProvider::new());

    let mut rt = SessionRuntime::start_track(
        vault.clone(),
        Arc::clone(&provider),
        "SQL Quorums".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();

    // Complete diagnostic with low-confidence answers -> PlacementReview -> DeepStudy.
    while rt.state().phase == intersect_domain::TrackPhase::Diagnostic {
        rt.dispatch(Command::SubmitAnswer {
            submission: UserSubmission::PromptAndReason {
                reasoning_scratchpad: "not sure".into(),
                final_answer: "idk".into(),
                confidence_pct: ConfidencePct::new(20).unwrap(),
            },
        })
        .await
        .unwrap();
    }
    rt.dispatch(Command::ConfirmPlacement {
        override_focus: None,
    })
    .await
    .unwrap();

    // Advance frontier climb turns until the pacer schedules a SandboxExerciseSurface.
    let mut saw_sandbox = false;
    for _ in 0..12 {
        match rt.active_view().surface.clone() {
            SemanticSurface::SandboxExerciseSurface { .. } => {
                saw_sandbox = true;
                break;
            }
            SemanticSurface::FlawSpotterSurface { .. } => {
                rt.dispatch(Command::SubmitAnswer {
                    submission: UserSubmission::FlawSpotter {
                        selected_spans: vec![intersect_domain::CodeSpan {
                            start_line: 3,
                            end_line: 3,
                        }],
                        explanation: "inclusive range is off by one".into(),
                        confidence_pct: ConfidencePct::new(85).unwrap(),
                    },
                })
                .await
                .unwrap();
            }
            SemanticSurface::PromptAndReasonSurface { .. } => {
                rt.dispatch(Command::SubmitAnswer {
                    submission: UserSubmission::PromptAndReason {
                        reasoning_scratchpad: "quorum requires strict majority".into(),
                        final_answer: "any two majorities overlap in at least one voter".into(),
                        confidence_pct: ConfidencePct::new(85).unwrap(),
                    },
                })
                .await
                .unwrap();
            }
            _ => break,
        }
    }
    assert!(
        saw_sandbox,
        "expected SandboxExerciseSurface during FrontierClimb, ended on {:?}",
        rt.active_view().surface
    );

    // Verify no-leak on the presented surface.
    let presented_json = serde_json::to_string(rt.active_view()).unwrap();
    assert!(!presented_json.contains("reference_solution"));
    assert!(!presented_json.contains("CREATE TABLE votes"));

    // 1. Failing Run Tests (submit_final: false): real SQLite row diff returned, mastery unchanged.
    let mastery_before = rt
        .vault()
        .load_subskill(rt.state().active_subskill.as_ref().unwrap())
        .unwrap()
        .mastery_level;

    let view1 = rt
        .dispatch(Command::SubmitAnswer {
            submission: UserSubmission::SandboxExercise {
                submitted_artifact: "SELECT 0;".into(),
                submit_final: false,
                confidence_pct: ConfidencePct::new(70).unwrap(),
            },
        })
        .await
        .unwrap();
    match &view1.surface {
        SemanticSurface::SandboxExerciseSurface {
            starter_artifact,
            last_runner_output,
            ..
        } => {
            assert_eq!(starter_artifact, "SELECT 0;");
            let out = last_runner_output.as_deref().unwrap_or("");
            assert!(out.contains("FAIL:"), "expected FAIL diff, got: {out}");
            assert!(out.contains("expected [[2]]"), "got: {out}");
        }
        other => panic!("expected SandboxExerciseSurface, got {other:?}"),
    }
    assert_eq!(
        rt.vault()
            .load_subskill(rt.state().active_subskill.as_ref().unwrap())
            .unwrap()
            .mastery_level,
        mastery_before
    );

    // retry_pending after a completed non-final run must be a no-op (no tutor invocation).
    let calls_before_retry = provider.recorder().lock().unwrap().len();
    rt.retry_pending().await.unwrap();
    assert_eq!(
        provider.recorder().lock().unwrap().len(),
        calls_before_retry
    );

    // 2. Second non-final run succeeds cleanly (proves pending_submission was cleared).
    let view2 = rt
        .dispatch(Command::SubmitAnswer {
            submission: UserSubmission::SandboxExercise {
                submitted_artifact: "SELECT COUNT(*) FROM votes WHERE granted = 1;".into(),
                submit_final: false,
                confidence_pct: ConfidencePct::new(90).unwrap(),
            },
        })
        .await
        .unwrap();
    match &view2.surface {
        SemanticSurface::SandboxExerciseSurface {
            last_runner_output, ..
        } => {
            assert!(
                last_runner_output
                    .as_deref()
                    .unwrap_or("")
                    .starts_with("PASS:"),
                "got: {last_runner_output:?}"
            );
        }
        other => panic!("expected SandboxExerciseSurface, got {other:?}"),
    }

    // 3. Final submission feeds real PASS output into tutor prompt and records SandboxVerified.
    rt.dispatch(Command::SubmitAnswer {
        submission: UserSubmission::SandboxExercise {
            submitted_artifact: "SELECT COUNT(*) FROM votes WHERE granted = 1;".into(),
            submit_final: true,
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    })
    .await
    .unwrap();

    let recorded = provider.recorder().lock().unwrap().clone();
    let tutor_prompt = recorded
        .iter()
        .rev()
        .find(|r| r.dynamic_prompt.contains("SANDBOX_RESULT="))
        .expect("tutor prompt must receive real SANDBOX_RESULT");
    assert!(
        tutor_prompt
            .dynamic_prompt
            .contains("SANDBOX_RESULT=passed=true;")
    );
    assert!(!tutor_prompt.static_system_prefix.contains("SANDBOX_RESULT"));

    let events = rt.vault().load_session_events(rt.session_id()).unwrap();
    let saw_verified = events.iter().any(|e| match &e.event {
        DomainEvent::TutorTurnCommitted { output, .. } => output
            .verdict
            .as_ref()
            .is_some_and(|v| v.check_kind == intersect_domain::CheckKind::SandboxVerified),
        _ => false,
    });
    assert!(
        saw_verified,
        "expected CheckKind::SandboxVerified in event log"
    );

    rt.shutdown().await;
}
