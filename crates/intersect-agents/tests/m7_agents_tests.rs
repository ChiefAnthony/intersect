use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use intersect_agents::{
    AgentError, CompletionRequest, CurriculumArchitect, ExerciseAuthor, GroundingPolicy,
    LiveSocraticTutor, MockLlmProvider, TutorPromptParams, assemble_author_prompt,
    assemble_author_prompt_with_grounding, assemble_final_exam_prompt,
    assemble_final_exam_prompt_with_grounding, assemble_sandbox_author_prompt_with_feedback,
    assemble_sandbox_author_prompt_with_grounding, assemble_tutor_prompt,
    assemble_tutor_prompt_with_language,
};
use intersect_domain::{
    DifficultyBias, MasteryLevel, SkillDag, SourceChunk, SourceChunkRef, SourceId, StudyLanguage,
    SubskillId, TopicId, TrackPhase, TurnMode,
};
use serde_json::{Value, json};

fn chunk(source: &str, index: u32, citation: &str, content: &str) -> SourceChunk {
    SourceChunk {
        source_id: SourceId::new(source).unwrap(),
        chunk_index: index,
        citation: citation.into(),
        file_path: None,
        start_line: None,
        end_line: None,
        page: None,
        heading: None,
        content: content.into(),
        content_hash: format!("hash-{source}-{index}"),
        section_index: Some(0),
    }
}

fn candidates() -> Vec<SourceChunk> {
    vec![
        chunk(
            "raft-notes",
            2,
            "notes.md:1-3 (# Elections)",
            "Raft leader election uses randomized timeouts to avoid split votes.",
        ),
        chunk(
            "raft-notes",
            7,
            "notes.md:4-6 (# Log Replication)",
            "A leader appends entries locally before replicating them to followers.",
        ),
    ]
}

fn topic() -> TopicId {
    TopicId::new("raft-consensus").unwrap()
}

fn focus() -> SubskillId {
    SubskillId::new("raft-elections").unwrap()
}

fn params<'a>(
    topic_id: &'a TopicId,
    subskill_id: &'a SubskillId,
    grounding: GroundingPolicy<'a>,
) -> TutorPromptParams<'a> {
    TutorPromptParams {
        topic_id,
        subskill_id: Some(subskill_id),
        phase: TrackPhase::DeepStudySession,
        turn_mode: TurnMode::Normal,
        difficulty: DifficultyBias::Standard,
        failed_attempts: 0,
        reveal_threshold: 3,
        scaffolds_used: 0,
        latest_submission: None,
        validation_feedback: None,
        stage: intersect_domain::SessionStage::FrontierClimb,
        synthesis_targets: &[],
        flaw_key: None,
        sandbox_result: None,
        excerpt_context: None,
        current_question: None,
        next_subskill: None,
        grounding,
    }
}

fn recorder() -> (MockLlmProvider, Arc<Mutex<Vec<CompletionRequest>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    (
        MockLlmProvider::with_recorder(Arc::clone(&recorded)),
        recorded,
    )
}

#[test]
fn unsourced_tutor_prompt_matches_the_m6_shape() {
    let topic_id = topic();
    let subskill_id = focus();
    let (_, dynamic) = assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &params(&topic_id, &subskill_id, GroundingPolicy::Unsourced),
    );
    let expected = "\
ROLE=tutor
LANGUAGE=English
PHASE=deep_study_session
MODE=normal
DIFFICULTY=standard
DIFFICULTY_RULE: standard means mechanism and invariant: ask why it holds and what it guarantees.
FAILED_ATTEMPTS=0
REVEAL_THRESHOLD=3
SCAFFOLDS_USED=0
SUBSKILL=raft-elections
STAGE=frontier_climb

HAS_SUBMISSION=false
";
    assert_eq!(dynamic, expected);
    assert!(!dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(!dynamic.contains("CLOSED_SOURCE_RULE:"));
}

#[test]
fn tutor_static_prefix_is_byte_identical_across_languages() {
    let topic_id = topic();
    let subskill_id = focus();
    let (english_static, english_dynamic) = assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &params(&topic_id, &subskill_id, GroundingPolicy::Unsourced),
    );
    let (swedish_static, swedish_dynamic) = assemble_tutor_prompt_with_language(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &params(&topic_id, &subskill_id, GroundingPolicy::Unsourced),
        StudyLanguage::Swedish,
    );

    assert_eq!(english_static, swedish_static);
    assert!(english_dynamic.contains("LANGUAGE=English"));
    assert!(swedish_dynamic.contains("LANGUAGE=Swedish"));
}

#[test]
fn tutor_static_prefix_is_byte_identical_for_unsourced_and_closed_source() {
    let topic_id = topic();
    let subskill_id = focus();
    let passages = candidates();
    let (plain_static, plain_dynamic) = assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &params(&topic_id, &subskill_id, GroundingPolicy::Unsourced),
    );
    let (grounded_static, grounded_dynamic) = assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &params(
            &topic_id,
            &subskill_id,
            GroundingPolicy::ClosedSource {
                passages: &passages,
            },
        ),
    );

    assert_eq!(plain_static, grounded_static);
    assert!(!plain_static.contains("GROUNDING_PASSAGES:"));
    assert!(!plain_static.contains("CLOSED_SOURCE_RULE:"));
    assert!(!plain_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains("CLOSED_SOURCE_RULE:"));
    assert!(grounded_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(
        grounded_dynamic
            .contains("[chunk_index=2] source_id=raft-notes citation=notes.md:1-3 (# Elections)")
    );
    assert!(grounded_dynamic.contains("Raft leader election uses randomized timeouts"));
}

#[test]
fn tutor_grounding_passes_are_capped_at_six_thousand_chars() {
    let topic_id = topic();
    let subskill_id = focus();
    let passages = vec![
        chunk("raft-notes", 0, "big.md:1", &"alpha ".repeat(1_200)),
        chunk("raft-notes", 1, "big.md:2", &"beta ".repeat(1_200)),
        chunk("raft-notes", 2, "big.md:3", &"gamma ".repeat(1_200)),
    ];
    let (_, dynamic) = assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &params(
            &topic_id,
            &subskill_id,
            GroundingPolicy::ClosedSource {
                passages: &passages,
            },
        ),
    );
    let (_, block) = dynamic.split_once("GROUNDING_PASSAGES:\n").unwrap();
    assert!(
        block.chars().count() <= 6_000,
        "grounding block was {} chars",
        block.chars().count()
    );
}

#[test]
fn flaw_spotter_static_prefix_is_byte_identical_with_closed_source_grounding() {
    let dag = SkillDag::new();
    let subskill_id = focus();
    let passages = candidates();
    let (plain_static, plain_dynamic) =
        assemble_author_prompt(&dag, &subskill_id, DifficultyBias::Standard);
    let (grounded_static, grounded_dynamic) = assemble_author_prompt_with_grounding(
        &dag,
        &subskill_id,
        DifficultyBias::Standard,
        GroundingPolicy::ClosedSource {
            passages: &passages,
        },
    );

    assert_eq!(plain_static, grounded_static);
    assert!(!plain_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains("CLOSED_SOURCE_RULE:"));
    assert!(grounded_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains(
        "[chunk_index=7] source_id=raft-notes citation=notes.md:4-6 (# Log Replication)"
    ));
}

#[test]
fn sandbox_exercise_static_prefix_is_byte_identical_with_closed_source_grounding() {
    let dag = SkillDag::new();
    let subskill_id = focus();
    let passages = candidates();
    let (plain_static, plain_dynamic) = assemble_sandbox_author_prompt_with_feedback(
        &dag,
        &subskill_id,
        DifficultyBias::Standard,
        None,
    );
    let (grounded_static, grounded_dynamic) = assemble_sandbox_author_prompt_with_grounding(
        &dag,
        &subskill_id,
        DifficultyBias::Standard,
        GroundingPolicy::ClosedSource {
            passages: &passages,
        },
    );

    assert_eq!(plain_static, grounded_static);
    assert!(!plain_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains("CLOSED_SOURCE_RULE:"));
    assert!(grounded_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains("source_id=raft-notes"));
}

#[test]
fn final_exam_static_prefix_is_byte_identical_with_closed_source_grounding() {
    let topic_id = topic();
    let subskills = [focus()];
    let passages = candidates();
    let (plain_static, plain_dynamic) = assemble_final_exam_prompt(&topic_id, &subskills);
    let (grounded_static, grounded_dynamic) = assemble_final_exam_prompt_with_grounding(
        &topic_id,
        &subskills,
        GroundingPolicy::ClosedSource {
            passages: &passages,
        },
    );

    assert_eq!(plain_static, grounded_static);
    assert!(!plain_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains("CLOSED_SOURCE_RULE:"));
    assert!(grounded_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(
        grounded_dynamic
            .contains("[chunk_index=2] source_id=raft-notes citation=notes.md:1-3 (# Elections)")
    );
}

#[tokio::test]
async fn empty_closed_source_tutor_fails_before_the_provider() {
    let (mock, recorded) = recorder();
    let tutor = LiveSocraticTutor::new(&mock, "mock-tutor");
    let topic_id = topic();
    let subskill_id = focus();
    let err = tutor
        .next_turn(
            &SkillDag::new(),
            &[],
            &VecDeque::new(),
            &params(
                &topic_id,
                &subskill_id,
                GroundingPolicy::ClosedSource { passages: &[] },
            ),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(recorded.lock().unwrap().is_empty(), "provider was called");
}

#[tokio::test]
async fn empty_closed_source_flaw_spotter_fails_before_the_provider() {
    let (mock, recorded) = recorder();
    let author = ExerciseAuthor::new(&mock, "mock-author");
    let err = author
        .author_flaw_spotter_with_grounding(
            &SkillDag::new(),
            &focus(),
            DifficultyBias::Standard,
            GroundingPolicy::ClosedSource { passages: &[] },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(recorded.lock().unwrap().is_empty(), "provider was called");
}

#[tokio::test]
async fn empty_closed_source_sandbox_fails_before_the_provider() {
    let (mock, recorded) = recorder();
    let author = ExerciseAuthor::new(&mock, "mock-author");
    let err = author
        .author_sandbox_exercise_with_grounding(
            &SkillDag::new(),
            &focus(),
            DifficultyBias::Standard,
            GroundingPolicy::ClosedSource { passages: &[] },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(recorded.lock().unwrap().is_empty(), "provider was called");
}

#[tokio::test]
async fn empty_closed_source_final_exam_fails_before_the_provider() {
    let (mock, recorded) = recorder();
    let architect = CurriculumArchitect::new(&mock, "mock-architect");
    let err = architect
        .generate_final_exam_with_grounding(
            &topic(),
            &[focus()],
            GroundingPolicy::ClosedSource { passages: &[] },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(recorded.lock().unwrap().is_empty(), "provider was called");
}

#[tokio::test]
async fn empty_closed_source_curriculum_fails_before_the_provider() {
    let (mock, recorded) = recorder();
    let architect = CurriculumArchitect::new(&mock, "mock-architect");
    let err = architect
        .map_curriculum_with_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &[],
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Config(_)), "{err}");
    assert!(recorded.lock().unwrap().is_empty(), "provider was called");
}

#[tokio::test]
async fn grounded_curriculum_rejects_anchors_for_chunks_the_prompt_never_rendered() {
    let chunks: Vec<SourceChunk> = (0..18)
        .map(|index| {
            chunk(
                "raft-notes",
                index,
                &format!("big.md:{index}"),
                &"alpha ".repeat(240),
            )
        })
        .collect();
    let (_, prompt, rendered) =
        intersect_agents::prompt::assemble_architect_prompt_with_rendered_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &chunks,
            None,
        );
    let rendered_indexes: Vec<u32> = rendered.iter().map(|chunk| chunk.chunk_index).collect();
    assert!(rendered_indexes.contains(&0));
    assert!(
        !rendered_indexes.contains(&17),
        "chunk 17 exceeds MAX_SOURCE_EXCERPTS and must not render"
    );
    assert!(!prompt.contains("citation=big.md:17"));

    let (mock, _) = recorder();
    let architect = CurriculumArchitect::new(&mock, "mock-architect");
    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        Some(anchor("raft-notes", 17))
    )])));
    let err = architect
        .map_curriculum_with_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &chunks,
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Parse(_)), "{err}");
    assert!(
        err.to_string().contains("anchors missing chunk 17"),
        "{err}"
    );

    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        Some(anchor("raft-notes", 0))
    )])));
    let mapped = architect
        .map_curriculum_with_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &chunks,
            None,
        )
        .await
        .unwrap();
    assert_eq!(mapped.subskills[0].resolved_anchors[0].chunk_index, 0);
    assert_eq!(mapped.subskills[0].resolved_anchors[0].citation, "big.md:0");
}

fn subskill_json(id: &str, anchors: Option<Value>) -> Value {
    let mut value = json!({
        "id": id,
        "title": id,
        "prerequisites": [],
        "prerequisite_weights": {},
        "initial_notes": "",
    });
    if let Some(anchors) = anchors {
        value["source_anchors"] = anchors;
    }
    value
}

fn curriculum_json(subskills: Value) -> String {
    json!({
        "topic_id": "raft-consensus",
        "title": "Raft Consensus",
        "overview_markdown": "",
        "subskills": subskills,
    })
    .to_string()
}

fn anchor(source: &str, index: u32) -> Value {
    json!([{ "source_id": source, "chunk_index": index }])
}

#[tokio::test]
async fn grounded_curriculum_stamps_authoritative_anchors_from_valid_llm_json() {
    let (mock, _) = recorder();
    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        Some(anchor("raft-notes", 2))
    ),])));
    let architect = CurriculumArchitect::new(&mock, "mock-architect");
    let chunks = candidates();

    let mapped = architect
        .map_curriculum_with_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &chunks,
            None,
        )
        .await
        .unwrap();

    assert_eq!(
        mapped.subskills[0].resolved_anchors,
        vec![SourceChunkRef {
            source_id: SourceId::new("raft-notes").unwrap(),
            chunk_index: 2,
            citation: "notes.md:1-3 (# Elections)".into(),
            content_hash: "hash-raft-notes-2".into(),
        }]
    );
}

#[tokio::test]
async fn grounded_curriculum_rejects_subskills_missing_source_anchors() {
    let (mock, _) = recorder();
    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        None
    ),])));
    let architect = CurriculumArchitect::new(&mock, "mock-architect");

    let err = architect
        .map_curriculum_with_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &candidates(),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Parse(_)), "{err}");
    assert!(err.to_string().contains("no source anchors"), "{err}");
}

#[tokio::test]
async fn grounded_curriculum_rejects_anchors_outside_the_candidate_chunks() {
    let (mock, _) = recorder();
    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        Some(anchor("raft-notes", 99))
    ),])));
    let architect = CurriculumArchitect::new(&mock, "mock-architect");

    let err = architect
        .map_curriculum_with_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &candidates(),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Parse(_)), "{err}");
    assert!(
        err.to_string().contains("anchors missing chunk 99"),
        "{err}"
    );
}

#[tokio::test]
async fn mock_llm_grounded_curriculum_stamps_valid_anchors_end_to_end() {
    let mock = MockLlmProvider::new();
    let architect = CurriculumArchitect::new(&mock, "mock-architect");
    let chunks = candidates();

    let mapped = architect
        .map_curriculum_with_sources(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            &chunks,
            None,
        )
        .await
        .unwrap();

    assert_eq!(mapped.subskills.len(), 4);
    for (position, subskill) in mapped.subskills.iter().enumerate() {
        assert_eq!(subskill.source_anchors.len(), 1);
        let expected = &chunks[position % chunks.len()];
        assert_eq!(subskill.resolved_anchors.len(), 1);
        let resolved = &subskill.resolved_anchors[0];
        assert_eq!(resolved.source_id, expected.source_id);
        assert_eq!(resolved.chunk_index, expected.chunk_index);
        assert_eq!(resolved.citation, expected.citation);
        assert_eq!(resolved.content_hash, expected.content_hash);
    }
}
