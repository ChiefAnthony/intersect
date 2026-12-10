use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use intersect_agents::{CompletionRequest, LlmProvider, MockLlmProvider};
use intersect_daemon::{Daemon, DaemonOptions};
use intersect_domain::{
    Command, ConfidencePct, MasteryLevel, SemanticSurface, SessionId, SourceId, Subskill,
    SubskillId, Topic, TopicId, UserSubmission,
};
use intersect_memory::VaultStore;
use intersect_protocol::{
    DispatchCommandParams, IngestSourceParams, InspectWorkspaceParams, ListSourcesResult, RpcError,
    StartTrackParams, StartTrackWithSourcesParams,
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

fn sub(id: &str, topic: &TopicId, title: &str) -> Subskill {
    Subskill {
        id: SubskillId::new(id).unwrap(),
        title: title.into(),
        topics: vec![topic.clone()],
        mastery_level: MasteryLevel::GUIDED,
        target_level: MasteryLevel::INDEPENDENT,
        prerequisites: vec![],
        prerequisite_weights: BTreeMap::new(),
        fsrs: Default::default(),
        evidence_at_current_level: vec![],
        last_applied_events: BTreeMap::new(),
        notes_markdown: format!("Seeded notes for {title}.\n"),
    }
}

/// Seeds the exact ids the mock architect produces so placement keeps Guided mastery.
fn seed_dag(vault: &VaultStore) {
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
            .save_subskill(&sub(id, &topic_id, titles[index]))
            .unwrap();
    }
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
        .start_track_with_sources(StartTrackWithSourcesParams {
            base: StartTrackParams {
                topic: Some("Raft Consensus".into()),
                capture_id: None,
                target_level: Some(MasteryLevel::INDEPENDENT),
                ambiguous: false,
            },
            source_ids,
        })
        .unwrap();
    wait_until(connection, "diagnostic prompt", |result| {
        result.phase == intersect_domain::TrackPhase::Diagnostic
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
        .start_track_with_sources(StartTrackWithSourcesParams {
            base: StartTrackParams {
                topic: Some("Raft Consensus".into()),
                capture_id: None,
                target_level: None,
                ambiguous: false,
            },
            source_ids: vec![sid("src-missing")],
        })
        .unwrap_err();
    assert!(matches!(err, RpcError::NotFound { .. }), "{err}");
    assert!(daemon.shutdown().await);
}
