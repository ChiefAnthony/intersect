//! In-process session manager tests: vault lock, shared services, early return, Busy,
//! optimistic locking, and the single `header_only` rule. No transport is involved.

use std::sync::Arc;

use chrono::Utc;
use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{
    Connection, Daemon, DaemonError, DaemonHandle, DaemonOptions, SessionEvent, VaultLockError,
};
use intersect_domain::{
    CaptureId, CaptureItem, CaptureStatus, Command, ConfidencePct, DifficultyDirection, SessionId,
    TopicId, TrackPhase, UserSubmission,
};
use intersect_memory::VaultStore;
use intersect_protocol::{
    AttachSessionParams, DispatchCommandEnvelope, DispatchCommandParams, HelloParams,
    InspectWorkspaceParams, PROTOCOL_VERSION, RpcError, StartReviewParams, StartTrackParams,
    ViewUpdatedParams,
};
use tempfile::TempDir;
use tokio::sync::{Semaphore, broadcast};

/// A provider that blocks every call until the test opens the gate, so a cascade can be held
/// in flight deterministically.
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

fn fast() -> Arc<dyn LlmProvider> {
    Arc::new(MockLlmProvider::new())
}

fn gated(gate: Arc<Semaphore>) -> Arc<dyn LlmProvider> {
    Arc::new(GateProvider {
        inner: MockLlmProvider::new(),
        gate,
    })
}

fn options(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> DaemonOptions {
    let mut options = DaemonOptions::new(tmp.path(), provider);
    options.socket_path = tmp.path().join("intersect.sock");
    options.start_watcher = false;
    options
}

async fn start(tmp: &TempDir, provider: Arc<dyn LlmProvider>) -> Daemon {
    Daemon::start(options(tmp, provider)).await.unwrap()
}

fn track_params(topic: &str) -> StartTrackParams {
    StartTrackParams {
        topic: Some(topic.into()),
        capture_id: None,
        target_level: None,
        ambiguous: false,
        source_ids: Vec::new(),
        topic_id: None,
        source_scopes: Vec::new(),
        parent_topic: None,
    }
}

fn submit_answer() -> Command {
    Command::SubmitAnswer {
        submission: UserSubmission::PromptAndReason {
            reasoning_scratchpad: "quorum intersection".into(),
            final_answer: "a majority agrees".into(),
            confidence_pct: ConfidencePct::new(90).unwrap(),
        },
    }
}

async fn wait_for_idle(handle: &DaemonHandle, session_id: &SessionId) {
    let mut subscription = handle.subscribe(session_id).unwrap();
    if !subscription.status.busy {
        return;
    }
    loop {
        match subscription.receiver.recv().await {
            Ok(SessionEvent::Status(status)) if !status.busy => return,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => panic!("session stream closed: {err}"),
        }
    }
}

/// Dispatches one command and collects every view notification it produces.
async fn dispatch_and_collect(
    connection: &Connection,
    handle: &DaemonHandle,
    session_id: &SessionId,
    command: Command,
) -> Vec<ViewUpdatedParams> {
    let mut subscription = handle.subscribe(session_id).unwrap();
    let expected = subscription.status.view_seq;
    connection
        .dispatch_command(DispatchCommandParams::Envelope(DispatchCommandEnvelope {
            command,
            expected_seq: Some(expected),
        }))
        .await
        .unwrap();
    let mut views = Vec::new();
    loop {
        match subscription.receiver.recv().await {
            Ok(SessionEvent::View(view)) => views.push(view),
            Ok(SessionEvent::Status(status)) if !status.busy => return views,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => panic!("session stream closed: {err}"),
        }
    }
}

#[tokio::test]
async fn second_daemon_on_the_same_vault_fails_fast() {
    let tmp = TempDir::new().unwrap();
    let first = start(&tmp, fast()).await;
    let socket = first.socket_path().display().to_string();

    let error = match Daemon::start(options(&tmp, fast())).await {
        Ok(_) => panic!("a second daemon must not take the vault"),
        Err(error) => error,
    };
    match error {
        DaemonError::Lock(VaultLockError::AlreadyRunning { socket_path }) => {
            assert_eq!(socket_path.as_deref(), Some(socket.as_str()));
        }
        other => panic!("unexpected second-daemon error: {other:?}"),
    }

    assert!(first.shutdown().await);
}

#[tokio::test]
async fn two_sessions_share_one_belief_worker() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();

    let a = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    let b = connection.start_track(track_params("Paxos")).unwrap();

    let worker_a = handle
        .session_belief_worker(&a.session_id)
        .expect("session a has a worker");
    let worker_b = handle
        .session_belief_worker(&b.session_id)
        .expect("session b has a worker");
    assert!(Arc::ptr_eq(&worker_a, &worker_b));
    assert!(Arc::ptr_eq(&worker_a, &handle.belief_worker()));
    assert_eq!(worker_a.id(), handle.belief_worker().id());

    wait_for_idle(&handle, &a.session_id).await;
    wait_for_idle(&handle, &b.session_id).await;
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn second_mutating_command_while_busy_gets_busy() {
    let tmp = TempDir::new().unwrap();
    let gate = Arc::new(Semaphore::new(0));
    let daemon = start(&tmp, gated(Arc::clone(&gate))).await;
    let handle = daemon.handle();
    let connection = handle.connect();

    let accepted = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    let subscription = handle.subscribe(&accepted.session_id).unwrap();
    assert!(
        subscription.status.busy,
        "the initial cascade keeps the session busy"
    );

    let error = connection
        .dispatch_command(DispatchCommandParams::Bare(Command::ShowProgress))
        .await
        .expect_err("a second command must be rejected while busy");
    assert!(matches!(error, RpcError::Busy));

    // Reads are always served, even while the actor is busy.
    assert!(handle.inspect(&accepted.session_id).unwrap().busy);
    assert_eq!(handle.list_sessions().unwrap().sessions.len(), 1);
    assert_eq!(handle.list_topics().unwrap().topics.len(), 0);

    gate.add_permits(64);
    wait_for_idle(&handle, &accepted.session_id).await;
    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn start_track_returns_before_mapping_and_status_brackets_the_cascade() {
    let tmp = TempDir::new().unwrap();
    let gate = Arc::new(Semaphore::new(0));
    let daemon = start(&tmp, gated(Arc::clone(&gate))).await;
    let handle = daemon.handle();
    let connection = handle.connect();

    let accepted = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    let mut subscription = handle.subscribe(&accepted.session_id).unwrap();

    // The response is already back while curriculum mapping is still blocked in the actor.
    assert!(subscription.status.busy);
    assert_eq!(subscription.status.view_seq, accepted.view_seq);
    assert_eq!(
        subscription.view.view.header.phase,
        TrackPhase::CurriculumMapping
    );

    gate.add_permits(64);
    loop {
        match subscription.receiver.recv().await {
            Ok(SessionEvent::Status(status)) if !status.busy => break,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(err) => panic!("session stream closed: {err}"),
        }
    }
    let after = handle.inspect(&accepted.session_id).unwrap();
    assert!(!after.busy);
    assert_ne!(after.phase, TrackPhase::CurriculumMapping);

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn start_track_with_a_capture_marks_it_mapped() {
    let tmp = TempDir::new().unwrap();
    let capture_id = CaptureId::new("cap-00000001").unwrap();
    {
        let vault = VaultStore::open(tmp.path()).unwrap();
        vault
            .save_capture(&CaptureItem {
                id: capture_id.clone(),
                concept: "Raft Consensus".into(),
                source: None,
                captured_at: Utc::now(),
                status: CaptureStatus::Pending,
            })
            .unwrap();
    }

    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection
        .start_track(StartTrackParams {
            topic: None,
            capture_id: Some(capture_id.clone()),
            target_level: None,
            ambiguous: false,
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let vault = VaultStore::open(tmp.path()).unwrap();
    let capture = vault.load_capture(&capture_id).unwrap();
    match capture.status {
        CaptureStatus::Mapped { topic_id } => {
            assert_eq!(topic_id, TopicId::new("raft-consensus").unwrap());
        }
        other => panic!("capture was not mapped: {other:?}"),
    }

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn start_review_with_nothing_due_returns_nothing_due() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();

    let error = connection
        .start_review(StartReviewParams { quick: false })
        .expect_err("an empty vault has nothing due");
    assert!(matches!(error, RpcError::NothingDue));

    let hello = handle
        .hello(HelloParams {
            protocol_version: PROTOCOL_VERSION,
            client_name: "session-test".into(),
        })
        .unwrap();
    assert_eq!(hello.protocol_version, PROTOCOL_VERSION);
    assert_eq!(hello.vault, tmp.path().display().to_string());
    assert!(matches!(
        handle.hello(HelloParams {
            protocol_version: PROTOCOL_VERSION + 1,
            client_name: "session-test".into(),
        }),
        Err(RpcError::ProtocolMismatch { .. })
    ));

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn stale_expected_seq_is_rejected_and_leaves_the_view_unchanged() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let before = handle.inspect(&accepted.session_id).unwrap();
    let error = connection
        .dispatch_command(DispatchCommandParams::Envelope(DispatchCommandEnvelope {
            command: Command::PauseSession,
            expected_seq: Some(before.view_seq + 99),
        }))
        .await
        .expect_err("a stale expected_seq must be rejected");
    match error {
        RpcError::StaleView { current_seq } => assert_eq!(current_seq, before.view_seq),
        other => panic!("unexpected stale-view error: {other:?}"),
    }

    let after = handle.inspect(&accepted.session_id).unwrap();
    assert_eq!(after.view, before.view);
    assert_eq!(after.view_seq, before.view_seq);

    // The current sequence is accepted and pauses the session.
    connection
        .dispatch_command(DispatchCommandParams::Envelope(DispatchCommandEnvelope {
            command: Command::PauseSession,
            expected_seq: Some(before.view_seq),
        }))
        .await
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;
    assert!(handle.inspect(&accepted.session_id).unwrap().paused);

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn pause_resume_and_surface_preserving_difficulty_are_header_only() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let before = handle.inspect(&accepted.session_id).unwrap();
    let views = dispatch_and_collect(
        &connection,
        &handle,
        &accepted.session_id,
        Command::PauseSession,
    )
    .await;
    let after = handle.inspect(&accepted.session_id).unwrap();
    assert!(after.paused);
    assert!(!views.is_empty(), "pausing emits a view");
    assert!(views.iter().all(|view| view.header_only));
    assert_eq!(before.view.surface, after.view.surface);

    let views = dispatch_and_collect(
        &connection,
        &handle,
        &accepted.session_id,
        Command::ResumeSession,
    )
    .await;
    assert!(views.iter().all(|view| view.header_only));

    let views = dispatch_and_collect(
        &connection,
        &handle,
        &accepted.session_id,
        Command::SetDifficulty {
            direction: DifficultyDirection::Harder,
        },
    )
    .await;
    assert!(!views.is_empty(), "difficulty changes emit a view");
    assert!(views.iter().all(|view| view.header_only));

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn attach_and_detach_bind_without_pausing_the_session() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let owner = handle.connect();
    let accepted = owner.start_track(track_params("Raft Consensus")).unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let viewer = handle.connect();
    let (attached, subscription) = viewer
        .attach_session(AttachSessionParams {
            session_id: accepted.session_id.clone(),
        })
        .unwrap();
    assert_eq!(attached.view_seq, subscription.view.view_seq);
    assert!(
        !subscription.view.header_only,
        "attach sends a full snapshot"
    );
    assert_eq!(
        subscription.view.view,
        handle.inspect(&accepted.session_id).unwrap().view
    );

    // The binding backs a params-less inspect.
    let inspected = viewer
        .inspect_workspace(InspectWorkspaceParams::default())
        .unwrap();
    assert_eq!(inspected.session_id, accepted.session_id);

    let detached = viewer.detach_session().unwrap();
    assert_eq!(detached.session_id, accepted.session_id);
    assert!(matches!(
        viewer.inspect_workspace(InspectWorkspaceParams::default()),
        Err(RpcError::NotAttached)
    ));
    assert!(
        !handle.inspect(&accepted.session_id).unwrap().paused,
        "detaching does not pause the session"
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn a_surface_change_is_not_header_only() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let before = handle.inspect(&accepted.session_id).unwrap();
    let views =
        dispatch_and_collect(&connection, &handle, &accepted.session_id, submit_answer()).await;
    let after = handle.inspect(&accepted.session_id).unwrap();

    assert!(!views.is_empty(), "a turn emits a view");
    assert!(
        views.iter().any(|view| !view.header_only),
        "a changed surface is a full update"
    );
    assert_ne!(before.view.surface, after.view.surface);

    assert!(daemon.shutdown().await);
}
