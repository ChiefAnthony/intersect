//! Milestone 7 book-first end-to-end verification against the real `intersect` binary and an
//! embedded daemon with a counting spy provider.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::{Command as Process, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{Daemon, DaemonOptions, RuntimeError, SessionRuntime};
use intersect_domain::{
    Command, ConfidencePct, FsrsState, MasteryLevel, SemanticSurface, SourceId, SourceKind,
    SourceRecord, SourceScope, Subskill, SubskillId, Topic, TopicId, TrackPhase, UserSubmission,
};
use intersect_memory::{SqliteIndex, VaultConfig, VaultStore};
use intersect_protocol::{
    DispatchCommandParams, IngestSourceParams, InspectWorkspaceParams, StartTrackParams,
};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, ObjectId, Stream, dictionary};
use serde_json::Value;
use tempfile::TempDir;

mod common;
use common::{JsonSession, good_answer, next_command};

const BIN: &str = env!("CARGO_BIN_EXE_intersect");

fn run_cli(vault: &Path, args: &[&str]) -> Output {
    Process::new(BIN)
        .arg("--vault")
        .arg(vault)
        .args(args)
        .output()
        .unwrap()
}

fn run_cli_ok(vault: &Path, args: &[&str]) -> Value {
    let output = run_cli(vault, args);
    assert!(
        output.status.success(),
        "`intersect {}` failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "`intersect {}` did not print one JSON value: {err}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn page_stream(text: &str) -> Stream {
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec![Object::Name(b"F1".to_vec()), 12.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal(text.as_bytes().to_vec())]),
            Operation::new("ET", vec![]),
        ],
    };
    Stream::new(dictionary! {}, content.encode().unwrap())
}

fn base_document(pages: &[&str]) -> (Document, ObjectId, Vec<ObjectId>) {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let mut page_ids = Vec::new();
    for text in pages {
        let content_id = doc.add_object(page_stream(text));
        page_ids.push(doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        }));
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => page_ids.iter().map(|id| Object::from(*id)).collect::<Vec<_>>(),
            "Count" => pages.len() as i64,
        }),
    );
    (doc, pages_id, page_ids)
}

fn build_pdf(pages: &[&str]) -> Vec<u8> {
    let (mut doc, pages_id, _) = base_document(pages);
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn dest_array(page: ObjectId) -> Object {
    Object::Array(vec![
        page.into(),
        Object::Name(b"XYZ".to_vec()),
        0.into(),
        792.into(),
        0.into(),
    ])
}

fn build_book_pdf() -> Vec<u8> {
    let (mut doc, pages_id, page_ids) = base_document(&[
        "Alpha marker: quorum intersection keeps committed entries safe.",
        "Beta marker: randomized election timeouts break split votes.",
        "Gamma marker: log matching guarantees replicated state.",
    ]);
    let root = doc.new_object_id();
    let mut items = Vec::new();
    for (index, title) in ["Chapter 1: Alpha", "Chapter 2: Beta", "Chapter 3: Gamma"]
        .iter()
        .enumerate()
    {
        let item = doc.new_object_id();
        doc.objects.insert(
            item,
            Object::Dictionary(dictionary! {
                "Title" => Object::string_literal(title.as_bytes().to_vec()),
                "Parent" => root,
                "Dest" => dest_array(page_ids[index]),
            }),
        );
        items.push(item);
    }
    for (index, item) in items.iter().enumerate() {
        if let Some(next) = items.get(index + 1) {
            doc.get_dictionary_mut(*item)
                .unwrap()
                .set("Next", Object::from(*next));
        }
        if index > 0 {
            doc.get_dictionary_mut(*item)
                .unwrap()
                .set("Prev", Object::from(items[index - 1]));
        }
    }
    doc.objects.insert(
        root,
        Object::Dictionary(dictionary! {
            "Type" => "Outlines",
            "First" => items[0],
            "Last" => items[2],
            "Count" => 3,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
        "Outlines" => root,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn delete_index(vault: &VaultStore) {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = vault.index_path().into_os_string();
        path.push(suffix);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to delete index file: {err}"),
        }
    }
}

fn topic_id(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}

fn drive_grounded_turn(session: &mut JsonSession) {
    let mut frame = session.first.clone();
    for _ in 0..40 {
        if frame.view.header.phase == TrackPhase::Diagnostic {
            let command = next_command(&frame.view);
            frame = session.send(&command);
            continue;
        }
        if matches!(
            frame.view.surface,
            SemanticSurface::PromptAndReasonSurface { .. }
        ) {
            session.send(&good_answer());
            return;
        }
        let command = next_command(&frame.view);
        frame = session.send(&command);
    }
    panic!("session never reached a grounded prompt turn");
}

fn chapter_section<'a>(
    sections: &'a [intersect_domain::SourceSection],
    title: &str,
) -> &'a intersect_domain::SourceSection {
    sections
        .iter()
        .find(|section| section.title == title)
        .unwrap_or_else(|| panic!("missing section {title}: {sections:#?}"))
}

#[test]
fn book_outline_plan_and_chapter_start_e2e() {
    let tmp = TempDir::new().unwrap();
    let pdf = tmp.path().join("book.pdf");
    fs::write(&pdf, build_book_pdf()).unwrap();
    let pdf_arg = pdf.to_string_lossy().into_owned();

    let ingested = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            &pdf_arg,
            "--embedder",
            "hash",
        ],
    );
    let source_id = SourceId::new(ingested["source"]["source_id"].as_str().unwrap()).unwrap();
    assert_eq!(ingested["chunk_count"].as_u64().unwrap(), 3);

    let outline = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "sources",
            "outline",
            source_id.as_str(),
        ],
    );
    let sections = outline["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 3);
    let titles: Vec<&str> = sections
        .iter()
        .map(|section| section["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        titles,
        vec!["Chapter 1: Alpha", "Chapter 2: Beta", "Chapter 3: Gamma"]
    );
    for (index, section) in sections.iter().enumerate() {
        assert_eq!(section["page_start"].as_u64(), Some(index as u64 + 1));
        assert_eq!(section["page_end"].as_u64(), Some(index as u64 + 1));
        assert!(section["chunk_start"].as_u64().is_some());
        assert!(section["chunk_end"].as_u64().is_some());
    }

    let plain_outline = run_cli(
        tmp.path(),
        &["--embedded", "sources", "outline", source_id.as_str()],
    );
    assert!(plain_outline.status.success());
    let plain = String::from_utf8_lossy(&plain_outline.stdout);
    let alpha = plain.find("Chapter 1: Alpha").unwrap();
    let beta = plain.find("Chapter 2: Beta").unwrap();
    let gamma = plain.find("Chapter 3: Gamma").unwrap();
    assert!(
        alpha < beta && beta < gamma,
        "outline order changed: {plain}"
    );
    assert!(plain.contains("p. 1") && plain.contains("p. 2") && plain.contains("p. 3"));

    let plan = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "book",
            "plan",
            source_id.as_str(),
            "--title",
            "M7 Book",
        ],
    );
    assert_eq!(plan["parent_topic"]["is_book_container"], true);
    let parent_id = plan["parent_topic"]["topic_id"].as_str().unwrap();
    assert_eq!(parent_id, "m7-book");
    let chapters = plan["chapter_topics"].as_array().unwrap();
    assert_eq!(chapters.len(), 3);
    let mut chapter_ids = Vec::new();
    for chapter in chapters {
        let id = chapter["topic_id"].as_str().unwrap();
        assert_ne!(id, parent_id);
        assert!(id.starts_with("m7-book-ch"));
        assert_eq!(chapter["parent_topic"], parent_id);
        assert!(!chapter["is_book_container"].as_bool().unwrap_or(false));
        chapter_ids.push(id.to_owned());
    }
    assert_eq!(
        chapter_ids.len(),
        chapter_ids
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len()
    );

    let topics = run_cli(tmp.path(), &["--embedded", "topics"]);
    assert!(topics.status.success());
    let topics_text = String::from_utf8_lossy(&topics.stdout);
    assert!(topics_text.contains("[book, 3 chapters]"), "{topics_text}");
    assert!(topics_text.contains("Not started"), "{topics_text}");
    assert!(!topics_text.contains("0 skills"), "{topics_text}");

    let container_start = run_cli(tmp.path(), &["--embedded", "--mock", "start", "M7 Book"]);
    assert!(
        !container_start.status.success(),
        "starting the book container must fail"
    );
    let stderr = String::from_utf8_lossy(&container_start.stderr);
    assert!(
        stderr.contains("book container"),
        "unexpected error: {stderr}"
    );
    assert!(
        stderr.contains("Chapter 2: Beta"),
        "error must list child chapters: {stderr}"
    );

    let chapter_two = chapter_ids[1].clone();
    let mut session =
        JsonSession::spawn(tmp.path(), &["start", "--topic-id", chapter_two.as_str()]);
    assert_eq!(
        session
            .first
            .view
            .header
            .topic_id
            .as_ref()
            .map(TopicId::as_str),
        Some(chapter_two.as_str()),
        "session must bind the exact child topic id"
    );
    drive_grounded_turn(&mut session);
    session.finish();

    let vault = VaultStore::open(tmp.path()).unwrap();
    let topic = vault.load_topic(&topic_id(&chapter_two)).unwrap();
    assert_eq!(
        topic.parent_topic.as_ref().map(TopicId::as_str),
        Some("m7-book")
    );
    assert_eq!(topic.sources, vec![source_id.clone()]);
    assert!(!topic.subskills.is_empty(), "chapter must map subskills");
    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let sections = index.list_source_sections(&source_id).unwrap();
    let chapter = chapter_section(&sections, "Chapter 2: Beta");
    for subskill_id in &topic.subskills {
        let subskill = vault.load_subskill(subskill_id).unwrap();
        assert!(
            !subskill.source_anchors.is_empty(),
            "subskill {subskill_id} has no verified anchors"
        );
        let loaded = index
            .load_verified_chunks(&subskill.source_anchors)
            .unwrap();
        assert_eq!(loaded.len(), subskill.source_anchors.len());
        for anchor in &subskill.source_anchors {
            assert_eq!(anchor.source_id, source_id);
            assert!(!anchor.content_hash.is_empty());
            assert!(
                anchor.chunk_index >= chapter.chunk_start
                    && anchor.chunk_index <= chapter.chunk_end,
                "anchor {} outside Chapter 2 span {}..={}",
                anchor.chunk_index,
                chapter.chunk_start,
                chapter.chunk_end
            );
        }
    }

    let stored = vault.load_source(&source_id).unwrap();
    assert!(stored.topics.contains(&topic_id(&chapter_two)));
}

#[test]
fn exact_pages_subrange_scopes_curriculum_and_tutor() {
    let tmp = TempDir::new().unwrap();
    let pages: Vec<String> = (1..=15)
        .map(|page| match page {
            1 => "page_one_marker alpha only".to_owned(),
            3 => "page_three_marker beta selected".to_owned(),
            4 => "page_four_marker gamma selected".to_owned(),
            10 => "page_ten_marker delta excluded".to_owned(),
            _ => format!("filler text on page {page}"),
        })
        .collect();
    let refs: Vec<&str> = pages.iter().map(String::as_str).collect();
    let pdf = tmp.path().join("fallback.pdf");
    fs::write(&pdf, build_pdf(&refs)).unwrap();

    let ingested = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            pdf.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    let source_id = SourceId::new(ingested["source"]["source_id"].as_str().unwrap()).unwrap();

    let outline = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "sources",
            "outline",
            source_id.as_str(),
        ],
    );
    let sections = outline["sections"].as_array().unwrap();
    assert_eq!(
        sections.len(),
        2,
        "15 pages must fall back to 12-page windows"
    );
    assert_eq!(sections[0]["title"], "Pages 1-12");
    assert_eq!(sections[1]["title"], "Pages 13-15");

    let mut session = JsonSession::spawn(
        tmp.path(),
        &[
            "start",
            "Pages Three Four",
            "--source",
            source_id.as_str(),
            "--pages",
            "3-4",
        ],
    );
    drive_grounded_turn(&mut session);
    session.finish();

    let vault = VaultStore::open(tmp.path()).unwrap();
    let topic = vault.load_topic(&topic_id("pages-three-four")).unwrap();
    assert_eq!(topic.source_scopes.len(), 1);
    let scope = &topic.source_scopes[0];
    assert_eq!(scope.source_id, source_id);
    assert_eq!(scope.page_start, Some(3));
    assert_eq!(scope.page_end, Some(4));
    assert!(scope.section_indices.is_empty());
    assert_eq!(
        scope.source_content_hash,
        vault.load_source(&source_id).unwrap().content_hash
    );
    assert!(!topic.subskills.is_empty());

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let page_by_chunk: BTreeMap<u32, u32> = index
        .list_source_chunks(&source_id, usize::MAX)
        .unwrap()
        .into_iter()
        .filter_map(|chunk| chunk.page.map(|page| (chunk.chunk_index, page)))
        .collect();
    for subskill_id in &topic.subskills {
        let subskill = vault.load_subskill(subskill_id).unwrap();
        assert!(
            !subskill.source_anchors.is_empty(),
            "subskill {subskill_id} has no anchored pages"
        );
        for anchor in &subskill.source_anchors {
            let page = page_by_chunk.get(&anchor.chunk_index).copied().unwrap();
            assert!(
                (3..=4).contains(&page),
                "anchor {} cites page {page}, outside 3-4",
                anchor.chunk_index
            );
        }
        let chunks = index
            .load_verified_chunks(&subskill.source_anchors)
            .unwrap();
        for chunk in chunks {
            assert!(!chunk.content.contains("page_one_marker"));
            assert!(!chunk.content.contains("page_ten_marker"));
        }
    }
}

#[test]
fn delete_sqlite_index_and_rebuild_preserves_book_grounding() {
    let tmp = TempDir::new().unwrap();
    let pdf = tmp.path().join("book.pdf");
    fs::write(&pdf, build_book_pdf()).unwrap();
    let ingested = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "ingest",
            pdf.to_str().unwrap(),
            "--embedder",
            "hash",
        ],
    );
    let source_id = SourceId::new(ingested["source"]["source_id"].as_str().unwrap()).unwrap();
    let plan = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "book",
            "plan",
            source_id.as_str(),
            "--title",
            "Rebuild Book",
        ],
    );
    let chapter_id = plan["chapter_topics"][0]["topic_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let mut first = JsonSession::spawn(tmp.path(), &["start", "--topic-id", chapter_id.as_str()]);
    drive_grounded_turn(&mut first);
    first.finish();

    let vault = VaultStore::open(tmp.path()).unwrap();
    let mapped = vault.load_topic(&topic_id(&chapter_id)).unwrap();
    let subskill_id = mapped.subskills[0].clone();
    let anchors_before = vault.load_subskill(&subskill_id).unwrap().source_anchors;
    assert!(!anchors_before.is_empty());
    delete_index(&vault);

    let rebuilt = run_cli_ok(
        tmp.path(),
        &["--json", "vault", "rebuild", "--embedder", "hash"],
    );
    assert!(rebuilt["sources"].as_u64().unwrap() >= 1);
    assert!(rebuilt["vectors"].as_u64().unwrap() >= 3);

    let outline = run_cli_ok(
        tmp.path(),
        &[
            "--embedded",
            "--json",
            "sources",
            "outline",
            source_id.as_str(),
        ],
    );
    assert_eq!(outline["sections"].as_array().unwrap().len(), 3);
    let topics = run_cli(tmp.path(), &["--embedded", "topics"]);
    assert!(topics.status.success());
    assert!(
        String::from_utf8_lossy(&topics.stdout).contains("Rebuild Book"),
        "topics after rebuild: {}",
        String::from_utf8_lossy(&topics.stdout)
    );

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let sections = index.list_source_sections(&source_id).unwrap();
    assert_eq!(sections.len(), 3);
    let chunks = index.list_source_chunks(&source_id, usize::MAX).unwrap();
    assert!(!chunks.is_empty());
    assert!(
        chunks.iter().all(|chunk| chunk.section_index.is_some()),
        "chunk section indexes did not survive the rebuild"
    );
    let anchors = index.subskill_source_anchors(&subskill_id).unwrap();
    assert_eq!(anchors, anchors_before);
    index.load_verified_chunks(&anchors).unwrap();

    let mut second = JsonSession::spawn(tmp.path(), &["start", "--topic-id", chapter_id.as_str()]);
    drive_grounded_turn(&mut second);
    second.finish();

    let after = vault.load_subskill(&subskill_id).unwrap();
    assert!(after.fsrs.last_reviewed.is_some());
}

fn hash_config() -> VaultConfig {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "hash".into();
    config.embeddings.model = "hash".into();
    config.embeddings.dimensions = intersect_domain::HASH_EMBEDDING_DIMS;
    config
}

struct SpyProvider {
    inner: MockLlmProvider,
    calls: AtomicUsize,
    requests: Mutex<Vec<CompletionRequest>>,
}

impl SpyProvider {
    fn new() -> Self {
        Self {
            inner: MockLlmProvider::new(),
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl LlmProvider for SpyProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(req.clone());
            self.inner.complete(req).await
        })
    }
}

fn daemon_options<T: LlmProvider + 'static>(dir: &Path, provider: Arc<T>) -> DaemonOptions {
    let mut options = DaemonOptions::new(dir, provider);
    options.socket_path = dir.join("intersect.sock");
    options.start_watcher = false;
    options.mock = true;
    options
}

async fn wait_until(
    connection: &intersect_daemon::Connection,
    label: &str,
    mut predicate: impl FnMut(&intersect_protocol::InspectWorkspaceResult) -> bool,
) -> intersect_protocol::InspectWorkspaceResult {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let result = connection
            .inspect_workspace(InspectWorkspaceParams { session_id: None })
            .unwrap();
        if predicate(&result) && !result.busy {
            return result;
        }
        if Instant::now() > deadline {
            panic!(
                "timed out waiting for {label}; phase={:?} surface={:?} busy={}",
                result.phase, result.view.surface, result.busy
            );
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn submit(
    connection: &intersect_daemon::Connection,
    submission: UserSubmission,
) -> intersect_protocol::InspectWorkspaceResult {
    let before = connection
        .inspect_workspace(InspectWorkspaceParams { session_id: None })
        .unwrap()
        .view_seq;
    connection
        .dispatch_command(DispatchCommandParams::Bare(Command::SubmitAnswer {
            submission,
        }))
        .await
        .unwrap();
    wait_until(connection, "committed turn", |result| {
        result.view_seq > before
    })
    .await
}

async fn complete_diagnostic(connection: &intersect_daemon::Connection) {
    let mut guard = 0;
    loop {
        let current = connection
            .inspect_workspace(InspectWorkspaceParams { session_id: None })
            .unwrap();
        if current.phase != TrackPhase::Diagnostic {
            break;
        }
        submit(
            connection,
            UserSubmission::PromptAndReason {
                reasoning_scratchpad: "not sure".into(),
                final_answer: "idk".into(),
                confidence_pct: ConfidencePct::new(20).unwrap(),
            },
        )
        .await;
        guard += 1;
        assert!(guard < 8, "diagnostic did not finish");
    }
    connection
        .dispatch_command(DispatchCommandParams::Bare(Command::ConfirmPlacement {
            override_focus: None,
        }))
        .await
        .unwrap();
    wait_until(connection, "deep study", |result| {
        result.phase == TrackPhase::DeepStudySession
    })
    .await;
}

fn save_grounded_topic(
    vault: &VaultStore,
    source_id: &SourceId,
    content_hash: &str,
    topic: &TopicId,
    title: &str,
) {
    let subskill = SubskillId::new(format!("{}-grounding", topic.as_str())).unwrap();
    vault
        .save_subskill(&Subskill {
            id: subskill.clone(),
            title: "Grounding Skill".into(),
            topics: vec![topic.clone()],
            mastery_level: MasteryLevel::GUIDED,
            target_level: MasteryLevel::INDEPENDENT,
            prerequisites: Vec::new(),
            prerequisite_weights: BTreeMap::new(),
            fsrs: FsrsState::default(),
            evidence_at_current_level: Vec::new(),
            last_applied_events: BTreeMap::new(),
            notes_markdown: String::new(),
            source_anchors: Vec::new(),
        })
        .unwrap();
    vault
        .save_topic(&Topic {
            id: topic.clone(),
            title: title.into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![subskill],
            parent_topic: None,
            sources: vec![source_id.clone()],
            overview_markdown: format!("# {title}\n"),
            source_scopes: vec![SourceScope {
                source_id: source_id.clone(),
                source_content_hash: content_hash.into(),
                section_indices: Vec::new(),
                page_start: None,
                page_end: None,
            }],
            placement_completed: false,
            study_language: Default::default(),
        })
        .unwrap();
}

#[tokio::test]
async fn missing_origin_and_hash_drift_fail_closed_e2e() {
    // Missing origin: a source published without readable chunks fails before any provider call.
    let missing_dir = TempDir::new().unwrap();
    let missing_vault = VaultStore::open(missing_dir.path()).unwrap();
    missing_vault.save_config(&hash_config()).unwrap();
    let missing_id = SourceId::new("missing-origin").unwrap();
    missing_vault
        .save_source(&SourceRecord {
            id: missing_id.clone(),
            title: "Missing Origin".into(),
            kind: SourceKind::Pdf,
            origin_path: missing_dir
                .path()
                .join("absent.pdf")
                .to_string_lossy()
                .into_owned(),
            content_hash: "deadbeefdeadbeef".into(),
            ingested_at: Utc::now(),
            chunk_count: 0,
            topics: Vec::new(),
            summary_markdown: String::new(),
            detected_language: Default::default(),
        })
        .unwrap();
    save_grounded_topic(
        &missing_vault,
        &missing_id,
        "deadbeefdeadbeef",
        &topic_id("missing-book"),
        "Missing Book",
    );
    let missing_subskill = SubskillId::new("missing-book-grounding").unwrap();
    let before_missing = missing_vault.load_subskill(&missing_subskill).unwrap();
    let missing_provider = Arc::new(SpyProvider::new());
    let missing_error = match SessionRuntime::start_track_with_model(
        missing_vault.clone(),
        Arc::clone(&missing_provider),
        "Missing Book".into(),
        Some(MasteryLevel::INDEPENDENT),
        false,
        None,
    )
    .await
    {
        Ok(_) => panic!("missing origin must fail closed"),
        Err(error) => error,
    };
    assert!(
        matches!(missing_error, RuntimeError::GroundingUnavailable(_)),
        "unexpected missing-origin error: {missing_error}"
    );
    assert_eq!(missing_provider.calls(), 0);
    assert_eq!(
        missing_vault.load_subskill(&missing_subskill).unwrap(),
        before_missing,
        "missing-origin failure must not mutate mastery or FSRS"
    );

    // Hash drift: re-ingest the edited origin while the mapped topic still pins the old revision.
    let drift_dir = TempDir::new().unwrap();
    let vault = VaultStore::open(drift_dir.path()).unwrap();
    vault.save_config(&hash_config()).unwrap();
    let pdf = drift_dir.path().join("drift.pdf");
    fs::write(&pdf, build_pdf(&["original drift passage", "second page"])).unwrap();
    let provider = Arc::new(SpyProvider::new());
    let daemon = Daemon::start(daemon_options(drift_dir.path(), Arc::clone(&provider)))
        .await
        .unwrap();
    let connection = daemon.handle().connect();
    let accepted = connection
        .ingest_source(IngestSourceParams {
            path: pdf.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: None,
        })
        .await
        .unwrap();
    let source_id = accepted.source.source_id;
    let _session = connection
        .start_track(StartTrackParams {
            topic: Some("Drift Book".into()),
            capture_id: None,
            target_level: Some(MasteryLevel::INDEPENDENT),
            ambiguous: false,
            source_ids: vec![source_id.clone()],
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    wait_until(&connection, "diagnostic", |result| {
        result.phase == TrackPhase::Diagnostic
    })
    .await;
    complete_diagnostic(&connection).await;
    let focus = connection
        .inspect_workspace(InspectWorkspaceParams { session_id: None })
        .unwrap()
        .view
        .header
        .visible_focus
        .unwrap();
    let before_turn = vault.load_subskill(&focus).unwrap();
    let calls_before = provider.calls();
    let topic = topic_id("drift-book");
    let pinned = vault.load_topic(&topic).unwrap().source_scopes;
    assert!(!pinned.is_empty());
    let pinned_hash = pinned[0].source_content_hash.clone();

    fs::write(
        &pdf,
        build_pdf(&["edited drift passage", "second page edited"]),
    )
    .unwrap();
    let reingested = connection
        .ingest_source(IngestSourceParams {
            path: pdf.to_string_lossy().into_owned(),
            source_id: Some(source_id.clone()),
            title: None,
            embedder: None,
        })
        .await
        .unwrap();
    assert_eq!(reingested.source.source_id, source_id);
    let drifted = vault.load_source(&source_id).unwrap();
    assert_ne!(
        drifted.content_hash, pinned_hash,
        "re-ingest must publish a new content hash"
    );

    let accepted = connection
        .dispatch_command(DispatchCommandParams::Bare(Command::SubmitAnswer {
            submission: UserSubmission::PromptAndReason {
                reasoning_scratchpad: "grounded reasoning".into(),
                final_answer: "a majority agrees".into(),
                confidence_pct: ConfidencePct::new(90).unwrap(),
            },
        }))
        .await
        .unwrap();
    assert!(accepted.accepted);
    // The actor runs the effect cascade after accepting, so wait for it to finish and prove the
    // failed grounding committed no turn.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let deadline = Instant::now() + Duration::from_secs(8);
    while daemon.handle().has_in_flight_work() {
        assert!(
            Instant::now() < deadline,
            "grounding cascade did not finish"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let after_failure = connection
        .inspect_workspace(InspectWorkspaceParams { session_id: None })
        .unwrap();
    assert_eq!(
        after_failure.view_seq, accepted.view_seq,
        "a failed grounding turn must not commit a new step"
    );
    assert_eq!(
        provider.calls(),
        calls_before,
        "drift must fail before any new provider call"
    );
    assert_eq!(
        vault.load_subskill(&focus).unwrap(),
        before_turn,
        "drift must not mutate mastery or FSRS"
    );

    assert!(!provider.requests().is_empty());
    assert!(daemon.shutdown().await);
}
