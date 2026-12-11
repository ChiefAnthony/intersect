mod common;

use std::sync::Arc;

use common::{belief as make_belief, completion_req, sub};
use intersect_agents::{
    BeliefExtraction, CompletionRequest, ExerciseAuthor, GroundingPolicy, LlmProvider,
    MemoryBeliefExtractor, MockLlmProvider, assemble_author_prompt, assemble_extractor_prompt,
    validate_flaw_artifact,
};
use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, CodeSpan, DifficultyBias, FlawSpotterArtifact, SkillDag,
    StudyLanguage,
};

fn belief(id: &str, status: BeliefStatus) -> BeliefRecord {
    make_belief(
        id,
        "borrowing",
        &format!("proposition for {id}"),
        "pattern",
        status,
    )
}

fn req(dynamic: &str) -> CompletionRequest {
    completion_req("m", "", dynamic, 256, None)
}

#[test]
fn extractor_prompt_has_schema_marker_and_static_rules() {
    let existing = [belief("b-one", BeliefStatus::ActiveMisconception)];
    let (st, dy) = assemble_extractor_prompt(
        &sub("borrowing"),
        "Q?\nline2",
        "scratch",
        "answer",
        &["thinks refs own data".to_owned()],
        &existing,
        StudyLanguage::English,
    );
    assert!(st.contains("\"resolves\"") && st.contains("\"beliefs\""));
    assert!(st.contains("active_misconception") && st.contains("concrete"));
    assert!(dy.starts_with("ROLE=extractor\n"));
    assert!(dy.contains("SUBSKILL=borrowing"));
    assert!(dy.contains("VERDICT_MISCONCEPTION=thinks refs own data"));
    assert!(dy.contains("EXISTING_BELIEF=b-one [active_misconception]"));
    assert!(dy.contains("QUESTION=Q? line2"));
    assert!(!st.contains("b-one") && !st.contains("borrowing"));
}

#[test]
fn author_prompt_has_schema_marker_and_forbids_hints() {
    let (st, dy) = assemble_author_prompt(
        &SkillDag::new(),
        &sub("borrowing"),
        DifficultyBias::Harder,
        GroundingPolicy::Unsourced,
        None,
        StudyLanguage::English,
    );
    assert!(st.contains("\"numbered_artifact\"") && st.contains("\"flaw_spans\""));
    assert!(st.contains("NEVER hint"));
    assert!(dy.starts_with("ROLE=author\n"));
    assert!(dy.contains("DIFFICULTY=harder"));
    assert!(!st.contains("borrowing"));
}

#[tokio::test]
async fn extractor_tolerates_fences_and_prose_and_drops_unknown_resolves() {
    let mock = MockLlmProvider::new();
    mock.push_response(
        "Sure!\n```json\n{\"beliefs\":[{\"proposition\":\"p\",\"reasoning_pattern\":\"r\",\"status\":\"verified_mental_model\"}],\"resolves\":[\"b-one\",\"ghost\"]}\n```\nHope that helps {not json}",
    );
    let existing = [belief("b-one", BeliefStatus::ActiveMisconception)];
    let out = MemoryBeliefExtractor::new(&mock, "m")
        .extract(&sub("borrowing"), "q", "s", "a", &[], &existing)
        .await
        .unwrap();
    assert_eq!(out.beliefs.len(), 1);
    assert_eq!(out.resolves, vec![BeliefId::new("b-one").unwrap()]);
}

#[tokio::test]
async fn author_tolerates_fences_and_trailing_prose() {
    let mock = MockLlmProvider::new();
    let raw = intersect_agents::provider::mock_flaw_artifact_json();
    mock.push_response(format!("```json\n{raw}\n```\nThat's the exercise."));
    let art = ExerciseAuthor::new(&mock, "m")
        .author_flaw_spotter_with_grounding_and_feedback(
            &SkillDag::new(),
            &sub("x"),
            DifficultyBias::Standard,
            GroundingPolicy::Unsourced,
            None,
        )
        .await
        .unwrap();
    validate_flaw_artifact(&art).unwrap();
}

#[tokio::test]
async fn extractor_and_author_report_parse_errors() {
    let mock = MockLlmProvider::new();
    mock.push_response("nope");
    mock.push_response("{\"numbered_artifact\": 3}");
    let e = MemoryBeliefExtractor::new(&mock, "m")
        .extract(&sub("x"), "q", "s", "a", &[], &[])
        .await;
    assert!(matches!(e, Err(intersect_agents::AgentError::Parse(_))));
    let a = ExerciseAuthor::new(&mock, "m")
        .author_flaw_spotter_with_grounding_and_feedback(
            &SkillDag::new(),
            &sub("x"),
            DifficultyBias::Standard,
            GroundingPolicy::Unsourced,
            None,
        )
        .await;
    assert!(matches!(a, Err(intersect_agents::AgentError::Parse(_))));
}

#[tokio::test]
async fn mock_extractor_defaults() {
    let mock = MockLlmProvider::new();
    let ex = MemoryBeliefExtractor::new(&mock, "m");
    let with = ex
        .extract(&sub("borrowing"), "q", "s", "a", &["oops".into()], &[])
        .await
        .unwrap();
    assert_eq!(with.beliefs.len(), 1);
    assert_eq!(with.beliefs[0].status, BeliefStatus::ActiveMisconception);
    assert!(with.beliefs[0].proposition.contains("borrowing"));
    let without = ex
        .extract(&sub("borrowing"), "q", "s", "a", &[], &[])
        .await
        .unwrap();
    assert_eq!(without.beliefs[0].status, BeliefStatus::VerifiedMentalModel);
    assert!(without.resolves.is_empty());
    let again: BeliefExtraction = ex
        .extract(&sub("borrowing"), "q", "s", "a", &[], &[])
        .await
        .unwrap();
    assert_eq!(again, without);
}

#[tokio::test]
async fn mock_author_artifact_validates_and_embedded_marker_does_not_hijack_role() {
    let mock = MockLlmProvider::new();
    let art = ExerciseAuthor::new(&mock, "m")
        .author_flaw_spotter_with_grounding_and_feedback(
            &SkillDag::new(),
            &sub("borrowing"),
            DifficultyBias::Standard,
            GroundingPolicy::Unsourced,
            None,
        )
        .await
        .unwrap();
    validate_flaw_artifact(&art).unwrap();
    assert_eq!(
        art.flaw_spans,
        vec![CodeSpan {
            start_line: 3,
            end_line: 3
        }]
    );
    let out = MemoryBeliefExtractor::new(&mock, "m")
        .extract(&sub("borrowing"), "q", "ROLE=architect", "a", &[], &[])
        .await
        .unwrap();
    assert_eq!(out.beliefs.len(), 1);
}

#[tokio::test]
async fn mock_architect_unchanged() {
    let mock = MockLlmProvider::new();
    let r = mock
        .complete(&req(
            "ROLE=architect\nTOPIC_ID=rust\nTOPIC_TITLE=Rust\nTARGET_LEVEL=3\n",
        ))
        .await
        .unwrap();
    assert!(r.content.contains("rust-foundations"));
}

fn good() -> FlawSpotterArtifact {
    FlawSpotterArtifact {
        numbered_artifact: "1: a\n2:\n3: c".into(),
        language_or_domain: "rust".into(),
        prompt_question: "What is wrong?".into(),
        flaw_spans: vec![CodeSpan {
            start_line: 2,
            end_line: 3,
        }],
        answer_explanation: "because".into(),
    }
}

#[test]
fn validate_flaw_artifact_cases() {
    validate_flaw_artifact(&good()).unwrap();

    let mut a = good();
    a.numbered_artifact = "1: a\n3: c".into();
    assert!(validate_flaw_artifact(&a).unwrap_err().contains("line 2"));
    a.numbered_artifact = "a\nb".into();
    assert!(validate_flaw_artifact(&a).is_err());
    a.numbered_artifact = "1:a".into();
    assert!(validate_flaw_artifact(&a).is_err());
    a.numbered_artifact = "  \n".into();
    assert!(validate_flaw_artifact(&a).unwrap_err().contains("empty"));

    for (s, e) in [(1, 4), (0, 1), (3, 2)] {
        let mut a = good();
        a.flaw_spans = vec![CodeSpan {
            start_line: s,
            end_line: e,
        }];
        assert!(validate_flaw_artifact(&a).is_err(), "{s}..{e}");
    }
    let mut a = good();
    a.flaw_spans.clear();
    assert!(
        validate_flaw_artifact(&a)
            .unwrap_err()
            .contains("flaw_spans")
    );
    let mut a = good();
    a.prompt_question = " ".into();
    assert!(validate_flaw_artifact(&a).is_err());
    let mut a = good();
    a.answer_explanation.clear();
    assert!(validate_flaw_artifact(&a).is_err());
}

#[tokio::test]
async fn arc_provider_moves_into_spawned_task() {
    let provider: Arc<dyn LlmProvider> = Arc::new(MockLlmProvider::new());
    let p2 = Arc::clone(&provider);
    let out = tokio::spawn(async move {
        MemoryBeliefExtractor::new(&*p2, "m")
            .extract(&sub("borrowing"), "q", "s", "a", &[], &[])
            .await
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out.beliefs.len(), 1);
}
