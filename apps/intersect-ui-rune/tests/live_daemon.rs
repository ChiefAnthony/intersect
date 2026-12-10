//! Live end-to-end test against the real `intersect daemon --mock`.
//!
//! This is `#[ignore]` only so plain `cargo test` stays offline. `scripts/check-all.sh`
//! builds the root binary, exports `INTERSECT_BIN`, and runs it with `--ignored`. When the
//! variable is unset the test fails instead of skipping, so a green suite always means the
//! real integration ran.

use std::path::{Path, PathBuf};
use std::process::{Child, Command as ProcessCommand, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use intersect_domain::{
    ActiveWorkspaceView, Command, SemanticSurface, SessionId, SourceId, TopicId, TrackPhase,
};
use intersect_protocol::StartTrackParams;
use intersect_ui_rune::SurfaceDraft;
use intersect_ui_rune::UiAppState;
use intersect_ui_rune::settings::Job;
use intersect_ui_rune::transport::daemon_rpc::{DaemonEndpoint, DaemonRpcTransport};
use intersect_ui_rune::transport::{ConnectionStatus, TransportEvent, WorkspaceTransport};
use rune::TextEdit;
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(30);

struct DaemonGuard {
    child: Child,
    socket: PathBuf,
}

impl DaemonGuard {
    fn spawn(bin: &Path, vault: &Path, socket: &Path) -> Self {
        let child = ProcessCommand::new(bin)
            .args([
                "daemon",
                "--mock",
                "--vault",
                vault.to_str().expect("utf-8 vault path"),
                "--socket",
                socket.to_str().expect("utf-8 socket path"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn the real intersect daemon");
        Self {
            child,
            socket: socket.to_owned(),
        }
    }

    fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
struct PumpReport {
    busy_started: bool,
}

struct Harness {
    state: UiAppState,
    transport: Arc<DaemonRpcTransport>,
    busy_transitions: Vec<bool>,
    view_seqs: Vec<u64>,
    phases: Vec<TrackPhase>,
    app_events: Arc<AtomicUsize>,
}

impl Harness {
    fn connect(socket: &Path) -> Self {
        let transport = Arc::new(DaemonRpcTransport::connect(DaemonEndpoint::UnixSocket {
            path: socket.to_owned(),
            command: None,
        }));
        let state = UiAppState::new(Arc::clone(&transport) as Arc<dyn WorkspaceTransport>);
        Self {
            state,
            transport,
            busy_transitions: Vec::new(),
            view_seqs: Vec::new(),
            phases: Vec::new(),
            app_events: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn pump(&mut self) -> PumpReport {
        let mut report = PumpReport::default();
        while let Some(event) = self.transport.try_recv() {
            match &event {
                TransportEvent::SessionStatus { busy, .. } => {
                    report.busy_started |= *busy;
                    self.busy_transitions.push(*busy);
                    self.app_events.fetch_add(1, Ordering::Relaxed);
                }
                TransportEvent::ViewUpdated { view, view_seq, .. } => {
                    self.view_seqs.push(*view_seq);
                    self.phases.push(view.header.phase);
                    self.app_events.fetch_add(1, Ordering::Relaxed);
                }
                TransportEvent::SessionBound(_) => {
                    self.app_events.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
            self.state.apply_transport_event(event);
        }
        report
    }

    fn wait_for(&mut self, what: &str, mut predicate: impl FnMut(&UiAppState) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.pump();
            if predicate(&self.state) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}; connection={:?} error={:?}",
                self.state.connection,
                self.state.last_error
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Wait until the command dispatched just before this call has produced its busy
    /// bracket and returned to idle. `before_seq` proves a view actually arrived. Returns
    /// false when the daemon answered `Busy`, so the caller can retry with the same draft.
    fn settle(&mut self, what: &str, before_seq: u64) -> bool {
        let deadline = Instant::now() + WAIT;
        let mut saw_busy = false;
        loop {
            let report = self.pump();
            saw_busy |= report.busy_started;
            if self.state.last_error.as_deref() == Some("Tutor is still thinking…") {
                return false;
            }
            let advanced = self.state.last_view_seq.unwrap_or(0) > before_seq;
            if (saw_busy || advanced)
                && !self.state.session_busy
                && self.state.pending_request.is_none()
            {
                return true;
            }
            assert!(
                Instant::now() < deadline,
                "timed out settling {what}; busy={} pending={:?} seq={:?} error={:?}",
                self.state.session_busy,
                self.state.pending_request,
                self.state.last_view_seq,
                self.state.last_error
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn seq(&self) -> u64 {
        self.state.last_view_seq.unwrap_or(0)
    }

    fn view(&self) -> &ActiveWorkspaceView {
        self.state.active_view.as_ref().expect("an active view")
    }
}

fn surface_kind(view: &ActiveWorkspaceView) -> &'static str {
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface { .. } => "prompt",
        SemanticSurface::FlawSpotterSurface { .. } => "flaw",
        SemanticSurface::TeachBackSurface { .. } => "teach_back",
        SemanticSurface::SkillMapSurface { .. } => "skill_map",
        SemanticSurface::SessionDebriefSurface { .. } => "debrief",
        SemanticSurface::SandboxExerciseSurface { .. } => "sandbox",
        SemanticSurface::ExcerptInterrogationSurface { .. } => "excerpt",
    }
}

fn is_block_debrief(view: &ActiveWorkspaceView) -> bool {
    matches!(
        view.surface,
        SemanticSurface::SessionDebriefSurface {
            track_completed: false,
            ..
        }
    )
}

/// Fill the active surface's draft and run its primary action through `UiAppState`.
/// Returns false for a surface this driver does not answer.
fn answer_active_surface(state: &mut UiAppState, diagnostic: bool) -> bool {
    let Some(view) = state.active_view.clone() else {
        return false;
    };
    match &view.surface {
        SemanticSurface::PromptAndReasonSurface { .. } => {
            let SurfaceDraft::PromptAndReason {
                scratchpad,
                final_answer,
                ..
            } = &mut state.draft
            else {
                return false;
            };
            *scratchpad = TextEdit::new(if diagnostic {
                "not sure"
            } else {
                "quorum intersection and term monotonicity"
            });
            *final_answer = TextEdit::new(if diagnostic {
                "idk"
            } else {
                "a considered answer"
            });
            state.set_confidence_pct(if diagnostic { 20 } else { 85 });
        }
        SemanticSurface::FlawSpotterSurface { .. } => {
            state.toggle_line_selection(3, false);
            let SurfaceDraft::FlawSpotter { explanation, .. } = &mut state.draft else {
                return false;
            };
            *explanation = TextEdit::new("the inclusive range reads one element past the end");
            state.set_confidence_pct(80);
        }
        SemanticSurface::TeachBackSurface { .. } => {
            let SurfaceDraft::TeachBack {
                structured_explanation,
                ..
            } = &mut state.draft
            else {
                return false;
            };
            *structured_explanation = TextEdit::new(
                "The candidate explains the rule, its precondition, and one counterexample.",
            );
            state.set_confidence_pct(85);
        }
        SemanticSurface::SandboxExerciseSurface {
            starter_artifact, ..
        } => {
            let starter = starter_artifact.clone();
            let SurfaceDraft::SandboxExercise { artifact_draft, .. } = &mut state.draft else {
                return false;
            };
            *artifact_draft = TextEdit::new(starter);
            state.set_confidence_pct(80);
        }
        SemanticSurface::ExcerptInterrogationSurface { .. } => {
            let SurfaceDraft::ExcerptInterrogation { final_answer, .. } = &mut state.draft else {
                return false;
            };
            *final_answer = TextEdit::new("the excerpt claims the invariant without its premise");
            state.set_confidence_pct(80);
        }
        _ => return false,
    }
    state.submit_active_surface();
    true
}

#[test]
#[ignore = "requires INTERSECT_BIN; scripts/check-all.sh runs it with --ignored"]
fn live_daemon_drives_a_study_session_and_recovers_from_a_restart() {
    let bin = std::env::var_os("INTERSECT_BIN").unwrap_or_else(|| {
        panic!(
            "INTERSECT_BIN must point at the built `intersect` binary (run scripts/check-all.sh)"
        )
    });
    let bin = PathBuf::from(bin);
    assert!(
        bin.is_file(),
        "INTERSECT_BIN does not point at a file: {}",
        bin.display()
    );

    let tmp = TempDir::new().expect("temp vault");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    let socket = tmp.path().join("daemon.sock");
    let mut daemon = DaemonGuard::spawn(&bin, &vault, &socket);

    let mut ui = Harness::connect(&socket);
    ui.wait_for("the daemon connection", |s| {
        s.connection == ConnectionStatus::Connected
    });

    // A fresh mock vault has nothing due: the launcher stays put with the calm message.
    ui.state.start_review(false);
    ui.wait_for("the nothing-due notice", |s| {
        s.launcher.notice.as_deref() == Some("Nothing is due for review.")
    });
    assert!(ui.state.shows_launcher());
    assert!(ui.state.bound_session.is_none());
    assert_eq!(
        ui.state.last_error.as_deref(),
        Some("Nothing is due for review.")
    );

    // Launch with an ambiguous topic through the wire protocol directly, so the intent guard
    // still appears even though the Study Desk no longer exposes the switch.
    ui.transport
        .start_track(StartTrackParams {
            topic: Some("Raft Consensus".to_owned()),
            capture_id: None,
            target_level: None,
            ambiguous: true,
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        })
        .expect("ambiguous start_track");
    ui.wait_for("the intent guard", |s| {
        s.bound_session.is_some()
            && s.active_view
                .as_ref()
                .is_some_and(|v| v.header.phase == TrackPhase::IntentGuard)
    });
    let session_id = ui.state.bound_session.clone().expect("bound session");
    assert_eq!(
        surface_kind(ui.view()),
        "prompt",
        "the intent guard asks its question on the answer surface"
    );

    loop {
        let before = ui.seq();
        ui.state.confirm_intent(true);
        if ui.settle("intent confirmation and curriculum mapping", before) {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    ui.wait_for("the first diagnostic question", |s| {
        s.active_view
            .as_ref()
            .is_some_and(|v| v.header.phase == TrackPhase::Diagnostic)
    });
    assert!(
        ui.busy_transitions.contains(&true) && ui.busy_transitions.contains(&false),
        "the mapping cascade must bracket session_status {{ busy }}"
    );

    // Diagnostic -> placement -> at least one study block -> its debrief.
    let mut saw_external_dispatch = false;
    let mut steps = 0;
    loop {
        steps += 1;
        assert!(steps < 200, "the session never reached a block debrief");
        ui.pump();
        let view = ui.view().clone();
        if is_block_debrief(&view) {
            break;
        }
        if ui.state.session_busy || ui.state.awaiting_response() {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        match view.header.phase {
            TrackPhase::IntentGuard => {
                let before = ui.seq();
                ui.state.confirm_intent(true);
                if !ui.settle("intent confirmation", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::CurriculumMapping => thread::sleep(Duration::from_millis(10)),
            TrackPhase::Diagnostic => {
                let before = ui.seq();
                assert!(
                    answer_active_surface(&mut ui.state, true),
                    "diagnostic surface {} is not answerable",
                    surface_kind(&view)
                );
                if !ui.settle("a diagnostic answer", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::PlacementReview => {
                let before = ui.seq();
                ui.state.confirm_placement();
                if !ui.settle("placement confirmation", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::DeepStudySession => {
                if !saw_external_dispatch && surface_kind(&view) != "skill_map" {
                    ui.wait_for("an idle daemon before the external dispatch", |s| {
                        !s.session_busy
                    });
                    thread::sleep(Duration::from_millis(100));
                    ui.pump();
                    run_external_dispatch(&bin, &vault, &socket, &session_id, "show_progress");
                    ui.wait_for("the external show_progress view", |s| {
                        s.active_view.as_ref().is_some_and(|v| {
                            matches!(v.surface, SemanticSurface::SkillMapSurface { .. })
                        })
                    });
                    run_external_dispatch(&bin, &vault, &socket, &session_id, "return_to_study");
                    ui.wait_for("the external return_to_study view", |s| {
                        s.active_view.as_ref().is_some_and(|v| {
                            !matches!(v.surface, SemanticSurface::SkillMapSurface { .. })
                        })
                    });
                    saw_external_dispatch = true;
                    continue;
                }
                let before = ui.seq();
                assert!(
                    answer_active_surface(&mut ui.state, false),
                    "study surface {} is not answerable",
                    surface_kind(&view)
                );
                if !ui.settle("a study turn", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::FinalAssessment => {
                let before = ui.seq();
                assert!(
                    answer_active_surface(&mut ui.state, false),
                    "final assessment surface {} is not answerable",
                    surface_kind(&view)
                );
                if !ui.settle("a final-assessment turn", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::Completed | TrackPhase::Review => break,
        }
    }
    assert!(saw_external_dispatch, "the external dispatch never ran");
    assert!(is_block_debrief(ui.view()));
    assert!(ui.phases.contains(&TrackPhase::Diagnostic));
    assert!(ui.phases.contains(&TrackPhase::PlacementReview));
    assert!(ui.phases.contains(&TrackPhase::DeepStudySession));
    assert!(ui.busy_transitions.iter().filter(|busy| **busy).count() >= 2);

    // A second client on the same session sees the same broadcast sequence.
    let mut other = Harness::connect(&socket);
    other.wait_for("the second client", |s| {
        s.connection == ConnectionStatus::Connected
    });
    other
        .transport
        .attach_session(session_id.clone())
        .expect("second client attaches");
    other.wait_for("the second client's view", |s| s.active_view.is_some());
    let mut paused = false;
    for _ in 0..20 {
        let before = other.seq();
        other.state.dispatch_command(Command::PauseSession);
        if other.settle("the second client's pause", before) {
            paused = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(paused, "the second client never paused the session");
    ui.wait_for("the first client's pause broadcast", |s| s.is_paused());
    assert_eq!(
        ui.seq(),
        other.seq(),
        "both clients must see the same view_seq"
    );

    // A real broadcast from the second client must not clear a real in-flight request on the
    // first client. The first client dispatches for real, then we replay the broadcast the
    // second client just observed while that request is still outstanding.
    let in_flight = ui
        .transport
        .dispatch(Command::SetDifficulty {
            direction: intersect_domain::DifficultyDirection::Harder,
        })
        .expect("a real dispatch");
    ui.state.pending_request = Some(in_flight.clone());
    let broadcast = TransportEvent::ViewUpdated {
        view: other.view().clone(),
        is_header_only: true,
        view_seq: other.seq(),
    };
    ui.state.apply_transport_event(broadcast);
    assert_eq!(
        ui.state.pending_request,
        Some(in_flight),
        "another client's broadcast must not clear this client's pending request"
    );
    ui.wait_for("the first client's own response", |s| {
        s.pending_request.is_none()
    });

    let mut resumed = false;
    for _ in 0..20 {
        let before = other.seq();
        other.state.dispatch_command(Command::ResumeSession);
        if other.settle("the second client's resume", before) {
            resumed = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(resumed, "the second client never resumed the session");
    ui.wait_for("the first client's resume broadcast", |s| !s.is_paused());

    // Kill the daemon mid-session, restart it on the same vault, and prove the client
    // reconnects and reopens the session from its event log (attach NotFound -> resume).
    let events_before_restart = ui.app_events.load(Ordering::Relaxed);
    let app_events = Arc::clone(&ui.app_events);
    daemon.stop();
    ui.wait_for("the disconnect", |s| {
        !matches!(s.connection, ConnectionStatus::Connected)
    });
    let _restarted = DaemonGuard::spawn(&bin, &vault, &socket);
    ui.wait_for("the reconnect and session reopen", move |s| {
        s.connection == ConnectionStatus::Connected
            && app_events.load(Ordering::Relaxed) > events_before_restart
    });
    ui.wait_for("the rehydrated view", |s| s.active_view.is_some());

    // The session is drivable again after the restart: End Block pauses the debrief. The
    // resumed actor may still be replaying its log, so a Busy answer is retried.
    let mut ended = false;
    for _ in 0..40 {
        let before = ui.seq();
        ui.state.dispatch_command(Command::EndBlock);
        if ui.settle("End Block after the reconnect", before) {
            ended = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(ended, "Open resume must have bound the session");
    assert!(ui.state.is_paused(), "End Block must pause the debrief");

    // Return to the desk, then open the paused row. One idempotent resume_session call
    // reopens the live session and unpauses it before the snapshot lands.
    ui.state.return_to_launcher();
    ui.wait_for("the study desk after detaching", |s| {
        s.shows_launcher() && !s.launcher.binding
    });
    ui.wait_for("the paused session row", |s| {
        s.launcher
            .sessions
            .iter()
            .any(|row| row.session_id == session_id && row.paused)
    });
    let row = ui
        .state
        .launcher
        .sessions
        .iter()
        .position(|row| row.session_id == session_id)
        .expect("the session row");
    ui.state.launcher.focus = row;
    ui.state.activate_launcher_row();
    ui.wait_for("the paused row to reopen unpaused", |s| {
        s.active_view.as_ref().is_some_and(|v| !v.header.paused)
    });
    assert_eq!(ui.state.bound_session.as_ref(), Some(&session_id));
}

fn run_external_dispatch(
    bin: &Path,
    vault: &Path,
    socket: &Path,
    session_id: &SessionId,
    command: &str,
) {
    let payload = vault.join(format!("{command}.json"));
    std::fs::write(&payload, format!("{{\"type\":\"{command}\"}}")).expect("write the payload");
    let output = ProcessCommand::new(bin)
        .args([
            "--daemon-socket",
            socket.to_str().expect("utf-8 socket path"),
            "--vault",
            vault.to_str().expect("utf-8 vault path"),
            "--mock",
            "--json",
            "ui",
            "dispatch",
            payload.to_str().expect("utf-8 payload path"),
            "--session",
            session_id.as_str(),
        ])
        .output()
        .expect("run intersect ui dispatch");
    assert!(
        output.status.success(),
        "intersect ui dispatch {command} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn ingest_path(bin: &Path, vault: &Path, socket: &Path, path: &Path) -> SourceId {
    let output = ProcessCommand::new(bin)
        .args([
            "--daemon-socket",
            socket.to_str().expect("utf-8 socket path"),
            "--vault",
            vault.to_str().expect("utf-8 vault path"),
            "--mock",
            "--json",
            "ingest",
            path.to_str().expect("utf-8 ingest path"),
            "--embedder",
            "hash",
        ])
        .output()
        .expect("run intersect ingest");
    assert!(
        output.status.success(),
        "intersect ingest failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).expect("ingest JSON");
    SourceId::new(
        result["source"]["source_id"]
            .as_str()
            .expect("source_id in ingest result"),
    )
    .expect("valid source id")
}

fn plan_book(bin: &Path, vault: &Path, socket: &Path, source_id: &SourceId) -> serde_json::Value {
    let output = ProcessCommand::new(bin)
        .args([
            "--daemon-socket",
            socket.to_str().expect("utf-8 socket path"),
            "--vault",
            vault.to_str().expect("utf-8 vault path"),
            "--mock",
            "--json",
            "book",
            "plan",
            source_id.as_str(),
        ])
        .output()
        .expect("run intersect book plan");
    assert!(
        output.status.success(),
        "intersect book plan failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("book plan JSON")
}

fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
#[ignore = "requires INTERSECT_BIN; scripts/check-all.sh runs it with --ignored"]
fn live_daemon_ingests_sources_and_presents_a_verified_excerpt_surface() {
    let bin = std::env::var_os("INTERSECT_BIN").unwrap_or_else(|| {
        panic!(
            "INTERSECT_BIN must point at the built `intersect` binary (run scripts/check-all.sh)"
        )
    });
    let bin = PathBuf::from(bin);
    assert!(bin.is_file(), "INTERSECT_BIN does not point at a file");

    let tmp = TempDir::new().expect("temp vault");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    let socket = tmp.path().join("daemon.sock");
    let repo = tmp.path().join("mini-repo");
    std::fs::create_dir_all(repo.join("src")).expect("repo dir");
    std::fs::write(
        repo.join("src/raft.md"),
        "# Leader Election\n\nRaft uses randomized election timeouts to break ties.\n\n# Replication\n\nA leader replicates entries to a majority quorum.\n",
    )
    .expect("raft notes");
    std::fs::write(
        repo.join("src/lib.rs"),
        "pub fn quorum(n: usize) -> usize {\n    n / 2 + 1\n}\n",
    )
    .expect("rust source");

    let mut daemon = DaemonGuard::spawn(&bin, &vault, &socket);
    let source_id = ingest_path(&bin, &vault, &socket, &repo);

    let mut ui = Harness::connect(&socket);
    ui.wait_for("the daemon connection", |s| {
        s.connection == ConnectionStatus::Connected
    });
    ui.transport.list_sources().expect("list_sources request");
    ui.wait_for("the ingested source on the study desk", |s| {
        s.launcher
            .sources
            .iter()
            .any(|source| source.source_id == source_id)
    });
    let title = ui
        .state
        .launcher
        .sources
        .iter()
        .find(|source| source.source_id == source_id)
        .map(|source| source.title.clone())
        .expect("ingested source summary");
    assert!(!title.is_empty(), "source title must be human-readable");

    ui.state.toggle_launcher_source(source_id.clone());
    ui.state.launcher.topic_input = TextEdit::new("Raft Consensus");
    ui.state.start_track_from_form();
    ui.wait_for("the sourced session to bind", |s| s.bound_session.is_some());

    let mut excerpt = None;
    for _ in 0..200 {
        ui.pump();
        let Some(view) = ui.state.active_view.clone() else {
            thread::sleep(Duration::from_millis(20));
            continue;
        };
        if let SemanticSurface::ExcerptInterrogationSurface {
            source_id,
            citation,
            excerpt_markdown,
            highlighted_anchor,
            ..
        } = &view.surface
        {
            excerpt = Some((
                source_id.clone(),
                citation.clone(),
                excerpt_markdown.clone(),
                highlighted_anchor.clone(),
            ));
            break;
        }
        if ui.state.session_busy || ui.state.awaiting_response() {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        if is_block_debrief(&view) {
            let before = ui.seq();
            ui.state.dispatch_command(Command::StartNextBlock);
            if !ui.settle("the next block", before) {
                thread::sleep(Duration::from_millis(50));
            }
            continue;
        }
        match view.header.phase {
            TrackPhase::IntentGuard => {
                let before = ui.seq();
                ui.state.confirm_intent(true);
                if !ui.settle("intent confirmation", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::CurriculumMapping => thread::sleep(Duration::from_millis(10)),
            TrackPhase::Diagnostic => {
                let before = ui.seq();
                assert!(
                    answer_active_surface(&mut ui.state, true),
                    "diagnostic surface {} is not answerable",
                    surface_kind(&view)
                );
                if !ui.settle("a diagnostic answer", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::PlacementReview => {
                let before = ui.seq();
                ui.state.confirm_placement();
                if !ui.settle("placement confirmation", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::DeepStudySession => {
                let before = ui.seq();
                assert!(
                    answer_active_surface(&mut ui.state, false),
                    "study surface {} is not answerable",
                    surface_kind(&view)
                );
                if !ui.settle("a study turn", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::FinalAssessment => {
                let before = ui.seq();
                assert!(
                    answer_active_surface(&mut ui.state, false),
                    "final-assessment surface {} is not answerable",
                    surface_kind(&view)
                );
                if !ui.settle("a final-assessment turn", before) {
                    thread::sleep(Duration::from_millis(50));
                }
            }
            TrackPhase::Completed | TrackPhase::Review => {
                panic!("track finished without an ExcerptInterrogationSurface")
            }
        }
    }

    let (excerpt_source, citation, excerpt_markdown, anchor) =
        excerpt.expect("no ExcerptInterrogationSurface within 200 steps");
    assert_eq!(
        excerpt_source, source_id,
        "the excerpt must come from the attached source"
    );
    assert!(!citation.trim().is_empty());
    assert!(
        normalize_whitespace(&excerpt_markdown).contains(&normalize_whitespace(&anchor)),
        "the highlighted anchor must occur verbatim in the excerpt"
    );

    let before = ui.seq();
    assert!(
        answer_active_surface(&mut ui.state, false),
        "excerpt surface is not answerable"
    );
    assert!(
        ui.settle("the graded excerpt", before),
        "the excerpt submission did not settle"
    );
    assert!(
        ui.state.last_error.is_none(),
        "grading the excerpt left an error: {:?}",
        ui.state.last_error
    );
    assert!(
        !matches!(
            ui.view().surface,
            SemanticSurface::ExcerptInterrogationSurface { .. }
        ),
        "the graded excerpt must advance to the next surface"
    );

    daemon.stop();
}

#[test]
#[ignore = "requires INTERSECT_BIN; scripts/check-all.sh runs it with --ignored"]
fn live_book_outline_plan_and_chapter_launch_through_study_desk() {
    let bin = std::env::var_os("INTERSECT_BIN").unwrap_or_else(|| {
        panic!(
            "INTERSECT_BIN must point at the built `intersect` binary (run scripts/check-all.sh)"
        )
    });
    let bin = PathBuf::from(bin);
    assert!(bin.is_file(), "INTERSECT_BIN does not point at a file");

    let tmp = TempDir::new().expect("temp vault");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    let socket = tmp.path().join("daemon.sock");
    let book_path = tmp.path().join("distributed-systems.md");
    std::fs::write(
        &book_path,
        "# Chapter 1: Foundations\n\nConsensus begins with a shared problem statement.\n\n\
         # Chapter 2: Consensus\n\nLeaders replicate a log to a quorum.\n\n\
         # Chapter 3: Recovery\n\nSnapshots and replay restore a failed replica.\n",
    )
    .expect("book markdown");

    let mut daemon = DaemonGuard::spawn(&bin, &vault, &socket);
    let source_id = ingest_path(&bin, &vault, &socket, &book_path);
    let plan = plan_book(&bin, &vault, &socket, &source_id);
    let book_id = TopicId::new(
        plan["parent_topic"]["topic_id"]
            .as_str()
            .expect("planned book id"),
    )
    .expect("valid book id");
    let chapter_ids: Vec<TopicId> = plan["chapter_topics"]
        .as_array()
        .expect("planned chapters")
        .iter()
        .map(|chapter| {
            TopicId::new(chapter["topic_id"].as_str().expect("planned chapter id"))
                .expect("valid chapter id")
        })
        .collect();
    assert_eq!(chapter_ids.len(), 3);
    assert_eq!(
        plan["parent_topic"]["is_book_container"],
        serde_json::json!(true)
    );

    let mut ui = Harness::connect(&socket);
    ui.wait_for("the daemon connection", |s| {
        s.connection == ConnectionStatus::Connected
    });
    ui.wait_for("the planned book on the desk", |s| {
        s.launcher
            .topics
            .iter()
            .any(|topic| topic.topic_id == book_id)
            && s.launcher
                .sources
                .iter()
                .any(|source| source.source_id == source_id)
    });

    let book = ui
        .state
        .launcher
        .topics
        .iter()
        .find(|topic| topic.topic_id == book_id)
        .expect("book container in list_topics");
    assert!(
        book.is_book_container,
        "the planned parent must be a container"
    );
    assert_eq!(book.subskill_count, 0);
    let children: Vec<&intersect_protocol::TopicSummary> = ui
        .state
        .launcher
        .topics
        .iter()
        .filter(|topic| topic.parent_topic.as_ref() == Some(&book_id))
        .collect();
    assert_eq!(children.len(), 3, "three planned chapters");
    for child in &children {
        assert_eq!(child.subskill_count, 0, "planned chapters start unmapped");
        assert!(!child.is_book_container);
    }

    ui.state.toggle_launcher_source(source_id.clone());
    ui.wait_for("the live source outline", |s| {
        s.launcher.selected_outline().is_some()
    });
    let sections = ui
        .state
        .launcher
        .selected_outline()
        .expect("selected outline")
        .sections
        .clone();
    assert_eq!(sections.len(), 3, "{sections:?}");
    assert_eq!(sections[0].title, "Chapter 1: Foundations");
    assert_eq!(sections[1].title, "Chapter 2: Consensus");
    assert_eq!(sections[2].title, "Chapter 3: Recovery");

    ui.state.toggle_launcher_chapter(sections[1].section_index);
    assert!(
        ui.state
            .launcher
            .selected_chapters
            .contains(&sections[1].section_index)
    );
    ui.state.toggle_launcher_chapter(sections[1].section_index);
    assert!(ui.state.launcher.selected_chapters.is_empty());

    let chapter_index = ui
        .state
        .launcher
        .topics
        .iter()
        .position(|topic| topic.topic_id == chapter_ids[0])
        .expect("the planned chapter row");
    ui.state.start_track_from_topic(chapter_index);
    ui.wait_for("the planned chapter session", |s| {
        s.bound_session.is_some()
            && s.active_view
                .as_ref()
                .and_then(|view| view.header.topic_id.as_ref())
                == Some(&chapter_ids[0])
    });
    assert_eq!(
        ui.view().header.topic_id,
        Some(chapter_ids[0].clone()),
        "the launched session must keep the exact planned topic id"
    );
    assert!(
        ui.state.last_error.is_none(),
        "chapter launch left an error: {:?}",
        ui.state.last_error
    );
    assert!(
        !surface_kind(ui.view()).is_empty(),
        "the launched surface must render"
    );

    daemon.stop();
}

fn vault_files_containing(root: &Path, needle: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_owned()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if std::fs::read_to_string(&path).is_ok_and(|text| text.contains(needle)) {
                found.push(path);
            }
        }
    }
    found
}

#[test]
#[ignore = "requires INTERSECT_BIN; scripts/check-all.sh runs it with --ignored"]
fn live_desk_adds_a_source_plans_it_in_swedish_captures_and_maintains_the_vault() {
    let bin = std::env::var_os("INTERSECT_BIN").unwrap_or_else(|| {
        panic!(
            "INTERSECT_BIN must point at the built `intersect` binary (run scripts/check-all.sh)"
        )
    });
    let bin = PathBuf::from(bin);
    assert!(bin.is_file(), "INTERSECT_BIN does not point at a file");

    let tmp = TempDir::new().expect("temp vault");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    let socket = tmp.path().join("daemon.sock");
    let book_path = tmp.path().join("natverk.md");
    std::fs::write(
        &book_path,
        "# Kapitel 1: Grunder\n\nKonsensus handlar om att enas.\n\n\
         # Kapitel 2: Ledare\n\nEn ledare replikerar loggen till en kvorum.\n",
    )
    .expect("book markdown");

    let mut daemon = DaemonGuard::spawn(&bin, &vault, &socket);
    let mut ui = Harness::connect(&socket);
    ui.wait_for("the daemon connection", |s| {
        s.connection == ConnectionStatus::Connected
    });

    // Add a source from the desk. The vault configures no embedder, so the UI's `auto` falls
    // back to the daemon's hash embedder.
    ui.state.add_sources(vec![book_path.clone()]);
    ui.wait_for("the ingested book and its plan step", |s| {
        !s.library.ingest.busy() && s.library.plan.is_some()
    });
    assert!(
        matches!(
            ui.state.library.ingest.outcomes.as_slice(),
            [intersect_ui_rune::library::IngestOutcome::Added(added)] if added.chunk_count > 0
        ),
        "{:?}",
        ui.state.library.ingest.outcomes
    );
    ui.wait_for("the new source in the list", |s| {
        s.launcher
            .sources
            .iter()
            .any(|source| source.title == "natverk")
    });

    // Plan it in Swedish.
    ui.state
        .set_plan_language(intersect_ui_rune::library::StudyLanguageChoice::Swedish);
    ui.state.submit_plan();
    ui.wait_for("the planned chapters", |s| {
        s.library
            .plan
            .as_ref()
            .is_some_and(|plan| plan.result.is_some() || plan.error.is_some())
    });
    let plan = ui.state.library.plan.clone().expect("plan step");
    assert!(plan.error.is_none(), "{:?}", plan.error);
    let planned = plan.result.expect("planned book");
    assert_eq!(planned.chapter_topics.len(), 2);
    ui.wait_for("the planned book in the topic list", |s| {
        s.launcher
            .topics
            .iter()
            .any(|topic| topic.topic_id == planned.parent_topic.topic_id)
    });
    let swedish = vault_files_containing(&vault, "study_language: sv");
    assert!(
        swedish.len() >= planned.chapter_topics.len(),
        "every planned topic carries study_language: sv, found in {swedish:?}"
    );
    assert!(
        vault_files_containing(&vault, "study_language: en").is_empty(),
        "no topic was detected as English"
    );

    // Quick capture.
    ui.state.library.capture = TextEdit::new("kvorum");
    ui.state.submit_capture();
    ui.wait_for("the captured concept in the list", |s| {
        s.launcher
            .captures
            .iter()
            .any(|capture| capture.concept == "kvorum")
    });
    assert!(ui.state.library.capture.text.is_empty());

    // Vault upkeep from the settings panel.
    ui.state.open_settings();
    ui.state.rebuild_index();
    ui.wait_for("the rebuilt index", |s| {
        s.settings.maintenance.running.is_none()
            && (s.settings.maintenance.message.is_some() || s.settings.maintenance.error.is_some())
    });
    assert!(
        ui.state.settings.maintenance.error.is_none(),
        "{:?}",
        ui.state.settings.maintenance.error
    );
    ui.state.backfill_embeddings();
    ui.wait_for("the backfilled embeddings", |s| {
        s.settings.maintenance.running.is_none()
            && s.settings
                .maintenance
                .message
                .as_deref()
                .is_some_and(|m| m.contains("chunks"))
    });
    assert!(
        ui.state.settings.maintenance.error.is_none(),
        "{:?}",
        ui.state.settings.maintenance.error
    );

    daemon.stop();
}

// ---- Delete and start over -------------------------------------------------------------------

/// The skill files in the vault, sorted.
fn skill_files(vault: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(vault.join("subskills"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Run one removal from the desk the way a learner does: open the menu's action, wait for the
/// daemon's counts, press the danger button, wait for the card to close.
fn remove_from_desk(
    ui: &mut Harness,
    item: intersect_ui_rune::removal::RemovalItem,
    action: intersect_ui_rune::removal::RemovalAction,
    also_sources: bool,
) -> intersect_protocol::RemovalPreview {
    ui.state.open_row_menu(item.clone());
    ui.state.ask_removal(item, action);
    ui.wait_for("the counted confirm card", |s| {
        s.removal
            .confirm
            .as_ref()
            .is_some_and(|confirm| confirm.preview.is_some() || confirm.error.is_some())
    });
    let confirm = ui.state.removal.confirm.clone().expect("confirm card");
    assert!(confirm.error.is_none(), "{:?}", confirm.error);
    if also_sources {
        assert!(confirm.offers_sources(), "{confirm:?}");
        ui.state.toggle_removal_sources();
    }
    ui.state.confirm_removal();
    ui.state.confirm_removal();
    ui.wait_for("the removal to finish", |s| {
        s.removal.confirm.is_none()
            || s.removal
                .confirm
                .as_ref()
                .is_some_and(|c| c.error.is_some())
    });
    assert!(
        ui.state.removal.confirm.is_none(),
        "{:?}",
        ui.state.removal.confirm
    );
    confirm.preview.expect("counted")
}

#[test]
#[ignore = "requires INTERSECT_BIN; scripts/check-all.sh runs it with --ignored"]
fn live_desk_starts_over_and_deletes_a_chapter_and_a_book_with_its_source() {
    use intersect_ui_rune::removal::{RemovalAction, RemovalItem, TopicKind};

    let bin = std::env::var_os("INTERSECT_BIN").unwrap_or_else(|| {
        panic!(
            "INTERSECT_BIN must point at the built `intersect` binary (run scripts/check-all.sh)"
        )
    });
    let bin = PathBuf::from(bin);
    assert!(bin.is_file(), "INTERSECT_BIN does not point at a file");

    let tmp = TempDir::new().expect("temp vault");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    let socket = tmp.path().join("daemon.sock");
    let book_path = tmp.path().join("replication.md");
    let original = "# Chapter 1: Leaders\n\nA leader replicates a log to a quorum.\n\n\
                    # Chapter 2: Terms\n\nTerms only move forward.\n";
    std::fs::write(&book_path, original).expect("book markdown");

    let mut daemon = DaemonGuard::spawn(&bin, &vault, &socket);
    let mut ui = Harness::connect(&socket);
    ui.wait_for("the daemon connection", |s| {
        s.connection == ConnectionStatus::Connected
    });

    // Add the book and plan it.
    ui.state.add_sources(vec![book_path.clone()]);
    ui.wait_for("the ingested book", |s| {
        !s.library.ingest.busy() && s.library.plan.is_some()
    });
    ui.state.submit_plan();
    ui.wait_for("the planned chapters", |s| {
        s.library
            .plan
            .as_ref()
            .is_some_and(|plan| plan.result.is_some() || plan.error.is_some())
    });
    let planned = ui
        .state
        .library
        .plan
        .clone()
        .and_then(|plan| plan.result)
        .expect("planned book");
    assert_eq!(planned.chapter_topics.len(), 2);
    let book_id = planned.parent_topic.topic_id.clone();
    let chapter = planned.chapter_topics[0].clone();
    ui.wait_for("the book in the topic list", |s| {
        s.launcher.topics.iter().any(|t| t.topic_id == book_id)
    });
    let source_id = planned.parent_topic.sources[0].clone();

    // Start the first chapter: the daemon maps it, then diagnoses.
    let index = ui
        .state
        .launcher
        .topics
        .iter()
        .position(|t| t.topic_id == chapter.topic_id)
        .expect("chapter row");
    ui.state.start_track_from_topic(index);
    ui.wait_for("the first diagnostic", |s| {
        s.bound_session.is_some()
            && s.active_view
                .as_ref()
                .is_some_and(|v| v.header.phase == TrackPhase::Diagnostic)
            && !s.session_busy
    });
    assert!(
        ui.phases.contains(&TrackPhase::CurriculumMapping),
        "the first start maps the chapter: {:?}",
        ui.phases
    );
    let skills_before = skill_files(&vault);
    assert!(skills_before.len() >= 4, "{skills_before:?}");
    ui.state.return_to_launcher();
    ui.wait_for("the study desk", |s| s.shows_launcher());
    ui.wait_for("the open session in the list", |s| {
        s.launcher.sessions.len() == 1
    });

    // Start the chapter over.
    let item = RemovalItem::Topic {
        topic_id: chapter.topic_id.clone(),
        title: chapter.title.clone(),
        kind: TopicKind::Chapter,
    };
    let counted = remove_from_desk(&mut ui, item.clone(), RemovalAction::StartOver, false);
    assert_eq!(counted.sessions, 1);
    assert!(counted.skills >= 4, "{counted:?}");
    ui.wait_for("the session list to empty", |s| {
        s.launcher.sessions.is_empty()
    });
    assert!(
        ui.state
            .launcher
            .notice
            .as_deref()
            .is_some_and(|n| n.contains("Started over")),
        "{:?}",
        ui.state.launcher.notice
    );
    let trash = vault.join(".trash");
    assert!(
        std::fs::read_dir(&trash).expect("a trash folder").count() >= 1,
        "start over copies what it clears to the trash"
    );
    assert!(
        ui.state
            .launcher
            .topics
            .iter()
            .any(|t| t.topic_id == chapter.topic_id),
        "start over keeps the chapter"
    );

    // Starting again begins with the diagnostic and never maps again.
    let before = ui.phases.len();
    let index = ui
        .state
        .launcher
        .topics
        .iter()
        .position(|t| t.topic_id == chapter.topic_id)
        .expect("chapter row");
    ui.state.start_track_from_topic(index);
    ui.wait_for("the second diagnostic", |s| {
        s.bound_session.is_some()
            && s.active_view
                .as_ref()
                .is_some_and(|v| v.header.phase == TrackPhase::Diagnostic)
            && !s.session_busy
    });
    // The brief mapping view the reducer passes through is not an architect call: the skill
    // map is the very same one (the daemon tests count the model calls themselves).
    assert!(ui.phases.len() > before);
    assert_eq!(
        skill_files(&vault),
        skills_before,
        "starting over keeps the skill map"
    );
    ui.state.return_to_launcher();
    ui.wait_for("the study desk", |s| s.shows_launcher());
    ui.wait_for("the open session in the list", |s| {
        s.launcher.sessions.len() == 1
    });

    // Delete that chapter: the book and the other chapter stay.
    remove_from_desk(&mut ui, item, RemovalAction::Delete, false);
    ui.wait_for("the chapter to leave the list", |s| {
        !s.launcher
            .topics
            .iter()
            .any(|t| t.topic_id == chapter.topic_id)
    });
    assert!(
        ui.state
            .launcher
            .topics
            .iter()
            .any(|t| t.topic_id == book_id)
    );
    assert!(
        ui.state
            .launcher
            .topics
            .iter()
            .any(|t| t.topic_id == planned.chapter_topics[1].topic_id)
    );
    ui.wait_for("the session list to empty", |s| {
        s.launcher.sessions.is_empty()
    });

    // Delete the book together with its source material.
    let book = RemovalItem::Topic {
        topic_id: book_id.clone(),
        title: planned.parent_topic.title.clone(),
        kind: TopicKind::Book,
    };
    remove_from_desk(&mut ui, book, RemovalAction::Delete, true);
    ui.wait_for("the lists to empty", |s| {
        s.launcher.topics.is_empty() && s.launcher.sources.is_empty()
    });

    // Recoverable, and the learner's own file is untouched.
    assert_eq!(
        std::fs::read_to_string(&book_path).expect("original file"),
        original
    );
    let trashed: Vec<_> = vault_files_containing(&trash, source_id.as_str());
    assert!(!trashed.is_empty(), "the source note is in the trash");
    assert!(
        std::fs::read_dir(vault.join("topics"))
            .map(|mut entries| entries.next().is_none())
            .unwrap_or(true),
        "no topic file is left in the vault"
    );
    for entry in std::fs::read_dir(&trash).expect("trash") {
        let path = entry.expect("entry").path();
        assert!(path.join("manifest.json").is_file(), "{path:?}");
    }

    daemon.stop();
}

#[test]
#[ignore = "requires INTERSECT_BIN; scripts/check-all.sh runs it with --ignored"]
fn live_panel_gives_the_tutor_and_the_note_taker_different_models() {
    let bin = std::env::var_os("INTERSECT_BIN").unwrap_or_else(|| {
        panic!(
            "INTERSECT_BIN must point at the built `intersect` binary (run scripts/check-all.sh)"
        )
    });
    let bin = PathBuf::from(bin);
    assert!(bin.is_file(), "INTERSECT_BIN does not point at a file");

    let tmp = TempDir::new().expect("temp vault");
    let vault = tmp.path().join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    let socket = tmp.path().join("daemon.sock");
    let config_path = vault.join("config.toml");

    let mut daemon = DaemonGuard::spawn(&bin, &vault, &socket);
    let mut ui = Harness::connect(&socket);
    ui.wait_for("the daemon connection", |s| {
        s.connection == ConnectionStatus::Connected
    });
    ui.state.open_settings();
    ui.wait_for("the daemon's settings", |s| s.settings.current.is_some());
    let in_use = ui
        .state
        .settings
        .current
        .as_ref()
        .expect("settings")
        .default_provider
        .clone();
    assert_eq!(ui.state.settings.provider.as_deref(), Some(in_use.as_str()));

    // A strong tutor and a cheap note-taker, set from the panel and applied in one request.
    ui.state.settings.type_model(Job::Tutor, "tutor-strong");
    ui.state.settings.type_model(Job::NoteTaker, "notes-cheap");
    assert!(ui.state.settings.can_apply());
    ui.state.apply_settings();
    ui.wait_for("the applied settings", |s| {
        !s.settings.applying && (s.settings.applied || s.settings.error.is_some())
    });
    assert_eq!(ui.state.settings.error, None);

    let models = ui.state.settings.current.clone().expect("settings").models;
    assert_eq!(models.tutor, "tutor-strong");
    assert_eq!(models.extractor, "notes-cheap");
    assert_eq!(
        models.architect, "",
        "jobs that were not named stay as they were"
    );
    assert_eq!(models.author, "");
    assert_eq!(
        ui.state.settings.summary().as_deref(),
        Some(format!("{in_use} · tutor-strong + helpers").as_str())
    );

    // Read the file back: each job's model is on its own line under [models], and no effort
    // was set, so the file gains no [efforts] table.
    let written = std::fs::read_to_string(&config_path).expect("config.toml");
    let models_table = written
        .split("[models]")
        .nth(1)
        .expect("a [models] table")
        .split("\n[")
        .next()
        .expect("the table body");
    let line = |key: &str| {
        models_table
            .lines()
            .find_map(|l| l.trim().strip_prefix(key)?.trim().strip_prefix('='))
            .map(|v| v.trim().trim_matches('"').to_owned())
            .unwrap_or_else(|| panic!("`{key}` in {models_table:?}"))
    };
    assert_eq!(line("tutor"), "tutor-strong");
    assert_eq!(line("extractor"), "notes-cheap");
    assert_eq!(line("architect"), "");
    assert_eq!(line("author"), "");
    assert!(
        !written.contains("[efforts]"),
        "no effort was set, so the file gains no table:\n{written}"
    );

    daemon.stop();
}
