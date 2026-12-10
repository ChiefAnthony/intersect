use std::collections::BTreeMap;

use chrono::{TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, Command, ConfidencePct, Effect, FinalExamItem, FinalExamPlan,
    FsrsState, MappedCurriculum, MasteryLevel, PrerequisiteWeight, ProposedSubskill, RuntimeEvent,
    SemanticSurface, SessionId, SkillDag, Subskill, SubskillId, Topic, TopicId, TrackPhase,
    TurnMode, TutorTurnOutput, UserSubmission, VerdictKind,
};
use intersect_engine::{EngineError, EngineInput, SessionState, reduce};

fn fixed_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

fn prompt_surface(q: &str) -> SemanticSurface {
    SemanticSurface::PromptAndReasonSurface {
        prompt_markdown: q.to_owned(),
        scaffold_card: None,
        explanation_card: None,
        timer_seconds: None,
        hint_locked: false,
    }
}

fn sub(id: &str) -> SubskillId {
    SubskillId::new(id).unwrap()
}

fn sample_curriculum() -> MappedCurriculum {
    let w = PrerequisiteWeight::new(0.7).unwrap();
    let proposed = |id: &str, title: &str, prereq: Option<&str>| ProposedSubskill {
        id: sub(id),
        title: title.into(),
        prerequisites: prereq.map(sub).into_iter().collect(),
        prerequisite_weights: prereq.map(|p| (sub(p), w)).into_iter().collect(),
        initial_notes: String::new(),
        source_anchors: Vec::new(),
        resolved_anchors: Vec::new(),
    };
    MappedCurriculum {
        topic_id: TopicId::new("raft-consensus").unwrap(),
        title: "Raft Consensus".into(),
        subskills: vec![
            proposed("terms-and-clocks", "Terms and Logical Clocks", None),
            proposed(
                "leader-election",
                "Leader Election",
                Some("terms-and-clocks"),
            ),
            proposed(
                "log-replication",
                "Log Replication",
                Some("leader-election"),
            ),
            proposed(
                "safety-commit-rule",
                "Safety Commit Rule",
                Some("log-replication"),
            ),
        ],
        overview_markdown: "Raft consensus overview".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

fn dag_from_curriculum(curr: &MappedCurriculum, target: MasteryLevel) -> SkillDag {
    let mut dag = SkillDag::new();
    dag.topics.insert(
        curr.topic_id.clone(),
        Topic {
            id: curr.topic_id.clone(),
            title: curr.title.clone(),
            target_level: target,
            subskills: curr.subskills.iter().map(|s| s.id.clone()).collect(),
            parent_topic: None,
            overview_markdown: curr.overview_markdown.clone(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
        },
    );
    for p in &curr.subskills {
        dag.subskills.insert(
            p.id.clone(),
            Subskill {
                id: p.id.clone(),
                title: p.title.clone(),
                topics: vec![curr.topic_id.clone()],
                mastery_level: MasteryLevel::UNSEEN,
                target_level: target,
                prerequisites: p.prerequisites.clone(),
                prerequisite_weights: p.prerequisite_weights.clone(),
                fsrs: FsrsState::default(),
                evidence_at_current_level: Vec::new(),
                last_applied_events: BTreeMap::new(),
                notes_markdown: p.initial_notes.clone(),
                source_anchors: Vec::new(),
            },
        );
    }
    dag
}

fn submission(answer: &str, confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "thinking through invariants".into(),
        final_answer: answer.to_owned(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

fn tutor_output(verdict: Option<VerdictKind>, question: &str) -> TutorTurnOutput {
    TutorTurnOutput {
        verdict: verdict.map(|v| AssessmentVerdict {
            verdict: v,
            check_kind: CheckKind::Prediction,
            explanation_of_gap: None,
            suspected_weak_prereq: None,
            detected_misconceptions: vec![],
        }),
        scaffold_markdown: None,
        explanation_markdown: None,
        question: question.into(),
        surface: prompt_surface(question),
    }
}

fn step(state: &SessionState, dag: &SkillDag, input: EngineInput) -> SessionState {
    reduce(Some(state), dag, input, fixed_time()).unwrap().state
}

fn submit(state: &SessionState, dag: &SkillDag) -> SessionState {
    step(
        state,
        dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("my answer", 85),
        }),
    )
}

fn tutor(state: &SessionState, dag: &SkillDag, out: TutorTurnOutput) -> SessionState {
    step(
        state,
        dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(out),
        }),
    )
}

/// Start -> map -> diagnostic -> confirm placement, leaving the opening deep-study tutor turn owed.
fn bootstrap_placement_confirmed() -> (SessionState, SkillDag) {
    let now = fixed_time();
    let curr = sample_curriculum();
    let target = MasteryLevel::INDEPENDENT;
    let mut dag = SkillDag::new();

    let mut state = reduce(
        None,
        &dag,
        EngineInput::Command(Command::StartTrack {
            session_id: SessionId::new("sess-1").unwrap(),
            topic_prompt: "Raft Consensus".into(),
            target_level: target,
            reveal_threshold: 2,
            ambiguous_intent: false,
            allow_code_exercises: true,
            scheduler: Default::default(),
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        }),
        now,
    )
    .unwrap()
    .state;
    state = step(
        &state,
        &dag,
        EngineInput::Runtime(RuntimeEvent::CurriculumMapped {
            curriculum: curr.clone(),
        }),
    );
    dag = dag_from_curriculum(&curr, target);
    state = tutor(
        &state,
        &dag,
        tutor_output(None, "What does a Raft term represent?"),
    );
    for _ in 0..state.diagnostic_target_turns {
        state = submit(&state, &dag);
        state = tutor(
            &state,
            &dag,
            tutor_output(Some(VerdictKind::Incorrect), "Next diagnostic question?"),
        );
    }
    assert_eq!(state.phase, TrackPhase::PlacementReview);
    state = step(
        &state,
        &dag,
        EngineInput::Command(Command::ConfirmPlacement {
            override_focus: None,
        }),
    );
    (state, dag)
}

/// Placement confirmed and the opening deep-study question shown, leaving the session idle in
/// DeepStudySession (no tutor turn owed).
fn bootstrap_deep_study() -> (SessionState, SkillDag) {
    let (mut state, dag) = bootstrap_placement_confirmed();
    state = tutor(
        &state,
        &dag,
        tutor_output(None, "Why does a candidate bump its term?"),
    );
    assert_eq!(state.phase, TrackPhase::DeepStudySession);
    assert!(!state.awaiting_tutor_turn);
    (state, dag)
}

fn valid_items(state: &SessionState) -> Vec<FinalExamItem> {
    state
        .topic_subskills
        .iter()
        .map(|s| FinalExamItem {
            target_subskills: vec![s.clone()],
            prompt: format!("Verify {s}."),
            integrative: false,
        })
        .chain(std::iter::once(FinalExamItem {
            target_subskills: vec![sub("leader-election"), sub("log-replication")],
            prompt: "Walk through an election followed by a replication.".into(),
            integrative: true,
        }))
        .collect()
}

fn generate_exam(
    state: &SessionState,
    dag: &SkillDag,
    items: Vec<FinalExamItem>,
) -> Result<SessionState, EngineError> {
    reduce(
        Some(state),
        dag,
        EngineInput::Runtime(RuntimeEvent::FinalExamGenerated {
            plan: FinalExamPlan { items },
        }),
        fixed_time(),
    )
    .map(|o| o.state)
}

// ---------- Bug 1: final exam plan validation ----------

#[test]
fn valid_exam_plan_is_accepted() {
    let (state, dag) = bootstrap_deep_study();
    let exam = generate_exam(&state, &dag, valid_items(&state)).unwrap();
    assert_eq!(exam.phase, TrackPhase::FinalAssessment);
}

#[test]
fn exam_plan_rejects_target_outside_topic_subskills() {
    let (state, dag) = bootstrap_deep_study();
    let mut items = valid_items(&state);
    items[0].target_subskills.push(sub("bogus-subskill"));
    assert!(matches!(
        generate_exam(&state, &dag, items),
        Err(EngineError::InvalidFinalExam(_))
    ));
}

#[test]
fn exam_plan_rejects_single_target_integrative_item() {
    let (state, dag) = bootstrap_deep_study();
    let mut items = valid_items(&state);
    // Drop the real integrative item; mark a single-target item integrative instead.
    items.pop();
    items[0].integrative = true;
    assert!(matches!(
        generate_exam(&state, &dag, items),
        Err(EngineError::InvalidFinalExam(_))
    ));
}

#[test]
fn exam_plan_rejects_multi_question_prompts() {
    let (state, dag) = bootstrap_deep_study();
    let mut items = valid_items(&state);
    items[1].prompt = "What is a term? And why does Raft use quorums?".into();
    assert!(matches!(
        generate_exam(&state, &dag, items),
        Err(EngineError::InvalidFinalExam(_))
    ));
}

#[test]
fn exam_view_shows_the_next_item_prompt_verbatim_not_the_tutor_question() {
    let (state, dag) = bootstrap_deep_study();
    let exam = generate_exam(&state, &dag, valid_items(&state)).unwrap();
    let exam = submit(&exam, &dag);
    let expected = format!("Verify {}.", state.topic_subskills[1]);
    let out = reduce(
        Some(&exam),
        &dag,
        EngineInput::Runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(tutor_output(
                Some(VerdictKind::Correct),
                "Tutor-validated next exam question?",
            )),
        }),
        fixed_time(),
    )
    .unwrap();
    let shown = out
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::UpdateUiSurface { view } => match &view.surface {
                SemanticSurface::PromptAndReasonSurface {
                    prompt_markdown, ..
                } => Some(prompt_markdown.clone()),
                _ => None,
            },
            _ => None,
        })
        .expect("exam turn should update the surface");
    assert_eq!(shown, expected, "the engine owns the exam prompt");
    assert_ne!(shown, "Tutor-validated next exam question?");
    assert_eq!(
        out.state.active_question.as_deref(),
        Some(expected.as_str())
    );
}

// ---------- Bug 2: SubmitAnswer while a tutor turn is owed ----------

#[test]
fn submit_while_tutor_turn_owed_is_rejected() {
    let (state, dag) = bootstrap_deep_study();
    let pending = submit(&state, &dag);
    assert!(pending.awaiting_tutor_turn);
    let second = reduce(
        Some(&pending),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("second answer", 50),
        }),
        fixed_time(),
    );
    assert!(
        second.is_err(),
        "second submit must be rejected, got {second:?}"
    );
}

#[test]
fn submit_before_opening_tutor_question_is_rejected() {
    let (state, dag) = bootstrap_placement_confirmed();
    assert!(state.awaiting_tutor_turn);
    let res = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::SubmitAnswer {
            submission: submission("answer to an unseen question", 50),
        }),
        fixed_time(),
    );
    assert!(
        res.is_err(),
        "submit before the opening question must be rejected, got {res:?}"
    );
}

#[test]
fn override_focus_before_opening_tutor_question_is_rejected() {
    let (state, dag) = bootstrap_placement_confirmed();
    let res = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::OverrideFocus {
            subskill_id: sub("safety-commit-rule"),
        }),
        fixed_time(),
    );
    assert!(
        res.is_err(),
        "override before the opening question must be rejected, got {res:?}"
    );
}

// ---------- Bug 3: OverrideFocus must not escape ForcedRetest or a pending turn ----------

fn into_forced_retest(state: &SessionState, dag: &SkillDag) -> SessionState {
    let state = step(state, dag, EngineInput::Command(Command::JustTellMe));
    let mut out = tutor_output(
        None,
        "Suppose a leader sees a higher term; what must it do?",
    );
    out.explanation_markdown = Some("Terms are logical clocks.".into());
    let state = tutor(&state, dag, out);
    assert_eq!(state.turn_mode, TurnMode::ForcedRetest);
    state
}

#[test]
fn override_focus_rejected_during_forced_retest() {
    let (state, dag) = bootstrap_deep_study();
    let locked = into_forced_retest(&state, &dag);
    let active = locked.active_subskill.clone().unwrap();
    for target in [active, sub("safety-commit-rule")] {
        let res = reduce(
            Some(&locked),
            &dag,
            EngineInput::Command(Command::OverrideFocus {
                subskill_id: target,
            }),
            fixed_time(),
        );
        assert!(
            res.is_err(),
            "override must be rejected under ForcedRetest, got {res:?}"
        );
    }
}

#[test]
fn override_focus_rejected_while_submission_pending() {
    let (state, dag) = bootstrap_deep_study();
    let pending = submit(&state, &dag);
    let res = reduce(
        Some(&pending),
        &dag,
        EngineInput::Command(Command::OverrideFocus {
            subskill_id: sub("safety-commit-rule"),
        }),
        fixed_time(),
    );
    assert!(
        res.is_err(),
        "override with pending submission must be rejected, got {res:?}"
    );
}

#[test]
fn override_focus_still_allowed_when_idle() {
    let (state, dag) = bootstrap_deep_study();
    let out = reduce(
        Some(&state),
        &dag,
        EngineInput::Command(Command::OverrideFocus {
            subskill_id: sub("safety-commit-rule"),
        }),
        fixed_time(),
    )
    .unwrap();
    assert_eq!(out.state.active_subskill, Some(sub("safety-commit-rule")));
}
