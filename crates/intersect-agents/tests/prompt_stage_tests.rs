use std::collections::VecDeque;

use intersect_agents::{TutorPromptParams, assemble_tutor_prompt};
use intersect_domain::{
    CodeSpan, ConfidencePct, DifficultyBias, FlawSpotterArtifact, SessionStage, SkillDag,
    SubskillId, TopicId, TrackPhase, TurnMode, UserSubmission,
};

fn sub(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn key() -> FlawSpotterArtifact {
    FlawSpotterArtifact {
        numbered_artifact: "1: a\n2: b\n3: c".into(),
        language_or_domain: "rust".into(),
        prompt_question: "What is wrong?".into(),
        flaw_spans: vec![
            CodeSpan {
                start_line: 3,
                end_line: 3,
            },
            CodeSpan {
                start_line: 5,
                end_line: 6,
            },
        ],
        answer_explanation: "Off by one in the loop bound.".into(),
    }
}

fn flaw_submission() -> UserSubmission {
    UserSubmission::FlawSpotter {
        selected_spans: vec![CodeSpan {
            start_line: 3,
            end_line: 3,
        }],
        explanation: "bound is inclusive".into(),
        confidence_pct: ConfidencePct::new(70).unwrap(),
    }
}

struct Spec<'a> {
    stage: SessionStage,
    mode: TurnMode,
    targets: &'a [SubskillId],
    submission: Option<&'a UserSubmission>,
    key: Option<&'a FlawSpotterArtifact>,
}

fn prompt(spec: Spec<'_>) -> (String, String) {
    let topic = TopicId::new("topic").unwrap();
    let focus = sub("alpha");
    assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &TutorPromptParams {
            topic_id: &topic,
            subskill_id: Some(&focus),
            phase: TrackPhase::DeepStudySession,
            turn_mode: spec.mode,
            difficulty: DifficultyBias::Standard,
            failed_attempts: 0,
            reveal_threshold: 3,
            scaffolds_used: 0,
            latest_submission: spec.submission,
            validation_feedback: None,
            stage: spec.stage,
            synthesis_targets: spec.targets,
            flaw_key: spec.key,
            sandbox_result: None,
        },
    )
}

fn plain(stage: SessionStage, mode: TurnMode) -> Spec<'static> {
    Spec {
        stage,
        mode,
        targets: &[],
        submission: None,
        key: None,
    }
}

#[test]
fn cold_recall_demands_one_unassisted_question_without_hints() {
    let (_, dy) = prompt(plain(SessionStage::ColdRecall, TurnMode::Normal));
    assert!(dy.contains("STAGE=cold_recall\n"));
    assert!(dy.contains("STAGE_RULE: Cold recall"));
    assert!(dy.contains("no hints"));
    assert!(!dy.contains("SYNTHESIS_TARGETS="));
}

#[test]
fn compressed_synthesis_lists_every_target() {
    let targets = [sub("alpha"), sub("beta")];
    let (_, dy) = prompt(Spec {
        targets: &targets,
        ..plain(SessionStage::CompressedSynthesis, TurnMode::Normal)
    });
    assert!(dy.contains("STAGE=compressed_synthesis\n"));
    assert!(dy.contains("SYNTHESIS_TARGETS=alpha,beta\n"));
    assert!(dy.contains("integrative problem"));
}

#[test]
fn surprise_review_rule_forbids_naming_the_review() {
    let (_, dy) = prompt(plain(SessionStage::FrontierClimb, TurnMode::SurpriseReview));
    assert!(dy.contains("MODE=surprise_review\n"));
    assert!(dy.contains("Never say or imply"));
    assert!(dy.contains("Ask naturally about SUBSKILL"));
}

#[test]
fn prereq_check_rule_targets_the_prerequisite() {
    let (_, dy) = prompt(plain(SessionStage::FrontierClimb, TurnMode::PrereqCheck));
    assert!(dy.contains("Prerequisite check"));
}

#[test]
fn frontier_normal_turn_has_stage_but_no_extra_rules() {
    let (_, dy) = prompt(plain(SessionStage::FrontierClimb, TurnMode::Normal));
    assert!(dy.contains("STAGE=frontier_climb\n"));
    assert!(!dy.contains("STAGE_RULE"));
}

#[test]
fn flaw_key_appears_only_when_grading_a_flaw_spotter_submission() {
    let k = key();
    let sub_fs = flaw_submission();
    let (_, graded) = prompt(Spec {
        submission: Some(&sub_fs),
        key: Some(&k),
        ..plain(SessionStage::FrontierClimb, TurnMode::Normal)
    });
    assert!(graded.contains("FLAW_KEY=spans 3,5-6; explanation: Off by one in the loop bound.\n"));

    // A key with no FlawSpotter submission never reaches the prompt.
    let (_, no_sub) = prompt(Spec {
        key: Some(&k),
        ..plain(SessionStage::FrontierClimb, TurnMode::Normal)
    });
    assert!(!no_sub.contains("FLAW_KEY"));
    let prose = UserSubmission::PromptAndReason {
        reasoning_scratchpad: "r".into(),
        final_answer: "a".into(),
        confidence_pct: ConfidencePct::new(50).unwrap(),
    };
    let (_, prose_sub) = prompt(Spec {
        submission: Some(&prose),
        key: Some(&k),
        ..plain(SessionStage::FrontierClimb, TurnMode::Normal)
    });
    assert!(!prose_sub.contains("FLAW_KEY"));
}

#[test]
fn static_prefix_is_identical_across_stages_and_free_of_per_turn_data() {
    let k = key();
    let sub_fs = flaw_submission();
    let targets = [sub("alpha"), sub("beta")];
    let (base, _) = prompt(plain(SessionStage::FrontierClimb, TurnMode::Normal));
    for spec in [
        plain(SessionStage::ColdRecall, TurnMode::Normal),
        Spec {
            targets: &targets,
            ..plain(SessionStage::CompressedSynthesis, TurnMode::Normal)
        },
        plain(SessionStage::FrontierClimb, TurnMode::SurpriseReview),
        Spec {
            submission: Some(&sub_fs),
            key: Some(&k),
            ..plain(SessionStage::FrontierClimb, TurnMode::Normal)
        },
    ] {
        let (st, _) = prompt(spec);
        assert_eq!(st, base, "static prefix must not vary per turn");
    }
    assert!(!base.contains("Off by one"));
    assert!(!base.contains("SYNTHESIS_TARGETS="));
}

#[test]
fn compressed_synthesis_detour_omits_synthesis_rule_when_targets_empty() {
    let (_, dy) = prompt(plain(
        SessionStage::CompressedSynthesis,
        TurnMode::PrereqCheck,
    ));
    assert!(dy.contains("Prerequisite check"));
    assert!(!dy.contains("Compressed synthesis:"));

    let (_, repair_dy) = prompt(plain(SessionStage::CompressedSynthesis, TurnMode::Normal));
    assert!(!repair_dy.contains("Compressed synthesis:"));
}

#[test]
fn sandbox_result_stays_in_dynamic_tail_and_preserves_static_prefix() {
    let (base, _) = prompt(plain(SessionStage::FrontierClimb, TurnMode::Normal));
    let topic = TopicId::new("topic").unwrap();
    let focus = sub("alpha");
    let sandbox_sub = UserSubmission::SandboxExercise {
        submitted_artifact: "SELECT COUNT(*) FROM votes;".into(),
        submit_final: true,
        confidence_pct: ConfidencePct::new(85).unwrap(),
    };
    let sandbox_res = intersect_domain::SandboxRunResult {
        passed: true,
        exit_code: Some(0),
        timed_out: false,
        stdout: "rows: [[2]]".into(),
        stderr: String::new(),
        summary: "PASS: 1 row(s) matched expected output.".into(),
    };
    let (st, dy) = assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &TutorPromptParams {
            topic_id: &topic,
            subskill_id: Some(&focus),
            phase: TrackPhase::DeepStudySession,
            turn_mode: TurnMode::Normal,
            difficulty: DifficultyBias::Standard,
            failed_attempts: 0,
            reveal_threshold: 3,
            scaffolds_used: 0,
            latest_submission: Some(&sandbox_sub),
            validation_feedback: None,
            stage: SessionStage::FrontierClimb,
            synthesis_targets: &[],
            flaw_key: None,
            sandbox_result: Some(&sandbox_res),
        },
    );
    assert_eq!(st, base);
    assert!(!st.contains("SANDBOX_RESULT"));
    assert!(dy.contains("SANDBOX_RESULT=passed=true;"));
    assert!(dy.contains("PASS: 1 row(s) matched expected output."));
}
