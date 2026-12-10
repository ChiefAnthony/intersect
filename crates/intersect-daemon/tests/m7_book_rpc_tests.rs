//! M7 Wave 2b: source outline, book planning, and session-start inheritance over JSON-RPC.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use intersect_agents::{CompletionRequest, MockLlmProvider};
use intersect_daemon::{Daemon, DaemonHandle, DaemonOptions, spawn_duplex_connection};
use intersect_domain::{DomainEvent, SessionId, SourceId, StudyLanguage, SubskillId, TopicId};
use intersect_memory::{SqliteIndex, VaultStore};
use intersect_protocol::methods;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::time::timeout;

const FRAME_TIMEOUT: Duration = Duration::from_secs(20);

fn options(tmp: &TempDir) -> DaemonOptions {
    let mut options = DaemonOptions::new(tmp.path(), Arc::new(MockLlmProvider::new()));
    options.socket_path = tmp.path().join("intersect.sock");
    options.start_watcher = false;
    options.mock = true;
    options
}

async fn start(tmp: &TempDir) -> (Daemon, RpcClient) {
    let daemon = Daemon::start(options(tmp)).await.unwrap();
    let client = connect(&daemon.handle()).await;
    (daemon, client)
}

fn options_with_recorder(
    tmp: &TempDir,
    recorded: Arc<Mutex<Vec<CompletionRequest>>>,
) -> DaemonOptions {
    let mut options = DaemonOptions::new(
        tmp.path(),
        Arc::new(MockLlmProvider::with_recorder(recorded)),
    );
    options.socket_path = tmp.path().join("intersect.sock");
    options.start_watcher = false;
    options.mock = true;
    options
}

async fn start_with_recorder(
    tmp: &TempDir,
) -> (Daemon, RpcClient, Arc<Mutex<Vec<CompletionRequest>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let daemon = Daemon::start(options_with_recorder(tmp, Arc::clone(&recorded)))
        .await
        .unwrap();
    let client = connect(&daemon.handle()).await;
    (daemon, client, recorded)
}

struct RpcClient {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next_id: u64,
}

impl RpcClient {
    fn new(stream: DuplexStream) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut line = serde_json::to_string(&frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        loop {
            let mut response = String::new();
            let read = timeout(FRAME_TIMEOUT, self.reader.read_line(&mut response))
                .await
                .expect("timed out waiting for a daemon frame")
                .unwrap();
            assert!(read > 0, "the daemon closed the connection");
            let value: Value = serde_json::from_str(response.trim()).unwrap();
            if value.get("id") == Some(&json!(id)) {
                return value;
            }
        }
    }

    async fn call_ok(&mut self, method: &str, params: Value) -> Value {
        let frame = self.call(method, params).await;
        if let Some(error) = frame.get("error") {
            panic!("request `{method}` failed: {error}");
        }
        frame["result"].clone()
    }

    async fn call_error(&mut self, method: &str, params: Value) -> Value {
        let frame = self.call(method, params).await;
        frame
            .get("error")
            .cloned()
            .unwrap_or_else(|| panic!("request `{method}` unexpectedly succeeded: {frame}"))
    }
}

async fn connect(handle: &DaemonHandle) -> RpcClient {
    let (client, server) = tokio::io::duplex(64 * 1024);
    spawn_duplex_connection(handle, server);
    RpcClient::new(client)
}

fn write_book(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("distributed-systems.md");
    std::fs::write(
        &path,
        "# Introduction\n\nConsensus begins with a shared problem statement.\n\n\
         # Methods\n\nLeaders replicate a log to a quorum.\n\n\
         # Introduction\n\nA second introduction keeps the duplicate-title case honest.\n",
    )
    .unwrap();
    path
}

async fn ingest_book(client: &mut RpcClient, path: &Path) -> String {
    ingest_source(client, path, "Distributed Systems").await
}

async fn ingest_source(client: &mut RpcClient, path: &Path, title: &str) -> String {
    let result = client
        .call_ok(
            methods::INGEST_SOURCE,
            json!({
                "path": path.to_string_lossy(),
                "title": title,
            }),
        )
        .await;
    result["source"]["source_id"].as_str().unwrap().to_owned()
}

fn write_other_book(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("other-systems.md");
    std::fs::write(
        &path,
        "# Alpha\n\nA first chapter about ordering.\n\n\
         # Beta\n\nA second chapter about durability.\n",
    )
    .unwrap();
    path
}

fn open_vault(daemon: &Daemon) -> VaultStore {
    VaultStore::open_without_reconcile(daemon.vault_path()).unwrap()
}

fn source_counts(vault: &VaultStore, source_id: &SourceId) -> (usize, usize) {
    let index = SqliteIndex::open_or_rebuild(vault).unwrap();
    (
        index.list_source_chunks(source_id, 10_000).unwrap().len(),
        index.source_vector_count().unwrap(),
    )
}

fn session_started(vault: &VaultStore, session_id: &str) -> DomainEvent {
    let session_id = SessionId::new(session_id).unwrap();
    let events = vault.load_session_events(&session_id).unwrap();
    events
        .into_iter()
        .find_map(|envelope| match envelope.event {
            event @ DomainEvent::SessionStarted { .. } => Some(event),
            _ => None,
        })
        .expect("session_started event")
}

#[tokio::test]
async fn get_source_outline_returns_ordered_sections_and_not_found() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;

    let outline = client
        .call_ok(
            methods::GET_SOURCE_OUTLINE,
            json!({ "source_id": source_id }),
        )
        .await;
    assert_eq!(outline["source"]["source_id"], json!(source_id));
    let sections = outline["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 3, "{sections:?}");
    assert_eq!(sections[0]["title"], json!("Introduction"));
    assert_eq!(sections[1]["title"], json!("Methods"));
    assert_eq!(sections[2]["title"], json!("Introduction"));
    assert_eq!(sections[0]["section_index"], json!(0));
    assert_eq!(sections[2]["section_index"], json!(2));

    let missing = client
        .call_error(
            methods::GET_SOURCE_OUTLINE,
            json!({ "source_id": "missing-source" }),
        )
        .await;
    assert_eq!(missing["data"]["kind"], json!("not_found"), "{missing}");

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn plan_book_creates_container_and_distinct_chapter_ids_without_losing_chunks() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;
    let source = SourceId::new(source_id.clone()).unwrap();
    let before = source_counts(&open_vault(&daemon), &source);
    assert!(before.0 > 0);

    let plan = client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;
    assert_eq!(plan["parent_topic"]["is_book_container"], json!(true));
    assert_eq!(plan["parent_topic"]["subskill_count"], json!(0));
    assert_eq!(plan["parent_topic"]["sources"], json!([source_id.clone()]));
    let parent_id = plan["parent_topic"]["topic_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(parent_id, "distributed-systems");

    let chapters = plan["chapter_topics"].as_array().unwrap();
    let ids: Vec<&str> = chapters
        .iter()
        .map(|chapter| chapter["topic_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 3, "{chapters:?}");
    assert!(
        ids.iter().collect::<std::collections::BTreeSet<_>>().len() == 3,
        "chapter ids must be distinct, including duplicate Introduction sections: {ids:?}"
    );
    assert_eq!(ids[0], "distributed-systems-ch01-introduction");
    assert_eq!(ids[1], "distributed-systems-ch02-methods");
    assert_eq!(ids[2], "distributed-systems-ch03-introduction");
    for chapter in chapters {
        assert_eq!(chapter["parent_topic"], json!(parent_id));
        assert_ne!(chapter["is_book_container"], json!(true));
        assert_eq!(chapter["sources"], json!([source_id.clone()]));
    }

    let again = client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;
    let again_ids: Vec<&str> = again["chapter_topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| chapter["topic_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        again_ids, ids,
        "re-planning must reuse the same chapter ids"
    );

    let topics = client.call_ok(methods::LIST_TOPICS, json!({})).await;
    let topics = topics["topics"].as_array().unwrap();
    let parent = topics
        .iter()
        .find(|topic| topic["topic_id"] == json!(parent_id))
        .expect("parent in list_topics");
    assert_eq!(parent["is_book_container"], json!(true));
    assert_eq!(parent["sources"], json!([source_id.clone()]));
    for child in &ids {
        let summary = topics
            .iter()
            .find(|topic| topic["topic_id"] == json!(child))
            .unwrap_or_else(|| panic!("{child} in list_topics"));
        assert_eq!(summary["parent_topic"], json!(parent_id));
        assert_eq!(summary["sources"], json!([source_id.clone()]));
    }

    let after = source_counts(&open_vault(&daemon), &source);
    assert_eq!(after, before, "plan_book must not wipe chunks or vectors");

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn direct_start_on_book_container_lists_its_chapters() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;
    let plan = client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;
    let parent_id = plan["parent_topic"]["topic_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let error = client
        .call_error(
            methods::START_TRACK,
            json!({ "topic_id": parent_id, "ambiguous": false }),
        )
        .await;
    assert_eq!(error["data"]["kind"], json!("invalid_params"), "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("cannot start book container"), "{message}");
    assert!(
        message.contains("distributed-systems-ch01-introduction"),
        "{message}"
    );
    assert!(message.contains("Introduction"), "{message}");

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn explicit_topic_id_inherits_scopes_and_parent() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;
    let plan = client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;
    let parent_id = plan["parent_topic"]["topic_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let child = &plan["chapter_topics"][0];
    let child_id = child["topic_id"].as_str().unwrap().to_owned();

    let accepted = client
        .call_ok(
            methods::START_TRACK,
            json!({
                "topic_id": child_id,
                "topic": null,
                "source_ids": [],
                "ambiguous": false,
            }),
        )
        .await;
    let session_id = accepted["session_id"].as_str().unwrap().to_owned();

    match session_started(&open_vault(&daemon), &session_id) {
        DomainEvent::SessionStarted {
            topic_id,
            source_ids,
            source_scopes,
            parent_topic,
            ..
        } => {
            assert_eq!(topic_id.as_str(), child_id);
            assert_eq!(source_ids, vec![SourceId::new(source_id.clone()).unwrap()]);
            assert_eq!(parent_topic, Some(TopicId::new(parent_id).unwrap()));
            assert_eq!(source_scopes.len(), 1);
            assert_eq!(source_scopes[0].source_id.as_str(), source_id);
            assert_eq!(source_scopes[0].section_indices, vec![0]);
            assert!(!source_scopes[0].source_content_hash.is_empty());
        }
        other => panic!("expected SessionStarted, got {other:?}"),
    }

    assert!(daemon.shutdown().await);
}

fn add_mapped_subskills(vault: &VaultStore, topic_id: &str, ids: &[&str]) {
    let topic_id = TopicId::new(topic_id).unwrap();
    let mut topic = vault.load_topic(&topic_id).unwrap();
    topic.subskills = ids.iter().map(|id| SubskillId::new(*id).unwrap()).collect();
    vault.save_topic(&topic).unwrap();
}

fn chapter_summary<'a>(topics: &'a [Value], topic_id: &str) -> &'a Value {
    topics
        .iter()
        .find(|topic| topic["topic_id"] == json!(topic_id))
        .unwrap_or_else(|| panic!("{topic_id} in list_topics"))
}

#[tokio::test]
async fn subset_replan_preserves_full_outline_ordinals_and_existing_chapters() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;
    let plan = client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;
    let ids: Vec<String> = plan["chapter_topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| chapter["topic_id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(ids[0], "distributed-systems-ch01-introduction");
    assert_eq!(ids[2], "distributed-systems-ch03-introduction");

    add_mapped_subskills(
        &open_vault(&daemon),
        "distributed-systems-ch01-introduction",
        &["chapter-one-skill"],
    );

    let replanned = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": source_id, "section_indices": [2] }),
        )
        .await;
    let replanned_chapters = replanned["chapter_topics"].as_array().unwrap();
    assert_eq!(replanned_chapters.len(), 1, "{replanned_chapters:?}");
    assert_eq!(
        replanned_chapters[0]["topic_id"],
        json!("distributed-systems-ch03-introduction"),
        "chapter 3 must reuse its full-outline ordinal id"
    );

    let vault = open_vault(&daemon);
    let chapter_one = vault
        .load_topic(&TopicId::new("distributed-systems-ch01-introduction").unwrap())
        .unwrap();
    assert_eq!(chapter_one.source_scopes.len(), 1);
    assert_eq!(chapter_one.source_scopes[0].section_indices, vec![0]);
    assert_eq!(
        chapter_one.subskills,
        vec![SubskillId::new("chapter-one-skill").unwrap()],
        "re-planning chapter 3 must not rewrite chapter 1"
    );
    let chapter_three = vault
        .load_topic(&TopicId::new("distributed-systems-ch03-introduction").unwrap())
        .unwrap();
    assert_eq!(chapter_three.source_scopes[0].section_indices, vec![2]);

    let topics = client.call_ok(methods::LIST_TOPICS, json!({})).await;
    let topics = topics["topics"].as_array().unwrap();
    assert_eq!(
        chapter_summary(topics, "distributed-systems-ch01-introduction")["subskill_count"],
        json!(1)
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn plan_book_rejects_same_title_collision_across_different_sources() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_a = ingest_book(&mut client, &write_book(dir.path())).await;
    let source_b = ingest_source(&mut client, &write_other_book(dir.path()), "Other Systems").await;
    assert_ne!(source_a, source_b);

    let plan_a = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": source_a, "title": "Shared Title" }),
        )
        .await;
    let parent_id = plan_a["parent_topic"]["topic_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(parent_id, "shared-title");
    let chapter_ids: Vec<String> = plan_a["chapter_topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| chapter["topic_id"].as_str().unwrap().to_owned())
        .collect();

    let error = client
        .call_error(
            methods::PLAN_BOOK,
            json!({ "source_id": source_b, "title": "Shared Title" }),
        )
        .await;
    assert_eq!(error["data"]["kind"], json!("invalid_params"), "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("already belongs to source"), "{message}");
    assert!(message.contains("different --title"), "{message}");

    let vault = open_vault(&daemon);
    let parent = vault
        .load_topic(&TopicId::new(&parent_id).unwrap())
        .unwrap();
    assert_eq!(
        parent.sources,
        vec![SourceId::new(source_a.clone()).unwrap()]
    );
    for chapter_id in &chapter_ids {
        let chapter = vault
            .load_topic(&TopicId::new(chapter_id).unwrap())
            .unwrap();
        assert_eq!(
            chapter.sources,
            vec![SourceId::new(source_a.clone()).unwrap()],
            "{chapter_id} must stay owned by source A"
        );
        assert_eq!(
            chapter.parent_topic,
            Some(TopicId::new(&parent_id).unwrap())
        );
    }

    let source_b_record = vault
        .load_source(&SourceId::new(source_b).unwrap())
        .unwrap();
    assert!(
        !source_b_record
            .topics
            .contains(&TopicId::new(&parent_id).unwrap()),
        "the rejected source must not link to source A's book"
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn start_track_rejects_zero_chunk_page_scope_without_creating_session() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;

    let error = client
        .call_error(
            methods::START_TRACK,
            json!({
                "topic": "Raft Consensus",
                "ambiguous": false,
                "source_scopes": [{
                    "source_id": source_id,
                    "section_indices": [],
                    "page_start": 50,
                    "page_end": 60,
                }],
            }),
        )
        .await;
    assert_eq!(error["data"]["kind"], json!("invalid_params"), "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("contains no indexed chunks"), "{message}");

    let sessions = client.call_ok(methods::LIST_SESSIONS, json!({})).await;
    assert_eq!(
        sessions["sessions"].as_array().unwrap().len(),
        0,
        "a rejected scope must not leave a dead mapping session behind"
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn plan_book_preserves_mapped_subskills_via_atomic_vault_save() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;
    client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;

    let vault = open_vault(&daemon);
    add_mapped_subskills(
        &vault,
        "distributed-systems-ch01-introduction",
        &["skill-one", "skill-two"],
    );
    add_mapped_subskills(&vault, "distributed-systems-ch02-methods", &["skill-three"]);

    let replanned = client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;
    assert_eq!(replanned["chapter_topics"].as_array().unwrap().len(), 3);

    let vault = open_vault(&daemon);
    let chapter_one = vault
        .load_topic(&TopicId::new("distributed-systems-ch01-introduction").unwrap())
        .unwrap();
    assert_eq!(
        chapter_one.subskills,
        vec![
            SubskillId::new("skill-one").unwrap(),
            SubskillId::new("skill-two").unwrap()
        ]
    );
    let chapter_two = vault
        .load_topic(&TopicId::new("distributed-systems-ch02-methods").unwrap())
        .unwrap();
    assert_eq!(
        chapter_two.subskills,
        vec![SubskillId::new("skill-three").unwrap()]
    );

    let topics = client.call_ok(methods::LIST_TOPICS, json!({})).await;
    let topics = topics["topics"].as_array().unwrap();
    assert_eq!(
        chapter_summary(topics, "distributed-systems-ch01-introduction")["subskill_count"],
        json!(2)
    );
    assert_eq!(
        chapter_summary(topics, "distributed-systems-ch02-methods")["subskill_count"],
        json!(1)
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn drifted_source_scope_fails_fast() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let source_id = ingest_book(&mut client, &write_book(dir.path())).await;
    let plan = client
        .call_ok(methods::PLAN_BOOK, json!({ "source_id": source_id }))
        .await;
    let child_id = plan["chapter_topics"][0]["topic_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let error = client
        .call_error(
            methods::START_TRACK,
            json!({
                "topic_id": child_id,
                "topic": null,
                "source_scopes": [{
                    "source_id": source_id,
                    "source_content_hash": "drifted-revision",
                    "section_indices": [0]
                }],
                "ambiguous": false,
            }),
        )
        .await;
    assert_eq!(error["data"]["kind"], json!("invalid_params"), "{error}");
    let message = error["message"].as_str().unwrap();
    assert!(message.contains("changed since it was scoped"), "{message}");

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn plan_book_filters_front_back_matter_and_folds_nested_sections() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;

    let mut md = String::new();
    md.push_str("# Cover\n\nBook cover blurb.\n\n");
    md.push_str("# Copyright\n\nAll rights reserved.\n\n");
    md.push_str("# Table of Contents\n\nContents list.\n\n");
    md.push_str(
        "# Preface\n\nWhy this book exists.\n\n## Who Should Read This Book?\n\nEngineers.\n\n",
    );
    for ch in 1..=14 {
        md.push_str(&format!(
            "# Chapter {ch}. Distributed Topic {ch}\n\nChapter {ch} overview.\n\n\
             ## Section {ch}.1 Core Mechanism\n\nDetailed mechanism for chapter {ch}.\n\n\
             ### Failure Case {ch}.1.1\n\nConcrete crash scenario for chapter {ch}.\n\n\
             ## Summary\n\nSummary for chapter {ch}.\n\n"
        ));
    }
    md.push_str("# Glossary\n\nKey definitions.\n\n# Index\n\nAlphabetical index.\n\n# About the Authors\n\nBios.\n\n# Colophon\n\nTypesetting.\n");
    let book_path = dir.path().join("ddia-shaped.md");
    std::fs::write(&book_path, md).unwrap();

    let source_id = ingest_source(&mut client, &book_path, "DDIA").await;
    let plan = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": source_id, "title": "DDIA" }),
        )
        .await;
    let chapters = plan["chapter_topics"].as_array().unwrap();
    assert_eq!(
        chapters.len(),
        14,
        "expected exactly 14 chapters (excluding front/back matter and folding subsections), got {}",
        chapters.len()
    );
    assert_eq!(
        chapters[0]["title"],
        json!("Chapter 1. Distributed Topic 1")
    );
    assert_eq!(
        chapters[0]["topic_id"],
        json!("ddia-ch01-chapter-1-distributed-topic-1")
    );
    assert_eq!(
        chapters[13]["title"],
        json!("Chapter 14. Distributed Topic 14")
    );

    // Verify Chapter 1's SourceScope folds all 4 sections (root + 2 level-2 + 1 level-3).
    let vault = open_vault(&daemon);
    let ch1 = vault
        .load_topic(&TopicId::new("ddia-ch01-chapter-1-distributed-topic-1").unwrap())
        .unwrap();
    assert_eq!(ch1.source_scopes.len(), 1);
    assert_eq!(
        ch1.source_scopes[0].section_indices.len(),
        4,
        "chapter 1 should fold its nested subsections: {:?}",
        ch1.source_scopes[0]
    );

    // Re-planning must keep all 14 chapter topic ids identical.
    let replan = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": source_id, "title": "DDIA" }),
        )
        .await;
    let ids_before: Vec<&str> = chapters
        .iter()
        .map(|c| c["topic_id"].as_str().unwrap())
        .collect();
    let ids_after: Vec<&str> = replan["chapter_topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["topic_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids_after, ids_before);

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn swedish_book_plans_two_chapters_and_tutors_in_swedish() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client, recorded) = start_with_recorder(&dir).await;

    let book = dir.path().join("svensk-matematik.md");
    std::fs::write(
        &book,
        "# Förord\n\nDet här är en bok om matematik. Vi har en ekvation och vi kan lösa den med en \
         metod som är enkel. Om vi inte förstår den, så måste vi öva mer.\n\n\
         # Innehållsförteckning\n\nKapitel 1 och kapitel 2.\n\n\
         # Kapitel 1. Förändringsfaktor\n\nEn förändringsfaktor är ett tal som vi kan multiplicera \
         med och vi kan räkna ut den från två värden.\n\n\
         ## 1.1 Procent\n\nProcent betyder hundradel och vi kan skriva den som en kvot.\n\n\
         # Kapitel 2. Sannolikhet\n\nSannolikhet är ett mått på hur ofta något inträffar och vi kan \
         beräkna den med en modell.\n\n\
         # Facit\n\nHär finns svar till övningarna och vi kan kontrollera dem.\n",
    )
    .unwrap();

    let source_id = ingest_source(&mut client, &book, "Svensk Matematik").await;
    let source = open_vault(&daemon)
        .load_source(&SourceId::new(source_id.clone()).unwrap())
        .unwrap();
    assert_eq!(
        source.detected_language,
        StudyLanguage::Swedish,
        "ingest must detect Swedish from the source text"
    );

    let plan = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": source_id, "title": "Svensk Matematik" }),
        )
        .await;
    let chapters = plan["chapter_topics"].as_array().unwrap();
    assert_eq!(chapters.len(), 2, "got {chapters:?}");
    assert_eq!(chapters[0]["title"], json!("Kapitel 1. Förändringsfaktor"));
    assert_eq!(chapters[1]["title"], json!("Kapitel 2. Sannolikhet"));

    let first_id = chapters[0]["topic_id"].as_str().unwrap();
    assert_eq!(
        first_id, "svensk-matematik-ch01-kapitel-1-forandringsfaktor",
        "diacritics must transliterate instead of leaving hole characters"
    );
    assert!(!first_id.contains("-r-"), "diacritic hole in {first_id}");

    let vault = open_vault(&daemon);
    let chapter = vault.load_topic(&TopicId::new(first_id).unwrap()).unwrap();
    assert_eq!(chapter.study_language, StudyLanguage::Swedish);

    // Re-planning must keep every chapter id stable through section ownership.
    let replan = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": source_id, "title": "Svensk Matematik" }),
        )
        .await;
    let ids_before: Vec<&str> = chapters
        .iter()
        .map(|chapter| chapter["topic_id"].as_str().unwrap())
        .collect();
    let ids_after: Vec<&str> = replan["chapter_topics"]
        .as_array()
        .unwrap()
        .iter()
        .map(|chapter| chapter["topic_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids_after, ids_before);

    client
        .call_ok(
            methods::START_TRACK,
            json!({
                "topic_id": first_id,
                "topic": null,
                "source_ids": [],
                "ambiguous": false,
            }),
        )
        .await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let tutor_prompt = loop {
        if let Some(prompt) = recorded
            .lock()
            .unwrap()
            .iter()
            .find(|request| request.dynamic_prompt.contains("ROLE=tutor"))
            .map(|request| request.dynamic_prompt.clone())
        {
            break prompt;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no tutor prompt was recorded within the timeout"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        tutor_prompt.contains("LANGUAGE=Swedish"),
        "tutor prompt did not carry the study language:\n{tutor_prompt}"
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn plan_book_study_language_overrides_detection_for_that_books_topics() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let book = write_book(dir.path());
    let source_id = ingest_book(&mut client, &book).await;
    let vault = open_vault(&daemon);
    let source = vault
        .load_source(&SourceId::new(source_id.clone()).unwrap())
        .unwrap();
    assert_eq!(source.detected_language, StudyLanguage::English);

    let plan = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": source_id, "title": "Systems", "study_language": "sv" }),
        )
        .await;
    let parent = TopicId::new(plan["parent_topic"]["topic_id"].as_str().unwrap()).unwrap();
    assert_eq!(
        vault.load_topic(&parent).unwrap().study_language,
        StudyLanguage::Swedish
    );
    for chapter in plan["chapter_topics"].as_array().unwrap() {
        let id = TopicId::new(chapter["topic_id"].as_str().unwrap()).unwrap();
        assert_eq!(
            vault.load_topic(&id).unwrap().study_language,
            StudyLanguage::Swedish,
            "chapter {id} must carry the override"
        );
    }

    // A second book without the field keeps detection (English here).
    let other = write_other_book(dir.path());
    let other_id = ingest_source(&mut client, &other, "Other Systems").await;
    let plan = client
        .call_ok(
            methods::PLAN_BOOK,
            json!({ "source_id": other_id, "title": "Other" }),
        )
        .await;
    let id = TopicId::new(plan["chapter_topics"][0]["topic_id"].as_str().unwrap()).unwrap();
    assert_eq!(
        vault.load_topic(&id).unwrap().study_language,
        StudyLanguage::English
    );
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn plan_book_rejects_an_unknown_study_language() {
    let dir = TempDir::new().unwrap();
    let (daemon, mut client) = start(&dir).await;
    let book = write_book(dir.path());
    let source_id = ingest_book(&mut client, &book).await;
    let error = client
        .call_error(
            methods::PLAN_BOOK,
            json!({ "source_id": source_id, "study_language": "klingon" }),
        )
        .await;
    assert_eq!(error["data"]["kind"], json!("invalid_params"));
    assert!(
        error["message"].as_str().unwrap().contains("klingon"),
        "{error}"
    );
    assert!(daemon.shutdown().await);
}
