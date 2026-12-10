//! A standalone review session must survive a pause. Resuming replays its `.events.jsonl`
//! and finishes with the same FSRS ratings and outcomes as an uninterrupted run.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use chrono::{Duration, Utc};
use common::{JsonSession, good_answer as cli_answer, next_command};
use intersect_agents::MockLlmProvider;
use intersect_cli::ReviewRuntime;
use intersect_domain::{
    Command, ConfidencePct, DomainEvent, FsrsRating, FsrsState, MasteryLevel, ReviewCredit,
    SessionId, Subskill, SubskillId, Topic, TopicId, TrackPhase, UserSubmission,
};
use intersect_memory::VaultStore;
use tempfile::TempDir;

fn answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum invariant".into(),
            final_answer: "a confident answer".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    }
}

/// Four due skills in one topic, all reviewed at a fixed past timestamp so two vaults start
/// from identical FSRS state.
fn seed_vault(path: &Path, reviewed_at: chrono::DateTime<Utc>) {
    let vault = VaultStore::open_without_reconcile(path).unwrap();
    let topic_id = TopicId::new("raft-consensus").unwrap();
    let ids: Vec<SubskillId> = ["terms", "election", "replication", "commit"]
        .iter()
        .map(|s| SubskillId::new(*s).unwrap())
        .collect();

    vault
        .save_topic(&Topic {
            id: topic_id.clone(),
            title: "Raft Consensus".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: ids.clone(),
            parent_topic: None,
            overview_markdown: "# Raft Consensus\n".into(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: false,
            study_language: Default::default(),
        })
        .unwrap();

    for id in &ids {
        vault
            .save_subskill(&Subskill {
                id: id.clone(),
                title: id.as_str().to_owned(),
                topics: vec![topic_id.clone()],
                mastery_level: MasteryLevel::INDEPENDENT,
                target_level: MasteryLevel::INDEPENDENT,
                prerequisites: Vec::new(),
                prerequisite_weights: BTreeMap::new(),
                fsrs: FsrsState {
                    stability: 5.0,
                    difficulty: 5.0,
                    last_reviewed: Some(reviewed_at),
                    due: Some(reviewed_at + Duration::days(1)),
                },
                evidence_at_current_level: Vec::new(),
                last_applied_events: BTreeMap::new(),
                notes_markdown: String::new(),
                source_anchors: Vec::new(),
            })
            .unwrap();
    }
}

/// Explicit FSRS reviews from the session log, in order.
fn explicit_reviews(path: &Path, session_id: &SessionId) -> Vec<(SubskillId, FsrsRating)> {
    let vault = VaultStore::open_without_reconcile(path).unwrap();
    vault
        .load_session_events(session_id)
        .unwrap()
        .into_iter()
        .filter_map(|env| match env.event {
            DomainEvent::FsrsUpdated {
                subskill_id,
                credit: ReviewCredit::Explicit { rating },
                ..
            } => Some((subskill_id, rating)),
            _ => None,
        })
        .collect()
}

fn fsrs_snapshot(path: &Path) -> BTreeMap<String, (f64, f64)> {
    let vault = VaultStore::open_without_reconcile(path).unwrap();
    vault
        .load_dag()
        .unwrap()
        .subskills
        .into_iter()
        .map(|(id, sub)| {
            (
                id.as_str().to_owned(),
                (sub.fsrs.stability, sub.fsrs.difficulty),
            )
        })
        .collect()
}

/// Runs one review to completion. With `pause_after`, answers that many items, pauses, and
/// resumes from the event log before finishing.
async fn run_review(
    path: &Path,
    pause_after: Option<usize>,
) -> (SessionId, Vec<(SubskillId, FsrsRating)>) {
    let provider = Arc::new(MockLlmProvider::new());
    let vault = VaultStore::open(path).unwrap();
    let mut rt = ReviewRuntime::start(vault, provider.clone(), false, None)
        .await
        .unwrap();
    let session_id = rt.session_id().clone();

    if let Some(n) = pause_after {
        for _ in 0..n {
            assert!(!rt.is_complete(), "pause point must be mid-queue");
            rt.dispatch(answer()).await.unwrap();
        }
        assert!(
            !rt.is_complete(),
            "pause point must leave work in the queue"
        );
        rt.dispatch(Command::PauseSession).await.unwrap();
        rt.shutdown().await;
        drop(rt);

        let vault = VaultStore::open(path).unwrap();
        rt = ReviewRuntime::resume_with_model(vault, provider, session_id.clone(), None)
            .await
            .unwrap();
    }

    while !rt.is_complete() {
        rt.dispatch(answer()).await.unwrap();
    }
    rt.shutdown().await;

    let reviews = explicit_reviews(path, &session_id);
    (session_id, reviews)
}

#[tokio::test]
async fn paused_review_resumes_from_its_log_and_matches_an_uninterrupted_run() {
    let uninterrupted = TempDir::new().unwrap();
    let paused = TempDir::new().unwrap();
    let reviewed_at = Utc::now() - Duration::days(30);
    seed_vault(uninterrupted.path(), reviewed_at);
    seed_vault(paused.path(), reviewed_at);

    let (_, straight) = run_review(uninterrupted.path(), None).await;
    let (session_id, resumed) = run_review(paused.path(), Some(1)).await;

    assert_eq!(straight.len(), 4, "every due skill was reviewed once");
    assert_eq!(
        resumed, straight,
        "the paused and resumed run records the same explicit ratings in the same order"
    );

    // The resumed log is complete and contiguous, ending with its debrief.
    let vault = VaultStore::open_without_reconcile(paused.path()).unwrap();
    let events = vault.load_session_events(&session_id).unwrap();
    assert!(matches!(
        events.last().map(|e| &e.event),
        Some(DomainEvent::ReviewSessionCompleted { .. })
    ));
    for (i, env) in events.iter().enumerate() {
        assert_eq!(env.seq.as_u64(), (i + 1) as u64);
    }

    // Final spaced-repetition state agrees with the uninterrupted run.
    let a = fsrs_snapshot(uninterrupted.path());
    let b = fsrs_snapshot(paused.path());
    for (id, (sa, da)) in &a {
        let (sb, db) = b[id];
        let tolerance = 1e-6 * sa.abs().max(1.0);
        assert!(
            (sa - sb).abs() < tolerance && (da - db).abs() < 1e-6,
            "FSRS drift on {id}: {sa}/{da} vs {sb}/{db}"
        );
    }
}

#[test]
fn cli_resume_routes_rev_sessions_to_the_review_runtime() {
    let tmp = TempDir::new().unwrap();
    seed_vault(tmp.path(), Utc::now() - Duration::days(30));

    let mut session = JsonSession::spawn(tmp.path(), &["review"]);
    let session_id = session.first.session_id();
    assert!(
        session_id.starts_with("rev-"),
        "a review session id is rev-prefixed"
    );
    session.send(&cli_answer());
    session.send(&Command::PauseSession);
    session.finish();

    // `intersect resume <rev-...>` reopens the review log instead of a study session.
    let mut resumed = JsonSession::spawn(tmp.path(), &["resume", session_id.as_str()]);
    let mut last = resumed.first.clone();
    while last.view.header.phase != TrackPhase::Completed {
        last = resumed.send(&next_command(&last.view));
    }
    resumed.finish();
}
