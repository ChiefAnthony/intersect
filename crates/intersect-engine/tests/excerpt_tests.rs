mod common;

use common::{
    StartConfig, StudyHarness, excerpt_artifact, flat_curriculum, flaw_artifact, flaw_submission,
    prompt_submission, src as source, tutor_turn, verdict_with_kind,
};
use intersect_domain::{
    CheckKind, DomainEvent, Effect, MasteryLevel, RuntimeEvent, SemanticSurface, SourceId,
    SourceScope, VerdictKind,
};
use intersect_engine::{EngineError, SessionState, pacer};

fn setup(source_ids: Vec<SourceId>) -> StudyHarness {
    setup_full(source_ids, Vec::new(), true)
}

fn setup_full(
    source_ids: Vec<SourceId>,
    source_scopes: Vec<SourceScope>,
    allow_code_exercises: bool,
) -> StudyHarness {
    let ids = ["raft-1", "raft-2", "raft-3", "raft-4"];
    let mut h = StudyHarness::start_with(
        StartConfig {
            session_id: "sess-excerpt01".into(),
            curriculum: flat_curriculum(
                "raft-consensus",
                "Raft Consensus",
                &ids,
                source_ids.clone(),
            ),
            allow_code_exercises,
            source_ids,
            source_scopes,
            ..StartConfig::default()
        },
        |dag| {
            for s in dag.subskills.values_mut() {
                s.mastery_level = MasteryLevel::GUIDED;
            }
        },
    );
    h.confirm(None);
    h.opener_with("Ready to practice Raft?");
    h
}

/// Runs one assessed FrontierClimb turn and returns its effects.
fn assessed_turn(h: &mut StudyHarness) -> Vec<Effect> {
    let submission = if h.state.pending_flaw_key.is_some() {
        flaw_submission(3, 3)
    } else {
        prompt_submission("a majority agrees", 90)
    };
    h.submit_raw(submission);
    let effects = h
        .tutor(tutor_turn(
            Some(verdict_with_kind(
                VerdictKind::Correct,
                CheckKind::Prediction,
            )),
            "What does quorum intersection guarantee?",
        ))
        .effects;

    // A FlawSpotter effect must be presented before the next submission, because the committed
    // view is a transition that owes the learner an authored card. Excerpts are left to the test
    // so it can assert the cadence reset itself.
    if has_flaw_effect(&effects) {
        h.runtime(RuntimeEvent::ArtifactAuthored {
            artifact: flaw_artifact(),
        });
    } else if h.state.awaiting_tutor_turn {
        h.opener();
    }
    effects
}

fn has_excerpt_effect(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::AuthorExcerptInterrogation { .. }))
}

fn has_flaw_effect(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::AuthorArtifact { .. }))
}

fn has_sandbox_effect(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::AuthorSandboxExercise { .. }))
}

#[test]
fn authored_surface_cooldown_is_symmetric_across_all_three_surfaces() {
    let guided = MasteryLevel::GUIDED;
    assert!(!pacer::excerpt_interrogation_due(true, guided, 10, 10, 0));
    assert!(!pacer::excerpt_interrogation_due(true, guided, 10, 0, 10));
    assert!(!pacer::flaw_spotter_due(true, guided, 10, 10, 0));
    assert!(!pacer::flaw_spotter_due(true, guided, 10, 0, 10));
    assert!(!pacer::sandbox_exercise_due(true, guided, 10, 10, 0));
    assert!(!pacer::sandbox_exercise_due(true, guided, 10, 0, 10));
    assert!(pacer::excerpt_interrogation_due(true, guided, 10, 2, 2));
    assert!(pacer::flaw_spotter_due(true, guided, 10, 2, 2));
    assert!(pacer::sandbox_exercise_due(true, guided, 10, 2, 2));
    assert!(!pacer::excerpt_interrogation_due(false, guided, 10, 10, 10));
    assert!(!pacer::excerpt_interrogation_due(
        true,
        MasteryLevel::NOVICE,
        10,
        10,
        10
    ));
    assert!(!pacer::excerpt_interrogation_due(true, guided, 2, 10, 10));
}

#[test]
fn sourced_sessions_schedule_excerpt_after_three_frontier_turns() {
    let mut h = setup(vec![source("src-raft")]);
    assert_eq!(h.state.source_ids, vec![source("src-raft")]);

    assert!(!has_excerpt_effect(&assessed_turn(&mut h)));
    assert!(!has_excerpt_effect(&assessed_turn(&mut h)));
    let third = assessed_turn(&mut h);
    assert!(
        has_excerpt_effect(&third),
        "third assessed frontier turn should schedule an excerpt interrogation"
    );
    assert!(third.iter().any(|effect| matches!(
        effect,
        Effect::AuthorExcerptInterrogation { source_ids, .. } if source_ids == &vec![source("src-raft")]
    )));
}

#[test]
fn prose_book_session_schedules_excerpt_but_never_code_exercises() {
    let mut h = setup_full(vec![source("book")], Vec::new(), false);
    assert!(!h.state.allow_code_exercises);

    let mut saw_excerpt = false;
    for _ in 0..3 {
        let effects = assessed_turn(&mut h);
        assert!(
            !has_flaw_effect(&effects),
            "a prose-only book must never schedule a FlawSpotter"
        );
        assert!(
            !has_sandbox_effect(&effects),
            "a prose-only book must never schedule a SandboxExercise"
        );
        saw_excerpt |= has_excerpt_effect(&effects);
    }
    assert!(
        saw_excerpt,
        "a prose-only book still schedules an excerpt interrogation"
    );
}

#[test]
fn sourced_scopes_reach_excerpt_effects_and_survive_replay() {
    let scope = SourceScope {
        source_id: source("src-raft"),
        source_content_hash: "hash-raft".into(),
        section_indices: vec![1],
        page_start: Some(3),
        page_end: Some(5),
    };
    let mut h = setup_full(Vec::new(), vec![scope.clone()], true);
    assert_eq!(h.state.source_ids, vec![source("src-raft")]);
    assert_eq!(h.state.source_scopes, vec![scope.clone()]);

    let mut scheduled_scopes = None;
    for _ in 0..3 {
        let effects = assessed_turn(&mut h);
        if let Some(scopes) = effects.iter().find_map(|effect| match effect {
            Effect::AuthorExcerptInterrogation { source_scopes, .. } => Some(source_scopes.clone()),
            _ => None,
        }) {
            scheduled_scopes = Some(scopes);
        }
    }
    assert_eq!(scheduled_scopes, Some(vec![scope.clone()]));

    let replayed = SessionState::replay(&h.log).unwrap();
    assert_eq!(replayed.source_scopes, vec![scope]);
    assert_eq!(replayed.parent_topic, None);
}

#[test]
fn unsourced_sessions_never_schedule_excerpt_interrogation() {
    let mut h = setup(Vec::new());
    let mut scheduled_excerpt = false;
    let mut scheduled_flaw = false;
    for _ in 0..6 {
        let effects = assessed_turn(&mut h);
        scheduled_excerpt |= has_excerpt_effect(&effects);
        scheduled_flaw |= has_flaw_effect(&effects);
        if scheduled_flaw {
            break;
        }
    }
    assert!(!scheduled_excerpt);
    assert!(
        scheduled_flaw,
        "unsourced sessions must keep the M1-M5 FlawSpotter cadence"
    );
}

#[test]
fn presenting_an_excerpt_resets_the_interval_and_replays_identically() {
    let mut h = setup(vec![source("src-raft")]);
    for _ in 0..3 {
        assessed_turn(&mut h);
    }
    assert_eq!(h.state.pacer.turns_since_excerpt, 3);

    let artifact = excerpt_artifact();
    let out = h.runtime(RuntimeEvent::ExcerptInterrogationAuthored {
        artifact: artifact.clone(),
    });
    assert!(out.events.iter().any(|envelope| matches!(
        &envelope.event,
        DomainEvent::ExcerptInterrogationPresented { artifact: presented, .. }
            if presented == &artifact
    )));
    assert!(
        out.effects
            .iter()
            .any(|effect| matches!(effect, Effect::UpdateUiSurface { .. }))
    );
    match &h.state.active_view.surface {
        SemanticSurface::ExcerptInterrogationSurface {
            citation,
            highlighted_anchor,
            question,
            ..
        } => {
            assert_eq!(citation, &artifact.citation);
            assert_eq!(highlighted_anchor, &artifact.highlighted_anchor);
            assert_eq!(question, &artifact.question);
        }
        other => panic!("expected ExcerptInterrogationSurface, got {other:?}"),
    }
    assert_eq!(h.state.pacer.turns_since_excerpt, 0);
    assert_eq!(h.state.pending_excerpt.as_ref(), Some(&artifact));
    let view_json = serde_json::to_string(&h.state.active_view).unwrap();
    assert!(!view_json.contains(&artifact.grounding_rubric));
    assert!(!view_json.contains("grounding_rubric"));

    let replayed = SessionState::replay(&h.log).unwrap();
    assert_eq!(replayed, h.state);
    assert_eq!(replayed.pending_excerpt.as_ref(), Some(&artifact));
}

#[test]
fn excerpt_authoring_rejects_bad_anchors_and_multi_question_output() {
    let mut h = setup(vec![source("src-raft")]);

    let mut bad_anchor = excerpt_artifact();
    bad_anchor.highlighted_anchor = "not in the excerpt".into();
    let err = h
        .try_runtime(RuntimeEvent::ExcerptInterrogationAuthored {
            artifact: bad_anchor,
        })
        .unwrap_err();
    assert!(matches!(err, EngineError::InvalidArtifact(_)), "{err}");

    let mut multi_question = excerpt_artifact();
    multi_question.question = "Why a majority? What breaks without it?".into();
    let err = h
        .try_runtime(RuntimeEvent::ExcerptInterrogationAuthored {
            artifact: multi_question,
        })
        .unwrap_err();
    assert!(matches!(err, EngineError::Validation(_)), "{err}");

    let mut empty_rubric = excerpt_artifact();
    empty_rubric.grounding_rubric.clear();
    let err = h
        .try_runtime(RuntimeEvent::ExcerptInterrogationAuthored {
            artifact: empty_rubric,
        })
        .unwrap_err();
    assert!(matches!(err, EngineError::InvalidArtifact(_)), "{err}");
}
