//! In-process session manager tests: vault lock, shared services, early return, Busy,
//! optimistic locking, and the single `header_only` rule. No transport is involved.

use std::sync::{Arc, Mutex};

use chrono::Utc;
use intersect_agents::provider::BoxFuture;
use intersect_agents::{
    AgentError, CompletionRequest, CompletionResponse, LlmProvider, MockLlmProvider,
};
use intersect_daemon::{
    Connection, Daemon, DaemonError, DaemonHandle, DaemonOptions, SessionEvent, VaultLockError,
};
use intersect_domain::{
    CaptureId, CaptureItem, CaptureStatus, Command, ConfidencePct, DifficultyDirection, FsrsState,
    MasteryLevel, SemanticSurface, SessionId, SessionStage, Subskill, SubskillId, Topic, TopicId,
    TrackPhase, UserSubmission,
};
use intersect_memory::VaultStore;
use intersect_protocol::{
    AttachSessionParams, DispatchCommandEnvelope, DispatchCommandParams, HelloParams,
    InspectWorkspaceParams, LogMisconceptionParams, PROTOCOL_VERSION, ResumeSessionParams,
    RpcError, StartReviewParams, StartTrackParams, ViewUpdatedParams,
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
            Ok(SessionEvent::View(view)) => views.push(*view),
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

fn first_skill_map_node(view: &ViewUpdatedParams) -> (intersect_domain::SubskillId, String) {
    let SemanticSurface::SkillMapSurface { nodes, .. } = &view.view.surface else {
        panic!("expected a skill map, got {:?}", view.view.surface);
    };
    let node = nodes.first().expect("a mapped curriculum has nodes");
    (node.id.clone(), format!("misconception about {}", node.id))
}

fn skill_map_view(views: &[ViewUpdatedParams]) -> &ViewUpdatedParams {
    views
        .iter()
        .rev()
        .find(|view| matches!(view.view.surface, SemanticSurface::SkillMapSurface { .. }))
        .expect("show progress emits a skill map")
}

#[tokio::test]
async fn skill_map_broadcasts_and_inspect_carry_vault_misconceptions() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let owner = handle.connect();
    let accepted = owner.start_track(track_params("Raft Consensus")).unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let views =
        dispatch_and_collect(&owner, &handle, &accepted.session_id, Command::ShowProgress).await;
    let (subskill_id, proposition) = first_skill_map_node(skill_map_view(&views));

    handle
        .log_misconception(LogMisconceptionParams {
            subskill_id: subskill_id.clone(),
            proposition: proposition.clone(),
            reasoning_pattern: "Confused the two roles".into(),
        })
        .await
        .unwrap();

    let views =
        dispatch_and_collect(&owner, &handle, &accepted.session_id, Command::ShowProgress).await;
    let SemanticSurface::SkillMapSurface { nodes, .. } = &skill_map_view(&views).view.surface
    else {
        unreachable!();
    };
    let node = nodes.iter().find(|node| node.id == subskill_id).unwrap();
    assert!(
        node.active_misconceptions.contains(&proposition),
        "the live broadcast carries the new belief"
    );

    let inspected = handle.inspect(&accepted.session_id).unwrap();
    let SemanticSurface::SkillMapSurface { nodes, .. } = &inspected.view.surface else {
        panic!("inspect should return the active skill map");
    };
    let node = nodes.iter().find(|node| node.id == subskill_id).unwrap();
    assert!(
        node.active_misconceptions.contains(&proposition),
        "inspect_workspace carries the new belief"
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn resumed_and_attached_skill_map_views_carry_vault_misconceptions() {
    let tmp = TempDir::new().unwrap();
    let (session_id, subskill_id, proposition) = {
        let daemon = start(&tmp, fast()).await;
        let handle = daemon.handle();
        let owner = handle.connect();
        let accepted = owner.start_track(track_params("Raft Consensus")).unwrap();
        wait_for_idle(&handle, &accepted.session_id).await;
        let views =
            dispatch_and_collect(&owner, &handle, &accepted.session_id, Command::ShowProgress)
                .await;
        let (subskill_id, proposition) = first_skill_map_node(skill_map_view(&views));
        handle
            .log_misconception(LogMisconceptionParams {
                subskill_id: subskill_id.clone(),
                proposition: proposition.clone(),
                reasoning_pattern: "Confused the two roles".into(),
            })
            .await
            .unwrap();
        assert!(daemon.shutdown().await);
        (accepted.session_id, subskill_id, proposition)
    };

    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let resumer = handle.connect();
    let resumed = resumer
        .resume_session(ResumeSessionParams {
            session_id: Some(session_id.clone()),
        })
        .await
        .unwrap()
        .0;
    assert_eq!(resumed.session_id, session_id);
    wait_for_idle(&handle, &session_id).await;

    let inspected = handle.inspect(&session_id).unwrap();
    let SemanticSurface::SkillMapSurface { nodes, .. } = &inspected.view.surface else {
        panic!("resume should restore the skill map that was open");
    };
    let node = nodes.iter().find(|node| node.id == subskill_id).unwrap();
    assert!(
        node.active_misconceptions.contains(&proposition),
        "a resumed session's first view carries fresh vault beliefs"
    );

    let viewer = handle.connect();
    let (_, subscription) = viewer
        .attach_session(AttachSessionParams {
            session_id: session_id.clone(),
        })
        .unwrap();
    let SemanticSurface::SkillMapSurface { nodes, .. } = &subscription.view.view.surface else {
        panic!("attach should send the resumed skill map");
    };
    let node = nodes.iter().find(|node| node.id == subskill_id).unwrap();
    assert!(
        node.active_misconceptions.contains(&proposition),
        "attach_session sends fresh vault beliefs"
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

fn placed_topic(id: &TopicId, title: &str) -> (Topic, Vec<Subskill>) {
    let topic = Topic {
        id: id.clone(),
        title: title.into(),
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
    };
    let subs = ["reliability", "scalability"]
        .into_iter()
        .map(|slug| Subskill {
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
        .collect();
    (topic, subs)
}

#[tokio::test]
async fn a_placed_topic_starts_in_deep_study_without_the_architect() {
    let tmp = TempDir::new().unwrap();
    let id = TopicId::new("designing-data-intensive-applications").unwrap();
    let (topic, subs) = placed_topic(&id, "Designing Data-Intensive Applications");
    {
        let vault = VaultStore::open(tmp.path()).unwrap();
        vault.save_topic(&topic).unwrap();
        for sub in &subs {
            vault.save_subskill(sub).unwrap();
        }
    }

    let recorded = Arc::new(Mutex::new(Vec::new()));
    let daemon = start(
        &tmp,
        Arc::new(MockLlmProvider::with_recorder(Arc::clone(&recorded))),
    )
    .await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection
        .start_track(StartTrackParams {
            topic: Some("Designing Data-Intensive Applications".into()),
            capture_id: None,
            target_level: None,
            ambiguous: false,
            source_ids: Vec::new(),
            topic_id: Some(id.clone()),
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let inspected = handle.inspect(&accepted.session_id).unwrap();
    assert_eq!(inspected.phase, TrackPhase::DeepStudySession);
    assert_eq!(inspected.view.header.stage, SessionStage::FrontierClimb);
    assert!(
        !recorded
            .lock()
            .unwrap()
            .iter()
            .any(|request| request.dynamic_prompt.contains("ROLE=architect")),
        "a placed topic must not call CurriculumArchitect"
    );

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn resume_session_is_idempotent_for_an_open_session() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    let first = connection
        .resume_session(ResumeSessionParams {
            session_id: Some(accepted.session_id.clone()),
        })
        .await
        .unwrap();
    let second = connection
        .resume_session(ResumeSessionParams {
            session_id: Some(accepted.session_id.clone()),
        })
        .await
        .unwrap();
    assert_eq!(first.0.session_id, accepted.session_id);
    assert_eq!(second.0.session_id, accepted.session_id);
    assert!(!first.1.view.header_only);
    assert!(!second.1.view.header_only);

    assert!(daemon.shutdown().await);
}

#[tokio::test]
async fn resume_session_unpauses_an_open_session() {
    let tmp = TempDir::new().unwrap();
    let daemon = start(&tmp, fast()).await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let accepted = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;

    connection
        .attach_session(AttachSessionParams {
            session_id: accepted.session_id.clone(),
        })
        .unwrap();
    connection
        .dispatch_command(DispatchCommandParams::Bare(Command::PauseSession))
        .await
        .unwrap();
    wait_for_idle(&handle, &accepted.session_id).await;
    assert!(handle.inspect(&accepted.session_id).unwrap().paused);

    let (_, subscription) = connection
        .resume_session(ResumeSessionParams {
            session_id: Some(accepted.session_id.clone()),
        })
        .await
        .unwrap();
    assert!(
        !subscription.view.view.header.paused,
        "resume_session must deliver the active session it advertises"
    );

    assert!(daemon.shutdown().await);
}

/// A provider whose calls fail until the test repairs it.
struct FlakyProvider {
    inner: MockLlmProvider,
    broken: Arc<std::sync::atomic::AtomicBool>,
}

impl LlmProvider for FlakyProvider {
    fn complete<'a>(
        &'a self,
        req: &'a CompletionRequest,
    ) -> BoxFuture<'a, Result<CompletionResponse, AgentError>> {
        Box::pin(async move {
            if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AgentError::HarnessFailed {
                    binary: "/opt/bin/agy".into(),
                    status: Some(1),
                    stderr: "Error: not signed in".into(),
                });
            }
            self.inner.complete(req).await
        })
    }
}

#[tokio::test]
async fn a_failed_cascade_reports_its_error_and_resume_session_retries_it() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = TempDir::new().unwrap();
    let broken = Arc::new(AtomicBool::new(true));
    let daemon = start(
        &tmp,
        Arc::new(FlakyProvider {
            inner: MockLlmProvider::new(),
            broken: Arc::clone(&broken),
        }),
    )
    .await;
    let handle = daemon.handle();
    let connection = handle.connect();
    let session_id = connection
        .start_track(track_params("Raft Consensus"))
        .unwrap()
        .session_id;
    wait_for_idle(&handle, &session_id).await;

    // A client that attaches after the failure still learns about it.
    let failed = handle.subscribe(&session_id).unwrap().status;
    assert!(!failed.busy);
    assert_eq!(failed.error.as_deref(), Some("agy failed: not signed in"));

    let resume = || ResumeSessionParams {
        session_id: Some(session_id.clone()),
    };

    // A rejected command must not hide the error while the step is still owed.
    connection
        .dispatch_command(DispatchCommandParams::Bare(submit_answer()))
        .await
        .ok();
    wait_for_idle(&handle, &session_id).await;
    assert!(
        handle
            .subscribe(&session_id)
            .unwrap()
            .status
            .error
            .is_some()
    );

    // Still broken: the retry runs, fails, and reports again.
    let (_, subscription) = connection.resume_session(resume()).await.unwrap();
    assert!(subscription.status.busy);
    assert!(subscription.status.error.is_none());
    wait_for_idle(&handle, &session_id).await;
    assert!(
        handle
            .subscribe(&session_id)
            .unwrap()
            .status
            .error
            .is_some()
    );

    broken.store(false, Ordering::SeqCst);
    connection.resume_session(resume()).await.unwrap();
    wait_for_idle(&handle, &session_id).await;
    let fixed = handle.subscribe(&session_id).unwrap();
    assert!(fixed.status.error.is_none());
    assert_eq!(fixed.view.view.header.phase, TrackPhase::Diagnostic);
    daemon.shutdown().await;
}
