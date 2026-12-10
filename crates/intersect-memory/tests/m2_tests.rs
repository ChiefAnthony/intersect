use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use chrono::{DateTime, TimeZone, Utc};
use intersect_domain::{
    BeliefId, BeliefRecord, BeliefStatus, CaptureItem, CaptureStatus, DomainEvent,
    EVENT_SCHEMA_VERSION, EventEnvelope, EventSeq, FsrsRating, FsrsState, MasteryLevel,
    ReviewCredit, SessionId, SourceRef, Subskill, SubskillId, TopicId, VaultMutation,
};
use intersect_memory::watcher::SyncKind;
use intersect_memory::{
    ConflictKind, SqliteIndex, SyncOutcome, VaultStore, VaultWatcher, belief_id_for,
    new_capture_id, sync_path,
};
use tempfile::TempDir;

fn t(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
}

fn sid(s: &str) -> SubskillId {
    SubskillId::new(s).unwrap()
}

fn sub(id: &str, due: Option<DateTime<Utc>>) -> Subskill {
    Subskill {
        id: sid(id),
        title: id.replace('-', " "),
        topics: vec![TopicId::new("topic-1").unwrap()],
        mastery_level: MasteryLevel::GUIDED,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState {
            stability: 1.0,
            difficulty: 5.0,
            last_reviewed: due.map(|d| d - chrono::Duration::days(1)),
            due,
        },
        evidence_at_current_level: vec![],
        last_applied_events: BTreeMap::new(),
        notes_markdown: "# notes\n".into(),
        source_anchors: Vec::new(),
    }
}

fn fsrs(last: Option<DateTime<Utc>>, due: Option<DateTime<Utc>>, stability: f64) -> FsrsState {
    FsrsState {
        stability,
        difficulty: 5.0,
        last_reviewed: last,
        due,
    }
}

fn fsrs_mutation(
    session: &SessionId,
    seq: u64,
    id: &SubskillId,
    before: FsrsState,
    after: FsrsState,
) -> VaultMutation {
    VaultMutation::ApplyFsrsUpdate {
        session_id: session.clone(),
        seq: EventSeq::new(seq),
        subskill_id: id.clone(),
        before,
        after,
    }
}

fn belief(subskill: &str, prop: &str, status: BeliefStatus) -> BeliefRecord {
    let s = sid(subskill);
    BeliefRecord {
        id: belief_id_for(&s, prop),
        subskills: vec![s],
        proposition: prop.into(),
        reasoning_pattern: "assumes ordering implies causality".into(),
        status,
        updated_at: t(3, 10),
    }
}

fn capture(concept: &str) -> CaptureItem {
    CaptureItem {
        id: new_capture_id(concept, t(3, 9)),
        concept: concept.into(),
        source: Some(SourceRef {
            path: "src/lib.rs".into(),
            line: Some(42),
        }),
        captured_at: t(3, 9),
        status: CaptureStatus::Pending,
    }
}

fn envelope(seq: u64, event: DomainEvent) -> EventEnvelope {
    EventEnvelope {
        schema_version: EVENT_SCHEMA_VERSION,
        seq: EventSeq::new(seq),
        at: t(3, 12),
        event,
    }
}

fn write_sub_with_mastery(path: &Path, id: &str, mastery: u8) {
    fs::write(
        path,
        format!(
            "---\nid: {id}\ntitle: Edited\ntopics: []\nmastery_level: {mastery}\ntarget_level: 4\n---\nbody\n"
        ),
    )
    .unwrap();
}

#[test]
fn fsrs_mutation_applies_once_is_idempotent_and_conflicts_on_external_edit() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let id = sid("raft");
    let original = sub("raft", Some(t(2, 0)));
    vault.save_subskill(&original).unwrap();
    let session = SessionId::new("s1").unwrap();

    let after = fsrs(Some(t(3, 0)), Some(t(9, 0)), 4.0);
    let m = fsrs_mutation(&session, 5, &id, original.fsrs.clone(), after.clone());

    assert_eq!(
        vault
            .apply_vault_mutation(&m, MasteryLevel::INDEPENDENT)
            .unwrap(),
        None
    );
    let loaded = vault.load_subskill(&id).unwrap();
    assert_eq!(loaded.fsrs, after);
    assert_eq!(loaded.last_applied_events[&session], EventSeq::new(5));

    // Re-applying (same seq) is a no-op, even though `before` no longer matches the vault.
    assert_eq!(
        vault
            .apply_vault_mutation(&m, MasteryLevel::INDEPENDENT)
            .unwrap(),
        None
    );
    assert_eq!(vault.load_subskill(&id).unwrap().fsrs, after);

    // Another session whose `before` is stale conflicts and leaves the vault alone.
    let other = SessionId::new("s2").unwrap();
    let stale = fsrs_mutation(
        &other,
        2,
        &id,
        original.fsrs.clone(),
        fsrs(Some(t(4, 0)), None, 9.0),
    );
    let conflict = vault
        .apply_vault_mutation(&stale, MasteryLevel::INDEPENDENT)
        .unwrap()
        .expect("conflict");
    assert_eq!(
        conflict.kind,
        ConflictKind::Fsrs {
            expected_last_reviewed: original.fsrs.last_reviewed,
            actual_last_reviewed: after.last_reviewed,
        }
    );
    assert_eq!(vault.load_subskill(&id).unwrap().fsrs, after);
}

#[test]
fn fsrs_conflicts_when_user_edited_last_reviewed_in_the_vault() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let id = sid("raft");
    let mut edited = sub("raft", Some(t(2, 0)));
    let before = edited.fsrs.clone();
    edited.fsrs.last_reviewed = Some(t(2, 20)); // manual edit after the event was computed
    vault.save_subskill(&edited).unwrap();

    let session = SessionId::new("s1").unwrap();
    let m = fsrs_mutation(
        &session,
        1,
        &id,
        before,
        fsrs(Some(t(3, 0)), Some(t(9, 0)), 4.0),
    );
    assert!(
        vault
            .apply_vault_mutation(&m, MasteryLevel::INDEPENDENT)
            .unwrap()
            .is_some()
    );
    assert_eq!(vault.load_subskill(&id).unwrap().fsrs, edited.fsrs);
}

#[test]
fn reconcile_heals_crash_between_fsrs_event_append_and_markdown_write() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();
    let id = sid("raft");
    let original = sub("raft", Some(t(2, 0)));
    vault.save_subskill(&original).unwrap();

    let session = SessionId::new("s1").unwrap();
    let after_level = MasteryLevel::DEVELOPING;
    let after_fsrs = fsrs(Some(t(3, 0)), Some(t(9, 0)), 4.0);
    let second = fsrs(Some(t(3, 1)), Some(t(12, 0)), 6.0);
    let lock = vault.acquire_session_lock(&session).unwrap();
    vault
        .append_events(
            &lock,
            &[
                envelope(
                    1,
                    DomainEvent::FsrsUpdated {
                        subskill_id: id.clone(),
                        credit: ReviewCredit::Explicit {
                            rating: FsrsRating::Good,
                        },
                        before: original.fsrs.clone(),
                        after: after_fsrs.clone(),
                    },
                ),
                envelope(
                    2,
                    DomainEvent::MasteryUpdated {
                        subskill_id: id.clone(),
                        before_level: MasteryLevel::GUIDED,
                        after_level,
                        evidence_added: None,
                        evidence_cleared: false,
                    },
                ),
                envelope(
                    3,
                    DomainEvent::FsrsUpdated {
                        subskill_id: id.clone(),
                        credit: ReviewCredit::Implicit {
                            source: sid("other"),
                            fraction: 0.5,
                        },
                        before: after_fsrs,
                        after: second.clone(),
                    },
                ),
            ],
        )
        .unwrap();
    drop(lock);

    // Crash: the .md still has the original state. Re-opening heals in seq order.
    let vault = VaultStore::open(tmp.path()).unwrap();
    let healed = vault.load_subskill(&id).unwrap();
    assert_eq!(healed.fsrs, second);
    assert_eq!(healed.mastery_level, after_level);
    assert_eq!(healed.last_applied_events[&session], EventSeq::new(3));

    let again = vault.reconcile_all_sessions().unwrap();
    assert_eq!(again.reapplied, 0);
    assert!(again.conflicts.is_empty());
}

#[test]
fn belief_ids_are_stable_and_upsert_twice_yields_one_file() {
    let s = sid("raft-election");
    let a = belief_id_for(&s, "Leaders are   chosen by Lowest id");
    let b = belief_id_for(&s, "leaders are chosen by lowest id");
    assert_eq!(a, b);
    assert_ne!(a, belief_id_for(&s, "something else"));
    assert!(a.as_str().starts_with("raft-election-"));
    // Pinned so an accidental hash change (which would orphan beliefs) fails loudly.
    assert_eq!(belief_id_for(&s, "x").as_str(), "raft-election-4c86021707");

    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let rec = belief(
        "raft-election",
        "leaders are chosen by lowest id",
        BeliefStatus::ActiveMisconception,
    );
    vault.upsert_belief(&rec).unwrap();
    vault.upsert_belief(&rec).unwrap();
    let files: Vec<_> = fs::read_dir(vault.beliefs_dir()).unwrap().collect();
    assert_eq!(files.len(), 1);
    assert_eq!(vault.load_beliefs().unwrap(), vec![rec.clone()]);

    let body = fs::read_to_string(vault.belief_path(&rec.id)).unwrap();
    assert!(body.contains("leaders are chosen by lowest id"));
    assert!(body.contains("## Status"));

    vault
        .set_belief_status(&rec.id, BeliefStatus::Resolved, t(4, 8))
        .unwrap();
    let after = vault.load_beliefs().unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].status, BeliefStatus::Resolved);
    assert_eq!(after[0].updated_at, t(4, 8));
}

#[test]
fn m1_multi_belief_files_still_load_alongside_single_belief_files() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let old = belief(
        "raft-election",
        "old multi belief",
        BeliefStatus::VerifiedMentalModel,
    );
    let old2 = belief(
        "raft-election",
        "second old belief",
        BeliefStatus::ActiveMisconception,
    );
    let yaml = serde_yaml_ng::to_string(&BTreeMap::from([("beliefs", vec![&old, &old2])])).unwrap();
    fs::write(
        vault.beliefs_dir().join("raft.md"),
        format!("---\n{yaml}---\nM1 body\n"),
    )
    .unwrap();
    let new = belief(
        "quorum",
        "new single belief",
        BeliefStatus::ActiveMisconception,
    );
    vault.upsert_belief(&new).unwrap();

    let mut got: Vec<BeliefId> = vault
        .load_beliefs()
        .unwrap()
        .into_iter()
        .map(|b| b.id)
        .collect();
    got.sort();
    let mut want = vec![old.id.clone(), old2.id.clone(), new.id.clone()];
    want.sort();
    assert_eq!(got, want);

    // A status change on an M1-resident belief materializes a single file that wins.
    vault
        .set_belief_status(&old.id, BeliefStatus::Resolved, t(5, 0))
        .unwrap();
    let loaded = vault.load_beliefs().unwrap();
    assert_eq!(loaded.len(), 3);
    assert_eq!(
        loaded.iter().find(|b| b.id == old.id).unwrap().status,
        BeliefStatus::Resolved
    );
}

#[test]
fn captures_round_trip_and_list_in_capture_order() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut a = capture("Monads in Haskell");
    let mut b = capture("Borrow checker NLL");
    b.captured_at = t(3, 11);
    b.id = new_capture_id(&b.concept, b.captured_at);
    b.source = None;
    b.status = CaptureStatus::Mapped {
        topic_id: TopicId::new("rust").unwrap(),
    };
    vault.save_capture(&b).unwrap();
    vault.save_capture(&a).unwrap();

    assert_eq!(vault.load_capture(&a.id).unwrap(), a);
    assert_eq!(vault.load_capture(&b.id).unwrap(), b);
    assert_eq!(vault.list_captures().unwrap(), vec![a.clone(), b]);
    assert_eq!(a.id.as_str(), "monads-in-haskell-20261203090000");
    assert!(vault.capture_path(&a.id).starts_with(vault.captures_dir()));

    a.status = CaptureStatus::Dismissed;
    vault.save_capture(&a).unwrap();
    assert_eq!(vault.list_captures().unwrap().len(), 2);
}

#[test]
fn due_subskills_orders_by_due_and_respects_now_and_limit() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_subskill(&sub("late", Some(t(5, 0)))).unwrap();
    vault.save_subskill(&sub("early", Some(t(1, 0)))).unwrap();
    vault.save_subskill(&sub("middle", Some(t(3, 0)))).unwrap();
    vault.save_subskill(&sub("future", Some(t(20, 0)))).unwrap();
    vault.save_subskill(&sub("never", None)).unwrap();
    let mut idx = SqliteIndex::open_or_rebuild(&vault).unwrap();

    let due = idx.due_subskills(t(6, 0), 10).unwrap();
    assert_eq!(due, vec![sid("early"), sid("middle"), sid("late")]);
    assert_eq!(
        idx.due_subskills(t(6, 0), 2).unwrap(),
        vec![sid("early"), sid("middle")]
    );
    assert_eq!(
        idx.due_subskills(t(3, 0), 10).unwrap(),
        vec![sid("early"), sid("middle")]
    );

    idx.delete_subskill(&sid("early")).unwrap();
    assert_eq!(
        idx.due_subskills(t(6, 0), 10).unwrap(),
        vec![sid("middle"), sid("late")]
    );
}

#[test]
fn rebuild_after_deleting_sqlite_restores_beliefs_captures_and_due() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_subskill(&sub("raft", Some(t(2, 0)))).unwrap();
    vault
        .upsert_belief(&belief(
            "raft",
            "a wrong idea",
            BeliefStatus::ActiveMisconception,
        ))
        .unwrap();
    let cap = capture("zebracorn concept");
    vault.save_capture(&cap).unwrap();

    drop(SqliteIndex::open_or_rebuild(&vault).unwrap());
    for suffix in ["", "-wal", "-shm"] {
        let mut p = vault.index_path().into_os_string();
        p.push(suffix);
        let _ = fs::remove_file(p);
    }

    let idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(idx.belief_count().unwrap(), 1);
    assert_eq!(idx.capture_count().unwrap(), 1);
    assert_eq!(idx.due_subskills(t(6, 0), 5).unwrap(), vec![sid("raft")]);
    assert!(idx.subskill_due(&sid("raft")).unwrap().is_some());
    let hits = idx.search_fts("zebracorn").unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].kind, "capture");
}

#[test]
fn old_schema_version_index_is_rebuilt_with_new_columns() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_subskill(&sub("raft", Some(t(2, 0)))).unwrap();
    {
        let conn = rusqlite::Connection::open(vault.index_path()).unwrap();
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO meta VALUES ('schema_version', '1');",
        )
        .unwrap();
    }
    let idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(idx.due_subskills(t(6, 0), 5).unwrap(), vec![sid("raft")]);
}

#[test]
fn sync_path_handles_each_kind_deletes_and_ignores_unrelated_files() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut idx = SqliteIndex::open_or_rebuild(&vault).unwrap();

    // subskill
    vault.save_subskill(&sub("raft", Some(t(2, 0)))).unwrap();
    let p = vault.subskill_path(&sid("raft"));
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Upserted(SyncKind::Subskill)
    );
    assert_eq!(idx.subskill_mastery(&sid("raft")).unwrap(), Some(2));
    fs::remove_file(&p).unwrap();
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Deleted(SyncKind::Subskill)
    );
    assert_eq!(idx.subskill_mastery(&sid("raft")).unwrap(), None);

    // topic
    let topic = intersect_domain::Topic {
        id: TopicId::new("topic-1").unwrap(),
        title: "Topic uniquetopicword".into(),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: vec![],
        parent_topic: None,
        overview_markdown: "overview\n".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        placement_completed: false,
        study_language: Default::default(),
    };
    vault.save_topic(&topic).unwrap();
    let p = vault.topic_path(&topic.id);
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Upserted(SyncKind::Topic)
    );
    assert_eq!(idx.search_fts("uniquetopicword").unwrap().len(), 1);
    fs::remove_file(&p).unwrap();
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Deleted(SyncKind::Topic)
    );
    assert!(idx.search_fts("uniquetopicword").unwrap().is_empty());

    // belief
    let b = belief("raft", "propositionzed", BeliefStatus::ActiveMisconception);
    vault.upsert_belief(&b).unwrap();
    let p = vault.belief_path(&b.id);
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Upserted(SyncKind::Belief)
    );
    assert_eq!(idx.belief_count().unwrap(), 1);
    fs::remove_file(&p).unwrap();
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Deleted(SyncKind::Belief)
    );
    assert_eq!(idx.belief_count().unwrap(), 0);

    // capture
    let c = capture("gadgetry");
    vault.save_capture(&c).unwrap();
    let p = vault.capture_path(&c.id);
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Upserted(SyncKind::Capture)
    );
    assert_eq!(idx.capture_count().unwrap(), 1);
    fs::remove_file(&p).unwrap();
    assert_eq!(
        sync_path(&vault, &mut idx, &p).unwrap(),
        SyncOutcome::Deleted(SyncKind::Capture)
    );
    assert_eq!(idx.capture_count().unwrap(), 0);

    // ignored: wrong extension, wrong directory, tmp file
    for ignored in [
        vault.subskills_dir().join("note.txt"),
        vault.sessions_dir().join("x.md"),
        vault.subskills_dir().join(".raft.md.tmp.1"),
        vault.root().join("README.md"),
    ] {
        fs::write(&ignored, "x").unwrap();
        assert_eq!(
            sync_path(&vault, &mut idx, &ignored).unwrap(),
            SyncOutcome::Ignored
        );
    }
}

#[test]
fn sync_path_with_malformed_file_errors_and_keeps_previous_row() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let mut idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    vault.save_subskill(&sub("raft", None)).unwrap();
    let p = vault.subskill_path(&sid("raft"));
    sync_path(&vault, &mut idx, &p).unwrap();

    fs::write(&p, "not frontmatter at all").unwrap();
    assert!(sync_path(&vault, &mut idx, &p).is_err());
    assert_eq!(idx.subskill_mastery(&sid("raft")).unwrap(), Some(2));

    for (path, junk) in [
        (vault.captures_dir().join("bad.md"), "---\nfoo: [\n---\n"),
        (vault.beliefs_dir().join("bad.md"), "---\nid: 3\n---\n"),
    ] {
        fs::write(&path, junk).unwrap();
        assert!(sync_path(&vault, &mut idx, &path).is_err());
    }
}

fn wait_for(mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    cond()
}

#[test]
fn watcher_syncs_external_edits_survives_garbage_and_stops() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_subskill(&sub("x", None)).unwrap();
    let reader = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(reader.subskill_mastery(&sid("x")).unwrap(), Some(2));

    let mut handle = VaultWatcher::spawn(tmp.path().to_path_buf()).unwrap();
    // Let the OS watcher settle before the first edit.
    std::thread::sleep(Duration::from_millis(300));
    let path = vault.subskill_path(&sid("x"));

    write_sub_with_mastery(&path, "x", 4);
    assert!(
        wait_for(|| reader.subskill_mastery(&sid("x")).unwrap() == Some(4)),
        "index did not reflect the external edit within 3s"
    );

    fs::write(&path, "}{ garbage\n").unwrap();
    std::thread::sleep(Duration::from_millis(600));
    assert!(handle.is_running(), "watcher died on a malformed file");
    assert_eq!(reader.subskill_mastery(&sid("x")).unwrap(), Some(4));

    write_sub_with_mastery(&path, "x", 5);
    assert!(
        wait_for(|| reader.subskill_mastery(&sid("x")).unwrap() == Some(5)),
        "watcher did not recover after garbage"
    );

    handle.stop();
    assert!(!handle.is_running());
    handle.stop();
}

#[test]
fn open_or_rebuild_waits_for_lock_without_unlinking_live_db() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    vault.save_subskill(&sub("raft", None)).unwrap();
    let reader = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(reader.subskill_mastery(&sid("raft")).unwrap(), Some(2));

    let db_path = vault.index_path();
    let locker = rusqlite::Connection::open(&db_path).unwrap();
    locker.execute_batch("BEGIN EXCLUSIVE;").unwrap();

    let (tx, rx) = std::sync::mpsc::channel();
    let vault_root = tmp.path().to_path_buf();
    let handle = std::thread::spawn(move || {
        let v = VaultStore::open_without_reconcile(&vault_root).unwrap();
        let res = SqliteIndex::open_or_rebuild(&v);
        tx.send(res.is_ok()).unwrap();
    });

    std::thread::sleep(Duration::from_millis(150));
    locker.execute_batch("COMMIT;").unwrap();

    assert!(
        rx.recv().unwrap(),
        "open_or_rebuild should wait on busy_timeout"
    );
    handle.join().unwrap();

    // Update through a fresh connection and verify the original reader still sees the same DB file.
    let mut writer = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let mut updated = sub("raft", None);
    updated.mastery_level = MasteryLevel::new(4).unwrap();
    writer.upsert_subskill(&updated).unwrap();
    assert_eq!(reader.subskill_mastery(&sid("raft")).unwrap(), Some(4));
}

#[test]
fn delete_subskill_removes_edges_where_subskill_is_prereq() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let prereq = sub("base", None);
    let mut dep = sub("advanced", None);
    dep.prerequisites = vec![sid("base")];
    vault.save_subskill(&prereq).unwrap();
    vault.save_subskill(&dep).unwrap();

    let mut idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(idx.dag_edge_count().unwrap(), 1);

    idx.delete_subskill(&sid("base")).unwrap();
    assert_eq!(idx.dag_edge_count().unwrap(), 0);
}

#[test]
fn malformed_belief_and_capture_notes_do_not_hide_valid_entries() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();

    let valid_belief = BeliefRecord {
        id: belief_id_for(&sid("raft"), "Leaders append entries"),
        subskills: vec![sid("raft")],
        proposition: "Leaders append entries".into(),
        reasoning_pattern: "replication".into(),
        status: BeliefStatus::VerifiedMentalModel,
        updated_at: t(4, 0),
    };
    vault.upsert_belief(&valid_belief).unwrap();
    fs::write(vault.beliefs_dir().join("corrupt.md"), "---\nid: [\n---\n").unwrap();

    let valid_capture = CaptureItem {
        id: intersect_domain::CaptureId::new("cap-valid").unwrap(),
        concept: "WAL checkpointing".into(),
        source: None,
        captured_at: t(4, 1),
        status: CaptureStatus::Pending,
    };
    vault.save_capture(&valid_capture).unwrap();
    fs::write(vault.captures_dir().join("corrupt.md"), "not frontmatter").unwrap();

    let beliefs = vault.load_beliefs().unwrap();
    assert_eq!(beliefs.len(), 1);
    assert_eq!(beliefs[0].id, valid_belief.id);

    let captures = vault.list_captures().unwrap();
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].id, valid_capture.id);

    let mut idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    idx.rebuild_from_vault(&vault).unwrap();
    assert_eq!(idx.search_fts("WAL").unwrap().len(), 1);
}
