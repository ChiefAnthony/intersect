//! Delete and start over through the daemon: preview equals execution, open sessions are
//! closed (or the request refused while a model call is in flight), starting over begins with
//! the diagnostic without an architect call, and late belief results cannot resurrect anything.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{
    Daemon, DaemonHandle, DaemonOptions, SessionEvent, spawn_duplex_connection,
};
use intersect_domain::{
    FsrsState, MasteryLevel, SessionId, SourceId, StudyLanguage, Subskill, SubskillId, Topic,
    TopicId, TrackPhase, TurnNumber,
};
use intersect_memory::VaultStore;
use intersect_protocol::{
    DeleteSourceParams, DeleteTopicParams, IngestSourceParams, PlanBookParams,
    PreviewRemovalParams, RemovalOperation, RemovalTarget, ResetTopicParams, RpcError, SessionKind,
    StartTrackParams, methods,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, ReadHalf, WriteHalf};
use tokio::sync::{Semaphore, broadcast};
use tokio::time::timeout;

fn tid(raw: &str) -> TopicId {
    TopicId::new(raw).unwrap()
}
fn skid(raw: &str) -> SubskillId {
    SubskillId::new(raw).unwrap()
}

/// Blocks every model call until the test opens the gate.
struct GateProvider {
    inner: MockLlmProvider,
    gate: Arc<Semaphore>,
}

impl LlmProvider for GateProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            let permit = self
                .gate
                .acquire()
                .await
                .map_err(|_| AgentError::ProviderHttp {
                    status: 500,
                    body: "gate closed".into(),
                })?;
            permit.forget();
            self.inner.complete(req).await
        })
    }
}

fn options(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> DaemonOptions {
    let mut options = DaemonOptions::new(tmp.path(), provider);
    options.socket_path = tmp.path().join("intersect.sock");
    options.start_watcher = false;
    options.mock = true;
    options
}

async fn start_recorded(tmp: &TempDir) -> (Daemon, Arc<Mutex<Vec<CompletionRequest>>>) {
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let provider = Arc::new(MockLlmProvider::with_recorder(Arc::clone(&recorded)));
    (
        Daemon::start(options(tmp, provider)).await.unwrap(),
        recorded,
    )
}

fn architect_calls(recorded: &Arc<Mutex<Vec<CompletionRequest>>>) -> usize {
    recorded
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.dynamic_prompt.starts_with("ROLE=architect"))
        .count()
}

async fn wait_for_idle(handle: &DaemonHandle, session_id: &SessionId) {
    let mut subscription = handle.subscribe(session_id).unwrap();
    if !subscription.status.busy {
        return;
    }
    loop {
        match timeout(Duration::from_secs(30), subscription.receiver.recv())
            .await
            .expect("session never went idle")
        {
            Ok(SessionEvent::Status(status)) if !status.busy => return,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => panic!("session stream closed: {err}"),
        }
    }
}

fn write_book(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("distributed-systems.md");
    std::fs::write(
        &path,
        "# Replication\n\nLeaders replicate a log to a quorum.\n\n\
         # Consensus\n\nA majority agrees before a value is chosen.\n",
    )
    .unwrap();
    path
}

fn track_for(topic_id: &TopicId) -> StartTrackParams {
    StartTrackParams {
        topic: None,
        capture_id: None,
        target_level: None,
        ambiguous: false,
        source_ids: Vec::new(),
        topic_id: Some(topic_id.clone()),
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

async fn ingest_and_plan(handle: &DaemonHandle, book: &Path) -> (SourceId, TopicId, Vec<TopicId>) {
    let connection = handle.connect();
    let ingested = connection
        .ingest_source(IngestSourceParams {
            path: book.to_string_lossy().into_owned(),
            source_id: None,
            title: Some("Distributed Systems".into()),
            embedder: None,
        })
        .await
        .unwrap();
    let source_id = ingested.source.source_id;
    let plan = handle
        .plan_book(PlanBookParams {
            source_id: source_id.clone(),
            title: None,
            target_level: None,
            section_indices: Vec::new(),
            study_language: None,
        })
        .unwrap();
    let chapters = plan
        .chapter_topics
        .iter()
        .map(|t| t.topic_id.clone())
        .collect();
    (source_id, plan.parent_topic.topic_id, chapters)
}

#[tokio::test]
async fn starting_over_begins_with_the_diagnostic_and_makes_no_architect_call() {
    let tmp = TempDir::new().unwrap();
    let book = write_book(tmp.path());
    let (daemon, recorded) = start_recorded(&tmp).await;
    let handle = daemon.handle();
    let (_source, _book_id, chapters) = ingest_and_plan(&handle, &book).await;
    let chapter = chapters[0].clone();
    let connection = handle.connect();

    let first = connection.start_track(track_for(&chapter)).unwrap();
    wait_for_idle(&handle, &first.session_id).await;
    assert_eq!(
        handle.inspect(&first.session_id).unwrap().phase,
        TrackPhase::Diagnostic
    );
    assert_eq!(
        architect_calls(&recorded),
        1,
        "the first start maps the chapter"
    );

    let result = handle
        .reset_topic(ResetTopicParams {
            topic_id: chapter.clone(),
        })
        .await
        .unwrap();
    assert_eq!(result.preview.operation, RemovalOperation::ResetTopic);
    assert_eq!(result.preview.sessions, 1);
    assert!(result.preview.skills >= 4);
    assert!(Path::new(&result.trash_path).join("manifest.json").exists());
    assert!(
        handle.inspect(&first.session_id).is_err(),
        "the open session of a reset track is closed"
    );
    assert!(handle.list_sessions().unwrap().sessions.is_empty());

    let second = connection.start_track(track_for(&chapter)).unwrap();
    wait_for_idle(&handle, &second.session_id).await;
    let view = handle.inspect(&second.session_id).unwrap();
    assert_eq!(
        view.phase,
        TrackPhase::Diagnostic,
        "the next start diagnoses first"
    );
    assert_eq!(
        architect_calls(&recorded),
        1,
        "starting over keeps the skill map: no second architect call"
    );
    let vault = VaultStore::open_without_reconcile(daemon.vault_path()).unwrap();
    assert!(!vault.load_topic(&chapter).unwrap().placement_completed);
    assert!(daemon.shutdown().await);
}

fn seed_placed_track(root: &Path) {
    let vault = VaultStore::open(root).unwrap();
    vault
        .save_topic(&Topic {
            id: tid("raft"),
            title: "Raft".into(),
            target_level: MasteryLevel::INDEPENDENT,
            subskills: vec![skid("raft-log"), skid("raft-election")],
            parent_topic: None,
            overview_markdown: "# Raft\n".into(),
            sources: Vec::new(),
            source_scopes: Vec::new(),
            placement_completed: true,
            study_language: StudyLanguage::English,
        })
        .unwrap();
    for id in ["raft-log", "raft-election"] {
        vault
            .save_subskill(&Subskill {
                id: skid(id),
                title: id.into(),
                topics: vec![tid("raft")],
                mastery_level: MasteryLevel::NOVICE,
                target_level: MasteryLevel::INDEPENDENT,
                prerequisites: Vec::new(),
                prerequisite_weights: BTreeMap::new(),
                fsrs: FsrsState::default(),
                evidence_at_current_level: Vec::new(),
                last_applied_events: BTreeMap::new(),
                notes_markdown: format!("# {id}\n"),
                source_anchors: Vec::new(),
            })
            .unwrap();
    }
}

#[tokio::test]
async fn a_session_in_a_model_call_is_refused_and_an_idle_one_is_closed_and_announced() {
    let tmp = TempDir::new().unwrap();
    seed_placed_track(tmp.path());
    let gate = Arc::new(Semaphore::new(0));
    let provider = Arc::new(GateProvider {
        inner: MockLlmProvider::new(),
        gate: Arc::clone(&gate),
    });
    let daemon = Daemon::start(options(&tmp, provider)).await.unwrap();
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection.start_track(track_for(&tid("raft"))).unwrap();
    let mut watcher = handle.subscribe(&accepted.session_id).unwrap();
    assert!(
        watcher.status.busy,
        "the opening question is a model call in flight"
    );

    let refused = handle
        .delete_topic(DeleteTopicParams {
            topic_id: tid("raft"),
            delete_sources: false,
        })
        .await
        .expect_err("a busy session blocks the removal");
    match refused {
        RpcError::Engine { message } => assert!(
            message.contains("model call"),
            "plain words, got: {message}"
        ),
        other => panic!("expected an Engine refusal, got {other:?}"),
    }
    let vault = VaultStore::open_without_reconcile(daemon.vault_path()).unwrap();
    assert!(
        vault.topic_path(&tid("raft")).exists(),
        "a refusal changes nothing"
    );
    assert!(handle.inspect(&accepted.session_id).is_ok());
    assert!(!vault.trash_dir().exists());

    gate.add_permits(64);
    wait_for_idle(&handle, &accepted.session_id).await;
    assert_eq!(handle.list_sessions().unwrap().sessions.len(), 1);

    let result = handle
        .delete_topic(DeleteTopicParams {
            topic_id: tid("raft"),
            delete_sources: false,
        })
        .await
        .unwrap();
    assert_eq!(result.preview.skills, 2);
    assert_eq!(result.preview.sessions, 1);
    assert!(handle.list_sessions().unwrap().sessions.is_empty());
    assert!(handle.list_topics().unwrap().topics.is_empty());
    assert!(
        connection.bound_session().is_none(),
        "the viewer is unbound"
    );

    // The viewer hears about it.
    let mut closed = None;
    while let Ok(Ok(event)) = timeout(Duration::from_millis(500), watcher.receiver.recv()).await {
        if let SessionEvent::Closed(params) = event {
            closed = Some(params);
            break;
        }
    }
    let closed = closed.expect("an attached client is told the session was closed");
    assert_eq!(closed.session_id, accepted.session_id);
    assert!(!closed.reason.is_empty());

    // It cannot be resumed.
    let again = connection
        .resume_session(intersect_protocol::ResumeSessionParams {
            session_id: Some(accepted.session_id.clone()),
        })
        .await;
    assert!(again.is_err());
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn preview_equals_execution_over_the_wire_and_the_index_is_clean_afterwards() {
    let tmp = TempDir::new().unwrap();
    let book = write_book(tmp.path());
    let (daemon, _recorded) = start_recorded(&tmp).await;
    let handle = daemon.handle();
    let (source_id, book_id, chapters) = ingest_and_plan(&handle, &book).await;
    let connection = handle.connect();
    let chapter = chapters[0].clone();
    let accepted = connection.start_track(track_for(&chapter)).unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;
    handle
        .create_capture(intersect_protocol::CreateCaptureParams {
            concept: "Quorums".into(),
            source: None,
        })
        .unwrap();

    let preview = handle
        .preview_removal(PreviewRemovalParams {
            target: RemovalTarget::Topic {
                topic_id: book_id.clone(),
                delete_sources: true,
            },
        })
        .unwrap();
    assert!(preview.is_book);
    assert_eq!(preview.chapters, 2);
    assert_eq!(preview.sources, 1);
    assert_eq!(preview.sessions, 1);
    assert!(preview.skills >= 4);

    let result = handle
        .delete_topic(DeleteTopicParams {
            topic_id: book_id.clone(),
            delete_sources: true,
        })
        .await
        .unwrap();
    assert_eq!(
        result.preview, preview,
        "the dialog counts are the executed counts"
    );
    assert!(handle.list_topics().unwrap().topics.is_empty());
    assert!(handle.list_sessions().unwrap().sessions.is_empty());
    assert!(connection.list_sources().await.unwrap().sources.is_empty());
    assert!(book.exists(), "the learner's own file is never touched");
    let trash = Path::new(&result.trash_path);
    assert!(trash.join(format!("sources/{source_id}.md")).exists());
    assert!(trash.join(format!("topics/{book_id}.md")).exists());

    // The index agrees with the vault, before and after a rebuild.
    let rebuilt = handle.rebuild_vault().await.unwrap();
    assert_eq!(
        (rebuilt.topics, rebuilt.subskills, rebuilt.sources),
        (0, 0, 0)
    );
    assert!(
        handle
            .get_knowledge_frontier(Default::default())
            .unwrap()
            .topics
            .is_empty()
    );
    assert_eq!(handle.list_captures().unwrap().captures.len(), 1);
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn a_source_in_use_is_refused_naming_its_tracks_then_deletes_once_they_are_gone() {
    let tmp = TempDir::new().unwrap();
    let book = write_book(tmp.path());
    let (daemon, _recorded) = start_recorded(&tmp).await;
    let handle = daemon.handle();
    let (source_id, book_id, _chapters) = ingest_and_plan(&handle, &book).await;

    let preview = handle
        .preview_removal(PreviewRemovalParams {
            target: RemovalTarget::Source {
                source_id: source_id.clone(),
            },
        })
        .unwrap();
    assert!(!preview.blocked_by.is_empty());
    let error = handle
        .delete_source(DeleteSourceParams {
            source_id: source_id.clone(),
        })
        .await
        .expect_err("the planned book still uses it");
    let RpcError::Engine { message } = error else {
        panic!("expected an Engine refusal");
    };
    assert!(
        message.contains("Distributed Systems"),
        "names the book: {message}"
    );

    handle
        .delete_topic(DeleteTopicParams {
            topic_id: book_id,
            delete_sources: false,
        })
        .await
        .unwrap();
    assert!(book.exists());
    let done = handle
        .delete_source(DeleteSourceParams {
            source_id: source_id.clone(),
        })
        .await
        .unwrap();
    assert_eq!(done.preview.sources, 1);
    assert!(book.exists(), "the original file survives every operation");
    assert!(
        handle
            .connect()
            .list_sources()
            .await
            .unwrap()
            .sources
            .is_empty()
    );
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn deleting_a_session_and_a_capture_over_json_rpc() {
    let tmp = TempDir::new().unwrap();
    seed_placed_track(tmp.path());
    let provider = Arc::new(MockLlmProvider::new());
    let daemon = Daemon::start(options(&tmp, provider)).await.unwrap();
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection.start_track(track_for(&tid("raft"))).unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;
    let capture = handle
        .create_capture(intersect_protocol::CreateCaptureParams {
            concept: "Leader leases".into(),
            source: None,
        })
        .unwrap()
        .capture;

    let mut client = RpcClient::connect(&handle).await;
    let preview = client
        .call_ok(
            methods::PREVIEW_REMOVAL,
            json!({"target": {"kind": "session", "session_id": accepted.session_id}}),
        )
        .await;
    assert_eq!(preview["operation"], json!("delete_session"));
    assert_eq!(preview["sessions"], json!(1));
    let done = client
        .call_ok(
            methods::DELETE_SESSION,
            json!({"session_id": accepted.session_id}),
        )
        .await;
    assert_eq!(done["preview"]["operation"], json!("delete_session"));
    assert!(handle.inspect(&accepted.session_id).is_err());
    let vault = VaultStore::open_without_reconcile(daemon.vault_path()).unwrap();
    assert!(vault.list_session_ids().unwrap().is_empty());
    assert!(vault.topic_path(&tid("raft")).exists(), "the track stays");

    let gone = client
        .call_ok(methods::DELETE_CAPTURE, json!({"capture_id": capture.id}))
        .await;
    assert_eq!(gone["preview"]["operation"], json!("delete_capture"));
    assert!(handle.list_captures().unwrap().captures.is_empty());
    let missing = client
        .call_error(methods::DELETE_CAPTURE, json!({"capture_id": capture.id}))
        .await;
    assert_eq!(missing["data"]["kind"], json!("not_found"));
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn an_open_review_that_contains_a_removed_skill_is_closed() {
    let tmp = TempDir::new().unwrap();
    seed_placed_track(tmp.path());
    // A skill whose review is due.
    {
        let vault = VaultStore::open(tmp.path()).unwrap();
        let mut sub = vault.load_subskill(&skid("raft-log")).unwrap();
        sub.mastery_level = MasteryLevel::DEVELOPING;
        sub.fsrs = FsrsState {
            stability: 1.0,
            difficulty: 5.0,
            last_reviewed: Some(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap()),
            due: Some(Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0).unwrap()),
        };
        vault.save_subskill(&sub).unwrap();
    }
    let daemon = Daemon::start(options(&tmp, Arc::new(MockLlmProvider::new())))
        .await
        .unwrap();
    let handle = daemon.handle();
    let connection = handle.connect();
    let review = connection
        .start_review(intersect_protocol::StartReviewParams { quick: false })
        .unwrap();
    wait_for_idle(&handle, &review.session_id).await;
    let kinds: Vec<SessionKind> = handle
        .list_sessions()
        .unwrap()
        .sessions
        .iter()
        .map(|s| s.kind)
        .collect();
    assert_eq!(kinds, vec![SessionKind::Review]);

    handle
        .reset_topic(ResetTopicParams {
            topic_id: tid("raft"),
        })
        .await
        .unwrap();
    assert!(
        handle.list_sessions().unwrap().sessions.is_empty(),
        "a review holding a reset skill is closed"
    );
    let vault = VaultStore::open_without_reconcile(daemon.vault_path()).unwrap();
    assert!(
        vault.session_events_path(&review.session_id).exists(),
        "its log is kept"
    );
    assert!(daemon.shutdown().await);
}

fn belief_job(session: &str, subskill: &str) -> intersect_daemon::beliefs::BeliefJob {
    intersect_daemon::beliefs::BeliefJob {
        session_id: SessionId::new(session).unwrap(),
        turn: TurnNumber::new(3),
        subskill_id: skid(subskill),
        question: "Why?".into(),
        scratchpad: "think".into(),
        answer: "because".into(),
        misconceptions: vec!["a wrong rule".into()],
    }
}

fn beliefs_about(vault: &VaultStore, subskill: &str) -> usize {
    vault
        .load_beliefs()
        .unwrap()
        .iter()
        .filter(|b| b.subskills.contains(&skid(subskill)))
        .count()
}

#[tokio::test]
async fn a_belief_result_arriving_after_a_delete_or_reset_does_not_come_back() {
    // Trap 3.
    let tmp = TempDir::new().unwrap();
    seed_placed_track(tmp.path());
    let gate = Arc::new(Semaphore::new(0));
    let provider = Arc::new(GateProvider {
        inner: MockLlmProvider::new(),
        gate: Arc::clone(&gate),
    });
    let daemon = Daemon::start(options(&tmp, provider)).await.unwrap();
    let handle = daemon.handle();
    let vault = VaultStore::open_without_reconcile(daemon.vault_path()).unwrap();

    // Control: with no removal the job writes its belief.
    gate.add_permits(1);
    handle
        .belief_worker()
        .submit(belief_job("ghost-a", "raft-log"));
    handle.belief_worker().flush().await;
    assert_eq!(beliefs_about(&vault, "raft-log"), 1);

    // A job is mid-extraction (blocked on the model) when the track is reset.
    handle
        .belief_worker()
        .submit(belief_job("ghost-b", "raft-election"));
    let reset = {
        let handle = handle.clone();
        tokio::spawn(async move {
            handle
                .reset_topic(ResetTopicParams {
                    topic_id: tid("raft"),
                })
                .await
        })
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    gate.add_permits(8);
    let result = timeout(Duration::from_secs(30), reset)
        .await
        .expect("the reset finishes once the model answers")
        .unwrap()
        .unwrap();
    assert_eq!(
        result.preview.beliefs, 2,
        "both beliefs were about its skills"
    );
    assert_eq!(beliefs_about(&vault, "raft-log"), 0);
    assert_eq!(beliefs_about(&vault, "raft-election"), 0);

    // A late result from a session the removal closed is dropped.
    let late = belief_job("ghost-b", "raft-election");
    handle.belief_worker().submit(late);
    handle.belief_worker().flush().await;
    // Deleting the track means no late result can recreate a belief for its skills.
    handle
        .delete_topic(DeleteTopicParams {
            topic_id: tid("raft"),
            delete_sources: false,
        })
        .await
        .unwrap();
    gate.add_permits(8);
    handle
        .belief_worker()
        .submit(belief_job("ghost-c", "raft-log"));
    handle.belief_worker().flush().await;
    assert_eq!(beliefs_about(&vault, "raft-log"), 0);
    assert_eq!(beliefs_about(&vault, "raft-election"), 0);
    assert!(daemon.shutdown().await);
}

// ---- A small JSON-RPC client for the wire-level checks -----------------------------------

struct RpcClient {
    reader: BufReader<ReadHalf<DuplexStream>>,
    writer: WriteHalf<DuplexStream>,
    next_id: u64,
}

impl RpcClient {
    async fn connect(handle: &DaemonHandle) -> Self {
        let (client, server) = tokio::io::duplex(64 * 1024);
        spawn_duplex_connection(handle, server);
        let (reader, writer) = tokio::io::split(client);
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let frame = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let mut line = serde_json::to_string(&frame).unwrap();
        line.push('\n');
        self.writer.write_all(line.as_bytes()).await.unwrap();
        self.writer.flush().await.unwrap();
        loop {
            let mut response = String::new();
            let read = timeout(
                Duration::from_secs(20),
                self.reader.read_line(&mut response),
            )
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
