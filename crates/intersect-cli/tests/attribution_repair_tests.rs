//! End-to-end run of upward failure attribution and repair through the CLI runtime:
//! a failed frontier turn routes to a `PrereqCheck`, the prerequisite is demoted, a repair
//! frame is pushed, and regaining the old level pops it and returns focus to the origin.

use std::sync::Arc;

use intersect_agents::MockLlmProvider;
use intersect_cli::SessionRuntime;
use intersect_domain::{
    AssessmentVerdict, CheckKind, Command, ConfidencePct, DomainEvent, MasteryLevel,
    SemanticSurface, SubskillId, TopicId, TrackPhase, TutorTurnOutput, UserSubmission, VerdictKind,
};
use intersect_memory::VaultStore;
use tempfile::TempDir;

fn wrong_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "not sure".into(),
            final_answer: "idk".into(),
            confidence_pct: ConfidencePct::new(20).unwrap(),
        },
    }
}

fn right_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum invariant".into(),
            final_answer: "a confident answer".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    }
}

/// A tutor verdict that blames a weak prerequisite, so the engine routes to `PrereqCheck`.
fn blames(prereq: &SubskillId) -> String {
    serde_json::to_string(&TutorTurnOutput {
        verdict: Some(AssessmentVerdict {
            verdict: VerdictKind::Incorrect,
            check_kind: CheckKind::CausalExplanation,
            explanation_of_gap: Some("a prerequisite is shaky".into()),
            suspected_weak_prereq: Some(prereq.clone()),
            detected_misconceptions: vec![],
        }),
        scaffold_markdown: None,
        explanation_markdown: None,
        question: "How does the underlying rule hold?".into(),
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: "How does the underlying rule hold?".into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: false,
        },
    })
    .unwrap()
}

#[tokio::test]
async fn failure_attribution_prereq_check_demotion_and_repair_return_through_the_cli_runtime() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let provider = Arc::new(MockLlmProvider::new());
    let mut rt = SessionRuntime::start_track(
        vault,
        provider.clone(),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();

    // All-incorrect diagnostic answers leave the placement with everything unmastered.
    while rt.state().phase == TrackPhase::Diagnostic {
        rt.dispatch(wrong_answer()).await.unwrap();
    }
    assert_eq!(rt.state().phase, TrackPhase::PlacementReview);

    let topic = TopicId::from_title("Raft Consensus").unwrap();
    let foundations = SubskillId::new(format!("{topic}-foundations")).unwrap();
    let mechanics = SubskillId::new(format!("{topic}-mechanics")).unwrap();
    assert!(
        rt.vault()
            .load_dag()
            .unwrap()
            .subskills
            .contains_key(&mechanics)
    );

    rt.dispatch(Command::ConfirmPlacement {
        override_focus: None,
    })
    .await
    .unwrap();
    rt.dispatch(Command::OverrideFocus {
        subskill_id: mechanics.clone(),
    })
    .await
    .unwrap();
    assert_eq!(
        rt.state().stage,
        intersect_domain::SessionStage::FrontierClimb
    );
    assert_eq!(rt.state().active_subskill, Some(mechanics.clone()));

    // A mastered prerequisite makes the eventual demotion observable.
    let mut prereq = rt.vault().load_subskill(&foundations).unwrap();
    prereq.mastery_level = MasteryLevel::INDEPENDENT;
    rt.vault().save_subskill(&prereq).unwrap();

    // The tutor blames the prerequisite on the next wrong mechanics answer.
    provider.push_response(blames(&foundations));
    rt.dispatch(wrong_answer()).await.unwrap();
    assert_eq!(
        rt.state().turn_mode,
        intersect_domain::TurnMode::PrereqCheck
    );
    assert_eq!(rt.state().active_subskill, Some(foundations.clone()));

    // Failing the prerequisite check demotes it and pushes a repair frame.
    rt.dispatch(wrong_answer()).await.unwrap();
    assert_eq!(rt.state().repair_stack.len(), 1);
    assert_eq!(rt.state().active_subskill, Some(foundations.clone()));

    // Two unprompted correct answers regain Independent and pop the repair.
    rt.dispatch(right_answer()).await.unwrap();
    rt.dispatch(right_answer()).await.unwrap();

    assert_eq!(rt.state().repair_stack.len(), 0);
    assert_eq!(
        rt.state().active_subskill,
        Some(mechanics.clone()),
        "focus returns to the origin after the repair"
    );

    let events: Vec<DomainEvent> = rt
        .vault()
        .load_session_events(rt.session_id())
        .unwrap()
        .into_iter()
        .map(|env| env.event)
        .collect();

    assert!(
        events.iter().any(|e| matches!(
            e,
            DomainEvent::TutorTurnCommitted { next_mode, subskill_id: Some(id), .. }
                if *next_mode == intersect_domain::TurnMode::PrereqCheck
                    && *id == foundations
        )),
        "the failing turn routed to a prerequisite check"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            DomainEvent::MasteryUpdated { subskill_id, before_level, after_level, .. }
                if *subskill_id == foundations
                    && *before_level == MasteryLevel::INDEPENDENT
                    && *after_level == MasteryLevel::DEVELOPING
        )),
        "the prerequisite was demoted"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            DomainEvent::RepairPushed { origin, repair, restore_level }
                if *origin == mechanics
                    && *repair == foundations
                    && *restore_level == MasteryLevel::INDEPENDENT
        )),
        "the repair frame was pushed"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            DomainEvent::RepairPopped { origin } if *origin == mechanics
        )),
        "regaining the level popped the repair and returned to the origin"
    );

    rt.shutdown().await;
}
