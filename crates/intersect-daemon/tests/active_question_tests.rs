//! CC-1 regression tests: the engine owns the active question, and every grading prompt and the
//! belief extractor receive exactly the question the learner was shown.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{ReviewRuntime, SessionRuntime};
use intersect_domain::{
    Command, ConfidencePct, FsrsState, MasteryLevel, SemanticSurface, SourceChunkRef, SourceRecord,
    SourceScope, Subskill, SubskillId, Topic, TopicId, TrackPhase, UserSubmission,
};
use intersect_memory::{VaultConfig, VaultStore, chunk_source_path, source_id_for};
use tempfile::TempDir;

struct SpyProvider {
    inner: MockLlmProvider,
    requests: Mutex<Vec<CompletionRequest>>,
}

impl SpyProvider {
    fn new() -> Self {
        Self {
            inner: MockLlmProvider::new(),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().unwrap().clone()
    }

    fn prompts_for_role(&self, role: &str) -> Vec<String> {
        let marker = format!("ROLE={role}");
        self.requests()
            .into_iter()
            .filter(|request| {
                request
                    .dynamic_prompt
                    .lines()
                    .next()
                    .is_some_and(|line| line.trim() == marker)
            })
            .map(|request| request.dynamic_prompt)
            .collect()
    }

    fn last_tutor_prompt(&self) -> String {
        self.prompts_for_role("tutor")
            .pop()
            .expect("a tutor prompt was recorded")
    }
}

impl LlmProvider for SpyProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(req.clone());
            self.inner.complete(req).await
        })
    }
}

fn hash_config() -> VaultConfig {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "hash".into();
    config.embeddings.model = "hash".into();
    config.embeddings.dimensions = intersect_domain::HASH_EMBEDDING_DIMS;
    config
}

fn answer(text: &str, confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "reasoning through the invariant".into(),
        final_answer: text.into(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

async fn submit(rt: &mut SessionRuntime, submission: UserSubmission) {
    rt.dispatch(Command::SubmitAnswer { submission })
        .await
        .unwrap();
}

fn shown_prompt(rt: &SessionRuntime) -> String {
    match &rt.active_view().surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } => prompt_markdown.clone(),
        other => panic!("expected a prompt surface, got {other:?}"),
    }
}

/// Completes the remaining diagnostic turns and confirms placement.
async fn finish_diagnostic(rt: &mut SessionRuntime) {
    while rt.state().phase == TrackPhase::Diagnostic {
        submit(
            rt,
            UserSubmission::PromptAndReason {
                reasoning_scratchpad: "not sure".into(),
                final_answer: "idk".into(),
                confidence_pct: ConfidencePct::new(20).unwrap(),
            },
        )
        .await;
    }
    rt.dispatch(Command::ConfirmPlacement {
        override_focus: None,
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn diagnostic_grading_turn_sends_current_question_and_next_subskill_in_n_plus_one_calls() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let provider = Arc::new(SpyProvider::new());
    let mut rt = SessionRuntime::start_track(
        vault,
        Arc::clone(&provider),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();

    assert_eq!(rt.state().phase, TrackPhase::Diagnostic);
    let opener_question = rt
        .state()
        .active_question
        .clone()
        .expect("the diagnostic opener is the active question");
    assert_eq!(shown_prompt(&rt), opener_question);

    let first_prompt = provider.last_tutor_prompt();
    assert!(
        !first_prompt.contains("CURRENT_QUESTION="),
        "an opener has nothing to grade"
    );

    submit(&mut rt, answer("terms order events", 90)).await;
    let grading_prompt = provider.last_tutor_prompt();
    assert!(
        grading_prompt.contains(&format!("CURRENT_QUESTION={opener_question}\n")),
        "grading prompt must carry the exact shown question:\n{grading_prompt}"
    );
    assert!(
        grading_prompt.contains("NEXT_SUBSKILL=raft-consensus-mechanics\n"),
        "grading turn 1 must target the next diagnostic subskill:\n{grading_prompt}"
    );

    rt.flush_beliefs().await;
    let extractor_prompt = provider
        .prompts_for_role("extractor")
        .pop()
        .expect("the belief worker ran");
    assert!(
        extractor_prompt.contains(&format!("QUESTION={opener_question}\n")),
        "the belief worker must receive the answered question:\n{extractor_prompt}"
    );

    let target_turns = u32::from(rt.state().diagnostic_target_turns);
    finish_diagnostic(&mut rt).await;

    let diagnostic_calls = provider
        .prompts_for_role("tutor")
        .iter()
        .filter(|prompt| prompt.contains("PHASE=diagnostic\n"))
        .count();
    assert_eq!(
        diagnostic_calls as u32,
        target_turns + 1,
        "Diagnostic must run N + 1 tutor calls, not 2N"
    );
}

#[tokio::test]
async fn deep_study_grading_turn_sends_current_question() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let provider = Arc::new(SpyProvider::new());
    let mut rt = SessionRuntime::start_track(
        vault,
        Arc::clone(&provider),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();

    finish_diagnostic(&mut rt).await;
    assert_eq!(rt.state().phase, TrackPhase::DeepStudySession);
    let opener_question = rt
        .state()
        .active_question
        .clone()
        .expect("the deep-study opener is the active question");
    assert_eq!(shown_prompt(&rt), opener_question);

    submit(&mut rt, answer("a mechanism answer", 90)).await;
    let grading_prompt = provider.last_tutor_prompt();
    assert!(
        grading_prompt.contains(&format!("CURRENT_QUESTION={opener_question}\n")),
        "Deep Study grading must carry the exact shown question:\n{grading_prompt}"
    );

    rt.flush_beliefs().await;
    let extractor_prompt = provider.prompts_for_role("extractor").pop().unwrap();
    assert!(extractor_prompt.contains(&format!("QUESTION={opener_question}\n")));
}

#[tokio::test]
async fn final_exam_item_zero_sends_current_question_not_a_transition_notice() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let provider = Arc::new(SpyProvider::new());
    let mut rt = SessionRuntime::start_track(
        vault,
        Arc::clone(&provider),
        "Raft Consensus".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();

    finish_diagnostic(&mut rt).await;

    // Put every topic skill at target so the next graded turn queues the final assessment.
    for subskill_id in rt.state().topic_subskills.clone() {
        let mut subskill = rt.vault().load_subskill(&subskill_id).unwrap();
        subskill.mastery_level = subskill.target_level;
        rt.vault().save_subskill(&subskill).unwrap();
    }

    submit(&mut rt, answer("full track answer", 90)).await;
    assert_eq!(rt.state().phase, TrackPhase::FinalAssessment);
    let item_prompt = rt
        .state()
        .active_question
        .clone()
        .expect("item zero prompt is the active question");
    assert_eq!(
        item_prompt,
        rt.state().final_exam_items[0].prompt,
        "the engine displays the stored exam item"
    );
    assert_eq!(shown_prompt(&rt), item_prompt);

    submit(&mut rt, answer("exam item zero answer", 90)).await;
    let grading_prompt = provider.last_tutor_prompt();
    assert!(
        grading_prompt.contains(&format!("CURRENT_QUESTION={item_prompt}\n")),
        "Final Exam item 0 grading must carry the item prompt:\n{grading_prompt}"
    );
    assert!(
        !grading_prompt.contains("All subskills reached target mastery"),
        "the transition notice must never reach the grader"
    );

    rt.flush_beliefs().await;
    let extractor_prompt = provider.prompts_for_role("extractor").pop().unwrap();
    assert!(extractor_prompt.contains(&format!("QUESTION={item_prompt}\n")));
}

fn save_review_skill(vault: &VaultStore, topic_id: &TopicId, id: &str, due: bool) {
    let last = Utc::now() - Duration::days(3);
    let fsrs = if due {
        FsrsState {
            stability: 1.0,
            difficulty: 5.0,
            last_reviewed: Some(last),
            due: Some(last + Duration::days(1)),
        }
    } else {
        FsrsState::default()
    };
    vault
        .save_subskill(&Subskill {
            id: SubskillId::new(id).unwrap(),
            title: format!("Review {id}"),
            topics: vec![topic_id.clone()],
            mastery_level: MasteryLevel::GUIDED,
            target_level: MasteryLevel::INDEPENDENT,
            prerequisites: Vec::new(),
            prerequisite_weights: BTreeMap::new(),
            fsrs,
            evidence_at_current_level: Vec::new(),
            last_applied_events: BTreeMap::new(),
            notes_markdown: format!("Notes for {id}."),
            source_anchors: Vec::new(),
        })
        .unwrap();
}

#[tokio::test]
async fn standalone_review_grading_turn_sends_current_question() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let topic_id = TopicId::new("raft").unwrap();
    save_review_skill(&vault, &topic_id, "review-skill", true);
    vault
        .save_topic(&Topic {
            id: topic_id.clone(),
            title: "Raft".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![SubskillId::new("review-skill").unwrap()],
            parent_topic: None,
            overview_markdown: String::new(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
        })
        .unwrap();

    let provider = Arc::new(SpyProvider::new());
    let mut rt = ReviewRuntime::start(vault, Arc::clone(&provider), false, None)
        .await
        .unwrap();
    let opener_question = rt
        .state()
        .active_question
        .clone()
        .expect("the review opener is the active question");
    assert_eq!(shown_prompt_review(&rt), opener_question);

    rt.dispatch(Command::SubmitAnswer {
        submission: answer("a review answer", 90),
    })
    .await
    .unwrap();
    let grading_prompt = provider.last_tutor_prompt();
    assert!(
        grading_prompt.contains(&format!("CURRENT_QUESTION={opener_question}\n")),
        "standalone Review grading must carry the exact shown question:\n{grading_prompt}"
    );

    rt.flush_beliefs().await;
    let extractor_prompt = provider.prompts_for_role("extractor").pop().unwrap();
    assert!(extractor_prompt.contains(&format!("QUESTION={opener_question}\n")));
}

fn shown_prompt_review(rt: &ReviewRuntime) -> String {
    match &rt.active_view().surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } => prompt_markdown.clone(),
        other => panic!("expected a prompt surface, got {other:?}"),
    }
}

fn chunk_ref(chunk: &intersect_domain::SourceChunk) -> SourceChunkRef {
    SourceChunkRef {
        source_id: chunk.source_id.clone(),
        chunk_index: chunk.chunk_index,
        citation: chunk.citation.clone(),
        content_hash: chunk.content_hash.clone(),
    }
}

fn save_sourced_subskill(
    vault: &VaultStore,
    topic_id: &TopicId,
    id: &str,
    title: &str,
    notes: &str,
    anchor: SourceChunkRef,
) {
    vault
        .save_subskill(&Subskill {
            id: SubskillId::new(id).unwrap(),
            title: title.into(),
            topics: vec![topic_id.clone()],
            mastery_level: MasteryLevel::UNSEEN,
            target_level: MasteryLevel::INDEPENDENT,
            prerequisites: Vec::new(),
            prerequisite_weights: BTreeMap::new(),
            fsrs: FsrsState::default(),
            evidence_at_current_level: Vec::new(),
            last_applied_events: BTreeMap::new(),
            notes_markdown: notes.into(),
            source_anchors: vec![anchor],
        })
        .unwrap();
}

fn seed_sourced_markdown(vault: &VaultStore, dir: &Path) -> SourceScope {
    let path = dir.join("focus.md");
    fs::write(
        &path,
        "# Old Anchor\n\nalpha reserved old anchor text\n\n\
         # New Anchor\n\nbeta reserved new anchor text\n\n\
         # Old Extra\n\nheartbeat stale term election replication quorum\n\n\
         # Filler One\n\ngamma filler text one\n\n\
         # Filler Two\n\ndelta filler text two\n\n\
         # Filler Three\n\nepsilon filler text three\n\n\
         # Filler Four\n\nzeta filler text four\n\n\
         # New Extra\n\nsnapshot compaction truncation install follower\n",
    )
    .unwrap();
    let canonical = fs::canonicalize(&path).unwrap();
    let source_id = source_id_for(&canonical).unwrap();
    let chunked = chunk_source_path(&source_id, &canonical).unwrap();
    vault
        .save_source(&SourceRecord {
            id: source_id.clone(),
            title: chunked.title.clone(),
            kind: chunked.kind,
            origin_path: canonical.to_string_lossy().into_owned(),
            content_hash: chunked.content_hash.clone(),
            ingested_at: Utc::now(),
            chunk_count: chunked.chunks.len(),
            topics: Vec::new(),
            summary_markdown: chunked.outline_markdown.clone(),
            detected_language: Default::default(),
        })
        .unwrap();
    assert!(
        chunked.chunks.len() >= 8,
        "the fixture must produce at least 8 chunks, got {}",
        chunked.chunks.len()
    );
    // Anchors follow the mock architect's position-based picks: 0, 1, 2, 3.
    let anchors: Vec<SourceChunkRef> = chunked.chunks.iter().map(chunk_ref).collect();
    let topic_id = TopicId::new("focus-change").unwrap();
    save_sourced_subskill(
        vault,
        &topic_id,
        "focus-change-foundations",
        "Focus Change Foundations",
        "heartbeat stale term election replication quorum",
        anchors[0].clone(),
    );
    save_sourced_subskill(
        vault,
        &topic_id,
        "focus-change-mechanics",
        "Focus Change Core Mechanics",
        "snapshot compaction truncation install follower",
        anchors[1].clone(),
    );
    save_sourced_subskill(
        vault,
        &topic_id,
        "focus-change-edge-cases",
        "Focus Change Failure Modes",
        "notes for edge cases",
        anchors[2].clone(),
    );
    save_sourced_subskill(
        vault,
        &topic_id,
        "focus-change-synthesis",
        "Focus Change Integrative Synthesis",
        "notes for synthesis",
        anchors[3].clone(),
    );
    let scope = SourceScope {
        source_id,
        source_content_hash: chunked.content_hash.clone(),
        section_indices: Vec::new(),
        page_start: None,
        page_end: None,
    };
    vault
        .save_topic(&Topic {
            id: topic_id,
            title: "Focus Change".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![
                SubskillId::new("focus-change-foundations").unwrap(),
                SubskillId::new("focus-change-mechanics").unwrap(),
                SubskillId::new("focus-change-edge-cases").unwrap(),
                SubskillId::new("focus-change-synthesis").unwrap(),
            ],
            parent_topic: None,
            overview_markdown: String::new(),
            sources: vec![scope.source_id.clone()],
            source_scopes: vec![scope.clone()],
            placement_completed: false,
            study_language: Default::default(),
        })
        .unwrap();
    scope
}

#[tokio::test]
async fn focus_change_opener_retrieves_for_the_new_subskill() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    seed_sourced_markdown(&vault, dir.path());

    let provider = Arc::new(SpyProvider::new());
    let mut rt = SessionRuntime::start_track(
        vault,
        Arc::clone(&provider),
        "Focus Change".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
    )
    .await
    .unwrap();
    finish_diagnostic(&mut rt).await;

    // The learner saw an opener on the foundations focus; the old question is still the last one.
    assert_eq!(
        rt.state().active_subskill.as_ref().map(|s| s.as_str()),
        Some("focus-change-foundations")
    );
    let old_question = rt.state().active_question.clone().unwrap();
    assert!(old_question.contains("focus-change-foundations"));

    rt.dispatch(Command::OverrideFocus {
        subskill_id: SubskillId::new("focus-change-mechanics").unwrap(),
    })
    .await
    .unwrap();

    let focus_prompt = provider.last_tutor_prompt();
    assert!(
        focus_prompt.contains("snapshot compaction truncation install follower"),
        "the focus-change opener must retrieve for the new subskill, not the old question:\n{focus_prompt}"
    );
}
