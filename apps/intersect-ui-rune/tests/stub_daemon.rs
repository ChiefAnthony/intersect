//! End-to-end discovery/reconnect test against a scripted stub daemon.
//!
//! The stub speaks the frozen `intersect-protocol` types over a real Unix socket. It can be
//! stopped and restarted at the same path, so the test exercises the transport's actual
//! reconnect loop rather than a mocked one.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chrono::{TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, Command, SessionId, SourceId, SourceKind, SourceSection, TopicId,
};
use intersect_protocol::{
    AttachSessionParams, DetachSessionResult, DispatchCommandResult, GetSourceOutlineParams,
    GetSourceOutlineResult, HelloResult, JsonRpcNotification, JsonRpcRequest, JsonRpcResponse,
    ListCapturesResult, ListSessionsResult, ListSourcesResult, ListTopicsResult, PROTOCOL_VERSION,
    ResumeSessionParams, RpcError, SessionAccepted, SourceSummary, StartReviewParams,
    StartTrackParams, UpdateSettingsParams, ViewUpdatedParams, methods,
};
use intersect_ui_rune::SurfaceDraft;
use intersect_ui_rune::UiAppState;
use intersect_ui_rune::transport::daemon_rpc::{DaemonEndpoint, DaemonRpcTransport};
use intersect_ui_rune::transport::fixture::fixture_settings;
use intersect_ui_rune::transport::{ConnectionStatus, TransportEvent, WorkspaceTransport};
use rune::TextEdit;

struct StubState {
    session_id: SessionId,
    view: ActiveWorkspaceView,
    view_seq: u64,
    hellos: AtomicU32,
    attaches: Mutex<Vec<SessionId>>,
    dispatches: AtomicU32,
    start_tracks: Mutex<Vec<StartTrackParams>>,
    bound: Mutex<Option<SessionId>>,
}

struct StubDaemon {
    path: PathBuf,
    state: Arc<StubState>,
    stop: Arc<AtomicBool>,
    connections: Arc<Mutex<Vec<UnixStream>>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl StubDaemon {
    fn start(
        path: PathBuf,
        session_id: SessionId,
        view: ActiveWorkspaceView,
        view_seq: u64,
    ) -> Self {
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).expect("bind stub socket");
        listener
            .set_nonblocking(true)
            .expect("stub listener is nonblocking");
        let state = Arc::new(StubState {
            session_id,
            view,
            view_seq,
            hellos: AtomicU32::new(0),
            attaches: Mutex::new(Vec::new()),
            dispatches: AtomicU32::new(0),
            start_tracks: Mutex::new(Vec::new()),
            bound: Mutex::new(None),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let connections: Arc<Mutex<Vec<UnixStream>>> = Arc::new(Mutex::new(Vec::new()));

        let state_bg = Arc::clone(&state);
        let stop_bg = Arc::clone(&stop);
        let connections_bg = Arc::clone(&connections);
        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        if let Ok(clone) = stream.try_clone() {
                            connections_bg
                                .lock()
                                .expect("connection list lock")
                                .push(clone);
                        }
                        let state = Arc::clone(&state_bg);
                        let stop = Arc::clone(&stop_bg);
                        thread::spawn(move || serve(stream, state, stop));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            path,
            state,
            stop,
            connections,
            handle: Some(handle),
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for stream in self
            .connections
            .lock()
            .expect("connection list lock")
            .drain(..)
        {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        let _ = UnixStream::connect(&self.path);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for StubDaemon {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve(stream: UnixStream, state: Arc<StubState>, stop: Arc<AtomicBool>) {
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(_) => return,
    };
    for line in BufReader::new(stream).lines() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(request) = serde_json::from_str::<JsonRpcRequest<serde_json::Value>>(line.trim())
        else {
            continue;
        };
        match request.method.as_str() {
            methods::HELLO => {
                state.hellos.fetch_add(1, Ordering::Relaxed);
                write_line(
                    &mut writer,
                    &JsonRpcResponse::success(
                        request.id,
                        HelloResult {
                            protocol_version: PROTOCOL_VERSION,
                            daemon_version: "stub".to_owned(),
                            vault: "/tmp/stub-vault".to_owned(),
                        },
                    ),
                );
            }
            methods::ATTACH_SESSION => {
                let params: AttachSessionParams =
                    serde_json::from_value(request.params.unwrap_or_default())
                        .expect("attach params");
                state
                    .attaches
                    .lock()
                    .expect("attach list lock")
                    .push(params.session_id.clone());
                *state.bound.lock().expect("bound lock") = Some(params.session_id.clone());
                send_bound(&mut writer, &state, request.id, params.session_id);
            }
            methods::LIST_SESSIONS => {
                let result: ListSessionsResult = golden_result("list_sessions.response.ndjson");
                write_line(&mut writer, &JsonRpcResponse::success(request.id, result));
            }
            methods::LIST_CAPTURES => {
                let result: ListCapturesResult = golden_result("list_captures.response.ndjson");
                write_line(&mut writer, &JsonRpcResponse::success(request.id, result));
            }
            methods::LIST_TOPICS => {
                let result: ListTopicsResult = golden_result("list_topics.response.ndjson");
                write_line(&mut writer, &JsonRpcResponse::success(request.id, result));
            }
            methods::LIST_SOURCES => {
                let at = Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap();
                let result = ListSourcesResult {
                    sources: vec![
                        SourceSummary {
                            source_id: SourceId::new("raft-consensus-paper").unwrap(),
                            title: "Raft consensus paper".to_owned(),
                            kind: SourceKind::Pdf,
                            origin_path: "/notes/raft-consensus.pdf".to_owned(),
                            chunk_count: 12,
                            ingested_at: at,
                            topics: vec![TopicId::new("raft-consensus").unwrap()],
                        },
                        SourceSummary {
                            source_id: SourceId::new("intersect-core").unwrap(),
                            title: "intersect-core".to_owned(),
                            kind: SourceKind::Codebase,
                            origin_path: "/src/intersect".to_owned(),
                            chunk_count: 84,
                            ingested_at: at,
                            topics: Vec::new(),
                        },
                    ],
                };
                write_line(&mut writer, &JsonRpcResponse::success(request.id, result));
            }
            methods::GET_SOURCE_OUTLINE => {
                let params: GetSourceOutlineParams =
                    serde_json::from_value(request.params.unwrap_or_default())
                        .expect("get_source_outline params");
                let at = Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0).unwrap();
                let source = SourceSummary {
                    source_id: params.source_id.clone(),
                    title: "Raft consensus paper".to_owned(),
                    kind: SourceKind::Pdf,
                    origin_path: "/notes/raft-consensus.pdf".to_owned(),
                    chunk_count: 12,
                    ingested_at: at,
                    topics: vec![TopicId::new("raft-consensus").unwrap()],
                };
                let sections = (0..3)
                    .map(|index| SourceSection {
                        source_id: params.source_id.clone(),
                        section_index: index,
                        title: format!("Chapter {}", index + 1),
                        level: 1,
                        page_start: Some(index * 4 + 1),
                        page_end: Some(index * 4 + 4),
                        chunk_start: index * 4,
                        chunk_end: index * 4 + 3,
                    })
                    .collect();
                write_line(
                    &mut writer,
                    &JsonRpcResponse::success(
                        request.id,
                        GetSourceOutlineResult { source, sections },
                    ),
                );
            }
            methods::START_TRACK => {
                let params: StartTrackParams =
                    serde_json::from_value(request.params.unwrap_or_default())
                        .expect("start_track params");
                state
                    .start_tracks
                    .lock()
                    .expect("start track lock")
                    .push(params);
                let session = SessionId::new("sess-stub-track").expect("stub session id");
                *state.bound.lock().expect("bound lock") = Some(session.clone());
                send_bound(&mut writer, &state, request.id, session);
            }
            methods::RESUME_SESSION => {
                let params: ResumeSessionParams =
                    serde_json::from_value(request.params.unwrap_or_default())
                        .expect("resume params");
                let session = params.session_id.unwrap_or_else(|| {
                    SessionId::new("sess-stub-resume").expect("stub session id")
                });
                *state.bound.lock().expect("bound lock") = Some(session.clone());
                send_bound(&mut writer, &state, request.id, session);
            }
            methods::START_REVIEW => {
                let _params: StartReviewParams =
                    serde_json::from_value(request.params.unwrap_or_default())
                        .expect("start_review params");
                let session = SessionId::new("rev-stub-review").expect("stub review id");
                *state.bound.lock().expect("bound lock") = Some(session.clone());
                send_bound(&mut writer, &state, request.id, session);
            }
            methods::DETACH_SESSION => {
                let session = state
                    .bound
                    .lock()
                    .expect("bound lock")
                    .take()
                    .unwrap_or_else(|| state.session_id.clone());
                write_line(
                    &mut writer,
                    &JsonRpcResponse::success(
                        request.id,
                        DetachSessionResult {
                            session_id: session,
                        },
                    ),
                );
            }
            methods::DISPATCH_COMMAND => {
                state.dispatches.fetch_add(1, Ordering::Relaxed);
                write_line(
                    &mut writer,
                    &JsonRpcResponse::success(
                        request.id,
                        DispatchCommandResult {
                            accepted: true,
                            view_seq: state.view_seq,
                        },
                    ),
                );
            }
            methods::UPDATE_SETTINGS => {
                let params: UpdateSettingsParams =
                    serde_json::from_value(request.params.unwrap_or_default())
                        .expect("update_settings params");
                if params.default_provider.as_deref() == Some("bad") {
                    write_line(
                        &mut writer,
                        &JsonRpcResponse::<serde_json::Value>::failure(
                            request.id,
                            &RpcError::InvalidParams {
                                message: "unknown provider `bad`".to_owned(),
                            },
                        ),
                    );
                    continue;
                }
                let mut result = fixture_settings();
                if let Some(provider) = params.default_provider {
                    result.default_provider = provider;
                }
                if let Some(model) = params.model {
                    result.models.tutor = model;
                }
                write_line(&mut writer, &JsonRpcResponse::success(request.id, result));
            }
            other => {
                write_line(
                    &mut writer,
                    &JsonRpcResponse::<serde_json::Value>::failure(
                        request.id,
                        &RpcError::NotFound {
                            what: other.to_owned(),
                        },
                    ),
                );
            }
        }
    }
}

fn send_bound(
    writer: &mut UnixStream,
    state: &StubState,
    id: intersect_protocol::RequestId,
    session: SessionId,
) {
    write_line(
        writer,
        &JsonRpcResponse::success(
            id,
            SessionAccepted {
                session_id: session.clone(),
                view_seq: state.view_seq,
            },
        ),
    );
    write_line(
        writer,
        &JsonRpcNotification::new(
            methods::VIEW_UPDATED,
            ViewUpdatedParams {
                session_id: session,
                view_seq: state.view_seq,
                view: state.view.clone(),
                header_only: false,
            },
        ),
    );
}

fn golden_result<T: serde::de::DeserializeOwned>(name: &str) -> T {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/intersect-protocol/tests/fixtures")
        .join(name);
    let line = std::fs::read_to_string(path).expect("golden fixture");
    let response: JsonRpcResponse<T> = serde_json::from_str(line.trim()).expect("golden response");
    response.result.expect("golden response result")
}

fn write_line(writer: &mut UnixStream, value: &impl serde::Serialize) {
    if let Ok(mut line) = serde_json::to_string(value) {
        line.push('\n');
        let _ = writer.write_all(line.as_bytes());
        let _ = writer.flush();
    }
}

fn golden_view() -> ActiveWorkspaceView {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../crates/intersect-protocol/tests/fixtures/view_updated.notification.ndjson");
    let line = std::fs::read_to_string(path).expect("view_updated fixture");
    let notification: JsonRpcNotification<ViewUpdatedParams> =
        serde_json::from_str(line.trim()).expect("view notification");
    notification.params.view
}

fn wait_until(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for the stub daemon");
}

fn pump(state: &mut UiAppState, transport: &DaemonRpcTransport) {
    while let Some(event) = transport.try_recv() {
        state.apply_transport_event(event);
    }
}

#[test]
fn reconnect_re_hellos_re_attaches_and_keeps_the_draft() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("daemon.sock");
    let session_id = SessionId::new("sess-00000001").expect("valid session id");
    let mut daemon = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);

    let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
        path: path.clone(),
        command: None,
    }));
    let mut state = UiAppState::new(Arc::clone(&transport) as Arc<dyn WorkspaceTransport>);

    wait_until(|| {
        pump(&mut state, &transport);
        transport.status() == ConnectionStatus::Connected
    });
    assert_eq!(daemon.state.hellos.load(Ordering::Relaxed), 1);

    transport
        .attach_session(session_id.clone())
        .expect("attach the stub session");
    wait_until(|| {
        pump(&mut state, &transport);
        state.active_view.is_some()
    });
    assert_eq!(
        daemon
            .state
            .attaches
            .lock()
            .expect("attach list lock")
            .len(),
        1
    );

    let SurfaceDraft::PromptAndReason { final_answer, .. } = &mut state.draft else {
        panic!("expected the fixture's PromptAndReason draft");
    };
    *final_answer = TextEdit::new("survive the reconnect");
    let revision = state.view_revision;

    daemon.stop();
    wait_until(|| {
        pump(&mut state, &transport);
        !matches!(transport.status(), ConnectionStatus::Connected)
    });
    assert!(
        transport.dispatch(Command::PauseSession).is_err(),
        "dispatch must be refused while the daemon is gone"
    );

    let restarted = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);
    let mut hydrated = false;
    wait_until(|| {
        while let Some(event) = transport.try_recv() {
            if let TransportEvent::ViewUpdated { view_seq, .. } = &event
                && *view_seq == 7
            {
                hydrated = true;
            }
            state.apply_transport_event(event);
        }
        hydrated
            && restarted.state.hellos.load(Ordering::Relaxed) >= 1
            && !restarted
                .state
                .attaches
                .lock()
                .expect("attach list lock")
                .is_empty()
    });

    assert_eq!(daemon.state.hellos.load(Ordering::Relaxed), 1);
    assert!(restarted.state.hellos.load(Ordering::Relaxed) >= 1);
    assert_eq!(
        restarted
            .state
            .attaches
            .lock()
            .expect("attach list lock")
            .as_slice(),
        &[session_id]
    );
    assert_eq!(state.view_revision, revision);
    let SurfaceDraft::PromptAndReason { final_answer, .. } = &state.draft else {
        panic!("the re-attach hydration must keep the PromptAndReason draft");
    };
    assert_eq!(final_answer.text, "survive the reconnect");
    assert_eq!(
        restarted.state.dispatches.load(Ordering::Relaxed),
        0,
        "the refused dispatch must never reach the restarted daemon"
    );
}

fn wait_connected(transport: &DaemonRpcTransport) {
    wait_until(|| transport.status() == ConnectionStatus::Connected);
}

fn wait_for_bound(transport: &DaemonRpcTransport) -> SessionAccepted {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        while let Some(event) = transport.try_recv() {
            if let TransportEvent::SessionBound(accepted) = event {
                return accepted;
            }
        }
        if Instant::now() > deadline {
            panic!("timed out waiting for SessionBound");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_detached(transport: &DaemonRpcTransport) -> SessionId {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        while let Some(event) = transport.try_recv() {
            if let TransportEvent::SessionDetached(session) = event {
                return session;
            }
        }
        if Instant::now() > deadline {
            panic!("timed out waiting for SessionDetached");
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn start_track_resume_and_review_feed_the_reconnect_session() {
    let session_id = SessionId::new("sess-00000001").expect("valid session id");
    let cases = [
        (
            "start_track",
            SessionId::new("sess-stub-track").expect("valid session id"),
        ),
        (
            "resume_session",
            SessionId::new("rev-00000002").expect("valid review id"),
        ),
        (
            "start_review",
            SessionId::new("rev-stub-review").expect("valid review id"),
        ),
    ];

    for (method, expected) in cases {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("daemon.sock");
        let mut daemon = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);
        let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
            path: path.clone(),
            command: None,
        }));
        wait_connected(&transport);

        match method {
            "start_track" => {
                transport
                    .start_track(StartTrackParams {
                        topic: Some("Raft Consensus".to_owned()),
                        capture_id: None,
                        target_level: None,
                        ambiguous: false,
                        source_ids: Vec::new(),
                        topic_id: None,
                        source_scopes: Vec::new(),
                        parent_topic: None,
                    })
                    .expect("start_track request");
            }
            "resume_session" => {
                transport
                    .resume_session(Some(expected.clone()))
                    .expect("resume_session request");
            }
            "start_review" => {
                transport.start_review(true).expect("start_review request");
            }
            other => panic!("unknown case {other}"),
        }

        let bound = wait_for_bound(&transport);
        assert_eq!(
            bound.session_id, expected,
            "{method} bound the wrong session"
        );

        daemon.stop();
        wait_until(|| !matches!(transport.status(), ConnectionStatus::Connected));

        let restarted = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);
        wait_until(|| {
            restarted
                .state
                .attaches
                .lock()
                .expect("attach list lock")
                .contains(&expected)
        });
    }
}

#[test]
fn list_sources_decodes_and_start_track_carries_source_ids() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("daemon.sock");
    let session_id = SessionId::new("sess-00000001").expect("valid session id");
    let mut daemon = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);
    let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
        path: path.clone(),
        command: None,
    }));
    wait_connected(&transport);

    transport.list_sources().expect("list_sources request");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut sources = None;
    while Instant::now() < deadline {
        if let Some(event) = transport.try_recv() {
            if let TransportEvent::SourcesListed(listed) = event {
                sources = Some(listed.sources);
                break;
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
    let sources = sources.expect("list_sources response");
    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].title, "Raft consensus paper");

    let selected = SourceId::new("intersect-core").expect("valid source id");
    transport
        .start_track(StartTrackParams {
            topic: Some("Raft Consensus".to_owned()),
            capture_id: None,
            target_level: None,
            ambiguous: false,
            source_ids: vec![selected.clone()],
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .expect("start_track request");
    let bound = wait_for_bound(&transport);
    assert_eq!(
        bound.session_id,
        SessionId::new("sess-stub-track").expect("valid session id")
    );
    let recorded = daemon.state.start_tracks.lock().expect("start track lock");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].source_ids, vec![selected]);
    drop(recorded);

    daemon.stop();
}

#[test]
fn get_source_outline_decodes_sections() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("daemon.sock");
    let session_id = SessionId::new("sess-00000001").expect("valid session id");
    let mut daemon = StubDaemon::start(path.clone(), session_id, golden_view(), 7);
    let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
        path,
        command: None,
    }));
    wait_connected(&transport);

    let source_id = SourceId::new("raft-consensus-paper").expect("valid source id");
    transport
        .get_source_outline(source_id.clone())
        .expect("get_source_outline request");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut outline = None;
    while Instant::now() < deadline {
        if let Some(event) = transport.try_recv() {
            if let TransportEvent::SourceOutlineLoaded(loaded) = event {
                outline = Some(loaded);
                break;
            }
        } else {
            thread::sleep(Duration::from_millis(10));
        }
    }
    let outline = outline.expect("get_source_outline response");
    assert_eq!(outline.source.source_id, source_id);
    assert_eq!(outline.sections.len(), 3);
    assert_eq!(outline.sections[1].section_index, 1);
    assert_eq!(outline.sections[1].title, "Chapter 2");

    daemon.stop();
}

fn wait_for_event<T>(
    transport: &DaemonRpcTransport,
    mut pick: impl FnMut(TransportEvent) -> Option<T>,
) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match transport.try_recv() {
            Some(event) => {
                if let Some(found) = pick(event) {
                    return found;
                }
            }
            None => thread::sleep(Duration::from_millis(10)),
        }
    }
    panic!("the expected transport event never arrived");
}

#[test]
fn update_settings_round_trips_and_a_rejection_arrives_as_its_own_event() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("daemon.sock");
    let session_id = SessionId::new("sess-00000001").expect("valid session id");
    let mut daemon = StubDaemon::start(path.clone(), session_id, golden_view(), 7);
    let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
        path,
        command: None,
    }));
    wait_connected(&transport);

    transport
        .update_settings(UpdateSettingsParams {
            default_provider: Some("opencode-cli".to_owned()),
            model: Some("opus".to_owned()),
            models: None,
            efforts: None,
        })
        .expect("update_settings request");
    let updated = wait_for_event(&transport, |event| match event {
        TransportEvent::SettingsUpdated(result) => Some(result),
        _ => None,
    });
    assert_eq!(updated.default_provider, "opencode-cli");
    assert_eq!(updated.models.tutor, "opus");
    assert!(updated.providers.iter().any(|p| !p.available));

    transport
        .update_settings(UpdateSettingsParams {
            default_provider: Some("bad".to_owned()),
            ..UpdateSettingsParams::default()
        })
        .expect("update_settings request");
    wait_for_event(&transport, |event| match event {
        TransportEvent::SettingsUpdateFailed(_) => Some(()),
        _ => None,
    });

    // The stub has no `get_settings`: an older daemon, so the Study Desk shows no line.
    transport.get_settings().expect("get_settings request");
    wait_for_event(&transport, |event| match event {
        TransportEvent::SettingsUnavailable => Some(()),
        _ => None,
    });

    daemon.stop();
}

#[test]
fn detach_clears_the_bound_session_and_prevents_reattach() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("daemon.sock");
    let session_id = SessionId::new("sess-00000001").expect("valid session id");
    let mut daemon = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);
    let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
        path: path.clone(),
        command: None,
    }));
    wait_connected(&transport);

    transport
        .attach_session(session_id.clone())
        .expect("attach request");
    assert_eq!(wait_for_bound(&transport).session_id, session_id);

    transport.detach_session().expect("detach request");
    assert_eq!(wait_for_detached(&transport), session_id);

    daemon.stop();
    wait_until(|| !matches!(transport.status(), ConnectionStatus::Connected));

    let restarted = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);
    wait_until(|| restarted.state.hellos.load(Ordering::Relaxed) >= 1);
    thread::sleep(Duration::from_millis(400));
    assert!(
        restarted
            .state
            .attaches
            .lock()
            .expect("attach list lock")
            .is_empty(),
        "a detached session must not be re-attached after reconnect"
    );
}

#[test]
fn ui_launcher_starts_a_track_and_reconnects_to_it() {
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("daemon.sock");
    let session_id = SessionId::new("sess-00000001").expect("valid session id");
    let mut daemon = StubDaemon::start(path.clone(), session_id.clone(), golden_view(), 7);
    let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
        path: path.clone(),
        command: None,
    }));
    let mut state = UiAppState::new(Arc::clone(&transport) as Arc<dyn WorkspaceTransport>);

    wait_until(|| {
        pump(&mut state, &transport);
        !state.launcher.sessions.is_empty()
    });
    assert!(state.shows_launcher());

    state.launcher.topic_input = TextEdit::new("Raft Consensus");
    state.start_track_from_form();
    wait_until(|| {
        pump(&mut state, &transport);
        state.bound_session.is_some()
    });
    let bound = SessionId::new("sess-stub-track").expect("valid session id");
    assert_eq!(state.bound_session, Some(bound.clone()));

    daemon.stop();
    wait_until(|| {
        pump(&mut state, &transport);
        !matches!(transport.status(), ConnectionStatus::Connected)
    });

    let restarted = StubDaemon::start(path.clone(), session_id, golden_view(), 7);
    wait_until(|| {
        pump(&mut state, &transport);
        restarted
            .state
            .attaches
            .lock()
            .expect("attach list lock")
            .contains(&bound)
    });
}
