use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write as IoWrite};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intersect_agents::{CompletionRequest, LlmProvider, MockLlmProvider};
use intersect_daemon::{Daemon, DaemonOptions, IngestionError};
use intersect_domain::{
    Command, ConfidencePct, DomainEvent, MasteryLevel, SemanticSurface, SessionId, SourceId,
    Subskill, SubskillId, Topic, TopicId, UserSubmission,
};
use intersect_memory::{
    ProviderConfig, SqliteIndex, VaultConfig, VaultStore, WireProtocol, chunk_source_path,
    source_id_for,
};
use intersect_protocol::{
    DispatchCommandParams, IngestSourceParams, InspectWorkspaceParams, ListSourcesResult, RpcError,
    StartTrackParams,
};
use pdf_extract::content::{Content, Operation};
use pdf_extract::{Document, Object, Stream, dictionary};
use tempfile::TempDir;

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

fn build_pdf(pages: &[&str]) -> Vec<u8> {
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
    let mut kids = Vec::new();
    for text in pages {
        let content_id = doc.add_object(page_stream(text));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        kids.push(page_id.into());
    }
    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => pages.len() as i64,
        }),
    );
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

fn options(dir: &Path, provider: Arc<dyn LlmProvider>, mock: bool) -> DaemonOptions {
    let mut options = DaemonOptions::new(dir, provider);
    options.socket_path = dir.join("intersect.sock");
    options.start_watcher = false;
    options.mock = mock;
    options
}

fn sid(raw: &str) -> SourceId {
    SourceId::new(raw).unwrap()
}

fn sub_with(id: &str, topic: &TopicId, title: &str, mastery: MasteryLevel) -> Subskill {
    Subskill {
        id: SubskillId::new(id).unwrap(),
        title: title.into(),
        topics: vec![topic.clone()],
        mastery_level: mastery,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: Default::default(),
        evidence_at_current_level: vec![],
        last_applied_events: BTreeMap::new(),
        notes_markdown: format!("Seeded notes for {title}.\n"),
        source_anchors: Vec::new(),
    }
}

/// Seeds the exact ids the mock architect produces.
fn seed_dag_with(vault: &VaultStore, mastery: MasteryLevel, placed: bool) {
    let topic_id = TopicId::new("raft-consensus").unwrap();
    let ids = [
        "raft-consensus-foundations",
        "raft-consensus-mechanics",
        "raft-consensus-edge-cases",
        "raft-consensus-synthesis",
    ];
    vault
        .save_topic(&Topic {
            id: topic_id.clone(),
            title: "Raft Consensus".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: ids.iter().map(|id| SubskillId::new(*id).unwrap()).collect(),
            parent_topic: None,
            overview_markdown: "# Raft Consensus\n".into(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: placed,
            study_language: Default::default(),
        })
        .unwrap();
    for (index, id) in ids.iter().enumerate() {
        let titles = [
            "Raft Consensus Foundations",
            "Raft Consensus Core Mechanics",
            "Raft Consensus Failure Modes",
            "Raft Consensus Integrative Synthesis",
        ];
        vault
            .save_subskill(&sub_with(id, &topic_id, titles[index], mastery))
            .unwrap();
    }
}

/// Unseen mastery keeps the topic unplaced, so the sourced diagnostic still runs.
fn seed_dag(vault: &VaultStore) {
    seed_dag_with(vault, MasteryLevel::UNSEEN, false);
}

/// A placed topic opens deep study directly at Guided mastery, which the authored surfaces need.
fn seed_placed_dag(vault: &VaultStore) {
    seed_dag_with(vault, MasteryLevel::GUIDED, true);
}

fn repo_fixture(dir: &Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("src/raft.md"),
        "# Leader Election\n\nRaft uses randomized election timeouts to break ties.\n\n# Replication\n\nA leader replicates entries to a majority quorum.\n",
    )
    .unwrap();
    fs::write(
        repo.join("src/lib.rs"),
        "pub fn quorum(n: usize) -> usize {\n    n / 2 + 1\n}\n",
    )
    .unwrap();
    repo
}

fn pdf_fixture(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("raft.pdf");
    fs::write(
        &path,
        build_pdf(&[
            "Raft leader election uses randomized timeouts.",
            "Log replication requires majority quorum agreement.",
        ]),
    )
    .unwrap();
    path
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

async fn start_sourced_track(
    connection: &intersect_daemon::Connection,
    source_ids: Vec<SourceId>,
) -> SessionId {
    let accepted = connection
        .start_track(StartTrackParams {
            topic: Some("Raft Consensus".into()),
            capture_id: None,
            target_level: Some(MasteryLevel::INDEPENDENT),
            ambiguous: false,
            source_ids,
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    wait_until(connection, "diagnostic prompt", |result| {
        result.phase == intersect_domain::TrackPhase::Diagnostic
    })
    .await;
    accepted.session_id
}

/// Starts a sourced track on the placed seed and waits for deep study to open.
async fn start_placed_sourced_track(
    connection: &intersect_daemon::Connection,
    source_ids: Vec<SourceId>,
) -> SessionId {
    let accepted = connection
        .start_track(StartTrackParams {
            topic: Some("Raft Consensus".into()),
            capture_id: None,
            target_level: Some(MasteryLevel::INDEPENDENT),
            ambiguous: false,
            source_ids,
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    wait_until(connection, "deep study", |result| {
        result.phase == intersect_domain::TrackPhase::DeepStudySession
    })
    .await;
    accepted.session_id
}

async fn complete_diagnostic(connection: &intersect_daemon::Connection) {
    let mut guard = 0;
    loop {
        let current = connection
            .inspect_workspace(InspectWorkspaceParams { session_id: None })
            .unwrap();
        if current.phase != intersect_domain::TrackPhase::Diagnostic {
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
        result.phase == intersect_domain::TrackPhase::DeepStudySession
    })
    .await;
}

async fn drive_to_excerpt(
    connection: &intersect_daemon::Connection,
) -> intersect_protocol::InspectWorkspaceResult {
    for _ in 0..15 {
        let current = connection
            .inspect_workspace(InspectWorkspaceParams { session_id: None })
            .unwrap();
        if matches!(
            current.view.surface,
            SemanticSurface::ExcerptInterrogationSurface { .. }
        ) && !current.busy
        {
            return current;
        }
        match &current.view.surface {
            SemanticSurface::FlawSpotterSurface { .. } => {
                submit(
                    connection,
                    UserSubmission::FlawSpotter {
                        selected_spans: vec![intersect_domain::CodeSpan {
                            start_line: 3,
                            end_line: 3,
                        }],
                        explanation: "inclusive range is off by one".into(),
                        confidence_pct: ConfidencePct::new(85).unwrap(),
                    },
                )
                .await;
            }
            _ => {
                submit(
                    connection,
                    UserSubmission::PromptAndReason {
                        reasoning_scratchpad: "quorum intersection".into(),
                        final_answer: "a majority agrees".into(),
                        confidence_pct: ConfidencePct::new(90).unwrap(),
                    },
                )
                .await;
            }
        }
    }
    panic!("no ExcerptInterrogationSurface after 15 turns");
}

fn recorded(recorder: &Arc<Mutex<Vec<CompletionRequest>>>) -> Vec<CompletionRequest> {
    recorder.lock().unwrap().clone()
}

#[tokio::test]
async fn ingest_fails_fast_without_an_embedder_then_accepts_hash() {
    let dir = TempDir::new().unwrap();
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, false))
        .await
        .unwrap();
    let connection = daemon.handle().connect();
    let repo = repo_fixture(dir.path());

    let err = connection
        .ingest_source(IngestSourceParams {
            path: repo.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, RpcError::InvalidParams { .. }), "{err}");
    assert!(err.to_string().contains("embeddings"), "{err}");

    let result = connection
        .ingest_source(IngestSourceParams {
            path: repo.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: Some("hash".into()),
        })
        .await
        .unwrap();
    assert!(!result.reused_existing);
    assert!(result.chunk_count > 0);

    let missing = connection
        .ingest_source(IngestSourceParams {
            path: dir.path().join("missing.md").to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: Some("hash".into()),
        })
        .await
        .unwrap_err();
    assert!(matches!(missing, RpcError::NotFound { .. }), "{missing}");

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn mock_daemon_ingests_idempotently_and_lists_repo_and_pdf() {
    let dir = TempDir::new().unwrap();
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, true))
        .await
        .unwrap();
    let connection = daemon.handle().connect();
    let repo = repo_fixture(dir.path());
    let pdf = pdf_fixture(dir.path());

    let repo_result = connection
        .ingest_source(IngestSourceParams {
            path: repo.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Raft notes".into()),
            embedder: None,
        })
        .await
        .unwrap();
    let pdf_result = connection
        .ingest_source(IngestSourceParams {
            path: pdf.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Raft paper".into()),
            embedder: None,
        })
        .await
        .unwrap();

    let again = connection
        .ingest_source(IngestSourceParams {
            path: repo.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Raft notes".into()),
            embedder: None,
        })
        .await
        .unwrap();
    assert!(again.reused_existing);
    assert_eq!(again.chunk_count, repo_result.chunk_count);

    let ListSourcesResult { sources } = connection.list_sources().await.unwrap();
    assert_eq!(sources.len(), 2);
    let kinds: Vec<_> = sources.iter().map(|s| s.kind).collect();
    assert!(kinds.contains(&intersect_domain::SourceKind::Codebase));
    assert!(kinds.contains(&intersect_domain::SourceKind::Pdf));
    let pdf_summary = sources
        .iter()
        .find(|s| s.kind == intersect_domain::SourceKind::Pdf)
        .unwrap();
    assert_eq!(pdf_summary.title, "Raft paper");
    assert_eq!(pdf_summary.chunk_count, pdf_result.chunk_count);

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn sourced_track_grounds_curriculum_presents_verified_excerpt_and_grades_with_context() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    seed_dag(&vault);
    let provider = Arc::new(MockLlmProvider::new());
    let recorder = provider.recorder();
    let daemon = Daemon::start(options(dir.path(), provider, true))
        .await
        .unwrap();
    let connection = daemon.handle().connect();
    let repo = repo_fixture(dir.path());
    let pdf = pdf_fixture(dir.path());

    let repo_id = connection
        .ingest_source(IngestSourceParams {
            path: repo.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Raft notes".into()),
            embedder: None,
        })
        .await
        .unwrap()
        .source
        .source_id;
    let pdf_id = connection
        .ingest_source(IngestSourceParams {
            path: pdf.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Raft paper".into()),
            embedder: None,
        })
        .await
        .unwrap()
        .source
        .source_id;
    let source_ids = vec![repo_id.clone(), pdf_id.clone()];

    let session_id = start_sourced_track(&connection, source_ids.clone()).await;
    let mut subscription = daemon.handle().subscribe(&session_id).unwrap();
    complete_diagnostic(&connection).await;

    // Curriculum grounding: the architect prompt carried retrieved source excerpts.
    let architect_prompt = recorded(&recorder)
        .into_iter()
        .find(|request| request.dynamic_prompt.contains("ROLE=architect"))
        .expect("architect request recorded");
    assert!(architect_prompt.dynamic_prompt.contains("SOURCE_EXCERPTS:"));
    assert!(architect_prompt.dynamic_prompt.contains("[chunk_index="));

    // Bidirectional source links.
    let topic_id = TopicId::new("raft-consensus").unwrap();
    let topic = vault.load_topic(&topic_id).unwrap();
    assert!(source_ids.iter().all(|id| topic.sources.contains(id)));
    for source_id in &source_ids {
        let record = vault.load_source(source_id).unwrap();
        assert!(record.topics.contains(&topic_id));
    }

    let excerpt = drive_to_excerpt(&connection).await;
    let (citation, anchor) = match &excerpt.view.surface {
        SemanticSurface::ExcerptInterrogationSurface {
            citation,
            highlighted_anchor,
            ..
        } => (citation.clone(), highlighted_anchor.clone()),
        other => panic!("expected ExcerptInterrogationSurface, got {other:?}"),
    };
    assert!(!citation.is_empty());
    assert!(!anchor.is_empty());
    assert!(anchor.split_whitespace().count() >= 2);

    // The citation must match an authoritative chunk for one of the attached sources.
    let mut matched = false;
    for source_id in &source_ids {
        let index = intersect_memory::SqliteIndex::open_or_rebuild(&vault).unwrap();
        for chunk in index.list_source_chunks(source_id, 100).unwrap() {
            if chunk.citation == citation {
                assert!(
                    chunk
                        .content
                        .contains(anchor.split_whitespace().next().unwrap())
                );
                matched = true;
            }
        }
    }
    assert!(matched, "presented citation did not match a stored chunk");

    // No rubric anywhere on the wire.
    let inspect_json = serde_json::to_string(&excerpt).unwrap();
    assert!(!inspect_json.contains("grounding_rubric"));
    assert!(!inspect_json.contains("The answer must explain"));
    while let Ok(event) = subscription.receiver.try_recv() {
        if let intersect_daemon::SessionEvent::View(view) = event {
            let json = serde_json::to_string(&view).unwrap();
            assert!(!json.contains("grounding_rubric"));
            assert!(!json.contains("The answer must explain"));
        }
    }

    let focus = excerpt
        .view
        .header
        .visible_focus
        .clone()
        .expect("excerpt focus");
    let before = vault.load_subskill(&focus).unwrap();

    let recorded_before = recorded(&recorder).len();
    let graded = submit(
        &connection,
        UserSubmission::ExcerptInterrogation {
            reasoning_scratchpad: "A majority guarantees overlapping quorums.".into(),
            final_answer: "Without a majority two leaders could both commit.".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    )
    .await;
    assert!(
        !matches!(
            graded.view.surface,
            SemanticSurface::ExcerptInterrogationSurface { .. }
        ),
        "grading must advance past the excerpt surface"
    );

    let requests = recorded(&recorder);
    let tail = &requests[recorded_before..];
    let tutor_prompt = tail
        .iter()
        .find(|request| {
            request
                .dynamic_prompt
                .contains("EXCERPT_CONTEXT=source_id=")
        })
        .expect("tutor prompt must carry EXCERPT_CONTEXT while grading an excerpt");
    assert!(tutor_prompt.dynamic_prompt.contains(&citation));
    assert!(tutor_prompt.dynamic_prompt.contains(&anchor));
    assert!(tutor_prompt.dynamic_prompt.contains("grounding_rubric="));

    let after = vault.load_subskill(&focus).unwrap();
    assert!(after.mastery_level >= before.mastery_level);
    assert!(after.fsrs.last_reviewed.is_some());
    assert!(after.fsrs.stability >= before.fsrs.stability);

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn start_track_rejects_unknown_source_ids() {
    let dir = TempDir::new().unwrap();
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, true))
        .await
        .unwrap();
    let connection = daemon.handle().connect();

    let err = connection
        .start_track(StartTrackParams {
            topic: Some("Raft Consensus".into()),
            capture_id: None,
            target_level: None,
            ambiguous: false,
            source_ids: vec![sid("src-missing")],
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap_err();
    assert!(matches!(err, RpcError::NotFound { .. }), "{err}");
    assert!(daemon.shutdown().await);
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A one-shot OpenAI-compatible `/embeddings` server returning one 4-dimensional vector.
fn spawn_fake_embedding_server() -> (u16, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(head_end) = find_subslice(&data, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
                let content_length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|raw| raw.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if data.len() >= head_end + 4 + content_length {
                    break;
                }
            }
        }
        let body = br#"{"data":[{"index":0,"embedding":[1.0,0.0,0.0,0.0]}]}"#;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        stream.write_all(body).unwrap();
        stream.flush().unwrap();
    });
    (port, handle)
}

fn fake_embedding_config(port: u16) -> VaultConfig {
    let mut config = VaultConfig::default();
    config.embeddings.provider = "fake-embed".into();
    config.embeddings.model = "fake-4".into();
    config.embeddings.dimensions = 4;
    config.providers.insert(
        "fake-embed".into(),
        ProviderConfig {
            protocol: WireProtocol::OpenAiCompatible,
            base_url: format!("http://127.0.0.1:{port}"),
            api_key_env: "INTERSECT_AUDIT_FAKE_EMBED_KEY".into(),
            harness: None,
            binary: None,
        },
    );
    config
}

#[tokio::test]
async fn retry_after_a_vault_only_write_reindexes_stale_chunks() {
    let dir = TempDir::new().unwrap();
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, true))
        .await
        .unwrap();
    let connection = daemon.handle().connect();
    let path = dir.path().join("stale.md");
    fs::write(&path, "# Old\n\nold alpha text\n").unwrap();

    let first = connection
        .ingest_source(IngestSourceParams {
            path: path.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: None,
        })
        .await
        .unwrap();
    assert!(!first.reused_existing);
    let id = first.source.source_id;

    // Simulate a crash between the vault note write and the index upsert: the note carries the
    // new content hash while the index still holds the old chunks.
    fs::write(&path, "# New\n\nfresh replacement content beta\n").unwrap();
    let canonical = fs::canonicalize(&path).unwrap();
    let chunked = chunk_source_path(&id, &canonical).unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    let mut record = vault.load_source(&id).unwrap();
    record.content_hash = chunked.content_hash.clone();
    record.chunk_count = chunked.chunks.len();
    vault.save_source(&record).unwrap();

    let retry = connection
        .ingest_source(IngestSourceParams {
            path: path.to_string_lossy().into_owned(),
            source_id: Some(id.clone()),
            title: None,
            embedder: None,
        })
        .await
        .unwrap();
    assert!(
        !retry.reused_existing,
        "a vault-only update must not reuse stale index chunks"
    );

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    let chunks = index.list_source_chunks(&id, 100).unwrap();
    assert!(
        chunks
            .iter()
            .any(|chunk| chunk.content.contains("fresh replacement content beta")),
        "index still serves the old chunk text: {chunks:?}"
    );
    assert!(
        chunks
            .iter()
            .all(|chunk| !chunk.content.contains("old alpha text")),
        "old chunk text survived the retry"
    );
    assert_eq!(
        index.source_content_hash(&id).unwrap().as_deref(),
        Some(chunked.content_hash.as_str())
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn per_source_embedder_change_fails_fast_without_wiping_other_vectors() {
    let (port, server) = spawn_fake_embedding_server();
    let key = "INTERSECT_AUDIT_FAKE_EMBED_KEY";
    // SAFETY: the variable name is unique to this test and is removed before it returns.
    unsafe { std::env::set_var(key, "test-key") };

    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    vault.save_config(&fake_embedding_config(port)).unwrap();
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, false))
        .await
        .unwrap();
    let connection = daemon.handle().connect();

    let source_a = dir.path().join("a.md");
    fs::write(&source_a, "# A\n\nsingle source a chunk\n").unwrap();
    let ingested_a = connection
        .ingest_source(IngestSourceParams {
            path: source_a.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: None,
        })
        .await
        .unwrap();
    let a_id = ingested_a.source.source_id;
    assert_eq!(
        ingested_a.source.kind,
        intersect_domain::SourceKind::Markdown
    );
    let a_chunks = ingested_a.chunk_count;

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(index.source_vector_count().unwrap(), a_chunks);
    assert_eq!(index.embedding_model().unwrap().as_deref(), Some("fake-4"));
    assert_eq!(index.embedding_dims().unwrap(), Some(4));
    drop(index);

    let source_b = dir.path().join("b.md");
    fs::write(&source_b, "# B\n\nsingle source b chunk\n").unwrap();
    let b_canonical = fs::canonicalize(&source_b).unwrap();
    let b_id = source_id_for(&b_canonical).unwrap();
    let err = connection
        .ingest_source(IngestSourceParams {
            path: source_b.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: Some("hash".into()),
        })
        .await
        .unwrap_err();
    assert!(matches!(err, RpcError::Engine { .. }), "{err}");
    assert!(err.to_string().contains("vault rebuild"), "{err}");

    let index = SqliteIndex::open_or_rebuild(&vault).unwrap();
    assert_eq!(
        index.source_vector_count().unwrap(),
        a_chunks,
        "a failed per-source model change must leave source A's vectors intact"
    );
    assert!(
        index
            .chunks_missing_embeddings()
            .unwrap()
            .iter()
            .all(|(_, chunk)| chunk.source_id != a_id)
    );
    assert!(
        vault.load_source(&b_id).is_err(),
        "the rejected source B must not be published"
    );

    assert!(daemon.shutdown().await);
    server.join().unwrap();
    unsafe { std::env::remove_var(key) };
}

#[tokio::test]
async fn shutdown_drains_and_closes_the_ingestion_worker() {
    let dir = TempDir::new().unwrap();
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, true))
        .await
        .unwrap();
    let worker = daemon.handle().ingestion_worker();
    let connection = daemon.handle().connect();
    let path = dir.path().join("drain.md");
    fs::write(&path, "# Drain\n\ncompleted before shutdown\n").unwrap();
    let ingested = connection
        .ingest_source(IngestSourceParams {
            path: path.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: None,
        })
        .await
        .unwrap();

    assert!(daemon.shutdown().await);
    let vault = VaultStore::open_without_reconcile(dir.path()).unwrap();
    assert_eq!(
        vault.load_source(&ingested.source.source_id).unwrap().title,
        ingested.source.title
    );

    let err = worker
        .ingest_source(IngestSourceParams {
            path: path.to_string_lossy().into_owned(),
            source_id: None,
            title: None,
            embedder: None,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, IngestionError::Closed), "{err}");
}

/// The `allow_code_exercises` flag persisted on the session's first event.
fn session_allow_code_exercises(vault: &VaultStore, session_id: &SessionId) -> bool {
    let events = vault.load_session_events(session_id).unwrap();
    match &events[0].event {
        DomainEvent::SessionStarted {
            allow_code_exercises,
            ..
        } => *allow_code_exercises,
        other => panic!("expected session_started, got {other:?}"),
    }
}

#[tokio::test]
async fn prose_pdf_session_sets_allow_code_false_and_never_presents_code_exercises() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    seed_placed_dag(&vault);
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, true))
        .await
        .unwrap();
    let connection = daemon.handle().connect();
    let pdf = pdf_fixture(dir.path());
    let pdf_id = connection
        .ingest_source(IngestSourceParams {
            path: pdf.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Raft paper".into()),
            embedder: None,
        })
        .await
        .unwrap()
        .source
        .source_id;

    let session_id = start_placed_sourced_track(&connection, vec![pdf_id.clone()]).await;
    assert!(
        !session_allow_code_exercises(&vault, &session_id),
        "a PDF-only session must gate code exercises off"
    );

    let mut saw_excerpt = false;
    for _ in 0..12 {
        let current = wait_until(&connection, "idle deep-study turn", |_| true).await;
        if current.phase == intersect_domain::TrackPhase::Completed {
            break;
        }
        match &current.view.surface {
            SemanticSurface::ExcerptInterrogationSurface { .. } => {
                saw_excerpt = true;
                submit(
                    &connection,
                    UserSubmission::ExcerptInterrogation {
                        reasoning_scratchpad: "majority quorum".into(),
                        final_answer: "a majority agrees".into(),
                        confidence_pct: ConfidencePct::new(90).unwrap(),
                    },
                )
                .await;
            }
            SemanticSurface::FlawSpotterSurface { .. } => {
                panic!("a PDF-only book must never present a FlawSpotter")
            }
            SemanticSurface::SandboxExerciseSurface { .. } => {
                panic!("a PDF-only book must never present a SandboxExercise")
            }
            SemanticSurface::SessionDebriefSurface { .. } => {
                connection
                    .dispatch_command(DispatchCommandParams::Bare(Command::StartNextBlock))
                    .await
                    .unwrap();
            }
            _ => {
                submit(
                    &connection,
                    UserSubmission::PromptAndReason {
                        reasoning_scratchpad: "quorum".into(),
                        final_answer: "a majority agrees".into(),
                        confidence_pct: ConfidencePct::new(90).unwrap(),
                    },
                )
                .await;
            }
        }
    }
    assert!(saw_excerpt, "a PDF-only book still presents an excerpt");
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn codebase_session_keeps_code_exercises_and_presents_a_flaw_spotter() {
    let dir = TempDir::new().unwrap();
    let vault = VaultStore::open(dir.path()).unwrap();
    seed_placed_dag(&vault);
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(dir.path(), provider, true))
        .await
        .unwrap();
    let connection = daemon.handle().connect();
    let repo = repo_fixture(dir.path());
    let repo_id = connection
        .ingest_source(IngestSourceParams {
            path: repo.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Raft notes".into()),
            embedder: None,
        })
        .await
        .unwrap()
        .source
        .source_id;

    let session_id = start_placed_sourced_track(&connection, vec![repo_id.clone()]).await;
    assert!(
        session_allow_code_exercises(&vault, &session_id),
        "a codebase-backed session must keep code exercises on"
    );

    let mut saw_flaw = false;
    let mut seen = Vec::new();
    for _ in 0..30 {
        let current = wait_until(&connection, "idle deep-study turn", |_| true).await;
        if current.phase == intersect_domain::TrackPhase::Completed {
            break;
        }
        seen.push(format!("{:?}", current.view.surface));
        match &current.view.surface {
            SemanticSurface::FlawSpotterSurface { .. } => {
                saw_flaw = true;
                submit(
                    &connection,
                    UserSubmission::FlawSpotter {
                        selected_spans: vec![intersect_domain::CodeSpan {
                            start_line: 3,
                            end_line: 3,
                        }],
                        explanation: "inclusive range is off by one".into(),
                        confidence_pct: ConfidencePct::new(85).unwrap(),
                    },
                )
                .await;
            }
            SemanticSurface::ExcerptInterrogationSurface { .. } => {
                submit(
                    &connection,
                    UserSubmission::ExcerptInterrogation {
                        reasoning_scratchpad: "majority quorum".into(),
                        final_answer: "a majority agrees".into(),
                        confidence_pct: ConfidencePct::new(90).unwrap(),
                    },
                )
                .await;
            }
            SemanticSurface::SessionDebriefSurface { .. } => {
                connection
                    .dispatch_command(DispatchCommandParams::Bare(Command::StartNextBlock))
                    .await
                    .unwrap();
            }
            _ => {
                submit(
                    &connection,
                    UserSubmission::PromptAndReason {
                        reasoning_scratchpad: "not sure".into(),
                        final_answer: "vague".into(),
                        confidence_pct: ConfidencePct::new(60).unwrap(),
                    },
                )
                .await;
            }
        }
    }
    assert!(
        saw_flaw,
        "a codebase session still schedules a FlawSpotter; saw {seen:#?}"
    );
    assert!(daemon.shutdown().await);
}
