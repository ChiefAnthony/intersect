use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use intersect_domain::{
    ActiveWorkspaceView, CodeSpan, Command, ConfidencePct, SemanticSurface, SessionStage,
    SubskillId, TrackPhase, UserSubmission,
};
use intersect_protocol::{RequestId, RpcError};
use rune::{AppSpec, Cx, El, TextEdit, Tx, col};

use crate::components;
use crate::shortcuts;
use crate::surfaces;
use crate::theme;
use crate::transport::fixture::{FixtureTransport, fixture_for_scene};
use crate::transport::{ConnectionStatus, ResponseError, TransportEvent, WorkspaceTransport};

static INITIAL_TRANSPORT: Mutex<Option<Arc<dyn WorkspaceTransport>>> = Mutex::new(None);

/// Configure the transport used when `app_spec()` initializes `UiAppState`.
pub fn configure_initial_transport(transport: Arc<dyn WorkspaceTransport>) {
    if let Ok(mut slot) = INITIAL_TRANSPORT.lock() {
        *slot = Some(transport);
    }
}

fn take_initial_transport() -> Arc<dyn WorkspaceTransport> {
    if let Ok(mut slot) = INITIAL_TRANSPORT.lock()
        && let Some(t) = slot.take()
    {
        return t;
    }
    Arc::new(FixtureTransport::new("prompt_reason"))
}

/// Ephemeral learner input drafts for the currently active `SemanticSurface`.
/// Reset ONLY when `view_revision` increments (surface/turn transition), never on
/// header-only updates (difficulty change, pause/resume).
#[derive(Debug, Clone)]
pub enum SurfaceDraft {
    None,
    PromptAndReason {
        scratchpad: TextEdit,
        final_answer: TextEdit,
        confidence_pct: u8,
        timer_remaining_secs: Option<u32>,
        timer_accum_secs: f64,
    },
    FlawSpotter {
        selected_lines: BTreeSet<u32>,
        anchor_line: Option<u32>,
        explanation: TextEdit,
        confidence_pct: u8,
    },
    TeachBack {
        structured_explanation: TextEdit,
        confidence_pct: u8,
    },
    SkillMap {
        selected_subskill: Option<SubskillId>,
    },
    SessionDebrief,
    SandboxExercise {
        artifact_draft: TextEdit,
        confidence_pct: u8,
    },
    ExcerptInterrogation {
        scratchpad: TextEdit,
        final_answer: TextEdit,
        confidence_pct: u8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DebriefMode {
    BlockDebrief,
    TrackCompleted,
    ReviewCompleted,
}

pub fn debrief_mode(phase: TrackPhase, stage: SessionStage, track_completed: bool) -> DebriefMode {
    if track_completed {
        DebriefMode::TrackCompleted
    } else if phase == TrackPhase::DeepStudySession && stage == SessionStage::Debrief {
        DebriefMode::BlockDebrief
    } else {
        DebriefMode::ReviewCompleted
    }
}

/// Text displaced from a surface by a genuine transition or a stale view, kept until
/// the learner dismisses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnsentAnswer {
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolMismatchInfo {
    pub client_version: u32,
    pub server_version: u32,
}

pub struct UiAppState {
    pub active_view: Option<ActiveWorkspaceView>,
    pub view_revision: u64,
    pub last_view_seq: Option<u64>,
    pub draft: SurfaceDraft,
    pub unsent_answer: Option<UnsentAnswer>,
    pub pending_request: Option<RequestId>,
    pub session_busy: bool,
    pub protocol_mismatch: Option<ProtocolMismatchInfo>,
    pub connection: ConnectionStatus,
    pub last_error: Option<String>,
    pub validation_error: Option<String>,
    pub show_shortcut_help: bool,
    pub transport: Arc<dyn WorkspaceTransport>,
    last_clock: Option<f64>,
}

impl UiAppState {
    pub fn new(transport: Arc<dyn WorkspaceTransport>) -> Self {
        let connection = transport.status();
        let mut state = Self {
            active_view: None,
            view_revision: 0,
            last_view_seq: None,
            draft: SurfaceDraft::None,
            unsent_answer: None,
            pending_request: None,
            session_busy: false,
            protocol_mismatch: None,
            connection,
            last_error: None,
            validation_error: None,
            show_shortcut_help: false,
            transport,
            last_clock: None,
        };
        // Drain any immediately available initial fixture view so frame 0 has content.
        while let Some(ev) = state.transport.try_recv() {
            state.apply_transport_event(ev);
        }
        state
    }

    pub fn from_configured_transport() -> Self {
        Self::new(take_initial_transport())
    }

    /// Replace the active view directly with a named fixture scene (for Rune `--scene`).
    pub fn set_scene(&mut self, name: &str) {
        let view = fixture_for_scene(name);
        let view_seq = self.last_view_seq.map_or(1, |seq| seq.wrapping_add(1));
        self.apply_transport_event(TransportEvent::ViewUpdated {
            view,
            is_header_only: false,
            view_seq,
        });
    }

    pub fn awaiting_response(&self) -> bool {
        self.pending_request.is_some()
    }

    pub fn dispatch_enabled(&self) -> bool {
        self.protocol_mismatch.is_none()
    }

    pub fn transport_ready(&self) -> bool {
        matches!(
            self.connection,
            ConnectionStatus::Connected | ConnectionStatus::Fixture
        )
    }

    pub fn dismiss_unsent_answer(&mut self) {
        self.unsent_answer = None;
    }

    pub fn is_paused(&self) -> bool {
        self.active_view.as_ref().is_some_and(|v| v.header.paused)
    }

    pub fn can_just_tell_me(&self) -> bool {
        let Some(view) = &self.active_view else {
            return false;
        };
        if view.header.paused
            || view.header.phase != TrackPhase::DeepStudySession
            || view.header.stage != SessionStage::FrontierClimb
        {
            return false;
        }
        match &view.surface {
            SemanticSurface::PromptAndReasonSurface { hint_locked, .. } => !hint_locked,
            SemanticSurface::FlawSpotterSurface { .. }
            | SemanticSurface::TeachBackSurface { .. }
            | SemanticSurface::SandboxExerciseSurface { .. }
            | SemanticSurface::ExcerptInterrogationSurface { .. } => true,
            SemanticSurface::SkillMapSurface { .. }
            | SemanticSurface::SessionDebriefSurface { .. } => false,
        }
    }

    pub fn can_toggle_skill_map(&self) -> bool {
        self.active_view.as_ref().is_some_and(|v| {
            !matches!(
                v.header.phase,
                TrackPhase::PlacementReview | TrackPhase::Review
            )
        })
    }

    pub fn can_adjust_difficulty(&self) -> bool {
        self.active_view
            .as_ref()
            .is_some_and(|v| v.header.phase != TrackPhase::Review)
    }

    /// Apply an inbound transport event. Preserves `draft` on header-only updates and on
    /// a snapshot whose `view_seq` was already seen; re-seeds it on genuine transitions
    /// and keeps displaced text as an "unsent answer" note.
    pub fn apply_transport_event(&mut self, ev: TransportEvent) {
        match ev {
            TransportEvent::ViewUpdated {
                view,
                is_header_only,
                view_seq,
            } => {
                self.last_error = None;
                let same_view = self.last_view_seq == Some(view_seq);
                self.last_view_seq = Some(view_seq);
                if is_header_only {
                    if let Some(existing) = &mut self.active_view {
                        existing.header = view.header;
                    }
                    return;
                }
                if same_view && self.active_view.is_some() {
                    self.active_view = Some(view);
                    return;
                }
                self.keep_draft_as_note();
                self.view_revision = self.view_revision.wrapping_add(1);
                self.draft = seed_draft_for_surface(&view.surface);
                self.validation_error = None;
                self.active_view = Some(view);
            }
            TransportEvent::SessionStatus { busy, .. } => {
                self.session_busy = busy;
            }
            TransportEvent::Response { id, error } => {
                if self.pending_request.as_ref() == Some(&id) {
                    self.pending_request = None;
                    if let Some(error) = error {
                        self.apply_response_error(error);
                    }
                }
            }
            TransportEvent::ProtocolMismatch {
                client_version,
                server_version,
            } => {
                self.pending_request = None;
                self.session_busy = false;
                self.protocol_mismatch = Some(ProtocolMismatchInfo {
                    client_version,
                    server_version,
                });
            }
            TransportEvent::ConnectionChanged(status) => {
                match &status {
                    ConnectionStatus::Disconnected { reason } => {
                        self.pending_request = None;
                        self.session_busy = false;
                        self.last_error = Some(reason.clone());
                    }
                    ConnectionStatus::Reconnecting { .. } => {
                        self.pending_request = None;
                        self.session_busy = false;
                    }
                    ConnectionStatus::Connected => self.last_error = None,
                    ConnectionStatus::Connecting | ConnectionStatus::Fixture => {}
                }
                self.connection = status;
            }
            TransportEvent::Error(msg) => {
                self.last_error = Some(msg);
            }
        }
    }

    fn apply_response_error(&mut self, error: ResponseError) {
        match error {
            ResponseError::Message(message) => self.last_error = Some(message),
            ResponseError::Typed(error) => match error {
                RpcError::Busy => self.last_error = Some("Tutor is still thinking…".to_owned()),
                RpcError::StaleView { .. } => {
                    self.last_error =
                        Some("The view moved on. Your unsent answer is kept below.".to_owned());
                    self.keep_draft_as_note();
                }
                RpcError::NotAttached => {
                    self.last_error = Some(
                        "No session is attached. Return to the launcher to continue.".to_owned(),
                    );
                }
                RpcError::NothingDue => {
                    self.last_error = Some("Nothing is due for review.".to_owned())
                }
                RpcError::ProtocolMismatch {
                    client_version,
                    server_version,
                } => {
                    self.session_busy = false;
                    self.protocol_mismatch = Some(ProtocolMismatchInfo {
                        client_version,
                        server_version,
                    });
                }
                other => self.last_error = Some(other.to_string()),
            },
        }
    }

    fn keep_draft_as_note(&mut self) {
        let text = draft_text(&self.draft);
        if !text.is_empty() {
            self.unsent_answer = Some(UnsentAnswer { text });
        }
    }

    /// Dispatch a domain `Command` to the active transport without computing pedagogy.
    pub fn dispatch_command(&mut self, cmd: Command) {
        if self.protocol_mismatch.is_some() {
            return;
        }
        if !self.transport_ready() {
            self.last_error =
                Some("Waiting for the daemon connection — your draft is kept.".to_owned());
            return;
        }
        self.last_error = None;
        self.validation_error = None;
        match self.transport.dispatch(cmd) {
            Ok(id) => self.pending_request = Some(id),
            Err(err) => {
                self.pending_request = None;
                self.last_error = Some(err.to_string());
                return;
            }
        }
        // Drain synchronous in-process responses (e.g. FixtureTransport) right away.
        while let Some(ev) = self.transport.try_recv() {
            self.apply_transport_event(ev);
        }
    }

    /// Update the confidence slider value (`0..=100`) on whichever draft supports it.
    pub fn set_confidence_pct(&mut self, pct: u8) {
        let clamped = pct.min(100);
        match &mut self.draft {
            SurfaceDraft::PromptAndReason { confidence_pct, .. }
            | SurfaceDraft::FlawSpotter { confidence_pct, .. }
            | SurfaceDraft::TeachBack { confidence_pct, .. }
            | SurfaceDraft::SandboxExercise { confidence_pct, .. }
            | SurfaceDraft::ExcerptInterrogation { confidence_pct, .. } => {
                *confidence_pct = clamped;
            }
            SurfaceDraft::None | SurfaceDraft::SkillMap { .. } | SurfaceDraft::SessionDebrief => {}
        }
    }

    /// Toggle or shift-extend a 1-indexed line selection in `FlawSpotter`.
    pub fn toggle_line_selection(&mut self, line: u32, shift_extend: bool) {
        let SurfaceDraft::FlawSpotter {
            selected_lines,
            anchor_line,
            ..
        } = &mut self.draft
        else {
            return;
        };
        if shift_extend && let Some(anchor) = *anchor_line {
            let (lo, hi) = if anchor <= line {
                (anchor, line)
            } else {
                (line, anchor)
            };
            for l in lo..=hi {
                selected_lines.insert(l);
            }
        } else if !selected_lines.remove(&line) {
            selected_lines.insert(line);
            *anchor_line = Some(line);
        } else {
            *anchor_line = Some(line);
        }
        self.validation_error = None;
    }

    /// Run sandbox tests without final submission (`submit_final: false`).
    pub fn run_sandbox_tests(&mut self) {
        if self.is_paused() || self.awaiting_response() || !self.dispatch_enabled() {
            return;
        }
        let SurfaceDraft::SandboxExercise {
            artifact_draft,
            confidence_pct,
        } = &self.draft
        else {
            return;
        };
        if artifact_draft.text.trim().is_empty() {
            self.validation_error =
                Some("Artifact code cannot be empty before running tests.".to_owned());
            return;
        }
        let confidence = ConfidencePct::new((*confidence_pct).min(100))
            .expect("clamped confidence_pct is always <= 100");
        let submission = UserSubmission::SandboxExercise {
            submitted_artifact: artifact_draft.text.clone(),
            submit_final: false,
            confidence_pct: confidence,
        };
        self.dispatch_command(Command::SubmitAnswer { submission });
    }

    /// Syntactic-only validation and submission for the active surface.
    pub fn submit_active_surface(&mut self) {
        if self.is_paused() || self.awaiting_response() || !self.dispatch_enabled() {
            return;
        }
        let Some(view) = &self.active_view else {
            return;
        };
        match (&view.surface, &self.draft) {
            (
                SemanticSurface::PromptAndReasonSurface { .. },
                SurfaceDraft::PromptAndReason {
                    scratchpad,
                    final_answer,
                    confidence_pct,
                    ..
                },
            ) => {
                if final_answer.text.trim().is_empty() {
                    self.validation_error =
                        Some("Enter a final answer before submitting.".to_owned());
                    return;
                }
                let confidence = ConfidencePct::new((*confidence_pct).min(100))
                    .expect("clamped confidence_pct is always <= 100");
                let submission = UserSubmission::PromptAndReason {
                    reasoning_scratchpad: scratchpad.text.clone(),
                    final_answer: final_answer.text.clone(),
                    confidence_pct: confidence,
                };
                self.dispatch_command(Command::SubmitAnswer { submission });
            }
            (
                SemanticSurface::FlawSpotterSurface { .. },
                SurfaceDraft::FlawSpotter {
                    selected_lines,
                    explanation,
                    confidence_pct,
                    ..
                },
            ) => {
                if selected_lines.is_empty() {
                    self.validation_error =
                        Some("Select at least one line containing the flaw.".to_owned());
                    return;
                }
                if explanation.text.trim().is_empty() {
                    self.validation_error = Some(
                        "Explain the flaw in the selected lines before submitting.".to_owned(),
                    );
                    return;
                }
                let confidence = ConfidencePct::new((*confidence_pct).min(100))
                    .expect("clamped confidence_pct is always <= 100");
                let submission = UserSubmission::FlawSpotter {
                    selected_spans: coalesce_line_spans(selected_lines),
                    explanation: explanation.text.clone(),
                    confidence_pct: confidence,
                };
                self.dispatch_command(Command::SubmitAnswer { submission });
            }
            (
                SemanticSurface::TeachBackSurface { .. },
                SurfaceDraft::TeachBack {
                    structured_explanation,
                    confidence_pct,
                },
            ) => {
                if structured_explanation.text.trim().is_empty() {
                    self.validation_error =
                        Some("Write your structured explanation before submitting.".to_owned());
                    return;
                }
                let confidence = ConfidencePct::new((*confidence_pct).min(100))
                    .expect("clamped confidence_pct is always <= 100");
                let submission = UserSubmission::TeachBack {
                    structured_explanation: structured_explanation.text.clone(),
                    confidence_pct: confidence,
                };
                self.dispatch_command(Command::SubmitAnswer { submission });
            }
            (
                SemanticSurface::SandboxExerciseSurface { .. },
                SurfaceDraft::SandboxExercise {
                    artifact_draft,
                    confidence_pct,
                },
            ) => {
                if artifact_draft.text.trim().is_empty() {
                    self.validation_error =
                        Some("Write your solution before submitting.".to_owned());
                    return;
                }
                let confidence = ConfidencePct::new((*confidence_pct).min(100))
                    .expect("clamped confidence_pct is always <= 100");
                let submission = UserSubmission::SandboxExercise {
                    submitted_artifact: artifact_draft.text.clone(),
                    submit_final: true,
                    confidence_pct: confidence,
                };
                self.dispatch_command(Command::SubmitAnswer { submission });
            }
            (
                SemanticSurface::ExcerptInterrogationSurface { .. },
                SurfaceDraft::ExcerptInterrogation {
                    scratchpad,
                    final_answer,
                    confidence_pct,
                },
            ) => {
                if final_answer.text.trim().is_empty() {
                    self.validation_error =
                        Some("Enter a final answer before submitting.".to_owned());
                    return;
                }
                let confidence = ConfidencePct::new((*confidence_pct).min(100))
                    .expect("clamped confidence_pct is always <= 100");
                let submission = UserSubmission::ExcerptInterrogation {
                    reasoning_scratchpad: scratchpad.text.clone(),
                    final_answer: final_answer.text.clone(),
                    confidence_pct: confidence,
                };
                self.dispatch_command(Command::SubmitAnswer { submission });
            }
            (
                SemanticSurface::SkillMapSurface {
                    placement_review, ..
                },
                SurfaceDraft::SkillMap { selected_subskill },
            ) => {
                if *placement_review {
                    self.dispatch_command(Command::ConfirmPlacement {
                        override_focus: selected_subskill.clone(),
                    });
                } else if let Some(subskill_id) = selected_subskill.clone() {
                    self.dispatch_command(Command::OverrideFocus { subskill_id });
                } else {
                    self.dispatch_command(Command::ReturnToStudy);
                }
            }
            (
                SemanticSurface::SessionDebriefSurface {
                    track_completed, ..
                },
                SurfaceDraft::SessionDebrief,
            ) => match debrief_mode(view.header.phase, view.header.stage, *track_completed) {
                DebriefMode::TrackCompleted => {
                    self.dispatch_command(Command::ReturnToStudy);
                }
                DebriefMode::BlockDebrief => {
                    self.dispatch_command(Command::StartNextBlock);
                }
                DebriefMode::ReviewCompleted => {}
            },
            _ => {}
        }
    }

    pub fn poll_frame(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = false;
        while let Some(ev) = self.transport.try_recv() {
            self.apply_transport_event(ev);
            changed = true;
        }

        let dt = match self.last_clock {
            Some(prev) if clock >= prev => clock - prev,
            _ => 0.0,
        };
        self.last_clock = Some(clock);

        if !self.is_paused()
            && let SurfaceDraft::PromptAndReason {
                timer_remaining_secs: Some(rem),
                timer_accum_secs,
                ..
            } = &mut self.draft
            && *rem > 0
        {
            *timer_accum_secs += dt;
            if *timer_accum_secs >= 1.0 {
                let ticks = (*timer_accum_secs).floor() as u32;
                *timer_accum_secs -= f64::from(ticks);
                *rem = rem.saturating_sub(ticks);
                changed = true;
            }
            if *rem > 0 {
                tx.wake_after(Duration::from_secs(1));
            }
        }

        changed
    }
}

/// Coalesce a sorted set of 1-indexed line numbers into contiguous `CodeSpan` ranges.
pub fn coalesce_line_spans(lines: &BTreeSet<u32>) -> Vec<CodeSpan> {
    let mut spans = Vec::new();
    let mut current: Option<CodeSpan> = None;
    for &line in lines {
        match &mut current {
            Some(span) if line == span.end_line.saturating_add(1) => {
                span.end_line = line;
            }
            Some(span) => {
                spans.push(span.clone());
                *span = CodeSpan {
                    start_line: line,
                    end_line: line,
                };
            }
            None => {
                current = Some(CodeSpan {
                    start_line: line,
                    end_line: line,
                });
            }
        }
    }
    if let Some(span) = current {
        spans.push(span);
    }
    spans
}

/// Seed a fresh `SurfaceDraft` when a new `SemanticSurface` becomes active.
pub fn seed_draft_for_surface(surface: &SemanticSurface) -> SurfaceDraft {
    match surface {
        SemanticSurface::PromptAndReasonSurface { timer_seconds, .. } => {
            SurfaceDraft::PromptAndReason {
                scratchpad: TextEdit::default(),
                final_answer: TextEdit::default(),
                confidence_pct: 50,
                timer_remaining_secs: *timer_seconds,
                timer_accum_secs: 0.0,
            }
        }
        SemanticSurface::FlawSpotterSurface { .. } => SurfaceDraft::FlawSpotter {
            selected_lines: BTreeSet::new(),
            anchor_line: None,
            explanation: TextEdit::default(),
            confidence_pct: 50,
        },
        SemanticSurface::TeachBackSurface { .. } => SurfaceDraft::TeachBack {
            structured_explanation: TextEdit::default(),
            confidence_pct: 50,
        },
        SemanticSurface::SkillMapSurface { proposed_focus, .. } => SurfaceDraft::SkillMap {
            selected_subskill: proposed_focus.clone(),
        },
        SemanticSurface::SessionDebriefSurface { .. } => SurfaceDraft::SessionDebrief,
        SemanticSurface::SandboxExerciseSurface {
            starter_artifact, ..
        } => SurfaceDraft::SandboxExercise {
            artifact_draft: TextEdit::new(starter_artifact.clone()),
            confidence_pct: 50,
        },
        SemanticSurface::ExcerptInterrogationSurface { .. } => SurfaceDraft::ExcerptInterrogation {
            scratchpad: TextEdit::default(),
            final_answer: TextEdit::default(),
            confidence_pct: 50,
        },
    }
}

/// The learner-visible text a draft holds, used for the "unsent answer" note.
fn draft_text(draft: &SurfaceDraft) -> String {
    let parts: Vec<&str> = match draft {
        SurfaceDraft::None | SurfaceDraft::SkillMap { .. } | SurfaceDraft::SessionDebrief => {
            Vec::new()
        }
        SurfaceDraft::PromptAndReason {
            scratchpad,
            final_answer,
            ..
        }
        | SurfaceDraft::ExcerptInterrogation {
            scratchpad,
            final_answer,
            ..
        } => vec![scratchpad.text.as_str(), final_answer.text.as_str()],
        SurfaceDraft::FlawSpotter { explanation, .. } => vec![explanation.text.as_str()],
        SurfaceDraft::TeachBack {
            structured_explanation,
            ..
        } => vec![structured_explanation.text.as_str()],
        SurfaceDraft::SandboxExercise { artifact_draft, .. } => vec![artifact_draft.text.as_str()],
    };
    parts
        .into_iter()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub fn view(state: &UiAppState, cx: &mut Cx<UiAppState>) -> El {
    let k = theme::kit();
    let header = components::header::workspace_header(state, &k);
    let body = surfaces::view_surface(state, &k, cx);
    let status = components::status_bar::status_bar(state, &k);

    let mut shell = col()
        .key("workspace-shell")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme::desk_bg())
        .child(header)
        .child(rune::el().w_full().h(1.0).fill(theme::border_subtle()));

    if let Some(mismatch) = state.protocol_mismatch {
        shell = shell.child(components::protocol_mismatch_banner(&k, mismatch));
    }
    if let Some(note) = &state.unsent_answer {
        shell = shell.child(components::unsent_answer_note(note, &k));
    }

    shell = shell
        .child(
            col()
                .key("surface-viewport")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(body),
        )
        .child(rune::el().w_full().h(1.0).fill(theme::border_subtle()))
        .child(status);

    if state.is_paused() {
        shell = shell.child(components::pause_overlay(&k));
    }
    if state.show_shortcut_help {
        shell = shell.child(components::shortcut_help_overlay(&k));
    }
    shell
}

pub fn app_spec() -> AppSpec<UiAppState> {
    AppSpec::<UiAppState> {
        min_size: Some((860.0, 600.0)),
        scenes: &[
            ("prompt_reason", |s| s.set_scene("prompt_reason")),
            ("flaw_spotter", |s| s.set_scene("flaw_spotter")),
            ("teach_back", |s| s.set_scene("teach_back")),
            ("skill_map", |s| s.set_scene("skill_map")),
            ("placement_review", |s| s.set_scene("placement_review")),
            ("debrief", |s| s.set_scene("debrief")),
            ("sandbox_exercise", |s| s.set_scene("sandbox_exercise")),
            ("excerpt_interrogation", |s| {
                s.set_scene("excerpt_interrogation")
            }),
            ("paused", |s| s.set_scene("paused")),
        ],
        setup: Some(|s: &mut UiAppState, waker: rune::Waker| {
            s.transport.set_waker(waker);
        }),
        poll: Some(|s: &mut UiAppState, clock: f64, tx: &mut Tx| s.poll_frame(clock, tx)),
        on_key: Some(shortcuts::handle_key_event),
        ..AppSpec::new(
            "Intersect",
            (1280.0, 800.0),
            UiAppState::from_configured_transport,
            view,
        )
    }
}
