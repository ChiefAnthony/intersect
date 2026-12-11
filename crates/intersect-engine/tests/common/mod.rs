#![allow(dead_code)]

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, TimeZone, Utc};
use intersect_domain::{
    AssessmentVerdict, CheckKind, CodeSpan, Command, ConfidencePct, DebriefSummary, DomainEvent,
    Effect, EventEnvelope, ExcerptInterrogationArtifact, FinalExamItem, FlawSpotterArtifact,
    FsrsRating, FsrsState, MappedCurriculum, MasteryLevel, PrerequisiteWeight, ProposedSubskill,
    ReviewCredit, RuntimeEvent, SandboxExerciseArtifact, SandboxLanguage, SchedulerConfig,
    SemanticSurface, SessionId, SkillDag, SourceId, SourceScope, Subskill, SubskillId, TestSpec,
    Topic, TopicId, TrackPhase, TurnMode, TutorTurnOutput, UserSubmission, VaultMutation,
    VerdictKind, WorkspaceHeader,
};
use intersect_engine::{EngineError, EngineInput, ReduceOutput, SessionState, reduce};

pub const TERMS: &str = "terms-and-clocks";
pub const ELECTION: &str = "leader-election";
pub const REPLICATION: &str = "log-replication";
pub const SAFETY: &str = "safety-commit-rule";

/// Confident enough to count as evidence (>= 50) yet below the Easy cutoff (85).
pub const GOOD_CONF: u8 = 70;
/// At or above the Easy cutoff.
pub const EASY_CONF: u8 = 90;

pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

pub fn sid(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

pub fn tid(s: &str) -> TopicId {
    TopicId::new(s).unwrap()
}

pub fn src(s: &str) -> SourceId {
    SourceId::new(s).unwrap()
}

pub fn sess_id(s: &str) -> SessionId {
    SessionId::new(s).unwrap()
}

pub fn sched(f: impl FnOnce(&mut SchedulerConfig)) -> SchedulerConfig {
    let mut cfg = SchedulerConfig::default();
    f(&mut cfg);
    cfg
}

pub fn make_subskill(
    id: &str,
    title: &str,
    topics: Vec<TopicId>,
    mastery_level: MasteryLevel,
    target_level: MasteryLevel,
    fsrs: FsrsState,
) -> Subskill {
    Subskill {
        id: sid(id),
        title: title.into(),
        topics,
        mastery_level,
        target_level,
        prerequisites: Vec::new(),
        prerequisite_weights: BTreeMap::new(),
        fsrs,
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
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

pub fn start_track_command(session_id: &str, topic_prompt: &str) -> Command {
    Command::StartTrack {
        session_id: sess_id(session_id),
        topic_prompt: topic_prompt.into(),
        target_level: MasteryLevel::INDEPENDENT,
        reveal_threshold: 2,
        ambiguous_intent: false,
        allow_code_exercises: true,
        scheduler: SchedulerConfig::default(),
        source_ids: Vec::new(),
        topic_id: None,
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

/// A four-skill chain: terms-and-clocks -> leader-election -> log-replication -> safety-commit-rule.
pub fn chain_curriculum() -> MappedCurriculum {
    let w = PrerequisiteWeight::new(0.7).unwrap();
    let node = |id: &str, title: &str, prereq: Option<&str>| ProposedSubskill {
        id: sid(id),
        title: title.into(),
        prerequisites: prereq.map(sid).into_iter().collect(),
        prerequisite_weights: prereq.map(|p| (sid(p), w)).into_iter().collect(),
        initial_notes: String::new(),
        source_anchors: Vec::new(),
        resolved_anchors: Vec::new(),
    };
    MappedCurriculum {
        topic_id: tid("raft-consensus"),
        title: "Raft Consensus".into(),
        subskills: vec![
            node(TERMS, "Terms and Logical Clocks", None),
            node(ELECTION, "Leader Election", Some(TERMS)),
            node(REPLICATION, "Log Replication", Some(ELECTION)),
            node(SAFETY, "Safety Commit Rule", Some(REPLICATION)),
        ],
        overview_markdown: "Raft consensus overview".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

pub fn flat_curriculum(
    topic_id: &str,
    title: &str,
    ids: &[&str],
    sources: Vec<SourceId>,
) -> MappedCurriculum {
    MappedCurriculum {
        topic_id: tid(topic_id),
        title: title.into(),
        subskills: ids
            .iter()
            .map(|id| ProposedSubskill {
                id: sid(id),
                title: (*id).into(),
                prerequisites: Vec::new(),
                prerequisite_weights: BTreeMap::new(),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            })
            .collect(),
        overview_markdown: String::new(),
        sources,
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

pub fn dag_from(curr: &MappedCurriculum, target: MasteryLevel) -> SkillDag {
    let mut dag = SkillDag::new();
    let mut topic = make_topic(
        curr.topic_id.as_str(),
        &curr.title,
        target,
        curr.subskills.iter().map(|s| s.id.clone()).collect(),
    );
    topic.overview_markdown = curr.overview_markdown.clone();
    topic.sources = curr.sources.clone();
    dag.topics.insert(curr.topic_id.clone(), topic);
    for p in &curr.subskills {
        let mut s = make_subskill(
            p.id.as_str(),
            &p.title,
            vec![curr.topic_id.clone()],
            MasteryLevel::UNSEEN,
            target,
            FsrsState::default(),
        );
        s.prerequisites = p.prerequisites.clone();
        s.prerequisite_weights = p.prerequisite_weights.clone();
        s.notes_markdown = p.initial_notes.clone();
        dag.subskills.insert(p.id.clone(), s);
    }
    dag
}

/// Seeds a skill's mastery level and, when given, a past review `(stability, days ago)` relative to `t0()`.
pub fn seed(dag: &mut SkillDag, id: &str, level: u8, review: Option<(f64, i64)>) {
    let sub = dag.subskills.get_mut(&sid(id)).unwrap();
    sub.mastery_level = MasteryLevel::new(level).unwrap();
    if let Some((stability, days_ago)) = review {
        let last = t0() - Duration::days(days_ago);
        sub.fsrs = FsrsState {
            stability,
            difficulty: 5.0,
            last_reviewed: Some(last),
            due: Some(last + Duration::days(stability.ceil() as i64)),
        };
    }
}

/// terms-and-clocks mastered but decayed; leader-election at Guided is the frontier.
pub fn decayed_root_guided_frontier(dag: &mut SkillDag) {
    seed(dag, TERMS, 4, Some((2.0, 10)));
    seed(dag, ELECTION, 2, None);
}

pub fn prompt_surface(q: &str) -> SemanticSurface {
    SemanticSurface::PromptAndReasonSurface {
        prompt_markdown: q.to_owned(),
        scaffold_card: None,
        explanation_card: None,
        timer_seconds: None,
        hint_locked: false,
    }
}

pub fn prompt_surface_locked(q: &str) -> SemanticSurface {
    SemanticSurface::PromptAndReasonSurface {
        prompt_markdown: q.to_owned(),
        scaffold_card: None,
        explanation_card: None,
        timer_seconds: None,
        hint_locked: true,
    }
}

pub fn verdict(kind: VerdictKind) -> AssessmentVerdict {
    verdict_with_kind(kind, CheckKind::CausalExplanation)
}

pub fn verdict_with_kind(kind: VerdictKind, check_kind: CheckKind) -> AssessmentVerdict {
    AssessmentVerdict {
        verdict: kind,
        check_kind,
        explanation_of_gap: None,
        suspected_weak_prereq: None,
        detected_misconceptions: Vec::new(),
    }
}

pub fn tutor_turn(v: Option<AssessmentVerdict>, question: &str) -> TutorTurnOutput {
    TutorTurnOutput {
        verdict: v,
        scaffold_markdown: None,
        explanation_markdown: None,
        question: question.to_owned(),
        surface: prompt_surface(question),
    }
}

pub fn opener(question: &str) -> TutorTurnOutput {
    tutor_turn(None, question)
}

pub fn prompt_submission(answer: &str, confidence: u8) -> UserSubmission {
    UserSubmission::PromptAndReason {
        reasoning_scratchpad: "reasoning about quorums and terms".into(),
        final_answer: answer.to_owned(),
        confidence_pct: ConfidencePct::new(confidence).unwrap(),
    }
}

pub fn flaw_artifact() -> FlawSpotterArtifact {
    FlawSpotterArtifact {
        numbered_artifact: "1: fn vote(term: u64, current: &mut u64) {\n2:     *current = term;\n3:     grant();\n4: }".into(),
        language_or_domain: "rust".into(),
        prompt_question: "Which lines let a stale candidate win a vote?".into(),
        flaw_spans: vec![CodeSpan {
            start_line: 2,
            end_line: 3,
        }],
        answer_explanation: "The term is overwritten before comparing it to the current term.".into(),
    }
}

pub fn flaw_submission(start: u32, end: u32) -> UserSubmission {
    UserSubmission::FlawSpotter {
        selected_spans: vec![CodeSpan {
            start_line: start,
            end_line: end,
        }],
        explanation: "the term is accepted without comparison".into(),
        confidence_pct: ConfidencePct::new(85).unwrap(),
    }
}

pub fn sandbox_artifact() -> SandboxExerciseArtifact {
    SandboxExerciseArtifact {
        language: SandboxLanguage::Sql,
        starter_artifact: "SELECT 0;".into(),
        exercise_prompt: "Count granted votes.".into(),
        test_specs: vec![TestSpec {
            name: "counts_granted".into(),
            description: "Returns count where granted = 1.".into(),
        }],
        test_code: r#"{"setup":"CREATE TABLE votes(granted INT); INSERT INTO votes VALUES (1),(0),(1);","expected":[[2]]}"#.into(),
        reference_solution: "SELECT COUNT(*) FROM votes WHERE granted = 1;".into(),
    }
}

pub fn excerpt_artifact() -> ExcerptInterrogationArtifact {
    ExcerptInterrogationArtifact {
        source_id: src("src-raft"),
        chunk_index: 0,
        citation: "raft.md:1-2 (# Leader Election)".into(),
        excerpt_markdown: "A leader needs a majority\nof votes before committing.".into(),
        highlighted_anchor: "a majority of votes".into(),
        question: "Why does a leader need a majority of votes?".into(),
        grounding_rubric: "Mentions quorum intersection.".into(),
    }
}

pub fn exam_items_for(state: &SessionState) -> Vec<FinalExamItem> {
    state
        .topic_subskills
        .iter()
        .map(|s| FinalExamItem {
            target_subskills: vec![s.clone()],
            prompt: format!("Verify {s}."),
            integrative: false,
        })
        .chain(std::iter::once(FinalExamItem {
            target_subskills: vec![sid(ELECTION), sid(REPLICATION)],
            prompt: "Walk through an election followed by a replication.".into(),
            integrative: true,
        }))
        .collect()
}

pub fn apply_mutations(dag: &mut SkillDag, effects: &[Effect]) {
    for effect in effects {
        let Effect::PersistVaultMutation { mutation } = effect else {
            continue;
        };
        match mutation {
            VaultMutation::ApplyMasteryUpdate {
                subskill_id,
                after_level,
                evidence_added,
                evidence_cleared,
                ..
            } => {
                if let Some(sub) = dag.subskills.get_mut(subskill_id) {
                    sub.mastery_level = *after_level;
                    if *evidence_cleared {
                        sub.evidence_at_current_level.clear();
                    } else if let Some(ev) = evidence_added {
                        sub.evidence_at_current_level.push(ev.clone());
                    }
                }
            }
            VaultMutation::ApplyFsrsUpdate {
                subskill_id, after, ..
            } => {
                if let Some(sub) = dag.subskills.get_mut(subskill_id) {
                    sub.fsrs = after.clone();
                }
            }
            _ => {}
        }
    }
}

pub fn event_name(env: &EventEnvelope) -> String {
    let text = format!("{:?}", env.event);
    text.split([' ', '{']).next().unwrap_or_default().to_owned()
}

pub fn has_event(events: &[EventEnvelope], name: &str) -> bool {
    events.iter().any(|e| event_name(e) == name)
}

pub fn fsrs_updates(events: &[EventEnvelope]) -> Vec<(SubskillId, ReviewCredit)> {
    events
        .iter()
        .filter_map(|e| match &e.event {
            DomainEvent::FsrsUpdated {
                subskill_id,
                credit,
                ..
            } => Some((subskill_id.clone(), credit.clone())),
            _ => None,
        })
        .collect()
}

pub fn explicit(rating: FsrsRating) -> ReviewCredit {
    ReviewCredit::Explicit { rating }
}

/// One `FsrsUpdated` event pairs with exactly one `ApplyFsrsUpdate` mutation carrying its seq.
pub fn assert_fsrs_effects_match(out: &ReduceOutput) {
    let from_events: Vec<_> = out
        .events
        .iter()
        .filter(|e| matches!(e.event, DomainEvent::FsrsUpdated { .. }))
        .map(|e| e.seq)
        .collect();
    let from_effects: Vec<_> = out
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::PersistVaultMutation {
                mutation: VaultMutation::ApplyFsrsUpdate { seq, .. },
            } => Some(*seq),
            _ => None,
        })
        .collect();
    assert_eq!(
        from_events, from_effects,
        "one FSRS mutation per FsrsUpdated"
    );
}

pub fn assert_json_replay(log: &[EventEnvelope], state: &SessionState) {
    let replayed = SessionState::replay(log).expect("log must replay");
    assert_eq!(&replayed, state);
    let json = serde_json::to_string(log).unwrap();
    let decoded: Vec<EventEnvelope> = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, log, "events survive a JSON round trip");
    let replayed = SessionState::replay(&decoded).expect("decoded log must replay");
    assert_eq!(
        &replayed, state,
        "replay after a JSON round trip must equal the reducer state"
    );
}

pub struct StartConfig {
    pub session_id: String,
    pub curriculum: MappedCurriculum,
    pub target_level: MasteryLevel,
    pub reveal_threshold: u8,
    pub allow_code_exercises: bool,
    pub scheduler: SchedulerConfig,
    pub source_ids: Vec<SourceId>,
    pub source_scopes: Vec<SourceScope>,
    pub now: DateTime<Utc>,
    pub tick_minutes: i64,
}

impl Default for StartConfig {
    fn default() -> Self {
        Self {
            session_id: "sess-1".into(),
            curriculum: chain_curriculum(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            allow_code_exercises: true,
            scheduler: SchedulerConfig::default(),
            source_ids: Vec::new(),
            source_scopes: Vec::new(),
            now: t0(),
            tick_minutes: 0,
        }
    }
}

/// Drives `reduce` like the runtime: keeps the event log, mirrors vault mutations into the DAG,
/// advances the clock on request, and checks after every step that replay matches reducer state.
pub struct StudyHarness {
    pub state: SessionState,
    pub dag: SkillDag,
    pub log: Vec<EventEnvelope>,
    pub now: DateTime<Utc>,
    pub last: ReduceOutput,
    /// Authored effects the reducer emitted, in order: "flaw", "sandbox", "excerpt".
    pub authored: Vec<&'static str>,
    pub tick_minutes: i64,
    pub check_replay: bool,
}

impl StudyHarness {
    /// Runs `StartTrack -> CurriculumMapped -> Diagnostic` and stops in `PlacementReview`.
    pub fn start_with(cfg: StartConfig, seed_dag: impl FnOnce(&mut SkillDag)) -> Self {
        let empty = SkillDag::new();
        let out = reduce(
            None,
            &empty,
            EngineInput::Command(Command::StartTrack {
                session_id: sess_id(&cfg.session_id),
                topic_prompt: cfg.curriculum.title.clone(),
                target_level: cfg.target_level,
                reveal_threshold: cfg.reveal_threshold,
                ambiguous_intent: false,
                allow_code_exercises: cfg.allow_code_exercises,
                scheduler: cfg.scheduler,
                source_ids: cfg.source_ids,
                topic_id: None,
                source_scopes: cfg.source_scopes,
                parent_topic: None,
            }),
            cfg.now,
        )
        .unwrap();
        let mut dag = dag_from(&cfg.curriculum, cfg.target_level);
        seed_dag(&mut dag);
        let mut h = Self {
            state: out.state.clone(),
            dag: empty,
            log: out.events.clone(),
            now: cfg.now,
            last: out,
            authored: Vec::new(),
            tick_minutes: cfg.tick_minutes,
            check_replay: true,
        };
        h.runtime(RuntimeEvent::CurriculumMapped {
            curriculum: cfg.curriculum,
        });
        h.dag = dag;
        h.opener_with("What does a Raft term number represent?");
        for _ in 0..h.state.diagnostic_target_turns {
            h.submit(30);
            h.tutor(tutor_turn(
                Some(verdict_with_kind(
                    VerdictKind::Incorrect,
                    CheckKind::Prediction,
                )),
                "Next diagnostic question?",
            ));
        }
        assert_eq!(h.state.phase, TrackPhase::PlacementReview);
        h
    }

    pub fn start(
        target_level: MasteryLevel,
        scheduler: SchedulerConfig,
        seed_dag: impl FnOnce(&mut SkillDag),
    ) -> Self {
        Self::start_with(
            StartConfig {
                session_id: "pacer-session".into(),
                target_level,
                scheduler,
                ..StartConfig::default()
            },
            seed_dag,
        )
    }

    /// Runs through diagnostic and placement confirmation, leaving the opening deep-study tutor
    /// turn owed.
    pub fn placement_confirmed(target_level: MasteryLevel) -> Self {
        let mut h = Self::start(target_level, SchedulerConfig::default(), |_| {});
        h.confirm(None);
        assert_eq!(h.state.phase, TrackPhase::DeepStudySession);
        h
    }

    /// Runs through placement confirmation and the opening deep-study question, leaving the
    /// session idle in `DeepStudySession`.
    pub fn deep_study(target_level: MasteryLevel) -> Self {
        let mut h = Self::placement_confirmed(target_level);
        h.opener_with("Why does a candidate bump its term?");
        assert!(!h.state.awaiting_tutor_turn);
        h
    }

    pub fn try_run(&mut self, input: EngineInput) -> Result<ReduceOutput, EngineError> {
        if self.tick_minutes > 0 {
            self.now += Duration::minutes(self.tick_minutes);
        }
        let out = reduce(Some(&self.state), &self.dag, input, self.now)?;
        self.log.extend(out.events.clone());
        self.state = out.state.clone();
        apply_mutations(&mut self.dag, &out.effects);
        assert_fsrs_effects_match(&out);
        if let Some(effect) = out.effects.iter().find(|e| {
            matches!(
                e,
                Effect::InvokeTutorAgent {
                    attempt: 1,
                    validation_feedback: None,
                    ..
                }
            )
        }) {
            assert_eq!(
                *effect,
                intersect_engine::tutor_effect(&self.state, None, 0)
            );
        }
        if self.state.surprise.is_some() {
            assert_ne!(
                self.state.active_view.header.turn_mode,
                TurnMode::SurpriseReview
            );
        }
        assert!(self.state.repair_stack.len() <= intersect_engine::MAX_REPAIR_DEPTH);
        for effect in &out.effects {
            match effect {
                Effect::AuthorArtifact { .. } => self.authored.push("flaw"),
                Effect::AuthorSandboxExercise { .. } => self.authored.push("sandbox"),
                Effect::AuthorExcerptInterrogation { .. } => self.authored.push("excerpt"),
                _ => {}
            }
        }
        self.last = out.clone();
        if self.check_replay {
            let replayed = SessionState::replay(&self.log).expect("log must replay");
            assert_eq!(replayed, self.state, "replay must equal the reducer state");
        }
        Ok(out)
    }

    pub fn run(&mut self, input: EngineInput) -> ReduceOutput {
        self.try_run(input).expect("reduce must accept the input")
    }

    pub fn try_cmd(&mut self, command: Command) -> Result<ReduceOutput, EngineError> {
        self.try_run(EngineInput::Command(command))
    }

    pub fn cmd(&mut self, command: Command) -> ReduceOutput {
        self.run(EngineInput::Command(command))
    }

    pub fn try_runtime(&mut self, event: RuntimeEvent) -> Result<ReduceOutput, EngineError> {
        self.try_run(EngineInput::Runtime(event))
    }

    pub fn runtime(&mut self, event: RuntimeEvent) -> ReduceOutput {
        self.run(EngineInput::Runtime(event))
    }

    pub fn later(&mut self, days: i64) {
        self.now += Duration::days(days);
    }

    pub fn confirm(&mut self, focus: Option<&str>) -> ReduceOutput {
        self.cmd(Command::ConfirmPlacement {
            override_focus: focus.map(sid),
        })
    }

    pub fn submit(&mut self, confidence: u8) -> ReduceOutput {
        self.submit_answer("a considered answer", confidence)
    }

    pub fn submit_answer(&mut self, answer: &str, confidence: u8) -> ReduceOutput {
        self.submit_raw(prompt_submission(answer, confidence))
    }

    pub fn submit_raw(&mut self, submission: UserSubmission) -> ReduceOutput {
        self.cmd(Command::SubmitAnswer { submission })
    }

    pub fn tutor(&mut self, output: TutorTurnOutput) -> ReduceOutput {
        self.runtime(RuntimeEvent::TutorTurnGenerated {
            output: Box::new(output),
        })
    }

    pub fn opener(&mut self) -> ReduceOutput {
        self.opener_with("Here is your next question.")
    }

    pub fn opener_with(&mut self, question: &str) -> ReduceOutput {
        self.tutor(opener(question))
    }

    pub fn answer(&mut self, kind: VerdictKind, confidence: u8) -> ReduceOutput {
        self.answer_with(verdict(kind), confidence)
    }

    pub fn answer_with(&mut self, v: AssessmentVerdict, confidence: u8) -> ReduceOutput {
        self.submit(confidence);
        self.tutor(tutor_turn(Some(v), "And the follow-up question?"))
    }

    pub fn view_header(&self) -> &WorkspaceHeader {
        &self.state.active_view.header
    }

    pub fn debrief(&self) -> &DebriefSummary {
        match &self.state.active_view.surface {
            SemanticSurface::SessionDebriefSurface {
                debrief,
                track_completed,
            } => {
                assert!(
                    !track_completed,
                    "a block debrief does not complete the track"
                );
                debrief
            }
            other => panic!("expected a block debrief, got {other:?}"),
        }
    }

    pub fn assert_json_replays(&self) {
        assert_json_replay(&self.log, &self.state);
    }
}
