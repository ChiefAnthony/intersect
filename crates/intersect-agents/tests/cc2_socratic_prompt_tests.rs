use std::collections::VecDeque;

use intersect_agents::prompt::assemble_architect_prompt_with_rendered_sources;
use intersect_agents::{
    CLOSED_SOURCE_RULE, CompletionRequest, GroundingPolicy, LlmProvider, MockLlmProvider,
    TutorPromptParams, assemble_tutor_prompt,
};
use intersect_domain::{
    DifficultyBias, MasteryLevel, SessionStage, SkillDag, SourceChunk, SourceId, Subskill,
    SubskillId, Topic, TopicId, TrackPhase, TurnMode,
};

fn sub(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn topic_id() -> TopicId {
    TopicId::new("raft-consensus").unwrap()
}

fn subskill(id: &str, title: &str, notes: &str) -> Subskill {
    Subskill {
        id: sub(id),
        title: title.into(),
        topics: vec![topic_id()],
        mastery_level: MasteryLevel::NOVICE,
        target_level: MasteryLevel::DEVELOPING,
        prerequisites: vec![],
        prerequisite_weights: Default::default(),
        fsrs: Default::default(),
        evidence_at_current_level: vec![],
        last_applied_events: Default::default(),
        notes_markdown: notes.into(),
        source_anchors: vec![],
    }
}

fn dag() -> SkillDag {
    let mut dag = SkillDag::new();
    dag.topics.insert(
        topic_id(),
        Topic {
            id: topic_id(),
            title: "Raft Consensus".into(),
            target_level: MasteryLevel::DEVELOPING,
            subskills: vec![sub("raft-elections"), sub("log-replication")],
            parent_topic: None,
            overview_markdown: String::new(),
            sources: vec![],
            source_scopes: vec![],
            placement_completed: false,
            study_language: Default::default(),
        },
    );
    dag.subskills.insert(
        sub("raft-elections"),
        subskill(
            "raft-elections",
            "Leader Election",
            "Randomized timeouts break split votes.\nElection terms increase monotonically.",
        ),
    );
    dag.subskills.insert(
        sub("log-replication"),
        subskill(
            "log-replication",
            "Log Replication",
            "A leader appends entries locally before replicating them to followers.",
        ),
    );
    dag
}

fn params<'a>(
    topic: &'a TopicId,
    focus: &'a SubskillId,
    phase: TrackPhase,
    mode: TurnMode,
    difficulty: DifficultyBias,
    next: Option<&'a SubskillId>,
) -> TutorPromptParams<'a> {
    TutorPromptParams {
        topic_id: topic,
        subskill_id: Some(focus),
        phase,
        turn_mode: mode,
        difficulty,
        failed_attempts: 0,
        reveal_threshold: 3,
        scaffolds_used: 0,
        latest_submission: None,
        validation_feedback: None,
        stage: SessionStage::FrontierClimb,
        synthesis_targets: &[],
        flaw_key: None,
        sandbox_result: None,
        excerpt_context: None,
        current_question: None,
        next_subskill: next,
        grounding: GroundingPolicy::Unsourced,
    }
}

fn prompt_for(
    dag: &SkillDag,
    focus: &SubskillId,
    phase: TrackPhase,
    mode: TurnMode,
    difficulty: DifficultyBias,
    next: Option<&SubskillId>,
) -> (String, String) {
    let topic = topic_id();
    assemble_tutor_prompt(
        dag,
        &[],
        &VecDeque::new(),
        &params(&topic, focus, phase, mode, difficulty, next),
    )
}

fn chunk(index: u32, content: String) -> SourceChunk {
    SourceChunk {
        source_id: SourceId::new("ddia").unwrap(),
        chunk_index: index,
        citation: format!("ddia.pdf:p.{}", index + 1),
        file_path: None,
        start_line: None,
        end_line: None,
        page: None,
        heading: None,
        content,
        content_hash: format!("hash-{index}"),
        section_index: Some(0),
    }
}

#[test]
fn tutor_dynamic_tail_carries_topic_and_subskill_titles_and_notes() {
    let dag = dag();
    let focus = sub("raft-elections");
    let (static_prefix, dynamic) = prompt_for(
        &dag,
        &focus,
        TrackPhase::DeepStudySession,
        TurnMode::Normal,
        DifficultyBias::Standard,
        None,
    );

    assert!(dynamic.contains("TOPIC_TITLE=Raft Consensus\n"));
    assert!(dynamic.contains("SUBSKILL_TITLE=Leader Election\n"));
    assert!(dynamic.contains(
        "SUBSKILL_NOTES=Randomized timeouts break split votes. Election terms increase monotonically.\n"
    ));
    assert!(!dynamic.contains("NEXT_SUBSKILL_TITLE"));
    for value in ["Raft Consensus", "Leader Election", "Randomized timeouts"] {
        assert!(
            !static_prefix.contains(value),
            "static prefix must stay free of {value:?}"
        );
    }
}

#[test]
fn diagnostic_tail_targets_the_next_subskill_title_and_notes() {
    let dag = dag();
    let focus = sub("raft-elections");
    let next = sub("log-replication");
    let (_, dynamic) = prompt_for(
        &dag,
        &focus,
        TrackPhase::Diagnostic,
        TurnMode::Normal,
        DifficultyBias::Standard,
        Some(&next),
    );

    assert!(dynamic.contains("NEXT_SUBSKILL=log-replication\n"));
    assert!(dynamic.contains("NEXT_SUBSKILL_TITLE=Log Replication\n"));
    assert!(dynamic.contains(
        "NEXT_SUBSKILL_NOTES=A leader appends entries locally before replicating them to followers.\n"
    ));
}

#[test]
fn socratic_static_prefix_stays_under_3500_chars() {
    let mut dag = dag();
    for index in 0..10 {
        let id = format!("skill-{index}");
        dag.subskills
            .insert(sub(&id), subskill(&id, &format!("Skill {index}"), ""));
    }
    let focus = sub("raft-elections");
    let (static_prefix, _) = prompt_for(
        &dag,
        &focus,
        TrackPhase::DeepStudySession,
        TurnMode::Normal,
        DifficultyBias::Standard,
        None,
    );
    assert!(
        static_prefix.chars().count() < 3_500,
        "static prefix was {} chars",
        static_prefix.chars().count()
    );
    assert!(static_prefix.contains(
        "Ask exactly one sharp question per turn that demands one single thing to answer"
    ));
    assert!(static_prefix.contains("Never ask textbook definition trivia"));
    assert!(static_prefix.contains("challenge lucky low-confidence answers"));
}

#[test]
fn every_turn_mode_emits_its_own_stage_rule() {
    let dag = dag();
    let focus = sub("raft-elections");
    let cases = [
        (
            TurnMode::MicroScaffold,
            "write at most 3 short sentences (under 700 chars)",
        ),
        (
            TurnMode::DevilsAdvocate,
            "present one plausible counterargument or boundary case",
        ),
        (
            TurnMode::JustTellMe,
            "give a direct 2 to 4 sentence explanation in explanation_markdown",
        ),
        (
            TurnMode::ForcedRetest,
            "probe the concept from a fresh scenario with no hints and no scaffolds",
        ),
        (
            TurnMode::EdgeCaseProbe,
            "ask about one concrete boundary condition or failure mode",
        ),
        (
            TurnMode::TeachBack,
            "explain the concept clearly enough for a peer to apply without notes",
        ),
        (
            TurnMode::SurpriseReview,
            "Never say or imply that this is a review",
        ),
        (
            TurnMode::PrereqCheck,
            "Prerequisite check: ask one targeted question that checks only SUBSKILL",
        ),
    ];
    for (mode, expected) in cases {
        let (_, dynamic) = prompt_for(
            &dag,
            &focus,
            TrackPhase::DeepStudySession,
            mode,
            DifficultyBias::Standard,
            None,
        );
        assert!(
            dynamic.contains(expected),
            "mode {mode:?} missing rule {expected:?}: {dynamic}"
        );
        assert!(dynamic.contains("STAGE_RULE: "));
    }
}

#[test]
fn diagnostic_surfaces_zero_hint_stepping_rule() {
    let dag = dag();
    let focus = sub("raft-elections");
    let (_, dynamic) = prompt_for(
        &dag,
        &focus,
        TrackPhase::Diagnostic,
        TurnMode::Normal,
        DifficultyBias::Standard,
        None,
    );
    assert!(dynamic.contains("Diagnostic calibration: step difficulty from intuition"));
    assert!(dynamic.contains("Emit zero hints, zero scaffolds, and zero explanations"));
}

#[test]
fn difficulty_rule_matches_each_bias() {
    let dag = dag();
    let focus = sub("raft-elections");
    let cases = [
        (
            DifficultyBias::Easier,
            "DIFFICULTY_RULE: easier means a concrete worked case",
        ),
        (
            DifficultyBias::Standard,
            "DIFFICULTY_RULE: standard means mechanism and invariant",
        ),
        (
            DifficultyBias::Harder,
            "DIFFICULTY_RULE: harder means an adversarial edge case",
        ),
    ];
    for (difficulty, expected) in cases {
        let (_, dynamic) = prompt_for(
            &dag,
            &focus,
            TrackPhase::DeepStudySession,
            TurnMode::Normal,
            difficulty,
            None,
        );
        assert!(
            dynamic.contains(expected),
            "missing {expected:?}: {dynamic}"
        );
    }
}

#[test]
fn closed_source_rule_grounds_book_claims_but_allows_transfer_scenarios() {
    assert!(CLOSED_SOURCE_RULE.starts_with("CLOSED_SOURCE_RULE:"));
    assert!(CLOSED_SOURCE_RULE.contains("cite its page or file citation"));
    assert!(
        CLOSED_SOURCE_RULE
            .contains("fresh concrete scenarios, counterexamples, and failure traces")
    );
    assert!(CLOSED_SOURCE_RULE.contains("not covered in the attached passages"));
}

#[test]
fn architect_renders_all_sixteen_sampled_chunks_under_the_shared_budget() {
    let chunks: Vec<SourceChunk> = (0..16)
        .map(|index| chunk(index, "x".repeat(1_200)))
        .collect();
    let (_, prompt, rendered) = assemble_architect_prompt_with_rendered_sources(
        &topic_id(),
        "DDIA Chapter 5",
        MasteryLevel::DEVELOPING,
        &chunks,
        None,
    );
    assert_eq!(rendered.len(), 16, "expected all sampled chunks to render");
    for index in 0..16 {
        assert!(
            prompt.contains(&format!("citation=ddia.pdf:p.{}", index + 1)),
            "chunk {index} was dropped from SOURCE_EXCERPTS"
        );
    }
    assert!(
        prompt.chars().count() < 12_000 + 2_000,
        "architect prompt grew past its budget"
    );
}

#[test]
fn tutor_grounding_gives_all_five_passages_equal_room() {
    let dag = dag();
    let focus = sub("raft-elections");
    let passages: Vec<SourceChunk> = (0..5)
        .map(|index| chunk(index, "y".repeat(4_000)))
        .collect();
    let topic = topic_id();
    let (_, dynamic) = assemble_tutor_prompt(
        &dag,
        &[],
        &VecDeque::new(),
        &TutorPromptParams {
            grounding: GroundingPolicy::ClosedSource {
                passages: &passages,
            },
            ..params(
                &topic,
                &focus,
                TrackPhase::DeepStudySession,
                TurnMode::Normal,
                DifficultyBias::Standard,
                None,
            )
        },
    );
    let (_, block) = dynamic.split_once("GROUNDING_PASSAGES:\n").unwrap();
    for index in 0..5 {
        assert!(
            block.contains(&format!("[chunk_index={index}]")),
            "passage {index} was lopped off"
        );
    }
    assert!(
        block.chars().count() <= 6_000,
        "grounding block was {} chars",
        block.chars().count()
    );
}

#[tokio::test]
async fn mock_diagnostic_question_targets_next_subskill_when_present() {
    let mock = MockLlmProvider::new();
    let request = CompletionRequest {
        model: "mock".into(),
        static_system_prefix: String::new(),
        dynamic_prompt: "ROLE=tutor\nPHASE=diagnostic\nMODE=normal\nSUBSKILL=current-skill\nNEXT_SUBSKILL=next-skill\nHAS_SUBMISSION=true\n"
            .into(),
        max_tokens: 512,
        effort: None,
    };
    let response = mock.complete(&request).await.unwrap();
    assert!(
        response.content.contains("on `next-skill`"),
        "{}",
        response.content
    );
    assert!(!response.content.contains("on `current-skill`"));
}
