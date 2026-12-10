//! `intersect study` resolves an existing topic by id, title, or slug and resumes it directly in
//! DeepStudySession instead of creating a duplicate slug.

mod common;

use std::path::Path;
use std::process::{Command as Process, Output};

use clap::Parser;
use common::JsonSession;
use intersect_cli::input::{Cli, Commands};
use intersect_domain::{FsrsState, MasteryLevel, Subskill, SubskillId, Topic, TopicId, TrackPhase};
use intersect_memory::VaultStore;
use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_intersect");

fn run_cli_ok(vault: &Path, args: &[&str]) -> Value {
    let output: Output = Process::new(BIN)
        .arg("--vault")
        .arg(vault)
        .args(["--mock", "--json", "--embedded"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "`intersect {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn topic_id() -> TopicId {
    TopicId::new("designing-data-intensive-applications").unwrap()
}

fn seed_placed_topic(vault_path: &Path) {
    let vault = VaultStore::open(vault_path).unwrap();
    let id = topic_id();
    vault
        .save_topic(&Topic {
            id: id.clone(),
            title: "Designing Data-Intensive Applications".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![
                SubskillId::new("reliability").unwrap(),
                SubskillId::new("scalability").unwrap(),
            ],
            parent_topic: None,
            overview_markdown: String::new(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: true,
            study_language: Default::default(),
        })
        .unwrap();
    for slug in ["reliability", "scalability"] {
        vault
            .save_subskill(&Subskill {
                id: SubskillId::new(slug).unwrap(),
                title: slug.into(),
                topics: vec![id.clone()],
                mastery_level: MasteryLevel::UNSEEN,
                target_level: MasteryLevel::INDEPENDENT,
                prerequisites: Vec::new(),
                prerequisite_weights: Default::default(),
                fsrs: FsrsState::default(),
                evidence_at_current_level: Vec::new(),
                last_applied_events: Default::default(),
                notes_markdown: String::new(),
                source_anchors: Vec::new(),
            })
            .unwrap();
    }
}

fn assert_single_placed_topic(vault_path: &Path) {
    let listed = run_cli_ok(vault_path, &["topics"]);
    let topics = listed["topics"].as_array().unwrap();
    let matches: Vec<&Value> = topics
        .iter()
        .filter(|topic| topic["topic_id"] == topic_id().as_str())
        .collect();
    assert_eq!(matches.len(), 1, "study must not create a duplicate topic");
}

#[test]
fn study_parses_topic_id_flag() {
    let cli = Cli::try_parse_from([
        "intersect",
        "study",
        "--topic-id",
        "designing-data-intensive-applications",
    ])
    .unwrap();
    let Commands::Study { topic, topic_id } = cli.command else {
        panic!("expected study command");
    };
    assert!(topic.is_none());
    assert_eq!(
        topic_id.as_deref(),
        Some("designing-data-intensive-applications")
    );
}

#[test]
fn study_by_title_resumes_the_existing_placed_topic() {
    let tmp = TempDir::new().unwrap();
    seed_placed_topic(tmp.path());

    let session = JsonSession::spawn(
        tmp.path(),
        &["study", "Designing Data-Intensive Applications"],
    );
    assert_eq!(
        session.first.view.header.phase,
        TrackPhase::DeepStudySession
    );
    assert_eq!(
        session.first.view.header.topic_id.as_ref(),
        Some(&topic_id())
    );
    session.finish();

    assert_single_placed_topic(tmp.path());
}

#[test]
fn study_by_title_is_case_insensitive() {
    let tmp = TempDir::new().unwrap();
    seed_placed_topic(tmp.path());

    let session = JsonSession::spawn(
        tmp.path(),
        &["study", "designing data-intensive applications"],
    );
    assert_eq!(
        session.first.view.header.phase,
        TrackPhase::DeepStudySession
    );
    session.finish();
}

#[test]
fn study_by_topic_id_resumes_directly() {
    let tmp = TempDir::new().unwrap();
    seed_placed_topic(tmp.path());

    let session = JsonSession::spawn(
        tmp.path(),
        &[
            "study",
            "--topic-id",
            "designing-data-intensive-applications",
        ],
    );
    assert_eq!(
        session.first.view.header.phase,
        TrackPhase::DeepStudySession
    );
    assert_eq!(
        session.first.view.header.topic_id.as_ref(),
        Some(&topic_id())
    );
    session.finish();

    assert_single_placed_topic(tmp.path());
}

#[test]
fn study_with_new_topic_preserves_topic_prompt() {
    let tmp = TempDir::new().unwrap();
    seed_placed_topic(tmp.path());

    let session = JsonSession::spawn(tmp.path(), &["study", "Raft Consensus"]);
    assert_eq!(
        session
            .first
            .view
            .header
            .topic_id
            .as_ref()
            .map(|id| id.as_str()),
        Some("raft-consensus")
    );
    session.finish();
}
