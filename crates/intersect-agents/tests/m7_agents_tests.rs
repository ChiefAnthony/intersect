mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use common::{assemble_en, chunk, src, sub, tid, tutor_params};
use intersect_agents::{
    AgentError, CompletionRequest, CurriculumArchitect, ExerciseAuthor, GroundingPolicy,
    LiveSocraticTutor, MockLlmProvider, TutorPromptParams, assemble_architect_prompt,
    assemble_author_prompt, assemble_final_exam_prompt, assemble_sandbox_author_prompt,
    assemble_tutor_prompt,
};
use intersect_domain::{
    DifficultyBias, MappedCurriculum, MasteryLevel, SkillDag, SourceChunk, SourceChunkRef,
    StudyLanguage, SubskillId, TopicId,
};
use serde_json::{Value, json};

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
    tid("raft-consensus")
}

fn focus() -> SubskillId {
    sub("raft-elections")
}

fn params<'a>(
    topic_id: &'a TopicId,
    subskill_id: &'a SubskillId,
    grounding: GroundingPolicy<'a>,
) -> TutorPromptParams<'a> {
    TutorPromptParams {
        grounding,
        ..tutor_params(topic_id, Some(subskill_id))
    }
}

fn recorder() -> (MockLlmProvider, Arc<Mutex<Vec<CompletionRequest>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    (
        MockLlmProvider::with_recorder(Arc::clone(&recorded)),
        recorded,
    )
}

async fn map_grounded(
    mock: &MockLlmProvider,
    passages: &[SourceChunk],
) -> Result<MappedCurriculum, AgentError> {
    CurriculumArchitect::new(mock, "mock-architect")
        .map_curriculum_with_grounding(
            &topic(),
            "Raft Consensus",
            MasteryLevel::INDEPENDENT,
            GroundingPolicy::ClosedSource { passages },
            None,
        )
        .await
}

fn assert_grounded_pair(
    (plain_static, plain_dynamic): (String, String),
    (grounded_static, grounded_dynamic): (String, String),
    expected_passage: &str,
) {
    assert_eq!(plain_static, grounded_static);
    assert!(!plain_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains("CLOSED_SOURCE_RULE:"));
    assert!(grounded_dynamic.contains("GROUNDING_PASSAGES:"));
    assert!(grounded_dynamic.contains(expected_passage));
}

#[test]
fn unsourced_tutor_prompt_matches_the_m6_shape() {
    let (topic_id, subskill_id) = (topic(), focus());
    let (_, dynamic) = assemble_en(
        &SkillDag::new(),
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
    let (topic_id, subskill_id) = (topic(), focus());
    let p = params(&topic_id, &subskill_id, GroundingPolicy::Unsourced);
    let (english_static, english_dynamic) = assemble_en(&SkillDag::new(), &p);
    let (swedish_static, swedish_dynamic) = assemble_tutor_prompt(
        &SkillDag::new(),
        &[],
        &VecDeque::new(),
        &p,
        StudyLanguage::Swedish,
    );

    assert_eq!(english_static, swedish_static);
    assert!(english_dynamic.contains("LANGUAGE=English"));
    assert!(swedish_dynamic.contains("LANGUAGE=Swedish"));
}

#[test]
fn tutor_static_prefix_is_byte_identical_for_unsourced_and_closed_source() {
    let (topic_id, subskill_id, passages) = (topic(), focus(), candidates());
    let plain = assemble_en(
        &SkillDag::new(),
        &params(&topic_id, &subskill_id, GroundingPolicy::Unsourced),
    );
    let grounded = assemble_en(
        &SkillDag::new(),
        &params(
            &topic_id,
            &subskill_id,
            GroundingPolicy::ClosedSource {
                passages: &passages,
            },
        ),
    );

    assert!(!plain.0.contains("GROUNDING_PASSAGES:"));
    assert!(!plain.0.contains("CLOSED_SOURCE_RULE:"));
    assert!(
        grounded
            .1
            .contains("Raft leader election uses randomized timeouts")
    );
    assert_grounded_pair(
        plain,
        grounded,
        "[chunk_index=2] source_id=raft-notes citation=notes.md:1-3 (# Elections)",
    );
}

#[test]
fn tutor_grounding_passes_are_capped_at_six_thousand_chars() {
    let (topic_id, subskill_id) = (topic(), focus());
    let passages = vec![
        chunk("raft-notes", 0, "big.md:1", &"alpha ".repeat(1_200)),
        chunk("raft-notes", 1, "big.md:2", &"beta ".repeat(1_200)),
        chunk("raft-notes", 2, "big.md:3", &"gamma ".repeat(1_200)),
    ];
    let (_, dynamic) = assemble_en(
        &SkillDag::new(),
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
    let (dag, subskill_id, passages) = (SkillDag::new(), focus(), candidates());
    let run = |g| {
        assemble_author_prompt(
            &dag,
            &subskill_id,
            DifficultyBias::Standard,
            g,
            None,
            StudyLanguage::English,
        )
    };
    assert_grounded_pair(
        run(GroundingPolicy::Unsourced),
        run(GroundingPolicy::ClosedSource {
            passages: &passages,
        }),
        "[chunk_index=7] source_id=raft-notes citation=notes.md:4-6 (# Log Replication)",
    );
}

#[test]
fn sandbox_exercise_static_prefix_is_byte_identical_with_closed_source_grounding() {
    let (dag, subskill_id, passages) = (SkillDag::new(), focus(), candidates());
    let run = |g| {
        assemble_sandbox_author_prompt(
            &dag,
            &subskill_id,
            DifficultyBias::Standard,
            g,
            None,
            StudyLanguage::English,
        )
    };
    assert_grounded_pair(
        run(GroundingPolicy::Unsourced),
        run(GroundingPolicy::ClosedSource {
            passages: &passages,
        }),
        "source_id=raft-notes",
    );
}

#[test]
fn final_exam_static_prefix_is_byte_identical_with_closed_source_grounding() {
    let (topic_id, subskills, passages) = (topic(), [focus()], candidates());
    let run = |g| assemble_final_exam_prompt(&topic_id, &subskills, g, StudyLanguage::English);
    assert_grounded_pair(
        run(GroundingPolicy::Unsourced),
        run(GroundingPolicy::ClosedSource {
            passages: &passages,
        }),
        "[chunk_index=2] source_id=raft-notes citation=notes.md:1-3 (# Elections)",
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
        .author_flaw_spotter_with_grounding_and_feedback(
            &SkillDag::new(),
            &focus(),
            DifficultyBias::Standard,
            GroundingPolicy::ClosedSource { passages: &[] },
            None,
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
        .author_sandbox_exercise_with_grounding_and_feedback(
            &SkillDag::new(),
            &focus(),
            DifficultyBias::Standard,
            GroundingPolicy::ClosedSource { passages: &[] },
            None,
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
    let err = map_grounded(&mock, &[]).await.unwrap_err();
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
    let (_, prompt, rendered) = assemble_architect_prompt(
        &topic(),
        "Raft Consensus",
        MasteryLevel::INDEPENDENT,
        &chunks,
        None,
        StudyLanguage::English,
    );
    let rendered_indexes: Vec<u32> = rendered.iter().map(|chunk| chunk.chunk_index).collect();
    assert!(rendered_indexes.contains(&0));
    assert!(
        !rendered_indexes.contains(&17),
        "chunk 17 exceeds MAX_SOURCE_EXCERPTS and must not render"
    );
    assert!(!prompt.contains("citation=big.md:17"));

    let (mock, _) = recorder();
    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        Some(anchor("raft-notes", 17))
    )])));
    let err = map_grounded(&mock, &chunks).await.unwrap_err();
    assert!(matches!(err, AgentError::Parse(_)), "{err}");
    assert!(
        err.to_string().contains("anchors missing chunk 17"),
        "{err}"
    );

    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        Some(anchor("raft-notes", 0))
    )])));
    let mapped = map_grounded(&mock, &chunks).await.unwrap();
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
    )])));
    let mapped = map_grounded(&mock, &candidates()).await.unwrap();
    assert_eq!(
        mapped.subskills[0].resolved_anchors,
        vec![SourceChunkRef {
            source_id: src("raft-notes"),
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
    )])));
    let err = map_grounded(&mock, &candidates()).await.unwrap_err();
    assert!(matches!(err, AgentError::Parse(_)), "{err}");
    assert!(err.to_string().contains("no source anchors"), "{err}");
}

#[tokio::test]
async fn grounded_curriculum_rejects_anchors_outside_the_candidate_chunks() {
    let (mock, _) = recorder();
    mock.push_response(curriculum_json(json!([subskill_json(
        "raft-elections",
        Some(anchor("raft-notes", 99))
    )])));
    let err = map_grounded(&mock, &candidates()).await.unwrap_err();
    assert!(matches!(err, AgentError::Parse(_)), "{err}");
    assert!(
        err.to_string().contains("anchors missing chunk 99"),
        "{err}"
    );
}

#[tokio::test]
async fn mock_llm_grounded_curriculum_stamps_valid_anchors_end_to_end() {
    let mock = MockLlmProvider::new();
    let chunks = candidates();
    let mapped = map_grounded(&mock, &chunks).await.unwrap();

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
