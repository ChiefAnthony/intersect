use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;

use chrono::{TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, CheckKind, ConfidencePct, DomainEvent, EVENT_SCHEMA_VERSION,
    EventEnvelope, EventSeq, EvidenceRecord, FsrsState, MappedCurriculum, MasteryLevel,
    PrerequisiteWeight, ProposedSubskill, SemanticSurface, SessionId, SessionStage, Subskill,
    SubskillId, TopicId, TrackPhase, TurnMode, TurnNumber, WorkspaceHeader,
};
use intersect_engine::SessionState;
use intersect_memory::{ConflictKind, SqliteIndex, VaultError, VaultStore};
use tempfile::TempDir;

fn fixed_time() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 3, 12, 0, 0).unwrap()
}

fn starter_view(topic: &str, paused: bool) -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: Some(TopicId::new(topic).unwrap()),
            phase: TrackPhase::DeepStudySession,
            stage: SessionStage::FrontierClimb,
            visible_focus: Some(SubskillId::new("shared-skill").unwrap()),
            turn_mode: TurnMode::ForcedRetest,
            difficulty: Default::default(),
            paused,
        },
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: "Retest prompt?".into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: true,
        },
        last_feedback: None,
    }
}

#[test]
fn markdown_frontmatter_wikilinks_and_user_body_round_trip() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();

    let sub = Subskill {
        id: SubskillId::new("raft-leader-election").unwrap(),
        title: "Raft Leader Election".into(),
        topics: vec![TopicId::new("distributed-systems").unwrap()],
        mastery_level: MasteryLevel::DEVELOPING,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![
            SubskillId::new("logical-clocks").unwrap(),
            SubskillId::new("quorum-consensus").unwrap(),
        ],
        prerequisite_weights: BTreeMap::from([
            (
                SubskillId::new("logical-clocks").unwrap(),
                PrerequisiteWeight::new(0.4).unwrap(),
            ),
            (
                SubskillId::new("quorum-consensus").unwrap(),
                PrerequisiteWeight::new(0.7).unwrap(),
            ),
        ]),
        fsrs: FsrsState {
            stability: 4.2,
            difficulty: 6.1,
            last_reviewed: Some(fixed_time()),
            due: Some(fixed_time()),
        },
        evidence_at_current_level: vec![EvidenceRecord {
            level: MasteryLevel::DEVELOPING,
            turn: TurnNumber::new(14),
            kind: CheckKind::Prediction,
            unprompted: true,
            confidence_pct: ConfidencePct::new(80).unwrap(),
            recorded_at: fixed_time(),
        }],
        last_applied_events: BTreeMap::new(),
        notes_markdown: "# My Obsidian Notes\n\nCustom user insight about split votes.\n".into(),
        source_anchors: Vec::new(),
    };

    vault.save_subskill(&sub).unwrap();
    let raw = fs::read_to_string(vault.subskill_path(&sub.id)).unwrap();
    assert!(raw.contains("[[logical-clocks]]"));
    assert!(raw.contains("[[quorum-consensus]]"));
    assert!(raw.contains("Custom user insight about split votes."));

    let loaded = vault.load_subskill(&sub.id).unwrap();
    assert_eq!(loaded, sub);
}

#[test]
fn shared_subskill_merge_preserves_existing_mastery_evidence_and_notes() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();

    let existing = Subskill {
        id: SubskillId::new("log-replication").unwrap(),
        title: "Log Replication".into(),
        topics: vec![TopicId::new("topic-a").unwrap()],
        mastery_level: MasteryLevel::INDEPENDENT,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState {
            stability: 12.0,
            difficulty: 4.5,
            last_reviewed: Some(fixed_time()),
            due: None,
        },
        evidence_at_current_level: vec![EvidenceRecord {
            level: MasteryLevel::INDEPENDENT,
            turn: TurnNumber::new(9),
            kind: CheckKind::EdgeCase,
            unprompted: true,
            confidence_pct: ConfidencePct::new(90).unwrap(),
            recorded_at: fixed_time(),
        }],
        last_applied_events: BTreeMap::new(),
        notes_markdown: "# Personal notes\nDo not wipe me!\n".into(),
        source_anchors: Vec::new(),
    };
    vault.save_subskill(&existing).unwrap();

    let topic_b = MappedCurriculum {
        topic_id: TopicId::new("topic-b").unwrap(),
        title: "Topic B".into(),
        subskills: vec![
            ProposedSubskill {
                id: SubskillId::new("log-replication").unwrap(),
                title: "Log Replication (reproposed)".into(),
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                initial_notes: "Overwrite attempt".into(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
            ProposedSubskill {
                id: SubskillId::new("snapshotting").unwrap(),
                title: "Snapshotting".into(),
                prerequisites: vec![SubskillId::new("log-replication").unwrap()],
                prerequisite_weights: BTreeMap::from([(
                    SubskillId::new("log-replication").unwrap(),
                    PrerequisiteWeight::new(0.8).unwrap(),
                )]),
                initial_notes: String::new(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
        ],
        overview_markdown: String::new(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };

    vault
        .merge_mapped_dag(&topic_b, MasteryLevel::INDEPENDENT)
        .unwrap();

    let reloaded = vault
        .load_subskill(&SubskillId::new("log-replication").unwrap())
        .unwrap();
    assert_eq!(reloaded.mastery_level, MasteryLevel::INDEPENDENT);
    assert_eq!(reloaded.fsrs.stability, 12.0);
    assert_eq!(reloaded.evidence_at_current_level.len(), 1);
    assert_eq!(
        reloaded.notes_markdown,
        "# Personal notes\nDo not wipe me!\n"
    );
    assert_eq!(
        reloaded.topics,
        vec![
            TopicId::new("topic-a").unwrap(),
            TopicId::new("topic-b").unwrap()
        ]
    );

    // Re-mapping topic-b must preserve user-authored topic overview_markdown.
    let mut existing_topic = vault.load_topic(&TopicId::new("topic-b").unwrap()).unwrap();
    existing_topic.overview_markdown = "# Custom Topic B Notes\nKeep this overview.\n".into();
    vault.save_topic(&existing_topic).unwrap();

    let topic_b_again = MappedCurriculum {
        topic_id: TopicId::new("topic-b").unwrap(),
        title: "Topic B".into(),
        subskills: vec![ProposedSubskill {
            id: SubskillId::new("compaction").unwrap(),
            title: "Compaction".into(),
            prerequisites: vec![SubskillId::new("snapshotting").unwrap()],
            prerequisite_weights: BTreeMap::from([(
                SubskillId::new("snapshotting").unwrap(),
                PrerequisiteWeight::new(0.6).unwrap(),
            )]),
            initial_notes: String::new(),
            source_anchors: Vec::new(),
            resolved_anchors: Vec::new(),
        }],
        overview_markdown: "Attempt to overwrite topic overview".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    vault
        .merge_mapped_dag(&topic_b_again, MasteryLevel::INDEPENDENT)
        .unwrap();
    let reloaded_topic = vault.load_topic(&TopicId::new("topic-b").unwrap()).unwrap();
    assert_eq!(
        reloaded_topic.overview_markdown,
        "# Custom Topic B Notes\nKeep this overview.\n"
    );
    assert!(
        reloaded_topic
            .subskills
            .contains(&SubskillId::new("compaction").unwrap())
    );
    assert!(
        reloaded_topic
            .subskills
            .contains(&SubskillId::new("log-replication").unwrap())
    );
}

#[test]
fn crash_between_event_fsync_and_markdown_write_is_healed_on_vault_open() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();

    let sub_id = SubskillId::new("shared-skill").unwrap();
    let sub = Subskill {
        id: sub_id.clone(),
        title: "Shared Skill".into(),
        topics: vec![TopicId::new("topic-a").unwrap()],
        mastery_level: MasteryLevel::GUIDED,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: "keep body\n".into(),
        source_anchors: Vec::new(),
    };
    vault.save_subskill(&sub).unwrap();

    // Simulate process writing & fsyncing events.jsonl then dying before writing subskills/shared-skill.md.
    let sid = SessionId::new("sess-crash").unwrap();
    let lock = vault.acquire_session_lock(&sid).unwrap();
    let events = vec![
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(1),
            at: fixed_time(),
            event: DomainEvent::SessionStarted {
                session_id: sid.clone(),
                topic_id: TopicId::new("topic-a").unwrap(),
                topic_title: "Topic A".into(),
                target_level: MasteryLevel::INDEPENDENT,
                reveal_threshold: 2,
                initial_prompt: "Topic A".into(),
                ambiguous_intent: false,
                allow_code_exercises: true,
                scheduler: Default::default(),
                source_ids: Vec::new(),
                source_scopes: Vec::new(),
                parent_topic: None,
                view: starter_view("topic-a", false),
                topic_subskills: Vec::new(),
            },
        },
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(2),
            at: fixed_time(),
            event: DomainEvent::MasteryUpdated {
                subskill_id: sub_id.clone(),
                before_level: MasteryLevel::GUIDED,
                after_level: MasteryLevel::DEVELOPING,
                evidence_added: None,
                evidence_cleared: true,
            },
        },
    ];
    vault.append_events(&lock, &events).unwrap();
    drop(lock);

    // Before reopen, Markdown still shows level 2.
    assert_eq!(
        vault.load_subskill(&sub_id).unwrap().mastery_level,
        MasteryLevel::GUIDED
    );

    // Opening the vault runs reconcile_all_sessions and heals Markdown to level 3.
    let reopened = VaultStore::open(tmp.path()).unwrap();
    let healed = reopened.load_subskill(&sub_id).unwrap();
    assert_eq!(healed.mastery_level, MasteryLevel::DEVELOPING);
    assert_eq!(healed.notes_markdown, "keep body\n");
    assert_eq!(
        healed.last_applied_events.get(&sid),
        Some(&EventSeq::new(2))
    );
}

#[test]
fn two_sessions_sharing_subskill_detect_conflict_without_undoing_newer_promotion() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();

    let sub_id = SubskillId::new("shared-skill").unwrap();
    let mut sub = Subskill {
        id: sub_id.clone(),
        title: "Shared Skill".into(),
        topics: vec![
            TopicId::new("topic-1").unwrap(),
            TopicId::new("topic-2").unwrap(),
        ],
        mastery_level: MasteryLevel::INDEPENDENT, // Already promoted to 4 by session B.
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::from([(
            SessionId::new("sess-b").unwrap(),
            EventSeq::new(5),
        )]),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
    };
    vault.save_subskill(&sub).unwrap();

    // Session A had an unapplied stale event (2 -> 3).
    let sid_a = SessionId::new("sess-a").unwrap();
    let lock_a = vault.acquire_session_lock(&sid_a).unwrap();
    vault
        .append_events(
            &lock_a,
            &[
                EventEnvelope {
                    schema_version: EVENT_SCHEMA_VERSION,
                    seq: EventSeq::new(1),
                    at: fixed_time(),
                    event: DomainEvent::SessionStarted {
                        session_id: sid_a.clone(),
                        topic_id: TopicId::new("topic-1").unwrap(),
                        topic_title: "Topic 1".into(),
                        target_level: MasteryLevel::INDEPENDENT,
                        reveal_threshold: 2,
                        initial_prompt: "Topic 1".into(),
                        ambiguous_intent: false,
                        allow_code_exercises: true,
                        scheduler: Default::default(),
                        source_ids: Vec::new(),
                        source_scopes: Vec::new(),
                        parent_topic: None,
                        view: starter_view("topic-1", false),
                        topic_subskills: Vec::new(),
                    },
                },
                EventEnvelope {
                    schema_version: EVENT_SCHEMA_VERSION,
                    seq: EventSeq::new(2),
                    at: fixed_time(),
                    event: DomainEvent::MasteryUpdated {
                        subskill_id: sub_id.clone(),
                        before_level: MasteryLevel::GUIDED,
                        after_level: MasteryLevel::DEVELOPING,
                        evidence_added: None,
                        evidence_cleared: true,
                    },
                },
            ],
        )
        .unwrap();
    drop(lock_a);

    let report = vault.reconcile_all_sessions().unwrap();
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(
        report.conflicts[0].kind,
        ConflictKind::Mastery {
            expected_before: MasteryLevel::GUIDED,
            actual_level: MasteryLevel::INDEPENDENT,
        }
    );

    // Session B's Level 4 promotion must remain untouched.
    sub = vault.load_subskill(&sub_id).unwrap();
    assert_eq!(sub.mastery_level, MasteryLevel::INDEPENDENT);
}

#[test]
fn torn_trailing_jsonl_line_recovers_seq_gaps_fail_and_lockfile_blocks_concurrent_writer() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let sid = SessionId::new("sess-log").unwrap();

    let lock = vault.acquire_session_lock(&sid).unwrap();
    // Second concurrent lock on same session must fail.
    assert!(matches!(
        vault.acquire_session_lock(&sid),
        Err(VaultError::SessionLocked(_))
    ));

    let env1 = EventEnvelope {
        schema_version: EVENT_SCHEMA_VERSION,
        seq: EventSeq::new(1),
        at: fixed_time(),
        event: DomainEvent::SessionStarted {
            session_id: sid.clone(),
            topic_id: TopicId::new("topic-1").unwrap(),
            topic_title: "Topic 1".into(),
            target_level: MasteryLevel::INDEPENDENT,
            reveal_threshold: 2,
            initial_prompt: "Topic 1".into(),
            ambiguous_intent: false,
            allow_code_exercises: true,
            scheduler: Default::default(),
            source_ids: Vec::new(),
            source_scopes: Vec::new(),
            parent_topic: None,
            view: starter_view("topic-1", false),
            topic_subskills: Vec::new(),
        },
    };
    vault.append_events(&lock, &[env1]).unwrap();
    drop(lock);

    // Append a torn trailing JSON line simulating mid-write crash.
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(vault.session_events_path(&sid))
            .unwrap();
        f.write_all(b"{\"schema_version\":1,\"seq\":2,\"partial")
            .unwrap();
    }

    let loaded = vault.load_session_events(&sid).unwrap();
    assert_eq!(loaded.len(), 1);

    // Loading is read-only; drop the torn bytes by hand, as a locked append would.
    {
        let path = vault.session_events_path(&sid);
        let mut bytes = fs::read(&path).unwrap();
        let torn_start = bytes.iter().rposition(|&b| b == b'\n').unwrap() + 1;
        bytes.truncate(torn_start);
        fs::write(&path, bytes).unwrap();
    }

    // Introduce a sequence gap (seq 1 followed by seq 3) and verify hard failure.
    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(vault.session_events_path(&sid))
            .unwrap();
        let bad = EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(3),
            at: fixed_time(),
            event: DomainEvent::DifficultyChanged {
                difficulty: intersect_domain::DifficultyBias::Harder,
            },
        };
        writeln!(f, "{}", serde_json::to_string(&bad).unwrap()).unwrap();
    }
    assert!(matches!(
        vault.load_session_events(&sid),
        Err(VaultError::CorruptEventLog { .. })
    ));
}

#[test]
fn golden_m1_event_fixture_loads_and_replays_cleanly() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let fixture = include_str!("fixtures/m1_session.events.jsonl");
    let sid = SessionId::new("golden-m1").unwrap();
    fs::write(vault.session_events_path(&sid), fixture).unwrap();

    let events = vault.load_session_events(&sid).unwrap();
    assert_eq!(events.len(), 3);
    let state = SessionState::replay(&events).unwrap();
    assert_eq!(state.session_id, sid);
    assert!(state.paused);
    assert_eq!(state.difficulty, intersect_domain::DifficultyBias::Harder);
}

#[test]
fn deleting_sqlite_index_mid_session_rebuilds_identically_from_vault() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();

    let curr = MappedCurriculum {
        topic_id: TopicId::new("raft").unwrap(),
        title: "Raft".into(),
        subskills: vec![
            ProposedSubskill {
                id: SubskillId::new("shared-skill").unwrap(),
                title: "Shared Skill".into(),
                prerequisites: vec![],
                prerequisite_weights: BTreeMap::new(),
                initial_notes: "Quorum intersection ensures safety.\n".into(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
            ProposedSubskill {
                id: SubskillId::new("leader-election").unwrap(),
                title: "Leader Election".into(),
                prerequisites: vec![SubskillId::new("shared-skill").unwrap()],
                prerequisite_weights: BTreeMap::from([(
                    SubskillId::new("shared-skill").unwrap(),
                    PrerequisiteWeight::new(0.7).unwrap(),
                )]),
                initial_notes: "Randomized election timeouts break split votes.\n".into(),
                source_anchors: Vec::new(),
                resolved_anchors: Vec::new(),
            },
        ],
        overview_markdown: "Raft consensus notes.\n".into(),
        sources: Vec::new(),
        source_scopes: Vec::new(),
        parent_topic: None,
    };
    vault
        .merge_mapped_dag(&curr, MasteryLevel::INDEPENDENT)
        .unwrap();

    let sid = SessionId::new("sess-rebuild").unwrap();
    let lock = vault.acquire_session_lock(&sid).unwrap();
    let events = vec![
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(1),
            at: fixed_time(),
            event: DomainEvent::SessionStarted {
                session_id: sid.clone(),
                topic_id: TopicId::new("raft").unwrap(),
                topic_title: "Raft".into(),
                target_level: MasteryLevel::INDEPENDENT,
                reveal_threshold: 2,
                initial_prompt: "Raft".into(),
                ambiguous_intent: false,
                allow_code_exercises: true,
                scheduler: Default::default(),
                source_ids: Vec::new(),
                source_scopes: Vec::new(),
                parent_topic: None,
                view: starter_view("raft", false),
                topic_subskills: Vec::new(),
            },
        },
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(2),
            at: fixed_time(),
            event: DomainEvent::JustTellMeInvoked {
                subskill_id: SubskillId::new("shared-skill").unwrap(),
                next_mode: TurnMode::ForcedRetest,
            },
        },
        EventEnvelope {
            schema_version: EVENT_SCHEMA_VERSION,
            seq: EventSeq::new(3),
            at: fixed_time(),
            event: DomainEvent::SessionPaused {
                view: starter_view("raft", true),
            },
        },
    ];
    vault.append_events(&lock, &events).unwrap();
    drop(lock);

    let mut idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    idx.rebuild_from_vault(&vault).unwrap();
    let before_edges = idx.dag_edge_count().unwrap();
    let before_events = idx.session_event_count(&sid).unwrap();
    let before_fts = idx.search_fts("Quorum").unwrap();
    assert_eq!(before_edges, 1);
    assert_eq!(before_events, 3);
    assert_eq!(before_fts.len(), 1);
    drop(idx);

    // Delete SQLite index file mid-session and rebuild cleanly.
    fs::remove_file(vault.index_path()).unwrap();
    assert!(!vault.index_path().exists());

    let rebuilt = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(rebuilt.dag_edge_count().unwrap(), before_edges);
    assert_eq!(rebuilt.session_event_count(&sid).unwrap(), before_events);
    assert_eq!(rebuilt.search_fts("Quorum").unwrap(), before_fts);

    let replayed = SessionState::replay(&vault.load_session_events(&sid).unwrap()).unwrap();
    assert!(replayed.paused);
    assert_eq!(replayed.turn_mode, TurnMode::ForcedRetest);
}

#[test]
fn conflicting_event_is_consumed_so_stale_promotion_never_resurrects() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();

    let sub_id = SubskillId::new("shared-skill").unwrap();
    let sub = Subskill {
        id: sub_id.clone(),
        title: "Shared Skill".into(),
        topics: vec![TopicId::new("topic-1").unwrap()],
        mastery_level: MasteryLevel::INDEPENDENT, // Session B promoted 2 -> 4.
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
    };
    vault.save_subskill(&sub).unwrap();

    // Session A logged 2 -> 3 and crashed before applying it.
    let sid_a = SessionId::new("sess-a").unwrap();
    let lock_a = vault.acquire_session_lock(&sid_a).unwrap();
    vault
        .append_events(
            &lock_a,
            &[EventEnvelope {
                schema_version: EVENT_SCHEMA_VERSION,
                seq: EventSeq::new(1),
                at: fixed_time(),
                event: DomainEvent::MasteryUpdated {
                    subskill_id: sub_id.clone(),
                    before_level: MasteryLevel::GUIDED,
                    after_level: MasteryLevel::DEVELOPING,
                    evidence_added: None,
                    evidence_cleared: true,
                },
            }],
        )
        .unwrap();
    drop(lock_a);

    assert_eq!(vault.reconcile_all_sessions().unwrap().conflicts.len(), 1);
    // The conflict is consumed: it is not reported again on the next open.
    assert!(vault.reconcile_all_sessions().unwrap().conflicts.is_empty());

    // Session B later demotes the subskill back to the stale event's before_level.
    let mut demoted = vault.load_subskill(&sub_id).unwrap();
    demoted.mastery_level = MasteryLevel::GUIDED;
    vault.save_subskill(&demoted).unwrap();

    let report = vault.reconcile_all_sessions().unwrap();
    assert_eq!(report.reapplied, 0);
    assert_eq!(
        vault.load_subskill(&sub_id).unwrap().mastery_level,
        MasteryLevel::GUIDED
    );
}

#[test]
fn index_reflects_mastery_healed_by_reconcile_at_open() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open_without_reconcile(tmp.path()).unwrap();

    let sub_id = SubskillId::new("shared-skill").unwrap();
    let sub = Subskill {
        id: sub_id.clone(),
        title: "Shared Skill".into(),
        topics: vec![TopicId::new("topic-a").unwrap()],
        mastery_level: MasteryLevel::GUIDED,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: FsrsState::default(),
        evidence_at_current_level: Vec::new(),
        last_applied_events: BTreeMap::new(),
        notes_markdown: String::new(),
        source_anchors: Vec::new(),
    };
    vault.save_subskill(&sub).unwrap();
    let idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(idx.subskill_mastery(&sub_id).unwrap(), Some(2));
    drop(idx);

    // Events were fsynced (level 2 -> 3) but the process died before Markdown was written.
    let sid = SessionId::new("sess-crash").unwrap();
    let lock = vault.acquire_session_lock(&sid).unwrap();
    vault
        .append_events(
            &lock,
            &[EventEnvelope {
                schema_version: EVENT_SCHEMA_VERSION,
                seq: EventSeq::new(1),
                at: fixed_time(),
                event: DomainEvent::MasteryUpdated {
                    subskill_id: sub_id.clone(),
                    before_level: MasteryLevel::GUIDED,
                    after_level: MasteryLevel::DEVELOPING,
                    evidence_added: None,
                    evidence_cleared: true,
                },
            }],
        )
        .unwrap();
    drop(lock);

    let reopened = VaultStore::open(tmp.path()).unwrap();
    assert_eq!(
        reopened.load_subskill(&sub_id).unwrap().mastery_level,
        MasteryLevel::DEVELOPING
    );
    let idx = SqliteIndex::open_or_rebuild(&reopened).unwrap();
    assert_eq!(idx.subskill_mastery(&sub_id).unwrap(), Some(3));
}

#[test]
fn corrupt_sqlite_index_is_discarded_and_rebuilt() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    fs::write(
        vault.index_path(),
        b"this is not a sqlite database, just garbage bytes",
    )
    .unwrap();

    let idx = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(idx.dag_edge_count().unwrap(), 0);
}

fn difficulty_env(seq: u64) -> EventEnvelope {
    EventEnvelope {
        schema_version: EVENT_SCHEMA_VERSION,
        seq: EventSeq::new(seq),
        at: fixed_time(),
        event: DomainEvent::DifficultyChanged {
            difficulty: intersect_domain::DifficultyBias::Harder,
        },
    }
}

#[test]
fn append_after_newline_less_last_line_keeps_every_event() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let sid = SessionId::new("sess-no-newline").unwrap();

    let lock = vault.acquire_session_lock(&sid).unwrap();
    vault
        .append_events(&lock, &[difficulty_env(1), difficulty_env(2)])
        .unwrap();

    // Crash left the final line complete but without its '\n'.
    let path = vault.session_events_path(&sid);
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(bytes.pop(), Some(b'\n'));
    fs::write(&path, bytes).unwrap();

    vault.append_events(&lock, &[difficulty_env(3)]).unwrap();
    drop(lock);

    let loaded = vault.load_session_events(&sid).unwrap();
    assert_eq!(loaded.len(), 3);
}

#[test]
fn failed_non_contiguous_append_writes_nothing() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let sid = SessionId::new("sess-partial").unwrap();

    let lock = vault.acquire_session_lock(&sid).unwrap();
    let result = vault.append_events(&lock, &[difficulty_env(1), difficulty_env(3)]);
    assert!(matches!(result, Err(VaultError::CorruptEventLog { .. })));
    drop(lock);

    assert!(vault.load_session_events(&sid).unwrap().is_empty());
}

#[test]
fn concurrent_sessions_on_one_shared_subskill_lose_no_updates() {
    const THREADS: u32 = 8;
    const ROUNDS: u32 = 40;

    let tmp = TempDir::new().unwrap();
    let root = tmp.path().to_path_buf();
    let seed = VaultStore::open(&root).unwrap();

    for round in 0..ROUNDS {
        let sub_id = SubskillId::new(format!("shared-{round}")).unwrap();
        seed.save_subskill(&Subskill {
            id: sub_id.clone(),
            title: "Shared".into(),
            topics: vec![TopicId::new("topic-1").unwrap()],
            mastery_level: MasteryLevel::DEVELOPING,
            target_level: MasteryLevel::INDEPENDENT,
            prerequisites: vec![],
            prerequisite_weights: BTreeMap::new(),
            fsrs: FsrsState::default(),
            evidence_at_current_level: Vec::new(),
            last_applied_events: BTreeMap::new(),
            notes_markdown: String::new(),
            source_anchors: Vec::new(),
        })
        .unwrap();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS as usize));
        let handles: Vec<_> = (0..THREADS)
            .map(|t| {
                let root = root.clone();
                let sub_id = sub_id.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    // Each thread is its own "process": a private VaultStore handle.
                    let vault = VaultStore::open_without_reconcile(&root).unwrap();
                    let evidence = EvidenceRecord {
                        level: MasteryLevel::DEVELOPING,
                        turn: TurnNumber::new(t + 1),
                        kind: CheckKind::Prediction,
                        unprompted: true,
                        confidence_pct: ConfidencePct::new(80).unwrap(),
                        recorded_at: fixed_time(),
                    };
                    barrier.wait();
                    vault
                        .apply_mastery_update_idempotent(
                            &SessionId::new(format!("sess-{t}")).unwrap(),
                            EventSeq::new(1),
                            &sub_id,
                            MasteryLevel::DEVELOPING,
                            MasteryLevel::DEVELOPING,
                            Some(&evidence),
                            false,
                        )
                        .unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }

        let sub = seed.load_subskill(&sub_id).unwrap();
        assert_eq!(
            sub.last_applied_events.len(),
            THREADS as usize,
            "round {round}: lost last_applied_events entries: {:?}",
            sub.last_applied_events
        );
        assert_eq!(
            sub.evidence_at_current_level.len(),
            THREADS as usize,
            "round {round}: lost evidence"
        );
    }
}

#[test]
fn lock_free_load_never_modifies_a_torn_log_and_locked_append_repairs_it() {
    let tmp = TempDir::new().unwrap();
    let vault = VaultStore::open(tmp.path()).unwrap();
    let sid = SessionId::new("sess-torn-reader").unwrap();

    let lock = vault.acquire_session_lock(&sid).unwrap();
    vault
        .append_events(&lock, &[difficulty_env(1), difficulty_env(2)])
        .unwrap();

    // Another process is mid-append: half a line is on disk.
    let path = vault.session_events_path(&sid);
    {
        let mut f = OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(b"{\"schema_version\":1,\"seq\":3,\"partial")
            .unwrap();
    }
    let before = fs::read(&path).unwrap();

    // A lock-free reader sees the valid prefix and must not touch the writer's bytes.
    let loaded = vault.load_session_events(&sid).unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(
        fs::read(&path).unwrap() == before,
        "lock-free load modified the event log"
    );

    // The lock holder repairs the torn tail before appending.
    vault.append_events(&lock, &[difficulty_env(3)]).unwrap();
    drop(lock);

    let seqs: Vec<u64> = vault
        .load_session_events(&sid)
        .unwrap()
        .iter()
        .map(|e| e.seq.as_u64())
        .collect();
    assert_eq!(seqs, vec![1, 2, 3]);
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("partial"));
    assert!(raw.ends_with('\n'));
}
