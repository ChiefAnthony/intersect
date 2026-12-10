use std::collections::VecDeque;

use intersect_agents::{
    GroundingPolicy, TutorPromptParams, assemble_architect_prompt,
    assemble_architect_prompt_with_sources, assemble_excerpt_author_prompt_with_feedback,
    assemble_tutor_prompt,
};
use intersect_domain::{
    CodeSpan, ConfidencePct, DifficultyBias, ExcerptInterrogationArtifact, FlawSpotterArtifact,
    MasteryLevel, SessionStage, SkillDag, SourceChunk, SourceId, SubskillId, TopicId, TrackPhase,
    TurnMode, UserSubmission,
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

fn excerpt_artifact() -> ExcerptInterrogationArtifact {
    ExcerptInterrogationArtifact {
        source_id: SourceId::new("raft-notes").unwrap(),
        chunk_index: 0,
        citation: "notes.md:1-3 (# Elections)".into(),
        excerpt_markdown: "Raft leader election uses randomized timeouts.".into(),
        highlighted_anchor: "randomized timeouts".into(),
        question: "Why does randomization prevent split votes?".into(),
        grounding_rubric: "Mentions split votes and bounded election liveness.".into(),
    }
}

fn excerpt_submission() -> UserSubmission {
    UserSubmission::ExcerptInterrogation {
        reasoning_scratchpad: "Randomization breaks symmetry.".into(),
        final_answer: "It avoids dueling candidates.".into(),
        confidence_pct: ConfidencePct::new(80).unwrap(),
    }
}

struct Spec<'a> {
    stage: SessionStage,
    mode: TurnMode,
    targets: &'a [SubskillId],
    submission: Option<&'a UserSubmission>,
    key: Option<&'a FlawSpotterArtifact>,
    excerpt: Option<&'a ExcerptInterrogationArtifact>,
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
            excerpt_context: spec.excerpt,
            grounding: GroundingPolicy::Unsourced,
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
        excerpt: None,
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
            excerpt_context: None,
            grounding: GroundingPolicy::Unsourced,
        },
    );
    assert_eq!(st, base);
    assert!(!st.contains("SANDBOX_RESULT"));
    assert!(dy.contains("SANDBOX_RESULT=passed=true;"));
    assert!(dy.contains("PASS: 1 row(s) matched expected output."));
}

#[test]
fn excerpt_context_is_rendered_only_in_the_dynamic_tail_while_grading() {
    let artifact = excerpt_artifact();
    let sub_excerpt = excerpt_submission();
    let (base, _) = prompt(plain(SessionStage::FrontierClimb, TurnMode::Normal));

    let (graded_static, graded_dynamic) = prompt(Spec {
        submission: Some(&sub_excerpt),
        excerpt: Some(&artifact),
        ..plain(SessionStage::FrontierClimb, TurnMode::Normal)
    });
    assert_eq!(
        graded_static, base,
        "static prefix must stay byte-identical"
    );
    assert!(!graded_static.contains("EXCERPT_CONTEXT"));
    assert!(graded_dynamic.contains(
        "EXCERPT_CONTEXT=source_id=raft-notes; citation=notes.md:1-3 (# Elections); \
         highlighted_anchor=randomized timeouts;"
    ));
    assert!(
        graded_dynamic.contains("excerpt_markdown=Raft leader election uses randomized timeouts.;")
    );
    assert!(graded_dynamic.contains("grounding_rubric=Mentions split votes"));

    // The context is never rendered for a different submission kind.
    let prose = UserSubmission::PromptAndReason {
        reasoning_scratchpad: "r".into(),
        final_answer: "a".into(),
        confidence_pct: ConfidencePct::new(50).unwrap(),
    };
    let (prose_static, prose_dynamic) = prompt(Spec {
        submission: Some(&prose),
        excerpt: Some(&artifact),
        ..plain(SessionStage::FrontierClimb, TurnMode::Normal)
    });
    assert_eq!(prose_static, base);
    assert!(!prose_dynamic.contains("EXCERPT_CONTEXT"));

    // Nor when no submission is being graded.
    let (idle_static, idle_dynamic) = prompt(Spec {
        excerpt: Some(&artifact),
        ..plain(SessionStage::FrontierClimb, TurnMode::Normal)
    });
    assert_eq!(idle_static, base);
    assert!(!idle_dynamic.contains("EXCERPT_CONTEXT"));
}

fn source_chunk(index: u32, citation: &str, path: &str, content: &str) -> SourceChunk {
    SourceChunk {
        source_id: SourceId::new("raft-notes").unwrap(),
        chunk_index: index,
        citation: citation.into(),
        file_path: Some(path.into()),
        start_line: Some(1),
        end_line: Some(3),
        page: None,
        heading: None,
        content: content.into(),
        content_hash: format!("hash-{index}"),
        section_index: None,
    }
}

#[test]
fn architect_prompt_appends_bounded_source_excerpts_without_touching_the_prefix() {
    let topic = TopicId::new("raft-consensus").unwrap();
    let (static_plain, dynamic_plain) =
        assemble_architect_prompt(&topic, "Raft Consensus", MasteryLevel::INDEPENDENT, None);
    let sources = vec![source_chunk(
        0,
        "notes.md:1-3 (# Elections)",
        "notes.md",
        "Raft leader election uses randomized timeouts.",
    )];
    let (static_grounded, dynamic_grounded) = assemble_architect_prompt_with_sources(
        &topic,
        "Raft Consensus",
        MasteryLevel::INDEPENDENT,
        &sources,
        None,
    );
    assert_eq!(static_plain, static_grounded);
    assert!(!dynamic_plain.contains("SOURCE_EXCERPTS"));
    assert!(dynamic_grounded.contains("SOURCE_EXCERPTS:"));
    assert!(
        dynamic_grounded
            .contains("[chunk_index=0] source_id=raft-notes citation=notes.md:1-3 (# Elections)")
    );
    assert!(dynamic_grounded.contains("Raft leader election uses randomized timeouts."));
    assert!(dynamic_grounded.contains("Reference real sections or files"));
    assert!(dynamic_grounded.contains("CLOSED_SOURCE_RULE:"));
    assert!(dynamic_grounded.contains("\"source_anchors\""));

    let many: Vec<SourceChunk> = (0..20)
        .map(|index| {
            source_chunk(
                index,
                &format!("notes.md:{index}-{index}"),
                "notes.md",
                &"long excerpt text ".repeat(80),
            )
        })
        .collect();
    let (_, bounded) = assemble_architect_prompt_with_sources(
        &topic,
        "Raft Consensus",
        MasteryLevel::INDEPENDENT,
        &many,
        None,
    );
    assert!(bounded.matches("[chunk_index=").count() <= 16);
    assert!(
        bounded.len() < 13_500,
        "excerpt block was not bounded: {}",
        bounded.len()
    );
}

#[test]
fn excerpt_author_prompt_lists_candidates_with_the_json_schema() {
    let topic = TopicId::new("raft-consensus").unwrap();
    let subskill = sub("raft-elections");
    let candidates = vec![
        source_chunk(
            0,
            "src/lib.rs:10-12",
            "src/lib.rs",
            "pub fn elect(timeout: u64) -> bool { timeout > 0 }",
        ),
        source_chunk(
            4,
            "notes.md:1-3 (# Elections)",
            "notes.md",
            "Randomized timeouts avoid split votes.",
        ),
    ];
    let (static_prefix, dynamic) = assemble_excerpt_author_prompt_with_feedback(
        &topic,
        &subskill,
        DifficultyBias::Standard,
        &candidates,
        Some("anchor was not verbatim"),
    );
    assert!(dynamic.starts_with("ROLE=excerpt_author\n"));
    assert!(dynamic.contains("CANDIDATE_CHUNKS:"));
    assert!(dynamic.contains("[chunk_index=0] source_id=raft-notes citation=src/lib.rs:10-12"));
    assert!(dynamic.contains("```rust\npub fn elect(timeout: u64) -> bool { timeout > 0 }\n```"));
    assert!(
        dynamic
            .contains("[chunk_index=4] source_id=raft-notes citation=notes.md:1-3 (# Elections)")
    );
    assert!(dynamic.contains("END_CANDIDATE_CHUNKS"));
    assert!(dynamic.contains("VALIDATION_FEEDBACK=anchor was not verbatim"));
    assert!(static_prefix.contains("\"source_id\": \"source-id-from-the-candidate-header\""));
    assert!(static_prefix.contains("\"chunk_index\": 0"));
    assert!(static_prefix.contains("\"highlighted_anchor\""));
    assert!(static_prefix.contains("\"grounding_rubric\""));
}
