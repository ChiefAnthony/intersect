use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, Command, ConfidencePct, DomainEvent, Effect, EventEnvelope,
    MappedCurriculum, MasteryLevel, ProposedSubskill, RuntimeEvent, SandboxExerciseArtifact,
    SandboxLanguage, SandboxRunResult, SchedulerConfig, SemanticSurface, SessionId, SkillDag,
    Subskill, SubskillId, TestSpec, Topic, TopicId, TutorTurnOutput, UserSubmission, VerdictKind,
};
use intersect_engine::{EngineInput, SessionState, reduce};

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

fn sub(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn topic() -> TopicId {
    TopicId::new("sql-basics").unwrap()
}

fn sql_artifact() -> SandboxExerciseArtifact {
    SandboxExerciseArtifact {
        language: SandboxLanguage::Sql,
        starter_artifact: "SELECT 0;".into(),
        exercise_prompt: "Count granted votes.".into(),
        test_specs: vec![TestSpec {
            name: "counts_granted".into(),
            description: "Returns count where granted = 1.".into(),
        }],
        test_code: r#"{"setup":"CREATE TABLE votes(granted INT); INSERT INTO votes VALUES (1),(0),(1);","expected":[[2]]}"#.into(),
        reference_solution: "SELECT COUNT(*) FROM votes WHERE granted = 1;".into(),
    }
}

fn tutor_reply(verdict: Option<AssessmentVerdict>, question: &str) -> TutorTurnOutput {
    TutorTurnOutput {
        verdict,
        scaffold_markdown: None,
        explanation_markdown: None,
        question: question.into(),
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: question.into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: false,
        },
    }
}

fn setup_frontier_session() -> (SkillDag, SessionState, Vec<EventEnvelope>) {
    let mut dag = SkillDag::new();
    let t = topic();
    let ids = [sub("sql-1"), sub("sql-2"), sub("sql-3"), sub("sql-4")];
    dag.topics.insert(
        t.clone(),
        Topic {
            id: t.clone(),
            title: "SQL Basics".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: ids.to_vec(),
            parent_topic: None,
            overview_markdown: String::new(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
        },
    );
    for id in &ids {
        dag.subskills.insert(
            id.clone(),
            Subskill {
                id: id.clone(),
                title: id.as_str().to_owned(),
                topics: vec![t.clone()],
                mastery_level: MasteryLevel::GUIDED,
                target_level: MasteryLevel::INDEPENDENT,
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                fsrs: Default::default(),
                evidence_at_current_level: vec![],
                last_applied_events: BTreeMap::new(),
                notes_markdown: String::new(),
                source_anchors: Vec::new(),
            },
        );
    }

    let mut log = Vec::new();
    let out = reduce(
        None,
        &dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-sandbox01").unwrap(),
            topic_prompt: "SQL Basics".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            // Seeded mastery counts as placed; Intent Guard still exercises map + diagnostic.
            ambiguous_intent: true,
            allow_code_exercises: true,
            scheduler: SchedulerConfig::default(),
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    let mut state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::ConfirmIntent {
            mastery_track: true,
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    let curriculum = MappedCurriculum {
        topic_id: t.clone(),
        title: "SQL Basics".into(),
        subskills: ids
            .iter()
            .map(|id| ProposedSubskill {
                id: id.clone(),
                title: id.as_str().to_owned(),
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            })
            .collect(),
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::CurriculumMapped { curriculum }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    // Opening diagnostic question + 4 diagnostic answers -> PlacementReview.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(tutor_reply(None, "Diagnostic Q1?")),
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    for i in 0..4 {
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: UserSubmission::PromptAndReason {
                    reasoning_scratchpad: "thinking".into(),
                    final_answer: "idk".into(),
                    confidence_pct: ConfidencePct::new(20).unwrap(),
                },
            }),
            now(),
        )
        .unwrap();
        log.extend(out.events);
        state = out.state;

        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
                output: Box::new(tutor_reply(
                    Some(AssessmentVerdict {
                        verdict: VerdictKind::Incorrect,
                        check_kind: CheckKind::Prediction,
                        explanation_of_gap: None,
                        suspected_weak_prereq: None,
                        detected_misconceptions: vec![],
                    }),
                    &format!("Diagnostic Q{}?", i + 2),
                )),
            }),
            now(),
        )
        .unwrap();
        log.extend(out.events);
        state = out.state;
    }

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::ConfirmPlacement {
            override_focus: None,
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    // Opening FrontierClimb question so session is idle and ready for an authored exercise.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(tutor_reply(None, "Ready to practice SQL?")),
        }),
        now(),
    )
    .unwrap();
    log.extend(out.events);
    state = out.state;

    (dag, state, log)
}

#[test]
fn nonfinal_runs_clear_pending_submission_preserve_turn_and_replay_cleanly() {
    let (dag, mut state, mut log) = setup_frontier_session();
    let artifact = sql_artifact();

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::SandboxExerciseAuthored {
            artifact: artifact.clone(),
        }),
        now(),
    )
    .unwrap();
    // Wire no-leak check: active view must never carry test_code or reference_solution.
    let view_json = serde_json::to_string(&out.state.active_view).unwrap();
    assert!(!view_json.contains(&artifact.test_code));
    assert!(!view_json.contains(&artifact.reference_solution));
    log.extend(out.events);
    state = out.state;

    let turn_before = state.turn;

    // Two consecutive non-final Run Tests submissions.
    for (idx, code) in ["SELECT 0;", "SELECT 1;"].iter().enumerate() {
        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Command(Command::SubmitAnswer {
                submission: UserSubmission::SandboxExercise {
                    submitted_artifact: (*code).into(),
                    submit_final: false,
                    confidence_pct: ConfidencePct::new(60).unwrap(),
                },
            }),
            now(),
        )
        .unwrap();
        assert!(out.state.awaiting_sandbox_check);
        assert!(!out.state.awaiting_tutor_turn);
        assert!(out.effects.iter().any(|e| matches!(
            e,
            Effect::RunSandboxCheck {
                submit_final: false,
                ..
            }
        )));
        log.extend(out.events);
        state = out.state;

        let out = reduce(
            Some(&state),
            &dag,
            EngineInput::Runtime(RuntimeEvent::SandboxCheckCompleted {
                result: SandboxRunResult {
                    passed: false,
                    exit_code: Some(1),
                    timed_out: false,
                    stdout: format!("rows: [[{idx}]]"),
                    stderr: "expected [[2]]".into(),
                    summary: format!("FAIL run #{idx}: expected [[2]], got [[{idx}]]"),
                },
                submit_final: false,
            }),
            now(),
        )
        .unwrap();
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
        log.extend(out.events);
        state = out.state;

        // Replay after non-final completion must leave the session completely idle and ready.
        let replayed = SessionState::replay(&log).unwrap();
        assert_eq!(replayed, state);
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
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: UserSubmission::SandboxExercise {
                submitted_artifact: "SELECT 1;".into(),
                submit_final: true,
                confidence_pct: ConfidencePct::new(90).unwrap(),
            },
        }),
        now(),
    )
    .unwrap();
    assert_eq!(out.state.turn, turn_before.next());
    log.extend(out.events);
    state = out.state;

    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::SandboxCheckCompleted {
            result: SandboxRunResult {
                passed: false,
                exit_code: Some(1),
                timed_out: false,
                stdout: "rows: [[1]]".into(),
                stderr: "expected [[2]]".into(),
                summary: "FAIL: expected [[2]], got [[1]]".into(),
            },
            submit_final: true,
        }),
        now(),
    )
    .unwrap();
    assert!(out.state.awaiting_tutor_turn);
    assert!(out.state.pending_submission.is_some());
    assert!(out.state.pending_sandbox_result.is_some());
    assert!(
        out.effects
            .iter()
            .any(|e| matches!(e, Effect::InvokeTutorAgent { .. }))
    );
    log.extend(out.events);
    state = out.state;

    // Tutor attempts to wave through with `Correct`, but Rust hard-gates it to `Incorrect` + `SandboxVerified`.
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(tutor_reply(
                Some(AssessmentVerdict {
                    verdict: VerdictKind::Correct,
                    check_kind: CheckKind::Prediction,
                    explanation_of_gap: None,
                    suspected_weak_prereq: None,
                    detected_misconceptions: vec![],
                }),
                "Why did your query return 1 instead of 2?",
            )),
        }),
        now(),
    )
    .unwrap();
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
    assert!(out.state.pending_sandbox_exercise.is_none());
    assert!(out.state.pending_sandbox_result.is_none());
    assert!(out.state.pending_submission.is_none());
    log.extend(out.events);

    // Every persisted SandboxExercisePresented / SandboxRunRecorded event must survive JSONL
    // round-tripping and replay to the exact live state.
    let round_tripped: Vec<intersect_domain::EventEnvelope> = log
        .iter()
        .map(|env| {
            let line = serde_json::to_string(env).unwrap();
            serde_json::from_str(&line).unwrap()
        })
        .collect();
    assert_eq!(SessionState::replay(&round_tripped).unwrap(), out.state);
}
