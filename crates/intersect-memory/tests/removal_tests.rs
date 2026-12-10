//! Deleting and resetting tracks, sessions, sources and captures: semantics, recoverability,
//! crash safety, and the traps around kept review sessions.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, BeliefId, BeliefRecord, BeliefStatus, CaptureId, CaptureItem,
    CaptureStatus, CheckKind, ConfidencePct, DomainEvent, EVENT_SCHEMA_VERSION, EventEnvelope,
    EventSeq, EvidenceRecord, FsrsState, MasteryLevel, PrerequisiteWeight, ReviewCredit,
    SemanticSurface, SessionId, SessionStage, SourceId, SourceKind, SourceRecord, StudyLanguage,
    Subskill, SubskillId, Topic, TopicId, TrackPhase, TurnMode, TurnNumber, WorkspaceHeader,
};
use intersect_memory::{
    RemovalOperation, RemovalTarget, SqliteIndex, SyncOutcome, VaultError, VaultStore, sync_path,
};
use tempfile::TempDir;

fn tid(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}
fn skid(raw: &str) -> SubskillId {
    SubskillId::new(raw).unwrap()
}
fn sid(raw: &str) -> SourceId {
    SourceId::new(raw).unwrap()
}
fn sess(raw: &str) -> SessionId {
    SessionId::new(raw).unwrap()
}
fn bid(raw: &str) -> BeliefId {
    BeliefId::new(raw).unwrap()
}

fn at() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
}

fn view(topic: &str) -> ActiveWorkspaceView {
    ActiveWorkspaceView {
        header: WorkspaceHeader {
            topic_id: Some(tid(topic)),
            phase: TrackPhase::DeepStudySession,
            stage: SessionStage::FrontierClimb,
            visible_focus: None,
            turn_mode: TurnMode::Normal,
            difficulty: Default::default(),
            paused: false,
        },
        surface: SemanticSurface::PromptAndReasonSurface {
            prompt_markdown: "Question?".into(),
            scaffold_card: None,
            explanation_card: None,
            timer_seconds: None,
            hint_locked: true,
        },
        last_feedback: None,
    }
}

fn evidence() -> EvidenceRecord {
    EvidenceRecord {
        level: MasteryLevel::DEVELOPING,
        turn: TurnNumber::new(2),
        kind: CheckKind::Prediction,
        unprompted: true,
        confidence_pct: ConfidencePct::new(80).unwrap(),
        recorded_at: at(),
    }
}

fn topic(id: &str, subskills: &[&str], parent: Option<&str>, sources: &[&str]) -> Topic {
    Topic {
        id: tid(id),
        title: format!("Title of {id}"),
        target_level: MasteryLevel::INDEPENDENT,
        subskills: subskills.iter().map(|s| skid(s)).collect(),
        parent_topic: parent.map(tid),
        overview_markdown: format!("# {id}\n"),
        sources: sources.iter().map(|s| sid(s)).collect(),
        source_scopes: Vec::new(),
        placement_completed: !subskills.is_empty(),
        study_language: StudyLanguage::Swedish,
    }
}

fn skill(id: &str, topics: &[&str], prereqs: &[&str], level: MasteryLevel) -> Subskill {
    let mut weights = BTreeMap::new();
    for p in prereqs {
        weights.insert(skid(p), PrerequisiteWeight::new(0.7).unwrap());
    }
    Subskill {
        id: skid(id),
        title: format!("Skill {id}"),
        topics: topics.iter().map(|t| tid(t)).collect(),
        mastery_level: level,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: prereqs.iter().map(|p| skid(p)).collect(),
        prerequisite_weights: weights,
        fsrs: FsrsState {
            stability: 4.0,
            difficulty: 6.0,
            last_reviewed: Some(at()),
            due: Some(at()),
        },
        evidence_at_current_level: vec![evidence()],
        last_applied_events: BTreeMap::new(),
        notes_markdown: format!("# {id}\n\nMy own notes about {id}.\n"),
        source_anchors: Vec::new(),
    }
}

fn belief(id: &str, subskills: &[&str]) -> BeliefRecord {
    BeliefRecord {
        id: bid(id),
        subskills: subskills.iter().map(|s| skid(s)).collect(),
        proposition: format!("Proposition {id}"),
        reasoning_pattern: "pattern".into(),
        status: BeliefStatus::ActiveMisconception,
        updated_at: at(),
    }
}

fn source(id: &str, origin: &Path, topics: &[&str]) -> SourceRecord {
    SourceRecord {
        id: sid(id),
        title: format!("Source {id}"),
        kind: SourceKind::Markdown,
        origin_path: origin.to_string_lossy().into_owned(),
        content_hash: format!("hash-{id}"),
        ingested_at: at(),
        chunk_count: 2,
        topics: topics.iter().map(|t| tid(t)).collect(),
        summary_markdown: format!("Summary of {id}\n"),
        detected_language: StudyLanguage::English,
    }
}

fn envelope(seq: u64, event: DomainEvent) -> EventEnvelope {
    EventEnvelope {
        schema_version: EVENT_SCHEMA_VERSION,
        seq: EventSeq::new(seq),
        at: at(),
        event,
    }
}

fn study_session(vault: &VaultStore, session: &str, topic_id: &str, touched: &str) {
    let id = sess(session);
    let lock = vault.acquire_session_lock(&id).unwrap();
    vault
        .append_events(
            &lock,
            &[
                envelope(
                    1,
                    DomainEvent::SessionStarted {
                        session_id: id.clone(),
                        topic_id: tid(topic_id),
                        topic_title: topic_id.into(),
                        target_level: MasteryLevel::INDEPENDENT,
                        reveal_threshold: 2,
                        initial_prompt: topic_id.into(),
                        ambiguous_intent: false,
                        allow_code_exercises: true,
                        scheduler: Default::default(),
                        source_ids: Vec::new(),
                        source_scopes: Vec::new(),
                        parent_topic: None,
                        topic_subskills: Vec::new(),
                        view: view(topic_id),
                    },
                ),
                envelope(
                    2,
                    DomainEvent::MasteryUpdated {
                        subskill_id: skid(touched),
                        before_level: MasteryLevel::UNSEEN,
                        after_level: MasteryLevel::NOVICE,
                        evidence_added: None,
                        evidence_cleared: false,
                    },
                ),
            ],
        )
        .unwrap();
    vault
        .write_session_debrief(
            &id,
            &intersect_domain::DebriefSummary {
                frontier_gains: Vec::new(),
                implicit_fire_refreshes: Vec::new(),
                newly_recorded_misconceptions: Vec::new(),
                summary_markdown: "done".into(),
            },
        )
        .unwrap();
}

/// A completed review whose events mention `touched`. `applied` marks the skill file as having
/// absorbed the review already, the way a live vault does.
fn review_session(vault: &VaultStore, session: &str, touched: &str) {
    let id = sess(session);
    let lock = vault.acquire_session_lock(&id).unwrap();
    let before = FsrsState::default();
    let after = FsrsState {
        stability: 9.0,
        difficulty: 4.0,
        last_reviewed: Some(at()),
        due: Some(at()),
    };
    vault
        .append_events(
            &lock,
            &[
                envelope(
                    1,
                    DomainEvent::ReviewSessionStarted {
                        session_id: id.clone(),
                        quick: false,
                        queue: vec![skid(touched)],
                        scheduler: Default::default(),
                        view: view("review"),
                    },
                ),
                envelope(
                    2,
                    DomainEvent::FsrsUpdated {
                        subskill_id: skid(touched),
                        credit: ReviewCredit::Explicit {
                            rating: intersect_domain::FsrsRating::Good,
                        },
                        before,
                        after,
                    },
                ),
            ],
        )
        .unwrap();
}

struct World {
    _tmp: TempDir,
    vault: VaultStore,
    origin_ddia: PathBuf,
    origin_shared: PathBuf,
    origin_other: PathBuf,
}

/// A book (`ddia`) with two chapters, a chapter sharing a skill with an unrelated track
/// (`rust-basics`), beliefs, sources, sessions, a kept review, and captures.
fn world() -> World {
    let tmp = TempDir::new().unwrap();
    let origin_dir = tmp.path().join("learner-files");
    fs::create_dir_all(&origin_dir).unwrap();
    let origin_ddia = origin_dir.join("ddia.md");
    let origin_shared = origin_dir.join("shared.md");
    let origin_other = origin_dir.join("other.md");
    for p in [&origin_ddia, &origin_shared, &origin_other] {
        fs::write(p, "# the learner's own file\n").unwrap();
    }
    let vault = VaultStore::open(tmp.path().join("vault")).unwrap();

    vault
        .save_topic(&topic("ddia", &[], None, &["ddia-src", "shared-src"]))
        .unwrap();
    vault
        .save_topic(&topic(
            "ddia-c1",
            &["log-skill", "shared-skill"],
            Some("ddia"),
            &["ddia-src", "shared-src"],
        ))
        .unwrap();
    vault
        .save_topic(&topic(
            "ddia-c2",
            &["index-skill"],
            Some("ddia"),
            &["ddia-src"],
        ))
        .unwrap();
    vault
        .save_topic(&topic(
            "rust-basics",
            &["shared-skill", "own-skill"],
            None,
            &["other-src", "shared-src"],
        ))
        .unwrap();

    vault
        .save_subskill(&skill(
            "shared-skill",
            &["ddia-c1", "rust-basics"],
            &[],
            MasteryLevel::GUIDED,
        ))
        .unwrap();
    vault
        .save_subskill(&skill(
            "log-skill",
            &["ddia-c1"],
            &["shared-skill"],
            MasteryLevel::DEVELOPING,
        ))
        .unwrap();
    vault
        .save_subskill(&skill(
            "index-skill",
            &["ddia-c2"],
            &["log-skill"],
            MasteryLevel::NOVICE,
        ))
        .unwrap();
    vault
        .save_subskill(&skill(
            "own-skill",
            &["rust-basics"],
            &["shared-skill"],
            MasteryLevel::NOVICE,
        ))
        .unwrap();

    vault
        .upsert_belief(&belief("b-log", &["log-skill"]))
        .unwrap();
    vault
        .upsert_belief(&belief("b-mixed", &["log-skill", "own-skill"]))
        .unwrap();
    vault
        .upsert_belief(&belief("b-shared", &["shared-skill"]))
        .unwrap();
    // The M1 multi-belief layout: one file, two records.
    let multi = format!(
        "---\nbeliefs:\n{}\n{}---\n# Older beliefs\n",
        yaml_belief("b-multi-index", "index-skill"),
        yaml_belief("b-multi-own", "own-skill"),
    );
    fs::write(vault.beliefs_dir().join("legacy-beliefs.md"), multi).unwrap();

    vault
        .save_source(&source(
            "ddia-src",
            &origin_ddia,
            &["ddia", "ddia-c1", "ddia-c2"],
        ))
        .unwrap();
    vault
        .save_source(&source(
            "shared-src",
            &origin_shared,
            &["ddia", "ddia-c1", "rust-basics"],
        ))
        .unwrap();
    vault
        .save_source(&source("other-src", &origin_other, &["rust-basics"]))
        .unwrap();

    study_session(&vault, "s-c1", "ddia-c1", "log-skill");
    study_session(&vault, "s-c2", "ddia-c2", "index-skill");
    study_session(&vault, "s-rust", "rust-basics", "own-skill");
    review_session(&vault, "rev-aaaa1111", "log-skill");

    for (id, status) in [
        ("cap-pending", CaptureStatus::Pending),
        (
            "cap-mapped",
            CaptureStatus::Mapped {
                topic_id: tid("ddia-c1"),
            },
        ),
    ] {
        vault
            .save_capture(&CaptureItem {
                id: CaptureId::new(id).unwrap(),
                concept: format!("Concept {id}"),
                source: None,
                captured_at: at(),
                status,
            })
            .unwrap();
    }

    // A live vault has already folded its sessions into the skill files (reconcile at open).
    let root = vault.root().to_path_buf();
    drop(vault);
    let vault = VaultStore::open(root).unwrap();

    World {
        _tmp: tmp,
        vault,
        origin_ddia,
        origin_shared,
        origin_other,
    }
}

fn yaml_belief(id: &str, subskill: &str) -> String {
    format!(
        "  - id: {id}\n    subskills:\n      - {subskill}\n    proposition: Prop {id}\n    reasoning_pattern: p\n    status: active_misconception\n    updated_at: 2026-12-10T12:00:00Z\n"
    )
}

fn delete_book(delete_sources: bool) -> RemovalTarget {
    RemovalTarget::DeleteTopic {
        topic_id: tid("ddia"),
        delete_sources,
    }
}

fn exists(vault: &VaultStore, rel: &str) -> bool {
    vault.root().join(rel).exists()
}

fn trash_entries(vault: &VaultStore) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = fs::read_dir(vault.trash_dir())
        .map(|dir| dir.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    entries.sort();
    entries
}

#[test]
fn deleting_a_book_removes_its_chapters_skills_sessions_and_beliefs_but_keeps_shared_skills() {
    let w = world();
    let preview = w.vault.preview_removal(&delete_book(false)).unwrap();
    assert_eq!(preview.operation, RemovalOperation::DeleteTopic);
    assert!(preview.is_book);
    assert_eq!(preview.chapters, 2);
    assert_eq!(preview.skills, 2, "log-skill and index-skill are exclusive");
    assert_eq!(preview.shared_skills_kept, 1, "shared-skill stays");
    assert_eq!(
        preview.sessions, 2,
        "s-c1 and s-c2, not the review or s-rust"
    );
    assert_eq!(
        preview.beliefs, 2,
        "b-log and b-multi-index; b-mixed keeps own-skill"
    );
    assert_eq!(preview.sources, 0, "sources stay unless asked for");
    assert_eq!(
        preview.removable_sources, 1,
        "only ddia-src is used by nothing else"
    );

    let outcome = w.vault.apply_removal(&delete_book(false)).unwrap();
    assert_eq!(
        outcome.preview, preview,
        "the dialog counts are the executed counts"
    );

    // The track, its chapters, exclusive skills and sessions are gone from their folders.
    for gone in [
        "topics/ddia.md",
        "topics/ddia-c1.md",
        "topics/ddia-c2.md",
        "subskills/log-skill.md",
        "subskills/index-skill.md",
        "sessions/s-c1.events.jsonl",
        "sessions/s-c1.md",
        "sessions/s-c2.events.jsonl",
        "beliefs/b-log.md",
    ] {
        assert!(!exists(&w.vault, gone), "{gone} should be gone");
    }
    // Unrelated work stays.
    for kept in [
        "topics/rust-basics.md",
        "subskills/shared-skill.md",
        "subskills/own-skill.md",
        "sessions/s-rust.events.jsonl",
        "sessions/rev-aaaa1111.events.jsonl",
        "beliefs/b-shared.md",
        "beliefs/b-mixed.md",
        "beliefs/legacy-beliefs.md",
        "sources/ddia-src.md",
        "sources/shared-src.md",
        "sources/other-src.md",
    ] {
        assert!(exists(&w.vault, kept), "{kept} should stay");
    }

    // Shared skill: progress intact, the deleted track stripped from it.
    let shared = w.vault.load_subskill(&skid("shared-skill")).unwrap();
    assert_eq!(shared.topics, vec![tid("rust-basics")]);
    assert_eq!(shared.mastery_level, MasteryLevel::GUIDED);
    assert_eq!(shared.fsrs.stability, 4.0);
    assert_eq!(shared.evidence_at_current_level.len(), 1);

    // Surviving skills lose references to deleted ones.
    let own = w.vault.load_subskill(&skid("own-skill")).unwrap();
    assert_eq!(own.prerequisites, vec![skid("shared-skill")]);

    // A belief about a deleted and a surviving skill keeps only the survivor; the multi-belief
    // file keeps its other record.
    let beliefs = w.vault.load_beliefs().unwrap();
    let ids: Vec<&str> = beliefs.iter().map(|b| b.id.as_str()).collect();
    assert!(!ids.contains(&"b-log"));
    assert!(!ids.contains(&"b-multi-index"));
    assert!(ids.contains(&"b-multi-own"));
    let mixed = beliefs.iter().find(|b| b.id.as_str() == "b-mixed").unwrap();
    assert_eq!(mixed.subskills, vec![skid("own-skill")]);

    // Sources keep their notes but forget the deleted tracks.
    let ddia_src = w.vault.load_source(&sid("ddia-src")).unwrap();
    assert!(ddia_src.topics.is_empty());
    let shared_src = w.vault.load_source(&sid("shared-src")).unwrap();
    assert_eq!(shared_src.topics, vec![tid("rust-basics")]);
    let rust = w.vault.load_topic(&tid("rust-basics")).unwrap();
    assert_eq!(rust.sources, vec![sid("other-src"), sid("shared-src")]);

    // A capture that pointed at a deleted track can be started again.
    let mapped = w
        .vault
        .load_capture(&CaptureId::new("cap-mapped").unwrap())
        .unwrap();
    assert_eq!(mapped.status, CaptureStatus::Pending);

    // The learner's own files are never touched.
    for origin in [&w.origin_ddia, &w.origin_shared, &w.origin_other] {
        assert_eq!(
            fs::read_to_string(origin).unwrap(),
            "# the learner's own file\n"
        );
    }

    // The lists are clean.
    let dag = w.vault.load_dag().unwrap();
    assert_eq!(
        dag.topics.keys().map(|t| t.as_str()).collect::<Vec<_>>(),
        vec!["rust-basics"]
    );
    assert_eq!(
        dag.subskills.keys().map(|t| t.as_str()).collect::<Vec<_>>(),
        vec!["own-skill", "shared-skill"]
    );
    let sessions: Vec<String> = w
        .vault
        .list_session_ids()
        .unwrap()
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(sessions, vec!["rev-aaaa1111", "s-rust"]);
}

#[test]
fn everything_removed_is_recoverable_from_the_trash() {
    let w = world();
    let before_log = fs::read_to_string(w.vault.root().join("subskills/log-skill.md")).unwrap();
    let before_shared =
        fs::read_to_string(w.vault.root().join("subskills/shared-skill.md")).unwrap();
    let outcome = w.vault.apply_removal(&delete_book(false)).unwrap();

    let trash = &outcome.trash_path;
    assert!(trash.starts_with(w.vault.trash_dir()));
    let name = trash.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.ends_with("-ddia"),
        "named `<timestamp>-<id>`, got {name}"
    );
    assert!(
        name.contains('T') && name.contains('Z'),
        "UTC timestamp, got {name}"
    );

    // Deleted files moved, byte for byte, at their relative paths.
    assert_eq!(
        fs::read_to_string(trash.join("subskills/log-skill.md")).unwrap(),
        before_log
    );
    assert!(trash.join("topics/ddia-c1.md").exists());
    assert!(trash.join("sessions/s-c1.events.jsonl").exists());
    assert!(trash.join("beliefs/b-log.md").exists());
    // Edited files keep their pre-image.
    assert_eq!(
        fs::read_to_string(trash.join("subskills/shared-skill.md")).unwrap(),
        before_shared
    );
    assert!(trash.join("beliefs/b-mixed.md").exists());
    assert!(trash.join("beliefs/legacy-beliefs.md").exists());
    assert!(trash.join("sources/ddia-src.md").exists());

    let manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(trash.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["operation"], "delete_topic");
    assert_eq!(manifest["target"], "ddia");
    let moved: Vec<&str> = manifest["moved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(moved.contains(&"topics/ddia.md"));
    assert!(moved.contains(&"subskills/log-skill.md"));
    let edited: Vec<&str> = manifest["edited"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(edited.contains(&"subskills/shared-skill.md"));

    // Restoring the trash by hand puts the vault back.
    for rel in moved.iter().chain(edited.iter()) {
        fs::copy(trash.join(rel), w.vault.root().join(rel)).unwrap();
    }
    let dag = w.vault.load_dag().unwrap();
    assert!(dag.topics.contains_key(&tid("ddia-c1")));
    assert!(dag.subskills.contains_key(&skid("log-skill")));
    assert_eq!(
        dag.subskills[&skid("shared-skill")].topics,
        vec![tid("ddia-c1"), tid("rust-basics")]
    );
}

#[test]
fn deleting_with_sources_removes_only_sources_no_remaining_track_uses() {
    let w = world();
    let preview = w.vault.preview_removal(&delete_book(true)).unwrap();
    assert_eq!(preview.sources, 1);
    let outcome = w.vault.apply_removal(&delete_book(true)).unwrap();
    assert_eq!(outcome.preview, preview);
    assert!(!exists(&w.vault, "sources/ddia-src.md"));
    assert!(
        exists(&w.vault, "sources/shared-src.md"),
        "rust-basics still uses it"
    );
    assert!(exists(&w.vault, "sources/other-src.md"));
    assert!(outcome.trash_path.join("sources/ddia-src.md").exists());
    assert_eq!(outcome.removed_sources, vec![sid("ddia-src")]);
    // The learner's original file survives every operation.
    assert_eq!(
        fs::read_to_string(&w.origin_ddia).unwrap(),
        "# the learner's own file\n"
    );
    assert!(w.origin_shared.exists() && w.origin_other.exists());
}

#[test]
fn deleting_one_chapter_leaves_the_book_and_its_other_chapters() {
    let w = world();
    let target = RemovalTarget::DeleteTopic {
        topic_id: tid("ddia-c2"),
        delete_sources: false,
    };
    let preview = w.vault.preview_removal(&target).unwrap();
    assert!(!preview.is_book);
    assert_eq!(preview.chapters, 0);
    assert_eq!(preview.skills, 1);
    assert_eq!(preview.sessions, 1);
    w.vault.apply_removal(&target).unwrap();
    let dag = w.vault.load_dag().unwrap();
    assert!(dag.topics.contains_key(&tid("ddia")));
    assert!(dag.topics.contains_key(&tid("ddia-c1")));
    assert!(!dag.topics.contains_key(&tid("ddia-c2")));
    assert!(dag.subskills.contains_key(&skid("log-skill")));
    assert!(!dag.subskills.contains_key(&skid("index-skill")));
    assert!(exists(&w.vault, "sessions/s-c1.events.jsonl"));
    assert!(!exists(&w.vault, "sessions/s-c2.events.jsonl"));
}

#[test]
fn reset_keeps_the_track_and_returns_its_exclusive_skills_to_new() {
    let w = world();
    // A review already folded into log-skill: its marker must survive the reset.
    let mut log = w.vault.load_subskill(&skid("log-skill")).unwrap();
    log.last_applied_events
        .insert(sess("rev-aaaa1111"), EventSeq::new(2));
    w.vault.save_subskill(&log).unwrap();

    let target = RemovalTarget::ResetTopic {
        topic_id: tid("ddia-c1"),
    };
    let preview = w.vault.preview_removal(&target).unwrap();
    assert_eq!(preview.operation, RemovalOperation::ResetTopic);
    assert_eq!(preview.skills, 1, "log-skill is exclusive to ddia-c1");
    assert_eq!(preview.shared_skills_kept, 1);
    assert_eq!(preview.sessions, 1);
    assert_eq!(preview.beliefs, 1, "b-log is only about log-skill");
    let outcome = w.vault.apply_removal(&target).unwrap();
    assert_eq!(outcome.preview, preview);

    let topic = w.vault.load_topic(&tid("ddia-c1")).unwrap();
    assert!(
        !topic.placement_completed,
        "the next start begins with the diagnostic"
    );
    assert_eq!(topic.sources, vec![sid("ddia-src"), sid("shared-src")]);
    assert_eq!(topic.study_language, StudyLanguage::Swedish);
    assert_eq!(topic.parent_topic, Some(tid("ddia")));
    assert_eq!(
        topic.subskills,
        vec![skid("log-skill"), skid("shared-skill")]
    );

    let log = w.vault.load_subskill(&skid("log-skill")).unwrap();
    assert_eq!(log.mastery_level, MasteryLevel::UNSEEN);
    assert_eq!(log.fsrs, FsrsState::default());
    assert!(log.evidence_at_current_level.is_empty());
    assert_eq!(
        log.notes_markdown, "# log-skill\n\nMy own notes about log-skill.\n",
        "the planner's scope for the skill stays: start over does not re-run the planner"
    );
    assert_eq!(
        log.prerequisites,
        vec![skid("shared-skill")],
        "the skill map stays"
    );
    assert_eq!(log.topics, vec![tid("ddia-c1")]);
    assert_eq!(
        log.last_applied_events.get(&sess("rev-aaaa1111")),
        Some(&EventSeq::new(2)),
        "markers stay, or a kept session would replay its mastery"
    );

    let shared = w.vault.load_subskill(&skid("shared-skill")).unwrap();
    assert_eq!(
        shared.mastery_level,
        MasteryLevel::GUIDED,
        "shared progress is kept"
    );
    assert_eq!(shared.fsrs.stability, 4.0);

    assert!(!exists(&w.vault, "sessions/s-c1.events.jsonl"));
    assert!(exists(&w.vault, "sessions/s-c2.events.jsonl"));
    assert!(exists(&w.vault, "sessions/rev-aaaa1111.events.jsonl"));
    assert!(!exists(&w.vault, "beliefs/b-log.md"));
    let mixed = w
        .vault
        .load_beliefs()
        .unwrap()
        .into_iter()
        .find(|b| b.id.as_str() == "b-mixed")
        .unwrap();
    assert_eq!(mixed.subskills, vec![skid("own-skill")]);
    assert!(outcome.trash_path.join("subskills/log-skill.md").exists());
    assert!(
        fs::read_to_string(outcome.trash_path.join("subskills/log-skill.md"))
            .unwrap()
            .contains("My own notes about log-skill")
    );
}

#[test]
fn reset_on_a_book_applies_to_every_chapter() {
    let w = world();
    let target = RemovalTarget::ResetTopic {
        topic_id: tid("ddia"),
    };
    let preview = w.vault.preview_removal(&target).unwrap();
    assert!(preview.is_book);
    assert_eq!(preview.chapters, 2);
    assert_eq!(preview.skills, 2);
    assert_eq!(preview.sessions, 2);
    w.vault.apply_removal(&target).unwrap();
    for chapter in ["ddia-c1", "ddia-c2"] {
        assert!(
            !w.vault
                .load_topic(&tid(chapter))
                .unwrap()
                .placement_completed
        );
    }
    for skill in ["log-skill", "index-skill"] {
        assert_eq!(
            w.vault.load_subskill(&skid(skill)).unwrap().mastery_level,
            MasteryLevel::UNSEEN
        );
    }
    assert_eq!(
        w.vault
            .load_subskill(&skid("own-skill"))
            .unwrap()
            .mastery_level,
        MasteryLevel::NOVICE
    );
}

#[test]
fn a_kept_review_that_mentions_a_deleted_skill_does_not_break_open_or_rebuild() {
    // Trap 1.
    let w = world();
    w.vault.apply_removal(&delete_book(true)).unwrap();
    let root = w.vault.root().to_path_buf();
    let reopened = VaultStore::open(&root).expect("open reconciles the kept review");
    let events = reopened.load_session_events(&sess("rev-aaaa1111")).unwrap();
    assert_eq!(events.len(), 2, "the review is untouched");
    let mut index = SqliteIndex::open_or_rebuild(&reopened).unwrap();
    index
        .rebuild_from_vault(&reopened)
        .expect("rebuild succeeds");
    assert_eq!(index.session_event_count(&sess("rev-aaaa1111")).unwrap(), 2);
}

#[test]
fn reopening_after_a_reset_does_not_replay_a_kept_session_onto_the_reset_skill() {
    // Trap 2. The review's FSRS update is already folded into log-skill (marker present).
    let w = world();
    let root = w.vault.root().to_path_buf();
    let mut log = w.vault.load_subskill(&skid("log-skill")).unwrap();
    log.fsrs = FsrsState {
        stability: 9.0,
        difficulty: 4.0,
        last_reviewed: Some(at()),
        due: Some(at()),
    };
    log.last_applied_events
        .insert(sess("rev-aaaa1111"), EventSeq::new(2));
    w.vault.save_subskill(&log).unwrap();

    w.vault
        .apply_removal(&RemovalTarget::ResetTopic {
            topic_id: tid("ddia-c1"),
        })
        .unwrap();
    let reopened = VaultStore::open(&root).unwrap();
    let log = reopened.load_subskill(&skid("log-skill")).unwrap();
    assert_eq!(
        log.fsrs,
        FsrsState::default(),
        "no replay of the kept review"
    );
    assert_eq!(log.mastery_level, MasteryLevel::UNSEEN);
    let mut index = SqliteIndex::open_or_rebuild(&reopened).unwrap();
    index.rebuild_from_vault(&reopened).unwrap();
    assert_eq!(
        reopened.load_subskill(&skid("log-skill")).unwrap().fsrs,
        FsrsState::default()
    );
}

#[test]
fn after_delete_and_rebuild_nothing_comes_back() {
    // Trap 4.
    let w = world();
    let mut index = SqliteIndex::open_or_rebuild(&w.vault).unwrap();
    index.rebuild_from_vault(&w.vault).unwrap();
    assert_eq!(index.source_count().unwrap(), 3);
    assert_eq!(index.session_event_count(&sess("s-c1")).unwrap(), 2);

    let outcome = w.vault.apply_removal(&delete_book(true)).unwrap();
    index.apply_removal(&w.vault, &outcome).unwrap();
    // The live index is already clean ...
    assert_eq!(index.topic_count().unwrap(), 1);
    assert_eq!(index.subskill_count().unwrap(), 2);
    assert_eq!(index.source_count().unwrap(), 2);
    assert_eq!(index.session_event_count(&sess("s-c1")).unwrap(), 0);
    assert_eq!(index.session_event_count(&sess("s-c2")).unwrap(), 0);
    assert_eq!(index.belief_count().unwrap(), 3);
    assert!(index.search_fts("\"log-skill\"").unwrap().is_empty());
    assert_eq!(
        index.dag_edge_count().unwrap(),
        1,
        "only own-skill after shared-skill"
    );
    let live = (
        index.topic_count().unwrap(),
        index.subskill_count().unwrap(),
        index.source_count().unwrap(),
        index.belief_count().unwrap(),
        index.dag_edge_count().unwrap(),
    );
    // ... and a rebuild from the vault agrees with it.
    index.rebuild_from_vault(&w.vault).unwrap();
    let rebuilt = (
        index.topic_count().unwrap(),
        index.subskill_count().unwrap(),
        index.source_count().unwrap(),
        index.belief_count().unwrap(),
        index.dag_edge_count().unwrap(),
    );
    assert_eq!(live, rebuilt);
    assert_eq!(index.capture_count().unwrap(), 2);
}

#[test]
fn deleting_a_session_keeps_the_progress_it_earned() {
    let w = world();
    let mut log = w.vault.load_subskill(&skid("log-skill")).unwrap();
    log.mastery_level = MasteryLevel::INDEPENDENT;
    w.vault.save_subskill(&log).unwrap();
    let target = RemovalTarget::DeleteSession {
        session_id: sess("s-c1"),
    };
    let preview = w.vault.preview_removal(&target).unwrap();
    assert_eq!(preview.sessions, 1);
    assert_eq!(preview.skills, 0);
    let outcome = w.vault.apply_removal(&target).unwrap();
    assert!(!exists(&w.vault, "sessions/s-c1.events.jsonl"));
    assert!(!exists(&w.vault, "sessions/s-c1.md"));
    assert!(
        outcome
            .trash_path
            .join("sessions/s-c1.events.jsonl")
            .exists()
    );
    assert_eq!(
        w.vault
            .load_subskill(&skid("log-skill"))
            .unwrap()
            .mastery_level,
        MasteryLevel::INDEPENDENT
    );
    assert!(exists(&w.vault, "topics/ddia-c1.md"));
}

#[test]
fn a_source_in_use_is_refused_with_the_tracks_that_use_it() {
    let w = world();
    let target = RemovalTarget::DeleteSource {
        source_id: sid("shared-src"),
    };
    let preview = w.vault.preview_removal(&target).unwrap();
    let mut blocked: Vec<&str> = preview
        .blocked_by
        .iter()
        .map(|t| t.topic_id.as_str())
        .collect();
    blocked.sort();
    assert_eq!(blocked, vec!["ddia", "ddia-c1", "rust-basics"]);
    match w.vault.apply_removal(&target) {
        Err(VaultError::SourceInUse { source_id, topics }) => {
            assert_eq!(source_id, sid("shared-src"));
            assert!(topics.iter().any(|t| t.contains("rust-basics")));
        }
        other => panic!("expected SourceInUse, got {other:?}"),
    }
    assert!(exists(&w.vault, "sources/shared-src.md"));
    assert!(
        trash_entries(&w.vault).is_empty(),
        "a refusal changes nothing"
    );
}

#[test]
fn an_unused_source_is_removed_and_the_original_file_is_untouched() {
    let w = world();
    w.vault
        .apply_removal(&RemovalTarget::DeleteTopic {
            topic_id: tid("rust-basics"),
            delete_sources: false,
        })
        .unwrap();
    let target = RemovalTarget::DeleteSource {
        source_id: sid("other-src"),
    };
    assert!(
        w.vault
            .preview_removal(&target)
            .unwrap()
            .blocked_by
            .is_empty()
    );
    let outcome = w.vault.apply_removal(&target).unwrap();
    assert!(!exists(&w.vault, "sources/other-src.md"));
    assert!(outcome.trash_path.join("sources/other-src.md").exists());
    assert_eq!(
        fs::read_to_string(&w.origin_other).unwrap(),
        "# the learner's own file\n"
    );
}

#[test]
fn deleting_a_capture_moves_its_note_to_the_trash() {
    let w = world();
    let id = CaptureId::new("cap-pending").unwrap();
    let outcome = w
        .vault
        .apply_removal(&RemovalTarget::DeleteCapture {
            capture_id: id.clone(),
        })
        .unwrap();
    assert!(w.vault.load_capture(&id).is_err());
    assert!(outcome.trash_path.join("captures/cap-pending.md").exists());
    assert_eq!(w.vault.list_captures().unwrap().len(), 1);
}

#[test]
fn unknown_targets_are_not_found() {
    let w = world();
    assert!(matches!(
        w.vault.preview_removal(&RemovalTarget::ResetTopic {
            topic_id: tid("nope")
        }),
        Err(VaultError::TopicNotFound(_))
    ));
    assert!(matches!(
        w.vault.preview_removal(&RemovalTarget::DeleteSession {
            session_id: sess("nope")
        }),
        Err(VaultError::SessionNotFound(_))
    ));
}

#[test]
fn nothing_in_the_trash_is_ever_read_back() {
    let w = world();
    let outcome = w.vault.apply_removal(&delete_book(true)).unwrap();
    // The trashed copies are real vault documents at vault-shaped paths.
    assert!(outcome.trash_path.join("topics/ddia-c1.md").exists());
    let dag = w.vault.load_dag().unwrap();
    assert!(!dag.topics.contains_key(&tid("ddia-c1")));
    assert!(
        w.vault
            .list_sources()
            .unwrap()
            .iter()
            .all(|s| s.id != sid("ddia-src"))
    );
    assert_eq!(w.vault.list_session_ids().unwrap().len(), 2);
    // The watcher ignores trash paths even when a file there changes.
    let mut index = SqliteIndex::open_or_rebuild(&w.vault).unwrap();
    for rel in [
        "topics/ddia-c1.md",
        "subskills/log-skill.md",
        "sources/ddia-src.md",
    ] {
        let outcome = sync_path(&w.vault, &mut index, &outcome.trash_path.join(rel)).unwrap();
        assert_eq!(outcome, SyncOutcome::Ignored);
    }
    index.rebuild_from_vault(&w.vault).unwrap();
    assert_eq!(index.topic_count().unwrap(), 1);
}

fn snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, String>) {
        // Each world lives in its own temp dir; its path is not part of the comparison.
        let tmp = root.parent().unwrap().to_string_lossy().into_owned();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if rel.starts_with(".trash")
                || rel.starts_with(".intersect-index")
                || rel.ends_with(".lock")
                || rel.contains(".tmp.")
            {
                continue;
            }
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                out.insert(
                    rel,
                    String::from_utf8_lossy(&fs::read(&path).unwrap()).replace(&tmp, "<tmp>"),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn crash_and_rerun(target: &RemovalTarget) {
    let reference = {
        let w = world();
        w.vault.apply_removal(target).unwrap();
        snapshot(w.vault.root())
    };
    let mut crash_points = 0;
    for stop_after in 0.. {
        let w = world();
        match w.vault.apply_removal_stopping_after(target, stop_after) {
            Ok(_) => break,
            Err(_) => crash_points += 1,
        }
        // A crash midway leaves a vault that opens and lists cleanly ...
        let reopened = VaultStore::open(w.vault.root())
            .unwrap_or_else(|e| panic!("vault must open after a crash at step {stop_after}: {e}"));
        reopened.load_dag().unwrap();
        reopened.load_beliefs().unwrap();
        reopened.list_sources().unwrap();
        let mut index = SqliteIndex::open_or_rebuild(&reopened).unwrap();
        index.rebuild_from_vault(&reopened).unwrap();
        // ... and running the same removal again finishes it.
        reopened
            .apply_removal(target)
            .unwrap_or_else(|e| panic!("rerun after a crash at step {stop_after} failed: {e}"));
        let got = snapshot(w.vault.root());
        let differing: Vec<String> = got
            .keys()
            .chain(reference.keys())
            .filter(|k| got.get(*k) != reference.get(*k))
            .map(|k| {
                format!(
                    "{k}:\n--- rerun\n{}\n--- clean\n{}",
                    got.get(k).map(String::as_str).unwrap_or("<missing>"),
                    reference.get(k).map(String::as_str).unwrap_or("<missing>")
                )
            })
            .collect();
        assert!(
            differing.is_empty(),
            "rerun after a crash at step {stop_after} must end where one clean run ends: {}",
            differing.join("\n")
        );
    }
    assert!(
        crash_points > 3,
        "the removal must have several steps to crash between"
    );
}

#[test]
fn a_crash_midway_leaves_an_openable_vault_and_rerunning_finishes_a_delete() {
    crash_and_rerun(&delete_book(true));
}

#[test]
fn a_crash_midway_leaves_an_openable_vault_and_rerunning_finishes_a_reset() {
    crash_and_rerun(&RemovalTarget::ResetTopic {
        topic_id: tid("ddia"),
    });
}

#[test]
fn starting_over_notes_that_the_skill_map_is_kept_until_the_topic_is_deleted() {
    let w = world();
    assert!(!w.vault.skill_map_kept(&tid("ddia-c1")));
    w.vault
        .apply_removal(&RemovalTarget::ResetTopic {
            topic_id: tid("ddia"),
        })
        .unwrap();
    assert!(w.vault.skill_map_kept(&tid("ddia-c1")));
    assert!(w.vault.skill_map_kept(&tid("ddia-c2")));
    assert!(
        !w.vault.skill_map_kept(&tid("rust-basics")),
        "other tracks are untouched"
    );
    w.vault
        .apply_removal(&RemovalTarget::DeleteTopic {
            topic_id: tid("ddia"),
            delete_sources: false,
        })
        .unwrap();
    assert!(!w.vault.skill_map_kept(&tid("ddia-c1")));
}
