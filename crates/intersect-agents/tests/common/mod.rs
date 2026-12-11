#![allow(dead_code)]

use std::collections::VecDeque;

use chrono::Utc;
use intersect_agents::{
    CompletionRequest, GroundingPolicy, TutorPromptParams, assemble_tutor_prompt,
};
use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, DifficultyBias, MasteryLevel, SessionStage, SkillDag,
    SourceChunk, SourceId, StudyLanguage, Subskill, SubskillId, Topic, TopicId, TrackPhase,
    TurnMode,
};

pub fn tid(s: &str) -> TopicId {
    TopicId::new(s).unwrap()
}

pub fn sub(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

pub fn src(s: &str) -> SourceId {
    SourceId::new(s).unwrap()
}

pub fn completion_req(
    model: &str,
    system: &str,
    prompt: &str,
    max_tokens: u32,
    effort: Option<&str>,
) -> CompletionRequest {
    CompletionRequest {
        model: model.into(),
        static_system_prefix: system.into(),
        dynamic_prompt: prompt.into(),
        max_tokens,
        effort: effort.map(str::to_owned),
    }
}

pub fn simple_req(model: &str) -> CompletionRequest {
    completion_req(model, "System", "Prompt", 512, None)
}

pub fn chunk(source: &str, index: u32, citation: &str, content: &str) -> SourceChunk {
    SourceChunk {
        source_id: src(source),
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

pub fn file_chunk(
    source: &str,
    index: u32,
    citation: &str,
    path: Option<&str>,
    content: &str,
) -> SourceChunk {
    SourceChunk {
        source_id: src(source),
        chunk_index: index,
        citation: citation.into(),
        file_path: path.map(Into::into),
        start_line: Some(1),
        end_line: Some(3),
        page: None,
        heading: None,
        content: content.into(),
        content_hash: format!("hash-{index}"),
        section_index: None,
    }
}

pub fn make_topic(
    id: &str,
    title: &str,
    target_level: MasteryLevel,
    subskills: Vec<SubskillId>,
) -> Topic {
    Topic {
        id: tid(id),
        title: title.into(),
        target_level,
        subskills,
        parent_topic: None,
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        placement_completed: false,
        study_language: Default::default(),
    }
}

pub fn make_subskill(
    id: &str,
    title: &str,
    topic: &str,
    mastery_level: MasteryLevel,
    target_level: MasteryLevel,
    prerequisites: Vec<SubskillId>,
    notes: &str,
) -> Subskill {
    Subskill {
        id: sub(id),
        title: title.into(),
        topics: vec![tid(topic)],
        mastery_level,
        target_level,
        prerequisites,
        prerequisite_weights: Default::default(),
        fsrs: Default::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: Default::default(),
        notes_markdown: notes.into(),
        source_anchors: Vec::new(),
    }
}

pub fn make_dag(topic: Topic, subskills: Vec<Subskill>) -> SkillDag {
    let mut dag = SkillDag::new();
    dag.topics.insert(topic.id.clone(), topic);
    for s in subskills {
        dag.subskills.insert(s.id.clone(), s);
    }
    dag
}

pub fn tutor_params<'a>(
    topic_id: &'a TopicId,
    subskill_id: Option<&'a SubskillId>,
) -> TutorPromptParams<'a> {
    TutorPromptParams {
        topic_id,
        subskill_id,
        phase: TrackPhase::DeepStudySession,
        turn_mode: TurnMode::Normal,
        difficulty: DifficultyBias::Standard,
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
        next_subskill: None,
        grounding: GroundingPolicy::Unsourced,
    }
}

pub fn assemble_en(dag: &SkillDag, params: &TutorPromptParams<'_>) -> (String, String) {
    assemble_tutor_prompt(dag, &[], &VecDeque::new(), params, StudyLanguage::English)
}

pub fn belief(
    id: &str,
    subskill: &str,
    proposition: &str,
    reasoning_pattern: &str,
    status: BeliefStatus,
) -> BeliefRecord {
    BeliefRecord {
        id: BeliefId::new(id).unwrap(),
        subskills: vec![sub(subskill)],
        proposition: proposition.into(),
        reasoning_pattern: reasoning_pattern.into(),
        status,
        updated_at: Utc::now(),
    }
}
