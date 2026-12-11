use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, CodeSpan, Command, ConfidencePct, MasteryLevel,
    SemanticSurface, SessionId, SessionStage, SkillMapNode, SourceId, SourceScope, SubskillId,
    TopicId, TrackPhase, UserSubmission,
};
use intersect_protocol::{
    GetSourceOutlineResult, RequestId, RpcError, SessionSummary, SourceSummary, StartTrackParams,
    TopicSummary,
};
use rune::{AppSpec, Cx, El, TextEdit, Tx};

use crate::components;
use crate::library::LibraryState;
use crate::removal::RemovalState;
use crate::settings::SettingsState;
use crate::shortcuts::{self, PrimaryCommand};
use crate::surfaces;
use crate::theme;
use crate::transport::fixture::{
    FixtureTransport, LauncherFixture, fixture_for_scene, fixture_settings, launcher_fixture,
};
use crate::transport::{
    ConnectionStatus, ResponseError, TransportError, TransportEvent, WorkspaceTransport,
};
use crate::update::{UpdatePhase, UpdateState};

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

/// The study-desk launcher. Every row is a projection of an RPC result; the only local
/// state is list selection, form input, and the latest calm notice.
#[derive(Debug, Clone, Default)]
pub struct LauncherState {
    pub sessions: Vec<SessionSummary>,
    pub captures: Vec<CaptureItem>,
    pub topics: Vec<TopicSummary>,
    pub sources: Vec<SourceSummary>,
    pub selected_sources: Vec<SourceId>,
    /// The topic the learner picked from the list, kept separately from the typed text so a
    /// title shared by two chapters still starts the exact one that was pressed.
    pub selected_topic: Option<TopicId>,
    pub topic_input: TextEdit,
    pub target_level: Option<MasteryLevel>,
    pub focus: usize,
    pub notice: Option<String>,
    pub binding: bool,
    /// Outlines are cached per source so toggling source chips never repeats the RPC.
    pub outline_cache: HashMap<SourceId, GetSourceOutlineResult>,
    pub outline_pending: Option<SourceId>,
    pub outline_failed: BTreeSet<SourceId>,
    /// The sole selected source whose chapter chips are on offer, and the toggled sections.
    pub chapter_source: Option<SourceId>,
    pub selected_chapters: BTreeSet<u32>,
    /// Books whose chapters are listed; the rest show one line.
    pub open_books: BTreeSet<TopicId>,
    pub collapsed: BTreeSet<DeskSection>,
}

/// A list on the Study Desk or its sidebar that folds away under its heading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeskSection {
    Topics,
    Sources,
    Continue,
    Review,
    Captures,
}

impl LauncherState {
    pub fn toggle_book(&mut self, id: &TopicId) {
        if !self.open_books.remove(id) {
            self.open_books.insert(id.clone());
        }
    }

    pub fn toggle_section(&mut self, section: DeskSection) {
        if !self.collapsed.remove(&section) {
            self.collapsed.insert(section);
        }
    }

    fn open_every_book(&mut self) {
        self.open_books = self
            .topics
            .iter()
            .filter(|topic| topic.is_book_container)
            .map(|topic| topic.topic_id.clone())
            .collect();
    }

    pub fn from_fixture(fixture: LauncherFixture) -> Self {
        let chapter_source = if fixture.selected_sources.len() == 1 {
            fixture.selected_sources.first().cloned()
        } else {
            None
        };
        Self {
            sessions: fixture.sessions,
            captures: fixture.captures,
            topics: fixture.topics,
            sources: fixture.sources,
            selected_sources: fixture.selected_sources,
            selected_topic: None,
            topic_input: TextEdit::default(),
            target_level: None,
            focus: 0,
            notice: fixture.notice,
            binding: false,
            outline_cache: fixture
                .outlines
                .into_iter()
                .map(|outline| (outline.source.source_id.clone(), outline))
                .collect(),
            outline_pending: None,
            outline_failed: BTreeSet::new(),
            chapter_source,
            selected_chapters: fixture.selected_chapters,
            open_books: BTreeSet::new(),
            collapsed: BTreeSet::new(),
        }
    }

    /// Toggle a source chip while preserving selection order.
    pub fn toggle_source(&mut self, id: SourceId) {
        if let Some(index) = self
            .selected_sources
            .iter()
            .position(|selected| selected == &id)
        {
            self.selected_sources.remove(index);
        } else {
            self.selected_sources.push(id);
        }
    }

    /// Keep the chapter chooser tied to exactly one selected source. Returns the source whose
    /// outline still has to be fetched, if any.
    pub fn sync_chapter_source(&mut self) -> Option<SourceId> {
        if self.selected_sources.len() != 1 {
            self.chapter_source = None;
            self.selected_chapters.clear();
            return None;
        }
        let id = self.selected_sources[0].clone();
        if self.chapter_source.as_ref() != Some(&id) {
            self.chapter_source = Some(id.clone());
            self.selected_chapters.clear();
        }
        let known = self.outline_cache.contains_key(&id)
            || self.outline_pending.as_ref() == Some(&id)
            || self.outline_failed.contains(&id);
        (!known).then_some(id)
    }

    /// The outline for the sole selected source, once its sections are known.
    pub fn selected_outline(&self) -> Option<&GetSourceOutlineResult> {
        if self.selected_sources.len() != 1 {
            return None;
        }
        let id = &self.selected_sources[0];
        (self.chapter_source.as_ref() == Some(id))
            .then(|| self.outline_cache.get(id))
            .flatten()
    }

    /// The topic id to send, but only while the input still names that topic.
    pub fn selected_topic_id(&self) -> Option<TopicId> {
        let selected = self.selected_topic.as_ref()?;
        let topic = self
            .topics
            .iter()
            .find(|topic| &topic.topic_id == selected)?;
        (self.topic_input.text.trim() == topic.title).then(|| selected.clone())
    }

    pub fn toggle_chapter(&mut self, section_index: u32) {
        if self.chapter_source.is_none() {
            return;
        }
        if !self.selected_chapters.insert(section_index) {
            self.selected_chapters.remove(&section_index);
        }
    }

    /// Row order: sessions, start-track form, quick review, full review, captures.
    pub fn row_count(&self) -> usize {
        self.sessions.len() + 3 + self.captures.len()
    }

    pub fn row(&self, index: usize) -> Option<LauncherRow> {
        let sessions = self.sessions.len();
        if index < sessions {
            Some(LauncherRow::Session(index))
        } else if index == sessions {
            Some(LauncherRow::StartTrack)
        } else if index == sessions + 1 {
            Some(LauncherRow::QuickReview)
        } else if index == sessions + 2 {
            Some(LauncherRow::FullReview)
        } else {
            let capture = index - sessions - 3;
            (capture < self.captures.len()).then_some(LauncherRow::Capture(capture))
        }
    }

    pub fn clamp_focus(&mut self) {
        let count = self.row_count();
        if count == 0 {
            self.focus = 0;
        } else if self.focus >= count {
            self.focus = count - 1;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherRow {
    Session(usize),
    StartTrack,
    QuickReview,
    FullReview,
    Capture(usize),
}

/// The last Skill Map the daemon sent, kept so the sidebar can show the session's progress
/// ring and skill list on every screen, not only while the Skill Map is open.
pub struct SkillSnapshot {
    pub topic_id: Option<TopicId>,
    pub nodes: Vec<SkillMapNode>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PendingSubmission {
    /// A final `SubmitAnswer` is awaiting its RPC response. If a non-header `ViewUpdated`
    /// arrives first, hold `displaced_text` until `Response` confirms acceptance or failure.
    InFlight {
        id: RequestId,
        view_advanced: bool,
        displaced_text: Option<String>,
    },
    /// The daemon accepted the final `SubmitAnswer` (`Response { error: None }`); waiting for
    /// the resulting non-header `ViewUpdated` so the submitted draft is not kept as unsent.
    Accepted,
}

fn is_final_submission(cmd: &Command) -> bool {
    matches!(
        cmd,
        Command::SubmitAnswer { submission }
            if !matches!(
                submission,
                UserSubmission::SandboxExercise {
                    submit_final: false,
                    ..
                }
            )
    )
}

pub struct UiAppState {
    pub active_view: Option<ActiveWorkspaceView>,
    pub view_revision: u64,
    pub last_view_seq: Option<u64>,
    pub draft: SurfaceDraft,
    pub unsent_answer: Option<UnsentAnswer>,
    pub pending_request: Option<RequestId>,
    pending_submission: Option<PendingSubmission>,
    pub session_busy: bool,
    /// Whole seconds the session has been busy, as shown beside the thinking label.
    pub busy_secs: u64,
    busy_since: Option<f64>,
    /// Why the session's last step failed, until it is retried or the session is left.
    pub session_error: Option<String>,
    pub protocol_mismatch: Option<ProtocolMismatchInfo>,
    pub launcher: LauncherState,
    /// The provider and model line on the Study Desk and its panel.
    pub settings: SettingsState,
    /// Adding sources, planning books and quick capture on the Study Desk.
    pub library: LibraryState,
    /// The open "…" row menu and the delete or start-over confirm card.
    pub removal: RemovalState,
    /// Newer versions of the installed app.
    pub update: UpdateState,
    pub bound_session: Option<SessionId>,
    pub connection: ConnectionStatus,
    pub last_error: Option<String>,
    pub validation_error: Option<String>,
    pub show_shortcut_help: bool,
    /// UI-only: the sidebar is shown (Cmd+backslash and its toggle button collapse it).
    pub sidebar_open: bool,
    /// UI-only: the answer card's Scratchpad chip is on (its field sits beside the answer).
    /// Reset when the view revision changes and by `set_scene`.
    pub scratchpad_open: bool,
    /// UI-only: the Skill Map's "Show prerequisites" chip is expanded. Kept across views so
    /// the choice sticks; reset by `set_scene`.
    pub prerequisites_open: bool,
    /// Renders the design-system gallery instead of a surface (the `ds_gallery` scene).
    pub ds_gallery: bool,
    /// Renders the Markdown gallery instead of a surface (the `markdown_gallery` scene).
    pub markdown_gallery: bool,
    /// Wakes the view when display math finishes rendering off-thread (`rune_kit::math`).
    pub math: rune_kit::math::Client,
    /// The last Skill Map seen; the sidebar uses it while its topic is the active one.
    pub skill_snapshot: Option<SkillSnapshot>,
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
            pending_submission: None,
            session_busy: false,
            busy_secs: 0,
            busy_since: None,
            session_error: None,
            protocol_mismatch: None,
            launcher: LauncherState::default(),
            settings: SettingsState::default(),
            library: LibraryState::default(),
            removal: RemovalState::default(),
            update: UpdateState::default(),
            bound_session: None,
            connection,
            last_error: None,
            validation_error: None,
            show_shortcut_help: false,
            sidebar_open: true,
            scratchpad_open: false,
            prerequisites_open: false,
            ds_gallery: false,
            markdown_gallery: false,
            math: rune_kit::math::Client::default(),
            skill_snapshot: None,
            transport,
            last_clock: None,
        };
        // Drain any immediately available initial fixture view so frame 0 has content.
        while let Some(ev) = state.transport.try_recv() {
            state.apply_transport_event(ev);
        }
        if state.active_view.is_none() {
            state.refresh_launcher();
            while let Some(ev) = state.transport.try_recv() {
                state.apply_transport_event(ev);
            }
        }
        state
    }

    pub fn from_configured_transport() -> Self {
        Self::new(take_initial_transport())
    }

    /// Replace the active view directly with a named fixture scene (for Rune `--scene`).
    pub fn set_scene(&mut self, name: &str) {
        self.connection = ConnectionStatus::Fixture;
        self.session_busy = false;
        self.session_error = None;
        self.last_error = None;
        self.validation_error = None;
        self.unsent_answer = None;
        self.pending_submission = None;
        self.show_shortcut_help = false;
        self.settings.open = false;
        self.settings.error = None;
        self.settings.applied = false;
        self.settings.picker = None;
        self.settings.key_entry = Default::default();
        self.removal = RemovalState::default();
        self.update = UpdateState::default();
        self.sidebar_open = true;
        self.scratchpad_open = false;
        self.prerequisites_open = false;
        self.ds_gallery = false;
        self.markdown_gallery = false;
        self.skill_snapshot = None;
        self.draft = SurfaceDraft::None;
        self.last_view_seq = None;
        if let Some(fixture) = launcher_fixture(name) {
            self.active_view = None;
            self.last_view_seq = None;
            self.bound_session = None;
            self.draft = SurfaceDraft::None;
            self.unsent_answer = None;
            self.launcher = LauncherState::from_fixture(fixture);
            self.library = LibraryState::default();
            self.settings = SettingsState::default();
            self.settings_loaded(fixture_settings());
            return;
        }
        let view = fixture_for_scene(name);
        self.apply_transport_event(TransportEvent::ViewUpdated {
            view,
            is_header_only: false,
            view_seq: 1,
        });
    }

    /// `CurriculumMapping` with the daemon busy, before any learner input is possible.
    pub fn scene_mapping_busy(&mut self) {
        self.set_scene("mapping_busy");
        self.session_busy = true;
        self.busy_secs = 42;
    }

    /// `CurriculumMapping` after the model call failed.
    pub fn scene_mapping_failed(&mut self) {
        self.set_scene("mapping_busy");
        self.session_error =
            Some("agy did not answer within 180 seconds. Check that it is signed in.".to_owned());
    }

    /// A final-assessment item with a real draft, evaluated by the daemon.
    pub fn scene_evaluating(&mut self) {
        self.set_scene("evaluating");
        if let SurfaceDraft::PromptAndReason { final_answer, .. } = &mut self.draft {
            *final_answer = TextEdit::new(
                "A leader may commit an entry from an earlier term only after it has committed an entry from its own term, which proves a majority already replicated the earlier one.",
            );
        }
        self.session_busy = true;
        self.busy_secs = 12;
    }

    /// A draft displaced onto a new surface by a `StaleView` response.
    pub fn scene_stale_view_note(&mut self) {
        self.set_scene("prompt_reason");
        if let SurfaceDraft::PromptAndReason { final_answer, .. } = &mut self.draft {
            *final_answer = TextEdit::new(
                "My unsent answer: the borrow lives until its last use, so the push after the read is fine.",
            );
        }
        self.apply_transport_event(TransportEvent::ViewUpdated {
            view: fixture_for_scene("teach_back"),
            is_header_only: false,
            view_seq: self.last_view_seq.unwrap_or(0).wrapping_add(1),
        });
        self.last_error = Some("The view moved on. Your unsent answer is kept below.".to_owned());
    }

    /// An open session while the daemon is unreachable. The draft stays visible.
    pub fn scene_reconnecting(&mut self) {
        self.set_scene("prompt_reason");
        if let SurfaceDraft::PromptAndReason { final_answer, .. } = &mut self.draft {
            *final_answer =
                TextEdit::new("Draft kept while the daemon reconnects. Nothing is lost.");
        }
        self.connection = ConnectionStatus::Reconnecting {
            attempt: 3,
            delay_ms: 2000,
        };
        self.last_error = None;
    }

    pub fn awaiting_response(&self) -> bool {
        self.pending_request.is_some()
    }

    /// Learner input is paused, already in flight, or waiting for the daemon.
    pub fn input_disabled(&self) -> bool {
        self.awaiting_response() || self.is_paused() || !self.transport_ready()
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

    pub fn toggle_sidebar(&mut self) {
        self.sidebar_open = !self.sidebar_open;
    }

    pub fn toggle_scratchpad(&mut self) {
        self.scratchpad_open = !self.scratchpad_open;
    }

    pub fn toggle_prerequisites(&mut self) {
        self.prerequisites_open = !self.prerequisites_open;
    }

    pub fn dismiss_unsent_answer(&mut self) {
        self.unsent_answer = None;
    }

    pub fn shows_launcher(&self) -> bool {
        self.active_view.is_none()
    }

    pub fn launcher_focus_next(&mut self) {
        let count = self.launcher.row_count();
        if count > 0 {
            self.launcher.focus = (self.launcher.focus + 1) % count;
        }
    }

    pub fn launcher_focus_prev(&mut self) {
        let count = self.launcher.row_count();
        if count > 0 {
            self.launcher.focus = if self.launcher.focus == 0 {
                count - 1
            } else {
                self.launcher.focus - 1
            };
        }
    }

    pub fn activate_launcher_row(&mut self) {
        if self.launcher.binding || self.session_busy || !self.dispatch_enabled() {
            return;
        }
        let Some(row) = self.launcher.row(self.launcher.focus) else {
            return;
        };
        match row {
            LauncherRow::Session(index) => self.resume_launcher_session(index),
            LauncherRow::StartTrack => self.start_track_from_form(),
            LauncherRow::QuickReview => self.start_review(true),
            LauncherRow::FullReview => self.start_review(false),
            LauncherRow::Capture(index) => {
                if let Some(capture) = self.launcher.captures.get(index) {
                    let capture_id = capture.id.clone();
                    self.start_track_from_capture(capture_id);
                }
            }
        }
    }

    /// Toggle one ingested source in the new-track form.
    pub fn toggle_launcher_source(&mut self, id: SourceId) {
        self.launcher.toggle_source(id);
        self.request_launcher_outline();
    }

    /// Forget outline requests tied to a connection that no longer exists. The next
    /// `Connected` transition re-requests the sole selected source's outline.
    fn clear_launcher_outline_requests(&mut self) {
        self.launcher.outline_pending = None;
        self.launcher.outline_failed.clear();
    }

    /// Ask the daemon for the sole selected source's outline once, and cache the answer.
    fn request_launcher_outline(&mut self) {
        let Some(id) = self.launcher.sync_chapter_source() else {
            return;
        };
        self.launcher.outline_pending = Some(id.clone());
        if self.transport.get_source_outline(id.clone()).is_err() {
            self.launcher.outline_pending = None;
            self.launcher.outline_failed.insert(id);
        }
    }

    /// Toggle one chapter chip of the sole selected source.
    pub fn toggle_launcher_chapter(&mut self, section_index: u32) {
        self.launcher.toggle_chapter(section_index);
    }

    /// Start the exact topic the learner pressed. Two chapters may share a title, so the id
    /// travels separately from the display text.
    pub fn start_track_from_topic(&mut self, index: usize) {
        let Some(topic) = self.launcher.topics.get(index) else {
            return;
        };
        if topic.is_book_container {
            return;
        }
        self.launcher.selected_topic = Some(topic.topic_id.clone());
        self.launcher.topic_input = TextEdit::new(topic.title.clone());
        self.start_track_from_form();
    }

    pub fn start_track_from_form(&mut self) {
        if self.launcher.binding || !self.can_launch() {
            return;
        }
        let topic = self.launcher.topic_input.text.trim().to_owned();
        if topic.is_empty() {
            self.launcher.notice = Some("Enter a topic to start a mastery track.".to_owned());
            return;
        }
        let source_ids = self.launcher.selected_sources.clone();
        let source_scopes = match (&self.launcher.chapter_source, source_ids.as_slice()) {
            (Some(chapter_source), [only])
                if chapter_source == only && !self.launcher.selected_chapters.is_empty() =>
            {
                vec![SourceScope {
                    source_id: only.clone(),
                    source_content_hash: String::new(),
                    section_indices: self.launcher.selected_chapters.iter().copied().collect(),
                    page_start: None,
                    page_end: None,
                }]
            }
            _ => Vec::new(),
        };
        let params = StartTrackParams {
            topic: Some(topic),
            capture_id: None,
            target_level: self.launcher.target_level,
            ambiguous: false,
            source_ids,
            topic_id: self.launcher.selected_topic_id(),
            source_scopes,
            parent_topic: None,
        };
        let result = self.transport.start_track(params);
        self.begin_request(result);
    }

    pub fn start_track_from_capture(&mut self, capture_id: CaptureId) {
        if self.launcher.binding || !self.can_launch() {
            return;
        }
        let params = StartTrackParams {
            topic: None,
            capture_id: Some(capture_id),
            target_level: self.launcher.target_level,
            ambiguous: false,
            source_ids: Vec::new(),
            topic_id: None,
            source_scopes: Vec::new(),
            parent_topic: None,
        };
        let result = self.transport.start_track(params);
        self.begin_request(result);
    }

    pub fn start_review(&mut self, quick: bool) {
        if self.launcher.binding || !self.can_launch() {
            return;
        }
        let result = self.transport.start_review(quick);
        self.begin_request(result);
    }

    /// Resume a launcher row through the single `resume_session` call. The daemon makes this
    /// idempotent for open sessions, unpauses a paused one, and pushes a full snapshot.
    fn resume_launcher_session(&mut self, index: usize) {
        if self.launcher.binding || !self.can_launch() {
            return;
        }
        let Some(summary) = self.launcher.sessions.get(index).cloned() else {
            return;
        };
        let result = self.transport.resume_session(Some(summary.session_id));
        self.begin_request(result);
    }

    /// Unbind without pausing. The daemon keeps the session resumable from the list.
    pub fn return_to_launcher(&mut self) {
        if !self.transport_ready() {
            self.last_error =
                Some("Waiting for the daemon connection — your draft is kept.".to_owned());
            return;
        }
        match self.transport.detach_session() {
            Ok(_) => {
                self.launcher.binding = true;
                self.last_error = None;
            }
            Err(error) => self.last_error = Some(error.to_string()),
        }
    }

    pub fn set_launcher_target_level(&mut self, level: Option<MasteryLevel>) {
        self.launcher.target_level = level;
    }

    fn can_launch(&mut self) -> bool {
        if self.session_busy {
            return false;
        }
        if !self.transport_ready() {
            self.launcher.notice =
                Some("Waiting for the daemon connection — your work is kept.".to_owned());
            return false;
        }
        true
    }

    fn begin_request(&mut self, result: Result<RequestId, TransportError>) {
        match result {
            Ok(_) => {
                self.launcher.binding = true;
                self.launcher.notice = None;
                self.last_error = None;
            }
            Err(error) => {
                self.launcher.binding = false;
                self.last_error = Some(error.to_string());
            }
        }
    }

    /// Run the step that failed again. Resuming an open session does exactly that; the status
    /// the daemon sends back clears the error.
    pub fn retry_session(&mut self) {
        if self.launcher.binding || !self.transport_ready() || !self.dispatch_enabled() {
            return;
        }
        let Some(session_id) = self.bound_session.clone() else {
            return;
        };
        self.last_error = None;
        match self.transport.resume_session(Some(session_id)) {
            Ok(_) => self.launcher.binding = true,
            Err(error) => self.last_error = Some(error.to_string()),
        }
    }

    pub(crate) fn refresh_launcher(&mut self) {
        if !self.transport_ready() {
            return;
        }
        let _ = self.transport.list_sessions();
        let _ = self.transport.list_captures();
        let _ = self.transport.list_topics();
        let _ = self.transport.list_sources();
        let _ = self.transport.get_settings();
    }

    pub(crate) fn show_launcher(&mut self) {
        if !matches!(self.pending_submission, Some(PendingSubmission::Accepted)) {
            self.keep_draft_as_note();
        }
        self.clear_pending_submission();
        self.active_view = None;
        self.last_view_seq = None;
        self.draft = SurfaceDraft::None;
        self.bound_session = None;
        self.pending_request = None;
        self.launcher.binding = false;
        self.launcher.notice = None;
        self.launcher.focus = 0;
        self.session_busy = false;
        self.session_error = None;
        self.refresh_launcher();
    }

    /// The engine rejects pause in `Completed`; its controls are hidden there.
    pub fn can_pause(&self) -> bool {
        self.active_view
            .as_ref()
            .is_some_and(|view| view.header.phase != TrackPhase::Completed)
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
        self.active_view
            .as_ref()
            .is_some_and(|v| v.header.phase == TrackPhase::DeepStudySession)
    }

    pub fn can_adjust_difficulty(&self) -> bool {
        self.active_view.as_ref().is_some_and(|v| {
            matches!(
                v.header.phase,
                TrackPhase::Diagnostic | TrackPhase::DeepStudySession
            )
        })
    }

    /// Whether the difficulty buttons take a press now. A model call in progress already has
    /// its difficulty, and the daemon refuses commands until it ends.
    pub fn difficulty_ready(&self) -> bool {
        self.can_adjust_difficulty() && !self.input_disabled() && !self.session_busy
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
                if !is_header_only
                    && let SemanticSurface::SkillMapSurface { nodes, .. } = &view.surface
                {
                    self.skill_snapshot = Some(SkillSnapshot {
                        topic_id: view.header.topic_id.clone(),
                        nodes: nodes.clone(),
                    });
                }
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
                // A non-final `Run Tests` echoes the same sandbox exercise with new runner
                // output. That is not a turn transition: keep the learner's edited draft and
                // confidence in place, and never treat the just-run code as an unsent answer.
                let same_sandbox = match (
                    self.active_view.as_ref().map(|current| &current.surface),
                    &view.surface,
                ) {
                    (
                        Some(SemanticSurface::SandboxExerciseSurface {
                            exercise_prompt: previous_prompt,
                            language: previous_language,
                            test_specs: previous_specs,
                            ..
                        }),
                        SemanticSurface::SandboxExerciseSurface {
                            exercise_prompt,
                            language,
                            test_specs,
                            ..
                        },
                    ) => {
                        previous_prompt == exercise_prompt
                            && previous_language == language
                            && previous_specs == test_specs
                    }
                    _ => false,
                };
                if same_sandbox {
                    if !matches!(self.draft, SurfaceDraft::SandboxExercise { .. }) {
                        self.draft = seed_draft_for_surface(&view.surface);
                    }
                    self.view_revision = self.view_revision.wrapping_add(1);
                    self.validation_error = None;
                    self.active_view = Some(view);
                    self.launcher.binding = false;
                    self.launcher.notice = None;
                    return;
                }
                match &mut self.pending_submission {
                    Some(PendingSubmission::Accepted) => {
                        self.pending_submission = None;
                    }
                    Some(PendingSubmission::InFlight {
                        view_advanced,
                        displaced_text,
                        ..
                    }) => {
                        *view_advanced = true;
                        if displaced_text.is_none() {
                            let text = draft_text(&self.draft);
                            if !text.is_empty() {
                                *displaced_text = Some(text);
                            }
                        }
                    }
                    None => {
                        self.keep_draft_as_note();
                    }
                }
                self.view_revision = self.view_revision.wrapping_add(1);
                self.scratchpad_open = false;
                self.draft = seed_draft_for_surface(&view.surface);
                self.validation_error = None;
                self.active_view = Some(view);
                self.launcher.binding = false;
                self.launcher.notice = None;
            }
            TransportEvent::SessionStatus { busy, error, .. } => {
                self.session_busy = busy;
                if !busy
                    && error.is_some()
                    && matches!(self.pending_submission, Some(PendingSubmission::Accepted))
                {
                    self.pending_submission = None;
                }
                self.session_error = error;
            }
            TransportEvent::Response { id, error } => {
                if self.pending_request.as_ref() == Some(&id) {
                    self.pending_request = None;
                    let submitted = match &self.pending_submission {
                        Some(PendingSubmission::InFlight { id: req_id, .. }) if req_id == &id => {
                            self.pending_submission.take()
                        }
                        _ => None,
                    };
                    match (error, submitted) {
                        (
                            None,
                            Some(PendingSubmission::InFlight {
                                view_advanced: false,
                                ..
                            }),
                        ) => {
                            self.pending_submission = Some(PendingSubmission::Accepted);
                        }
                        (None, _) => {}
                        (Some(error), submitted) => {
                            self.apply_response_error(error);
                            if let Some(PendingSubmission::InFlight {
                                displaced_text: Some(text),
                                ..
                            }) = submitted
                            {
                                self.unsent_answer = Some(UnsentAnswer { text });
                            }
                        }
                    }
                }
            }
            TransportEvent::SessionsListed(listed) => {
                self.launcher.sessions = listed.sessions;
                self.launcher.clamp_focus();
            }
            TransportEvent::CapturesListed(listed) => {
                self.launcher.captures = listed.captures;
                self.launcher.clamp_focus();
            }
            TransportEvent::TopicsListed(listed) => {
                self.launcher.topics = listed.topics;
            }
            TransportEvent::SourcesListed(listed) => {
                self.launcher.sources = listed.sources;
                self.launcher.selected_sources.retain(|selected| {
                    self.launcher
                        .sources
                        .iter()
                        .any(|s| &s.source_id == selected)
                });
                self.request_launcher_outline();
            }
            TransportEvent::SourceOutlineLoaded(outline) => {
                let id = outline.source.source_id.clone();
                if self.launcher.outline_pending.as_ref() == Some(&id) {
                    self.launcher.outline_pending = None;
                }
                self.launcher.outline_cache.insert(id, outline);
            }
            TransportEvent::SourceOutlineUnavailable(source_id) => {
                if self.launcher.outline_pending.as_ref() == Some(&source_id) {
                    self.launcher.outline_pending = None;
                }
                self.launcher.outline_failed.insert(source_id);
            }
            TransportEvent::SettingsLoaded(result) => self.settings_loaded(result),
            TransportEvent::SettingsUpdated(result) => self.settings_updated(result),
            TransportEvent::SettingsUpdateFailed(error) => self.settings_update_failed(&error),
            TransportEvent::ModelsListed(result) => self.models_listed(result),
            TransportEvent::ModelsUnavailable(provider) => self.models_unavailable(&provider),
            TransportEvent::ApiKeySaved(result) => self.api_key_saved(result),
            TransportEvent::ApiKeyFailed(error) => self.api_key_failed(&error),
            TransportEvent::SettingsUnavailable => self.settings.current = None,
            TransportEvent::SourceIngested(result) => self.source_ingested(result),
            TransportEvent::SourceIngestFailed(error) => self.source_ingest_failed(&error),
            TransportEvent::BookPlanned(result) => self.book_planned(result),
            TransportEvent::BookPlanFailed(error) => self.book_plan_failed(&error),
            TransportEvent::CaptureCreated(result) => self.capture_created(result),
            TransportEvent::CaptureFailed(error) => self.capture_failed(&error),
            TransportEvent::VaultRebuilt(result) => self.vault_rebuilt(result),
            TransportEvent::EmbeddingsBackfilled(result) => self.embeddings_backfilled(result),
            TransportEvent::MaintenanceFailed { error, .. } => self.maintenance_failed(&error),
            TransportEvent::RemovalPreviewed(preview) => self.removal_previewed(preview),
            TransportEvent::RemovalPreviewFailed(error) => self.removal_preview_failed(&error),
            TransportEvent::RemovalDone(result) => self.removal_done(result),
            TransportEvent::RemovalFailed(error) => self.removal_failed(&error),
            TransportEvent::SessionClosed(params) => self.session_closed(params),
            TransportEvent::SessionBound(accepted) => {
                self.bound_session = Some(accepted.session_id);
                self.launcher.binding = false;
                self.launcher.notice = None;
                self.launcher.topic_input = TextEdit::default();
                self.launcher.selected_topic = None;
                self.launcher.selected_sources.clear();
                self.launcher.selected_chapters.clear();
                self.launcher.chapter_source = None;
                self.launcher.outline_pending = None;
            }
            TransportEvent::SessionDetached(_) => self.show_launcher(),
            TransportEvent::RequestFailed(error) => {
                self.launcher.binding = false;
                self.apply_response_error(error);
            }
            TransportEvent::ProtocolMismatch {
                client_version,
                server_version,
            } => {
                self.pending_request = None;
                self.clear_pending_submission();
                self.session_busy = false;
                self.protocol_mismatch = Some(ProtocolMismatchInfo {
                    client_version,
                    server_version,
                });
            }
            TransportEvent::ConnectionChanged(status) => {
                match &status {
                    ConnectionStatus::Disconnected { .. }
                    | ConnectionStatus::Reconnecting { .. } => {
                        self.pending_request = None;
                        self.clear_pending_submission();
                        self.session_busy = false;
                        self.launcher.binding = false;
                        // The connection indicator carries the calm status; the raw reason is logged.
                        self.last_error = None;
                        self.clear_launcher_outline_requests();
                    }
                    ConnectionStatus::Connected => {
                        self.last_error = None;
                        self.clear_launcher_outline_requests();
                    }
                    ConnectionStatus::Connecting | ConnectionStatus::Fixture => {}
                }
                self.connection = status;
                if self.connection == ConnectionStatus::Connected {
                    if self.active_view.is_none() {
                        self.refresh_launcher();
                    }
                    // A dropped outline request is gone with the old connection. Retry it now
                    // that the daemon answers again.
                    self.request_launcher_outline();
                }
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
                    self.show_launcher();
                }
                RpcError::NothingDue => {
                    let message = "Nothing is due for review.";
                    self.last_error = Some(message.to_owned());
                    self.launcher.notice = Some(message.to_owned());
                    self.launcher.binding = false;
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

    fn clear_pending_submission(&mut self) {
        if let Some(PendingSubmission::InFlight {
            displaced_text: Some(text),
            ..
        }) = self.pending_submission.take()
        {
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
        let final_submission = is_final_submission(&cmd);
        match self.transport.dispatch(cmd) {
            Ok(id) => {
                self.pending_request = Some(id.clone());
                self.pending_submission = final_submission.then_some(PendingSubmission::InFlight {
                    id,
                    view_advanced: false,
                    displaced_text: None,
                });
            }
            Err(err) => {
                self.pending_request = None;
                self.pending_submission = None;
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
            confidence_pct: pct,
        } = &self.draft
        else {
            return;
        };
        if artifact_draft.text.trim().is_empty() {
            self.validation_error =
                Some("Artifact code cannot be empty before running tests.".to_owned());
            return;
        }
        let submission = UserSubmission::SandboxExercise {
            submitted_artifact: artifact_draft.text.clone(),
            submit_final: false,
            confidence_pct: confidence_pct(*pct),
        };
        self.dispatch_command(Command::SubmitAnswer { submission });
    }

    /// Submit through the active table row. Buttons on answer surfaces call this.
    pub fn submit_active_surface(&mut self) {
        self.run_primary_action();
    }

    /// Run the active table row's `Cmd+Enter` action.
    pub fn run_primary_action(&mut self) {
        let Some(row) = shortcuts::primary_action_row(self) else {
            return;
        };
        self.apply_primary_command(row.primary);
    }

    /// Run the active table row's `Cmd+Shift+Enter` action.
    pub fn run_secondary_action(&mut self) {
        let Some((command, _)) = shortcuts::primary_action_row(self).and_then(|row| row.secondary)
        else {
            return;
        };
        self.apply_primary_command(command);
    }

    /// Execute one primary-action table command. A paused session or an in-flight request
    /// never starts another one, matching the shortcut router's guards.
    pub fn apply_primary_command(&mut self, command: PrimaryCommand) {
        match command {
            PrimaryCommand::ActivateLauncherRow => self.activate_launcher_row(),
            PrimaryCommand::ReturnToLauncher => self.return_to_launcher(),
            _ => {
                if self.is_paused() || self.awaiting_response() {
                    return;
                }
                match command {
                    PrimaryCommand::ConfirmIntent { mastery_track } => {
                        self.confirm_intent(mastery_track)
                    }
                    PrimaryCommand::SubmitAnswer => self.submit_answer(false),
                    PrimaryCommand::SubmitFinal => self.submit_answer(true),
                    PrimaryCommand::RunTests => self.run_sandbox_tests(),
                    PrimaryCommand::ConfirmPlacement => self.confirm_placement(),
                    PrimaryCommand::ReturnToStudy => self.dispatch_command(Command::ReturnToStudy),
                    PrimaryCommand::StartNextBlock => {
                        self.dispatch_command(Command::StartNextBlock)
                    }
                    PrimaryCommand::EndBlock => self.dispatch_command(Command::EndBlock),
                    PrimaryCommand::ActivateLauncherRow | PrimaryCommand::ReturnToLauncher => {
                        unreachable!("handled before the guard")
                    }
                }
            }
        }
    }

    /// Confirm the intent guard's two outcomes. Never sends `SubmitAnswer`.
    pub fn confirm_intent(&mut self, mastery_track: bool) {
        let in_intent_guard = self
            .active_view
            .as_ref()
            .is_some_and(|view| view.header.phase == TrackPhase::IntentGuard);
        if !in_intent_guard
            || self.is_paused()
            || self.awaiting_response()
            || !self.dispatch_enabled()
        {
            return;
        }
        self.dispatch_command(Command::ConfirmIntent { mastery_track });
    }

    /// Confirm the placement focus. An override is sent only when the learner selected a
    /// different subskill than the daemon proposed.
    pub fn confirm_placement(&mut self) {
        if self.is_paused() || self.awaiting_response() || !self.dispatch_enabled() {
            return;
        }
        let Some(view) = &self.active_view else {
            return;
        };
        let SemanticSurface::SkillMapSurface { proposed_focus, .. } = &view.surface else {
            return;
        };
        let proposed_focus = proposed_focus.clone();
        let selected = match &self.draft {
            SurfaceDraft::SkillMap { selected_subskill } => selected_subskill.clone(),
            _ => None,
        };
        let override_focus =
            selected.filter(|selection| Some(selection) != proposed_focus.as_ref());
        self.dispatch_command(Command::ConfirmPlacement { override_focus });
    }

    /// Submit the active answer surface. The primary-action table decides which surface is
    /// active; this method only builds the submission and runs the syntactic validation.
    fn submit_answer(&mut self, submit_final_for_sandbox: bool) {
        if self.is_paused() || self.awaiting_response() || !self.dispatch_enabled() {
            return;
        }
        let Some(view) = &self.active_view else {
            return;
        };
        let submission = match (&view.surface, &self.draft) {
            (
                SemanticSurface::PromptAndReasonSurface { .. },
                SurfaceDraft::PromptAndReason {
                    scratchpad,
                    final_answer,
                    confidence_pct: pct,
                    ..
                },
            ) => {
                if final_answer.text.trim().is_empty() {
                    self.validation_error =
                        Some("Enter a final answer before submitting.".to_owned());
                    return;
                }
                UserSubmission::PromptAndReason {
                    reasoning_scratchpad: scratchpad.text.clone(),
                    final_answer: final_answer.text.clone(),
                    confidence_pct: confidence_pct(*pct),
                }
            }
            (
                SemanticSurface::FlawSpotterSurface { .. },
                SurfaceDraft::FlawSpotter {
                    selected_lines,
                    explanation,
                    confidence_pct: pct,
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
                UserSubmission::FlawSpotter {
                    selected_spans: coalesce_line_spans(selected_lines),
                    explanation: explanation.text.clone(),
                    confidence_pct: confidence_pct(*pct),
                }
            }
            (
                SemanticSurface::TeachBackSurface { .. },
                SurfaceDraft::TeachBack {
                    structured_explanation,
                    confidence_pct: pct,
                },
            ) => {
                if structured_explanation.text.trim().is_empty() {
                    self.validation_error =
                        Some("Write your structured explanation before submitting.".to_owned());
                    return;
                }
                UserSubmission::TeachBack {
                    structured_explanation: structured_explanation.text.clone(),
                    confidence_pct: confidence_pct(*pct),
                }
            }
            (
                SemanticSurface::SandboxExerciseSurface { .. },
                SurfaceDraft::SandboxExercise {
                    artifact_draft,
                    confidence_pct: pct,
                },
            ) => {
                if artifact_draft.text.trim().is_empty() {
                    self.validation_error =
                        Some("Write your solution before submitting.".to_owned());
                    return;
                }
                UserSubmission::SandboxExercise {
                    submitted_artifact: artifact_draft.text.clone(),
                    submit_final: submit_final_for_sandbox,
                    confidence_pct: confidence_pct(*pct),
                }
            }
            (
                SemanticSurface::ExcerptInterrogationSurface { .. },
                SurfaceDraft::ExcerptInterrogation {
                    scratchpad,
                    final_answer,
                    confidence_pct: pct,
                },
            ) => {
                if final_answer.text.trim().is_empty() {
                    self.validation_error =
                        Some("Enter a final answer before submitting.".to_owned());
                    return;
                }
                UserSubmission::ExcerptInterrogation {
                    reasoning_scratchpad: scratchpad.text.clone(),
                    final_answer: final_answer.text.clone(),
                    confidence_pct: confidence_pct(*pct),
                }
            }
            _ => return,
        };
        self.dispatch_command(Command::SubmitAnswer { submission });
    }

    pub(crate) fn has_draft(&self) -> bool {
        !draft_text(&self.draft).is_empty()
    }

    pub fn poll_frame(&mut self, clock: f64, tx: &mut Tx) -> bool {
        let mut changed = self.poll_update(tx);
        while let Some(ev) = self.transport.try_recv() {
            self.apply_transport_event(ev);
            changed = true;
        }

        let dt = match self.last_clock {
            Some(prev) if clock >= prev => clock - prev,
            _ => 0.0,
        };
        self.last_clock = Some(clock);

        if self.session_busy {
            let waited = clock - *self.busy_since.get_or_insert(clock);
            let secs = waited.max(0.0) as u64;
            changed |= secs != self.busy_secs;
            self.busy_secs = secs;
            tx.wake_after(Duration::from_secs(1));
        } else {
            self.busy_since = None;
            self.busy_secs = 0;
        }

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

fn confidence_pct(pct: u8) -> ConfidencePct {
    ConfidencePct::new(pct.min(100)).expect("clamped confidence_pct is always <= 100")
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
    if state.ds_gallery {
        return components::ds::gallery(&k);
    }
    if state.markdown_gallery {
        return components::ds::markdown_gallery(&k);
    }
    let titlebar_inset = cx.titlebar_inset();
    let surface = surfaces::view_surface(state, &k, cx);
    components::shell::workspace(state, surface, &k, titlebar_inset)
}

pub fn app_spec() -> AppSpec<UiAppState> {
    AppSpec::<UiAppState> {
        min_size: Some((860.0, 600.0)),
        families: theme::FONT_FAMILIES,
        scenes: &[
            ("prompt_reason", |s| s.set_scene("prompt_reason")),
            ("flaw_spotter", |s| s.set_scene("flaw_spotter")),
            ("teach_back", |s| s.set_scene("teach_back")),
            ("feedback", |s| s.set_scene("feedback")),
            ("skill_map", |s| s.set_scene("skill_map")),
            ("skill_map_large", |s| s.set_scene("skill_map_large")),
            ("skill_map_prerequisites", |s| {
                s.set_scene("skill_map");
                s.prerequisites_open = true;
            }),
            ("placement_review", |s| s.set_scene("placement_review")),
            ("debrief", |s| s.set_scene("debrief")),
            ("sandbox_exercise", |s| s.set_scene("sandbox_exercise")),
            ("excerpt_interrogation", |s| {
                s.set_scene("excerpt_interrogation")
            }),
            ("paused", |s| s.set_scene("paused")),
            ("intent_guard", |s| s.set_scene("intent_guard")),
            ("shortcut_help", |s| {
                s.set_scene("prompt_reason");
                s.show_shortcut_help = true;
            }),
            ("mapping_busy", |s| s.scene_mapping_busy()),
            ("mapping_failed", |s| s.scene_mapping_failed()),
            ("evaluating", |s| s.scene_evaluating()),
            ("math", |s| s.set_scene("math")),
            ("quick_exit_debrief", |s| s.set_scene("quick_exit_debrief")),
            ("stale_view_note", |s| s.scene_stale_view_note()),
            ("reconnecting", |s| s.scene_reconnecting()),
            ("launcher", |s| s.set_scene("launcher")),
            ("launcher_empty", |s| s.set_scene("launcher_empty")),
            ("launcher_many_chapters", |s| {
                s.set_scene("launcher_many_chapters")
            }),
            ("launcher_open_book", |s| {
                s.set_scene("launcher_many_chapters");
                s.launcher.open_every_book();
            }),
            ("launcher_long_list", |s| s.set_scene("launcher_long_list")),
            ("launcher_connecting", |s| {
                s.set_scene("launcher_connecting");
                s.connection = ConnectionStatus::Connecting;
            }),
            ("launcher_nothing_due", |s| {
                s.set_scene("launcher_nothing_due")
            }),
            ("launcher_settings", |s| {
                s.set_scene("launcher");
                s.open_settings();
            }),
            ("launcher_model_picker", |s| {
                s.set_scene("launcher");
                let mut settings = fixture_settings();
                for provider in &mut settings.providers {
                    if provider.id == "agy" {
                        provider.available = true;
                        provider.unavailable_reason = None;
                    }
                }
                settings.default_provider = "agy".to_owned();
                settings.models.tutor = "gemini-4-neon".to_owned();
                settings.models.architect = "claude-opus-5-5".to_owned();
                settings.models.author = "gemini-4-hydrogen".to_owned();
                settings.models.extractor = String::new();
                s.settings_loaded(settings);
                s.open_settings();
                while let Some(event) = s.transport.try_recv() {
                    s.apply_transport_event(event);
                }
                s.toggle_model_picker(crate::settings::Job::Tutor);
            }),
            ("launcher_api_key", |s| {
                s.set_scene("launcher");
                s.open_settings();
                s.open_key_entry("anthropic");
            }),
            ("launcher_one_model", |s| {
                // Every job on one model: the Study Desk line names it without "+ helpers".
                s.set_scene("launcher");
                let mut settings = fixture_settings();
                let tutor = settings.models.tutor.clone();
                settings.models.architect = tutor.clone();
                settings.models.author = tutor.clone();
                settings.models.extractor = tutor;
                s.settings_loaded(settings);
            }),
            ("launcher_add_source", |s| {
                s.set_scene("launcher_add_source");
            }),
            ("launcher_settings_maintenance", |s| {
                s.set_scene("launcher_settings_maintenance");
                s.open_settings();
                s.vault_rebuilt(intersect_protocol::RebuildVaultResult {
                    topics: 2,
                    subskills: 10,
                    dag_edges: 9,
                    sources: 2,
                    vectors: 0,
                });
            }),
            ("launcher_removal", |s| s.set_scene("launcher_removal")),
            ("launcher_removal_menu", |s| {
                s.set_scene("launcher_removal");
                s.launcher.open_every_book();
                if let Some(item) = s.scene_topic_item("Fault models and failure detectors") {
                    s.open_row_menu(item);
                }
            }),
            ("launcher_removal_session_menu", |s| {
                s.set_scene("launcher_removal");
                if let Some(summary) = s.launcher.sessions.first() {
                    let title = s
                        .launcher
                        .topics
                        .iter()
                        .find(|topic| Some(&topic.topic_id) == summary.topic.as_ref())
                        .map_or_else(String::new, |topic| topic.title.clone());
                    let item = crate::removal::RemovalItem::Session {
                        session_id: summary.session_id.clone(),
                        title,
                    };
                    s.open_row_menu(item);
                }
            }),
            ("launcher_removal_delete_book", |s| {
                s.set_scene("launcher_removal");
                if let Some(item) = s.scene_topic_item("Distributed systems") {
                    s.scene_removal_confirm(
                        "launcher_removal",
                        item,
                        crate::removal::RemovalAction::Delete,
                        None,
                    );
                }
            }),
            ("launcher_removal_start_over", |s| {
                s.set_scene("launcher_removal");
                if let Some(item) = s.scene_topic_item("Raft Consensus") {
                    s.scene_removal_confirm(
                        "launcher_removal",
                        item,
                        crate::removal::RemovalAction::StartOver,
                        None,
                    );
                }
            }),
            ("launcher_start_over_chapter", |s| {
                s.set_scene("launcher_removal");
                if let Some(item) = s.scene_topic_item("Fault models and failure detectors") {
                    s.scene_removal_confirm(
                        "launcher_removal",
                        item,
                        crate::removal::RemovalAction::StartOver,
                        None,
                    );
                }
            }),
            ("launcher_removal_error", |s| {
                s.set_scene("launcher_removal");
                if let Some(item) = s.scene_topic_item("Raft Consensus") {
                    s.scene_removal_confirm(
                        "launcher_removal",
                        item,
                        crate::removal::RemovalAction::Delete,
                        Some(
                            "A study session for this is in the middle of a model call. \
                             Try again when it finishes.",
                        ),
                    );
                }
            }),
            ("launcher_settings_error", |s| {
                s.set_scene("launcher");
                s.open_settings();
                s.settings.error = Some("unknown provider `codex-2`".to_owned());
            }),
            ("update_available", |s| {
                s.set_scene("prompt_reason");
                s.update.supported = true;
                s.update.phase = UpdatePhase::Available(vec!["Show math".to_owned()]);
            }),
            ("update_settings", |s| {
                s.set_scene("launcher");
                s.open_settings();
                s.update.supported = true;
                s.update.phase = UpdatePhase::Available(vec![
                    "Write lesson math as LaTeX and show when the tutor is thinking".to_owned(),
                    "Install Intersect as a Mac app with the owl icon".to_owned(),
                ]);
            }),
            ("update_installing", |s| {
                s.set_scene("prompt_reason");
                s.update.supported = true;
                s.update.phase = UpdatePhase::Installing;
            }),
            ("diagnostic_difficulty", |s| {
                s.set_scene("prompt_reason");
                if let Some(view) = &mut s.active_view {
                    view.header.phase = TrackPhase::Diagnostic;
                    view.header.difficulty = intersect_domain::DifficultyBias::Harder;
                }
            }),
            ("prompt_reason_collapsed", |s| {
                s.set_scene("prompt_reason");
                s.sidebar_open = false;
            }),
            ("ds_gallery", |s| {
                s.set_scene("launcher_empty");
                s.ds_gallery = true;
            }),
            ("markdown_gallery", |s| {
                s.set_scene("launcher_empty");
                s.markdown_gallery = true;
            }),
        ],
        setup: Some(|s: &mut UiAppState, waker: rune::Waker| {
            s.math.set_waker(waker.clone());
            s.update.start(waker.clone());
            s.transport.set_waker(waker);
        }),
        poll: Some(|s: &mut UiAppState, clock: f64, tx: &mut Tx| {
            // Both must run: `changed` also hands the math worker its queued renders.
            let math_ready = s.math.changed();
            s.poll_frame(clock, tx) || math_ready
        }),
        on_key: Some(shortcuts::handle_key_event),
        ..AppSpec::new(
            "Intersect",
            (1280.0, 800.0),
            UiAppState::from_configured_transport,
            view,
        )
    }
}
