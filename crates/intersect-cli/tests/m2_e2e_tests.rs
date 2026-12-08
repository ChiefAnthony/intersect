//! End-to-end M2 flows through the real binary (`--json --mock`) on a tempdir vault.

mod common;

use std::collections::BTreeSet;
use std::fs;

use chrono::{DateTime, Utc};
use common::*;
use intersect_domain::{
    CaptureStatus, Command, DomainEvent, SemanticSurface, SessionStage, TopicId, TrackPhase,
    TurnMode,
};
use intersect_memory::{SqliteIndex, VaultStore};
use serde_json::Value;
use tempfile::TempDir;

fn stages(frames: &[Frame]) -> Vec<SessionStage> {
    let mut seen: Vec<SessionStage> = Vec::new();
    for f in frames {
        let stage = f.view.header.stage;
        if seen.last() != Some(&stage) {
            seen.push(stage);
        }
    }
    seen
}

/// Starts `topic` and drives it to the first block debrief.
fn first_block(tmp: &TempDir, topic: &str) -> (JsonSession, Vec<Frame>) {
    let mut session = JsonSession::spawn(tmp.path(), &["start", topic]);
    let first = session.first.clone();
    let frames = drive_to_debrief(&mut session, first, 120);
    (session, frames)
}

fn session_events(vault: &VaultStore, sid: &str) -> Vec<DomainEvent> {
    vault
        .load_session_events(&intersect_domain::SessionId::new(sid).unwrap())
        .unwrap()
        .into_iter()
        .map(|e| e.event)
        .collect()
}

#[test]
fn full_block_walks_every_stage_and_takes_a_flaw_spotter_submission() {
    let tmp = TempDir::new().unwrap();
    let (mut session, block1) = first_block(&tmp, "Raft Consensus");
    let sid = block1[0].session_id();

    // Block 1 has nothing due, so it opens on FrontierClimb and ends in synthesis, then debrief.
    let seen1 = stages(&block1);
    assert!(!seen1.contains(&SessionStage::ColdRecall), "{seen1:?}");
    assert!(seen1.contains(&SessionStage::FrontierClimb));
    assert!(seen1.contains(&SessionStage::CompressedSynthesis));
    assert_eq!(seen1.last(), Some(&SessionStage::Debrief));

    // A FlawSpotter frame appeared, and the frame after our span submission is a normal turn.
    let at = block1
        .iter()
        .position(|f| surface_kind(&f.view) == "flaw_spotter")
        .expect("a FlawSpotter frame in the block");
    match &block1[at].view.surface {
        SemanticSurface::FlawSpotterSurface {
            numbered_artifact,
            prompt_question,
            ..
        } => {
            assert!(numbered_artifact.starts_with("1: "));
            assert!(!prompt_question.is_empty());
        }
        other => panic!("unexpected surface {other:?}"),
    }
    assert_eq!(surface_kind(&block1[at + 1].view), "prompt");
    // The answer key must not leak through the frame the learner sees.
    let flaw_frame = block1[at].raw.to_string();
    assert!(!flaw_frame.contains("answer_explanation") && !flaw_frame.contains("flaw_spans"));

    // The submission and the key are in the event log.
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let events = session_events(&vault, &sid);
    assert!(events.iter().any(|e| matches!(
        e,
        DomainEvent::LearnerSubmitted {
            submission: intersect_domain::UserSubmission::FlawSpotter { .. },
            ..
        }
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DomainEvent::FlawSpotterPresented { .. }))
    );

    // End the block, let the skills decay, and come back: block 2 opens on cold recall.
    let parked = session.send(&Command::EndBlock);
    assert!(parked.view.header.paused);
    session.finish();
    backdate_fsrs(&vault, 90);

    let mut resumed = JsonSession::spawn(tmp.path(), &["resume", &sid]);
    assert!(is_block_debrief(&resumed.first.view));
    let started = resumed.send(&Command::StartNextBlock);
    assert_eq!(started.view.header.stage, SessionStage::ColdRecall);
    assert_eq!(started.view.header.turn_mode, TurnMode::Normal);
    let block2 = drive_to_debrief(&mut resumed, started, 120);
    let seen2 = stages(&block2);
    assert_eq!(
        seen2,
        vec![
            SessionStage::ColdRecall,
            SessionStage::FrontierClimb,
            SessionStage::CompressedSynthesis,
            SessionStage::Debrief,
        ],
        "block 2 must traverse all four stages in order"
    );

    // A stealth surprise review never shows in what the learner sees.
    for f in block1.iter().chain(&block2) {
        assert_ne!(f.view.header.turn_mode, TurnMode::SurpriseReview);
    }

    // The block debrief reports its work and offers the next actions.
    let last = block2.last().unwrap();
    match &last.view.surface {
        SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed,
        } => {
            assert!(!track_completed);
            assert!(!debrief.summary_markdown.is_empty());
        }
        other => panic!("expected a debrief, got {other:?}"),
    }
    assert!(last.raw["pending_captures"].is_array());
    let ended = resumed.send(&Command::EndBlock);
    assert!(ended.view.header.paused);
    resumed.finish();
}

#[test]
fn beliefs_are_written_one_per_file_reload_and_do_not_duplicate_on_a_rerun() {
    let tmp = TempDir::new().unwrap();
    let (mut session, frames) = first_block(&tmp, "Raft Consensus");
    session.send(&Command::EndBlock);
    session.finish();
    assert!(frames.len() > 10);

    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let files = |vault: &VaultStore| -> BTreeSet<String> {
        fs::read_dir(vault.beliefs_dir())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".md"))
            .collect()
    };
    let before = files(&vault);
    assert!(!before.is_empty(), "the worker must write beliefs/*.md");
    let loaded = vault.load_beliefs().unwrap();
    assert_eq!(
        loaded.len(),
        before.len(),
        "every file reloads as one belief"
    );
    for belief in &loaded {
        assert!(before.contains(&format!("{}.md", belief.id)));
        assert!(!belief.proposition.is_empty());
    }

    // The same answers against the same topic converge on the same belief ids.
    let (mut again, _) = first_block(&tmp, "Raft Consensus");
    again.send(&Command::EndBlock);
    again.finish();
    assert_eq!(files(&vault), before);
    assert_eq!(vault.load_beliefs().unwrap().len(), loaded.len());

    // The index agrees.
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(index.belief_count().unwrap(), loaded.len());
}

#[test]
fn assessed_turns_leave_fsrs_state_in_the_vault_and_the_index_agrees() {
    let tmp = TempDir::new().unwrap();
    let (mut session, _) = first_block(&tmp, "Raft Consensus");
    session.send(&Command::EndBlock);
    session.finish();

    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let dag = vault.load_dag().unwrap();
    let reviewed: Vec<_> = dag
        .subskills
        .values()
        .filter(|s| s.fsrs.stability > 0.0)
        .collect();
    assert!(
        !reviewed.is_empty(),
        "assessed turns must update FSRS state"
    );
    for sub in &reviewed {
        assert!(sub.fsrs.last_reviewed.is_some() && sub.fsrs.due.is_some());
        assert!(sub.fsrs.due > sub.fsrs.last_reviewed);
        // The frontmatter on disk carries it, not only the loaded copy.
        let raw = fs::read_to_string(vault.subskill_path(&sub.id)).unwrap();
        assert!(
            raw.contains("stability:") && raw.contains("last_reviewed:"),
            "{raw}"
        );
    }

    // `fsrs_due` in the index matches the files, so the review queue sees the same skills.
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let far_future = Utc::now() + chrono::Duration::days(3650);
    let due_in_index: BTreeSet<_> = index
        .due_subskills(far_future, 100)
        .unwrap()
        .into_iter()
        .collect();
    let due_in_files: BTreeSet<_> = reviewed.iter().map(|s| s.id.clone()).collect();
    assert_eq!(due_in_index, due_in_files);
    for sub in &reviewed {
        let text = index.subskill_due(&sub.id).unwrap().expect("indexed due");
        let indexed: DateTime<Utc> = text.parse().unwrap();
        assert_eq!(indexed, sub.fsrs.due.unwrap());
    }
}

#[test]
fn review_quick_with_due_items_completes_with_a_debrief_and_updates_fsrs() {
    let tmp = TempDir::new().unwrap();
    let (mut session, _) = first_block(&tmp, "Raft Consensus");
    session.send(&Command::EndBlock);
    session.finish();
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    backdate_fsrs(&vault, 60);
    let before = vault.load_dag().unwrap();
    let due_ids: Vec<_> = before
        .subskills
        .values()
        .filter(|s| s.fsrs.stability > 0.0)
        .map(|s| s.id.clone())
        .collect();
    assert!(!due_ids.is_empty());

    let mut review = JsonSession::spawn(tmp.path(), &["review", "--quick"]);
    let rev_id = review.first.session_id();
    assert!(rev_id.starts_with("rev-") && rev_id.len() == 12, "{rev_id}");
    assert_eq!(review.first.view.header.phase, TrackPhase::Review);

    let mut frame = review.first.clone();
    let mut asked = 0;
    while frame.view.header.phase != TrackPhase::Completed {
        assert_eq!(surface_kind(&frame.view), "prompt", "{:?}", frame.view);
        frame = review.send(&good_answer());
        asked += 1;
        assert!(asked < 40, "review never completed");
    }
    match &frame.view.surface {
        SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed,
        } => {
            assert!(!track_completed);
            assert!(
                debrief.summary_markdown.starts_with("Reviewed"),
                "{debrief:?}"
            );
        }
        other => panic!("review must end on a debrief, got {other:?}"),
    }
    review.finish();

    // FSRS moved forward for the reviewed skills.
    let after = vault.load_dag().unwrap();
    let mut moved = 0;
    for id in &due_ids {
        let (b, a) = (&before.subskills[id].fsrs, &after.subskills[id].fsrs);
        if a.last_reviewed > b.last_reviewed && a.due > b.due {
            moved += 1;
        }
    }
    assert!(moved >= 1, "no reviewed skill advanced its FSRS clock");

    // The review has its own log, which a study resume never mistakes for a session.
    let events = session_events(&vault, &rev_id);
    assert!(matches!(
        events[0],
        DomainEvent::ReviewSessionStarted { quick: true, .. }
    ));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, DomainEvent::ReviewSessionCompleted { .. }))
    );
    assert!(
        vault
            .session_debrief_path(&intersect_domain::SessionId::new(&rev_id).unwrap())
            .exists()
    );
    let latest = intersect_cli::SessionRuntime::find_latest_session(&vault, None).unwrap();
    assert_ne!(latest.as_str(), rev_id);
}

#[test]
fn review_with_nothing_due_completes_immediately() {
    let tmp = TempDir::new().unwrap();
    let review = JsonSession::spawn(tmp.path(), &["review", "--quick"]);
    assert_eq!(review.first.view.header.phase, TrackPhase::Completed);
    match &review.first.view.surface {
        SemanticSurface::SessionDebriefSurface { debrief, .. } => {
            assert!(debrief.summary_markdown.contains("Nothing is due"));
        }
        other => panic!("expected a debrief, got {other:?}"),
    }
    review.finish();
}

fn run_capture(tmp: &TempDir, args: &[&str]) -> Value {
    let out = std::process::Command::new(BIN)
        .arg("--vault")
        .arg(tmp.path())
        .args(["--json", "capture"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn capture_then_start_capture_marks_it_mapped() {
    let tmp = TempDir::new().unwrap();
    let out = run_capture(
        &tmp,
        &["Paxos quorums", "--source", "notes/consensus.md:42"],
    );
    assert_eq!(out["status"], "captured");
    let id = out["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("paxos-quorums-"), "{id}");

    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let item = vault
        .load_capture(&intersect_domain::CaptureId::new(&id).unwrap())
        .unwrap();
    assert_eq!(item.status, CaptureStatus::Pending);
    let source = item.source.unwrap();
    assert_eq!(
        (source.path.as_str(), source.line),
        ("notes/consensus.md", Some(42))
    );
    assert_eq!(
        SqliteIndex::open_or_rebuild(&vault)
            .unwrap()
            .capture_count()
            .unwrap(),
        1
    );

    // The block debrief of an unrelated session lists it as pending.
    let (mut other, frames) = {
        let mut s = JsonSession::spawn(tmp.path(), &["start", "Raft Consensus"]);
        let first = s.first.clone();
        let frames = drive_to_debrief(&mut s, first, 120);
        (s, frames)
    };
    let pending = frames.last().unwrap().raw["pending_captures"].clone();
    assert_eq!(pending[0]["id"], id.as_str());
    other.send(&Command::EndBlock);
    other.finish();

    // Starting from the capture uses its concept as the topic and maps it.
    let start = JsonSession::spawn(tmp.path(), &["start", "--capture", &id]);
    let expected_topic = TopicId::from_title("Paxos quorums").unwrap();
    assert_eq!(
        start.first.view.header.topic_id.as_ref(),
        Some(&expected_topic)
    );
    start.finish();
    let mapped = vault
        .load_capture(&intersect_domain::CaptureId::new(&id).unwrap())
        .unwrap();
    assert_eq!(
        mapped.status,
        CaptureStatus::Mapped {
            topic_id: expected_topic
        }
    );
    // A mapped capture is no longer pending.
    let idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(idx.capture_count().unwrap(), 1);
}

#[test]
fn start_requires_a_topic_or_a_capture() {
    let tmp = TempDir::new().unwrap();
    let out = std::process::Command::new(BIN)
        .arg("--vault")
        .arg(tmp.path())
        .args(["--mock", "--json", "--embedded", "start"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let missing = std::process::Command::new(BIN)
        .arg("--vault")
        .arg(tmp.path())
        .args([
            "--mock",
            "--json",
            "--embedded",
            "start",
            "--capture",
            "no-such-capture",
        ])
        .output()
        .unwrap();
    assert!(!missing.status.success());
}

#[test]
fn vault_watch_syncs_an_edit_into_the_index() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command as Process, Stdio};
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let (mut session, _) = first_block(&tmp, "Raft Consensus");
    session.send(&Command::EndBlock);
    session.finish();
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();

    let mut child = Process::new(BIN)
        .arg("--vault")
        .arg(tmp.path())
        .args(["--json", "vault", "watch"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("watching"), "{line}");

    let dag = vault.load_dag().unwrap();
    let mut sub = dag.subskills.values().next().unwrap().clone();
    sub.title = "Renamed In Obsidian".into();
    vault.save_subskill(&sub).unwrap();

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut synced = false;
    while Instant::now() < deadline {
        if index
            .search_fts("Renamed")
            .map(|hits| hits.iter().any(|h| h.id == sub.id.as_str()))
            .unwrap_or(false)
        {
            synced = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(synced, "the watcher never indexed the edit");
}
