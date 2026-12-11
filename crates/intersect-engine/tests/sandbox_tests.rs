mod common;

use common::{
    StartConfig, StudyHarness, flat_curriculum, sandbox_artifact, tutor_turn, verdict_with_kind,
};
use intersect_domain::{
    CheckKind, ConfidencePct, DomainEvent, Effect, MasteryLevel, RuntimeEvent, SandboxRunResult,
    SemanticSurface, UserSubmission, VerdictKind,
};
use intersect_engine::SessionState;

fn setup_frontier_session() -> StudyHarness {
    let mut h = StudyHarness::start_with(
        StartConfig {
            session_id: "sess-sandbox01".into(),
            curriculum: flat_curriculum(
                "sql-basics",
                "SQL Basics",
                &["sql-1", "sql-2", "sql-3", "sql-4"],
                Vec::new(),
            ),
            ..StartConfig::default()
        },
        |dag| {
            for s in dag.subskills.values_mut() {
                s.mastery_level = MasteryLevel::GUIDED;
            }
        },
    );
    h.confirm(None);
    h.opener_with("Ready to practice SQL?");
    h
}

#[test]
fn nonfinal_runs_clear_pending_submission_preserve_turn_and_replay_cleanly() {
    let mut h = setup_frontier_session();
    let artifact = sandbox_artifact();

    h.runtime(RuntimeEvent::SandboxExerciseAuthored {
        artifact: artifact.clone(),
    });
    // Wire no-leak check: active view must never carry test_code or reference_solution.
    let view_json = serde_json::to_string(&h.state.active_view).unwrap();
    assert!(!view_json.contains(&artifact.test_code));
    assert!(!view_json.contains(&artifact.reference_solution));

    let turn_before = h.state.turn;

    // Two consecutive non-final Run Tests submissions.
    for (idx, code) in ["SELECT 0;", "SELECT 1;"].iter().enumerate() {
        let out = h.submit_raw(UserSubmission::SandboxExercise {
            submitted_artifact: (*code).into(),
            submit_final: false,
            confidence_pct: ConfidencePct::new(60).unwrap(),
        });
        assert!(h.state.awaiting_sandbox_check);
        assert!(!h.state.awaiting_tutor_turn);
        assert!(out.effects.iter().any(|e| matches!(
            e,
            Effect::RunSandboxCheck {
                submit_final: false,
                ..
            }
        )));

        let out = h.runtime(RuntimeEvent::SandboxCheckCompleted {
            result: SandboxRunResult {
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                stdout: format!("rows: [[{idx}]]"),
                stderr: "expected [[2]]".into(),
                summary: format!("FAIL run #{idx}: expected [[2]], got [[{idx}]]"),
            },
            submit_final: false,
        });
        // Must not invoke tutor or advance mastery/FSRS on non-final run.
        assert!(
            !out.effects
                .iter()
                .any(|e| matches!(e, Effect::InvokeTutorAgent { .. }))
        );
        assert!(!out.events.iter().any(|e| matches!(
            e.event,
            DomainEvent::FsrsUpdated { .. } | DomainEvent::MasteryUpdated { .. }
        )));

        // Replay after non-final completion must leave the session completely idle and ready.
        let replayed = SessionState::replay(&h.log).unwrap();
        assert_eq!(replayed, h.state);
        assert!(replayed.pending_submission.is_none());
        assert!(!replayed.awaiting_sandbox_check);
        assert!(!replayed.awaiting_tutor_turn);
        assert_eq!(replayed.turn, turn_before);
        assert!(replayed.pending_sandbox_exercise.is_some());
        match &replayed.active_view.surface {
            SemanticSurface::SandboxExerciseSurface {
                starter_artifact,
                last_runner_output,
                ..
            } => {
                assert_eq!(starter_artifact, code);
                assert!(
                    last_runner_output
                        .as_deref()
                        .unwrap()
                        .contains(&format!("FAIL run #{idx}"))
                );
            }
            other => panic!("expected SandboxExerciseSurface, got {other:?}"),
        }
    }

    // Now Submit Final with a failing runner result: Rust must override tutor's `Correct` to `Incorrect`.
    h.submit_raw(UserSubmission::SandboxExercise {
        submitted_artifact: "SELECT 1;".into(),
        submit_final: true,
        confidence_pct: ConfidencePct::new(90).unwrap(),
    });
    assert_eq!(h.state.turn, turn_before.next());

    let out = h.runtime(RuntimeEvent::SandboxCheckCompleted {
        result: SandboxRunResult {
            passed: false,
            exit_code: Some(1),
            timed_out: false,
            stdout: "rows: [[1]]".into(),
            stderr: "expected [[2]]".into(),
            summary: "FAIL: expected [[2]], got [[1]]".into(),
        },
        submit_final: true,
    });
    assert!(h.state.awaiting_tutor_turn);
    assert!(h.state.pending_submission.is_some());
    assert!(h.state.pending_sandbox_result.is_some());
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::InvokeTutorAgent { .. }))
    );

    // Tutor attempts to wave through with `Correct`, but Rust hard-gates it to `Incorrect` + `SandboxVerified`.
    let out = h.tutor(tutor_turn(
        Some(verdict_with_kind(
            VerdictKind::Correct,
            CheckKind::Prediction,
        )),
        "Why did your query return 1 instead of 2?",
    ));
    let committed = out
        .events
        .iter()
        .find_map(|e| match &e.event {
            DomainEvent::TutorTurnCommitted { output, .. } => Some(output),
            _ => None,
        })
        .expect("committed turn");
    let verdict = committed.verdict.as_ref().unwrap();
    assert_eq!(verdict.verdict, VerdictKind::Incorrect);
    assert_eq!(verdict.check_kind, CheckKind::SandboxVerified);
    assert!(h.state.pending_sandbox_exercise.is_none());
    assert!(h.state.pending_sandbox_result.is_none());
    assert!(h.state.pending_submission.is_none());

    // Every persisted SandboxExercisePresented / SandboxRunRecorded event must survive JSONL
    // round-tripping and replay to the exact live state.
    h.assert_json_replays();
}
