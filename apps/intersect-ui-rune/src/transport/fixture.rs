use std::collections::{BTreeSet, VecDeque};
use std::sync::Mutex;

use chrono::{TimeZone, Utc};
use intersect_domain::{
    ActiveWorkspaceView, CaptureId, CaptureItem, CaptureStatus, Command, DebriefSummary,
    DifficultyBias, DifficultyDirection, MasteryLevel, SemanticSurface, SessionId, SessionStage,
    SkillMapEdge, SkillMapNode, SourceId, SourceKind, SourceRef, SourceSection, SubskillId,
    TestSpec, TopicId, TrackPhase, TurnFeedback, TurnMode, UserSubmission, VerdictKind,
    WorkspaceHeader,
};
use intersect_protocol::{
    ApiKeyStatus, BackfillEmbeddingsResult, CreateCaptureParams, CreateCaptureResult,
    GetSourceOutlineResult, IngestSourceParams, IngestSourceResult, ListCapturesResult,
    ListModelsResult, ListSessionsResult, ListSourcesResult, ListTopicsResult, ModelInfo,
    PlanBookParams, PlanBookResult, ProviderInfo, ProviderKind, RebuildVaultResult,
    RemovalOperation, RemovalPreview, RemovalResult, RemovalTarget, RequestId, RoleEffortsWire,
    RoleModelsWire, RpcError, SessionAccepted, SessionKind, SessionSummary, SetApiKeyParams,
    SettingsResult, SourceSummary, StartTrackParams, TopicSummary, UpdateSettingsParams,
};

use super::{ConnectionStatus, ResponseError, TransportError, TransportEvent, WorkspaceTransport};

/// Data for the launcher scenes. `--fixture launcher*` seeds these without a daemon.
#[derive(Debug, Clone, Default)]
pub struct LauncherFixture {
    pub sessions: Vec<SessionSummary>,
    pub captures: Vec<CaptureItem>,
    pub topics: Vec<TopicSummary>,
    pub sources: Vec<SourceSummary>,
    pub selected_sources: Vec<SourceId>,
    pub outlines: Vec<GetSourceOutlineResult>,
    pub selected_chapters: BTreeSet<u32>,
    pub notice: Option<String>,
}

/// Deterministic in-process fixture driver covering all 7 `SemanticSurface` variants,
/// Placement Review, Paused state, and live command transitions.
pub struct FixtureTransport {
    state: Mutex<FixtureInner>,
}

struct FixtureInner {
    current: ActiveWorkspaceView,
    saved_study_view: Option<ActiveWorkspaceView>,
    queue: VecDeque<TransportEvent>,
    waker: Option<rune::Waker>,
    next_id: u64,
    view_seq: u64,
    session_id: SessionId,
    launcher: LauncherFixture,
    settings: SettingsResult,
    /// Source-chunk vectors the canned index holds; a rebuild drops them, a backfill restores
    /// them, like the real daemon.
    vectors: usize,
}

impl FixtureInner {
    fn total_chunks(&self) -> usize {
        self.launcher
            .sources
            .iter()
            .map(|source| source.chunk_count)
            .sum()
    }

    fn emit(&mut self, view: ActiveWorkspaceView, is_header_only: bool) -> TransportEvent {
        self.view_seq = self.view_seq.wrapping_add(1);
        TransportEvent::ViewUpdated {
            view,
            is_header_only,
            view_seq: self.view_seq,
        }
    }

    fn next_request_id(&mut self) -> RequestId {
        let id = RequestId::Number(self.next_id);
        self.next_id += 1;
        id
    }
}

impl FixtureTransport {
    pub fn new(initial_scene: &str) -> Self {
        let initial = fixture_for_scene(initial_scene);
        let launcher = launcher_fixture(initial_scene);
        let mut inner = FixtureInner {
            current: initial.clone(),
            saved_study_view: None,
            queue: VecDeque::new(),
            waker: None,
            next_id: 1,
            view_seq: 0,
            session_id: SessionId::new("sess-00000001").expect("valid fixture session id"),
            launcher: launcher.clone().unwrap_or_default(),
            settings: fixture_settings(),
            vectors: 0,
        };
        inner.vectors = inner.total_chunks();
        if let Some(launcher) = launcher {
            inner
                .queue
                .push_back(TransportEvent::SessionsListed(ListSessionsResult {
                    sessions: launcher.sessions,
                }));
            inner
                .queue
                .push_back(TransportEvent::CapturesListed(ListCapturesResult {
                    captures: launcher.captures,
                }));
            inner
                .queue
                .push_back(TransportEvent::TopicsListed(ListTopicsResult {
                    topics: launcher.topics,
                }));
            inner
                .queue
                .push_back(TransportEvent::SourcesListed(ListSourcesResult {
                    sources: launcher.sources,
                }));
        } else {
            let event = inner.emit(initial, false);
            inner.queue.push_back(event);
        }
        Self {
            state: Mutex::new(inner),
        }
    }

    /// Replace the active fixture scene immediately (used by Rune `--scene` hooks).
    pub fn load_scene(&self, name: &str) -> ActiveWorkspaceView {
        let view = fixture_for_scene(name);
        if let Ok(mut inner) = self.state.lock() {
            inner.current = view.clone();
            inner.saved_study_view = None;
            inner.queue.clear();
            inner.launcher = launcher_fixture(name).unwrap_or_default();
            inner.vectors = inner.total_chunks();
        }
        view
    }

    /// Run `f` on the canned state, queue the event it returns and wake the UI.
    fn answer(
        &self,
        f: impl FnOnce(&mut FixtureInner) -> TransportEvent,
    ) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let event = f(&mut inner);
            inner.queue.push_back(event);
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, FixtureInner>, TransportError> {
        self.state
            .lock()
            .map_err(|_| TransportError::Disconnected("fixture lock poisoned".into()))
    }

    fn bind_view(&self, view: ActiveWorkspaceView) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            inner.current = view.clone();
            let seq = inner.view_seq.wrapping_add(1);
            let view_event = inner.emit(view, false);
            let session_id = inner.session_id.clone();
            inner
                .queue
                .push_back(TransportEvent::SessionBound(SessionAccepted {
                    session_id,
                    view_seq: seq,
                }));
            inner.queue.push_back(view_event);
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn prompt_view() -> ActiveWorkspaceView {
        fixture_for_scene("prompt_reason")
    }

    fn mapping_view() -> ActiveWorkspaceView {
        let mut view = fixture_for_scene("intent_guard");
        view.header.phase = TrackPhase::CurriculumMapping;
        if let SemanticSurface::PromptAndReasonSurface {
            prompt_markdown,
            hint_locked,
            ..
        } = &mut view.surface
        {
            *prompt_markdown =
                "Mapping prerequisite curriculum for \"Raft Consensus\"...".to_owned();
            *hint_locked = true;
        }
        view
    }

    /// The reducer's `ConfirmIntent { mastery_track: false }` result: phase `Completed`,
    /// stage left at the initial `FrontierClimb`, and a track-completed debrief that says the
    /// track was never initialized. No answer is generated.
    fn quick_exit_view() -> ActiveWorkspaceView {
        let mut view = fixture_for_scene("intent_guard");
        view.header.phase = TrackPhase::Completed;
        view.surface = SemanticSurface::SessionDebriefSurface {
            debrief: DebriefSummary {
                frontier_gains: Vec::new(),
                implicit_fire_refreshes: Vec::new(),
                newly_recorded_misconceptions: Vec::new(),
                summary_markdown:
                    "Exited before mastery track initialization (quick answer selected).".to_owned(),
            },
            track_completed: true,
        };
        view
    }

    fn review_view() -> ActiveWorkspaceView {
        let mut next = fixture_for_scene("prompt_reason");
        next.header.phase = TrackPhase::Review;
        next.header.stage = SessionStage::ColdRecall;
        if let SemanticSurface::PromptAndReasonSurface {
            scaffold_card,
            hint_locked,
            ..
        } = &mut next.surface
        {
            *scaffold_card = None;
            *hint_locked = true;
        }
        next
    }
}

impl WorkspaceTransport for FixtureTransport {
    fn dispatch(&self, cmd: Command) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let event = apply_fixture_command(&mut inner, cmd);
            inner.queue.push_back(event);
            inner.queue.push_back(TransportEvent::Response {
                id: id.clone(),
                error: None,
            });
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn attach_session(&self, _session_id: SessionId) -> Result<RequestId, TransportError> {
        let view = self.lock()?.current.clone();
        self.bind_view(view)
    }

    fn list_sessions(&self) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let sessions = inner.launcher.sessions.clone();
            inner
                .queue
                .push_back(TransportEvent::SessionsListed(ListSessionsResult {
                    sessions,
                }));
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn list_captures(&self) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let captures = inner.launcher.captures.clone();
            inner
                .queue
                .push_back(TransportEvent::CapturesListed(ListCapturesResult {
                    captures,
                }));
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn list_topics(&self) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let topics = inner.launcher.topics.clone();
            inner
                .queue
                .push_back(TransportEvent::TopicsListed(ListTopicsResult { topics }));
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn list_sources(&self) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let sources = inner.launcher.sources.clone();
            inner
                .queue
                .push_back(TransportEvent::SourcesListed(ListSourcesResult { sources }));
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn get_settings(&self) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let settings = inner.settings.clone();
            inner
                .queue
                .push_back(TransportEvent::SettingsLoaded(settings));
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn list_models(&self, provider: &str) -> Result<RequestId, TransportError> {
        let provider = provider.to_owned();
        self.answer(|inner| fixture_models(&inner.settings, provider))
    }

    fn set_api_key(&self, params: SetApiKeyParams) -> Result<RequestId, TransportError> {
        self.answer(|inner| fixture_api_key(&mut inner.settings, &params))
    }

    fn update_settings(&self, params: UpdateSettingsParams) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let event = apply_fixture_settings(&mut inner.settings, params);
            inner.queue.push_back(event);
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn ingest_source(&self, params: IngestSourceParams) -> Result<RequestId, TransportError> {
        self.answer(|inner| fixture_ingest(inner, params))
    }

    fn plan_book(&self, params: PlanBookParams) -> Result<RequestId, TransportError> {
        self.answer(|inner| fixture_plan_book(inner, params))
    }

    fn create_capture(&self, params: CreateCaptureParams) -> Result<RequestId, TransportError> {
        self.answer(|inner| {
            let capture = CaptureItem {
                id: CaptureId::new(format!("cap-{:08}", inner.launcher.captures.len() + 1))
                    .expect("valid capture id"),
                concept: params.concept.trim().to_owned(),
                source: params.source,
                captured_at: fixture_at(),
                status: CaptureStatus::Pending,
            };
            inner.launcher.captures.push(capture.clone());
            TransportEvent::CaptureCreated(CreateCaptureResult { capture })
        })
    }

    fn rebuild_vault(&self) -> Result<RequestId, TransportError> {
        self.answer(|inner| {
            inner.vectors = 0;
            TransportEvent::VaultRebuilt(RebuildVaultResult {
                topics: inner.launcher.topics.len(),
                subskills: inner
                    .launcher
                    .topics
                    .iter()
                    .map(|topic| topic.subskill_count)
                    .sum(),
                dag_edges: 9,
                sources: inner.launcher.sources.len(),
                vectors: 0,
            })
        })
    }

    fn backfill_embeddings(&self) -> Result<RequestId, TransportError> {
        self.answer(|inner| {
            let total = inner.total_chunks();
            let backfilled = total.saturating_sub(inner.vectors);
            inner.vectors = total;
            TransportEvent::EmbeddingsBackfilled(BackfillEmbeddingsResult {
                backfilled,
                vectors: total,
            })
        })
    }

    fn start_track(&self, _params: StartTrackParams) -> Result<RequestId, TransportError> {
        self.bind_view(Self::prompt_view())
    }

    fn get_source_outline(&self, source_id: SourceId) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let event = match fixture_outline(&inner.launcher.sources, &source_id) {
                Some(outline) => TransportEvent::SourceOutlineLoaded(outline),
                None => TransportEvent::SourceOutlineUnavailable(source_id),
            };
            inner.queue.push_back(event);
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn resume_session(&self, _session_id: Option<SessionId>) -> Result<RequestId, TransportError> {
        self.bind_view(Self::prompt_view())
    }

    fn start_review(&self, _quick: bool) -> Result<RequestId, TransportError> {
        self.bind_view(Self::review_view())
    }

    fn detach_session(&self) -> Result<RequestId, TransportError> {
        let (id, waker) = {
            let mut inner = self.lock()?;
            let id = inner.next_request_id();
            let session_id = inner.session_id.clone();
            inner
                .queue
                .push_back(TransportEvent::SessionDetached(session_id));
            (id, inner.waker.clone())
        };
        if let Some(wake) = waker {
            wake();
        }
        Ok(id)
    }

    fn preview_removal(&self, target: RemovalTarget) -> Result<RequestId, TransportError> {
        self.answer(
            |inner| match fixture_removal_plan(&inner.launcher, &target) {
                Ok(plan) => TransportEvent::RemovalPreviewed(plan.preview),
                Err(error) => TransportEvent::RemovalPreviewFailed(ResponseError::Typed(error)),
            },
        )
    }

    fn remove(&self, target: RemovalTarget) -> Result<RequestId, TransportError> {
        self.answer(|inner| fixture_remove(&mut inner.launcher, &target))
    }

    fn try_recv(&self) -> Option<TransportEvent> {
        self.state.lock().ok()?.queue.pop_front()
    }

    fn set_waker(&self, waker: rune::Waker) {
        if let Ok(mut inner) = self.state.lock() {
            inner.waker = Some(waker);
        }
    }

    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Fixture
    }
}

fn apply_fixture_command(inner: &mut FixtureInner, cmd: Command) -> TransportEvent {
    match cmd {
        Command::SetDifficulty { direction } => {
            inner.current.header.difficulty = match direction {
                DifficultyDirection::Harder => inner.current.header.difficulty.harder(),
                DifficultyDirection::Easier => inner.current.header.difficulty.easier(),
            };
            inner.emit(inner.current.clone(), true)
        }
        Command::PauseSession => {
            inner.current.header.paused = true;
            inner.emit(inner.current.clone(), true)
        }
        Command::ResumeSession => {
            inner.current.header.paused = false;
            inner.emit(inner.current.clone(), true)
        }
        Command::StartNextBlock => {
            let mut next = fixture_for_scene("prompt_reason");
            next.header.difficulty = inner.current.header.difficulty;
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::EndBlock => {
            inner.current.header.paused = true;
            inner.emit(inner.current.clone(), true)
        }
        Command::StartReview { .. } => {
            let mut next = fixture_for_scene("prompt_reason");
            next.header.phase = TrackPhase::Review;
            next.header.stage = SessionStage::ColdRecall;
            if let SemanticSurface::PromptAndReasonSurface {
                scaffold_card,
                hint_locked,
                ..
            } = &mut next.surface
            {
                *scaffold_card = None;
                *hint_locked = true;
            }
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::ShowProgress => {
            if !matches!(
                inner.current.surface,
                SemanticSurface::SkillMapSurface { .. }
            ) {
                inner.saved_study_view = Some(inner.current.clone());
            }
            let mut next = fixture_for_scene("skill_map");
            next.header.difficulty = inner.current.header.difficulty;
            next.header.paused = inner.current.header.paused;
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::ReturnToStudy => {
            let mut next = inner
                .saved_study_view
                .take()
                .unwrap_or_else(|| fixture_for_scene("prompt_reason"));
            next.header.difficulty = inner.current.header.difficulty;
            next.header.paused = false;
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::JustTellMe => {
            inner.current.header.turn_mode = TurnMode::JustTellMe;
            if let SemanticSurface::PromptAndReasonSurface {
                explanation_card,
                hint_locked,
                ..
            } = &mut inner.current.surface
            {
                *explanation_card = Some(
                    "### Direct Explanation\n\n\
                     A mutable borrow (`&mut T`) requires exclusive access for its entire live region. \
                     Two mutable references cannot overlap because aliasing mutation violates Rust's \
                     aliasing XOR mutability invariant.\n\n\
                     **Follow-up check:** Restate why non-lexical lifetimes (NLL) still allow sequential `&mut` borrows."
                        .to_owned(),
                );
                *hint_locked = true;
            }
            inner.emit(inner.current.clone(), false)
        }
        Command::ConfirmPlacement { override_focus } => {
            let mut next = fixture_for_scene("prompt_reason");
            if let Some(focus) = override_focus {
                next.header.visible_focus = Some(focus);
            }
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::OverrideFocus { subskill_id } => {
            let mut next = fixture_for_scene("prompt_reason");
            next.header.visible_focus = Some(subskill_id);
            next.header.difficulty = inner.current.header.difficulty;
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::SubmitAnswer { submission } => {
            if let UserSubmission::SandboxExercise {
                submit_final: false,
                submitted_artifact,
                ..
            } = submission
            {
                if let SemanticSurface::SandboxExerciseSurface {
                    starter_artifact,
                    last_runner_output,
                    ..
                } = &mut inner.current.surface
                {
                    *starter_artifact = submitted_artifact;
                    *last_runner_output = Some(
                        "running 2 tests\n\
                         test split_first_mut_non_empty ... ok\n\
                         test split_first_mut_empty ... ok\n\n\
                         test result: ok. 2 passed; 0 failed"
                            .to_owned(),
                    );
                }
                return inner.emit(inner.current.clone(), false);
            }

            let next_scene = match inner.current.surface {
                SemanticSurface::PromptAndReasonSurface { .. } => "flaw_spotter",
                SemanticSurface::FlawSpotterSurface { .. } => "teach_back",
                SemanticSurface::TeachBackSurface { .. } => "skill_map",
                SemanticSurface::SkillMapSurface { .. } => "debrief",
                SemanticSurface::SandboxExerciseSurface { .. } => "debrief",
                SemanticSurface::ExcerptInterrogationSurface { .. } => "debrief",
                SemanticSurface::SessionDebriefSurface { .. } => "prompt_reason",
            };
            let mut next = fixture_for_scene(next_scene);
            next.header.difficulty = inner.current.header.difficulty;
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::ConfirmIntent { mastery_track } => {
            let mut next = if mastery_track {
                FixtureTransport::mapping_view()
            } else {
                FixtureTransport::quick_exit_view()
            };
            next.header.difficulty = inner.current.header.difficulty;
            inner.current = next.clone();
            inner.emit(next, false)
        }
        Command::StartTrack { .. } => {
            let next = fixture_for_scene("prompt_reason");
            inner.current = next.clone();
            inner.emit(next, false)
        }
    }
}

fn topic(raw: &str) -> TopicId {
    TopicId::new(raw).expect("valid fixture topic slug")
}

fn subskill(raw: &str) -> SubskillId {
    SubskillId::new(raw).expect("valid fixture subskill slug")
}

fn source(raw: &str) -> SourceId {
    SourceId::new(raw).expect("valid fixture source slug")
}

fn header_for(
    topic_raw: &str,
    phase: TrackPhase,
    stage: SessionStage,
    focus: Option<&str>,
    turn_mode: TurnMode,
) -> WorkspaceHeader {
    WorkspaceHeader {
        topic_id: Some(topic(topic_raw)),
        phase,
        stage,
        visible_focus: focus.map(subskill),
        turn_mode,
        difficulty: DifficultyBias::Standard,
        paused: false,
    }
}

fn base_header(
    phase: TrackPhase,
    stage: SessionStage,
    focus: Option<&str>,
    turn_mode: TurnMode,
) -> WorkspaceHeader {
    header_for("rust-ownership", phase, stage, focus, turn_mode)
}

fn raft_header(
    phase: TrackPhase,
    stage: SessionStage,
    focus: Option<&str>,
    turn_mode: TurnMode,
) -> WorkspaceHeader {
    header_for("raft-consensus", phase, stage, focus, turn_mode)
}

/// Deterministic fixture views for all 7 `SemanticSurface` variants plus
/// `placement_review` and `paused`.
pub fn fixture_for_scene(name: &str) -> ActiveWorkspaceView {
    match name {
        "flaw_spotter" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::EdgeCaseProbe,
            ),
            surface: SemanticSurface::FlawSpotterSurface {
                numbered_artifact: [
                    "1: fn append_first(items: &mut Vec<String>) {",
                    "2:     let first = &items[0];",
                    "3:     items.push(first.clone());",
                    "4:     println!(\"first was: {first}\");",
                    "5: }",
                ]
                .join("\n"),
                language_or_domain: "rust".to_owned(),
                prompt_question: "Select the exact lines that create a borrow-checker conflict and explain why reallocation invalidates the borrow.".to_owned(),
            },
            last_feedback: None,
        },
        "teach_back" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::CompressedSynthesis,
                Some("lifetime-elision"),
                TurnMode::TeachBack,
            ),
            surface: SemanticSurface::TeachBackSurface {
                target_concept: "Lifetime Elision & Output Borrow Provenance".to_owned(),
                evaluation_criteria: vec![
                    "State the three lifetime elision rules accurately.".to_owned(),
                    "Explain when the compiler refuses to elide an output reference lifetime.".to_owned(),
                    "Give a concrete counterexample with two input references where explicit annotations are required.".to_owned(),
                ],
            },
            last_feedback: None,
        },
        "feedback" => {
            let mut view = fixture_for_scene("prompt_reason");
            view.last_feedback = Some(TurnFeedback {
                verdict: VerdictKind::Partial,
                summary: "You named the reallocation but not the dangling reference it leaves behind."
                    .to_owned(),
            });
            view
        }
        "math" => {
            let mut view = fixture_for_scene("prompt_reason");
            if let SemanticSurface::PromptAndReasonSurface {
                prompt_markdown, ..
            } = &mut view.surface
            {
                *prompt_markdown = r"När man löser ekvationen $\frac{z}{5} - \frac{z}{8} = \frac{1}{20}$ multipliceras båda leden med MGN $= 40$. Varför har ekvationen ändå samma lösning för $z$?".to_owned();
            }
            view.last_feedback = Some(TurnFeedback {
                verdict: VerdictKind::Partial,
                summary: r"Du fick $z = \frac{2}{3}$, men du sade inte varför."
                    .to_owned(),
            });
            view
        }
        "skill_map" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: skill_map_surface(false),
            last_feedback: None,
        },
        "skill_map_large" => ActiveWorkspaceView {
            header: raft_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("raft-consensus-mechanics"),
                TurnMode::Normal,
            ),
            surface: skill_map_large_surface(),
            last_feedback: None,
        },
        "placement_review" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::PlacementReview,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: skill_map_surface(true),
            last_feedback: None,
        },
        "debrief" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::Debrief,
                None,
                TurnMode::Normal,
            ),
            surface: SemanticSurface::SessionDebriefSurface {
                debrief: DebriefSummary {
                    frontier_gains: vec![
                        "aliasing-and-borrowing: Level 2 (Guided) -> Level 4 (Independent)".to_owned(),
                        "lifetime-elision: Level 1 (Novice) -> Level 3 (Developing)".to_owned(),
                    ],
                    implicit_fire_refreshes: vec![
                        subskill("move-semantics"),
                        subskill("stack-vs-heap"),
                    ],
                    newly_recorded_misconceptions: vec![
                        "Assumed &mut borrows always end at lexical block close rather than last use (NLL).".to_owned(),
                        "Treated a shared reference as permission to mutate through interior state.".to_owned(),
                    ],
                    summary_markdown: "### Session Debrief\n\n\
                        You resolved the borrow-reallocation conflict cleanly and articulated the \
                        elision rules under pressure.\n\n\
                        - Next recommended frontier: **interior-mutability** (`RefCell` / `Cell`).\n\
                        - Two prerequisite skills received implicit FIRe memory refreshes."
                        .to_owned(),
                },
                track_completed: false,
            },
            last_feedback: None,
        },
        "sandbox_exercise" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("slice-splitting"),
                TurnMode::Normal,
            ),
            surface: SemanticSurface::SandboxExerciseSurface {
                starter_artifact: "pub fn split_first_mut<T>(slice: &mut [T]) -> Option<(&mut T, &mut [T])> {\n    // TODO: return disjoint mutable references\n    todo!()\n}".to_owned(),
                language: "rust".to_owned(),
                exercise_prompt: "Implement `split_first_mut` without violating aliasing rules, then run tests before final submission.".to_owned(),
                test_specs: vec![
                    TestSpec {
                        name: "split_first_mut_non_empty".to_owned(),
                        description: "Splits a 3-element slice into head and remaining 2-element tail.".to_owned(),
                    },
                    TestSpec {
                        name: "split_first_mut_empty".to_owned(),
                        description: "Returns None for an empty slice.".to_owned(),
                    },
                ],
                last_runner_output: None,
            },
            last_feedback: None,
        },
        "excerpt_interrogation" => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: SemanticSurface::ExcerptInterrogationSurface {
                source_id: source("rust-nomicon-aliasing"),
                citation: "The Rustonomicon, Ch. 3.1 — Aliasing".to_owned(),
                excerpt_markdown: "Variables and pointers *alias* if they refer to overlapping regions of memory.\n\n\
                    Why does Rust care about aliasing? Knowing that a `&mut` reference cannot alias \
                    lets the compiler keep values in registers and reorder reads/writes safely."
                    .to_owned(),
                highlighted_anchor: "Knowing that a `&mut` reference cannot alias lets the compiler keep values in registers".to_owned(),
                question: "How does this guarantee prevent iterator invalidation in safe Rust without a garbage collector?".to_owned(),
            },
            last_feedback: None,
        },
        "paused" => {
            let mut view = fixture_for_scene("prompt_reason");
            view.header.paused = true;
            view
        }
        "intent_guard" => ActiveWorkspaceView {
            header: raft_header(
                TrackPhase::IntentGuard,
                SessionStage::FrontierClimb,
                None,
                TurnMode::Normal,
            ),
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: "Do you want a quick direct answer about \"Raft Consensus\", or a full mastery track?".to_owned(),
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: true,
            },
            last_feedback: None,
        },
        "mapping_busy" => FixtureTransport::mapping_view(),
        "evaluating" => ActiveWorkspaceView {
            header: raft_header(
                TrackPhase::FinalAssessment,
                SessionStage::FrontierClimb,
                Some("raft-consensus-mechanics"),
                TurnMode::Normal,
            ),
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: "### Final Assessment\n\nExplain when a Raft leader may commit an entry from a previous term, and why that rule is safe.".to_owned(),
                scaffold_card: None,
                explanation_card: None,
                timer_seconds: None,
                hint_locked: true,
            },
            last_feedback: None,
        },
        "quick_exit_debrief" => FixtureTransport::quick_exit_view(),
        "stale_view_note" => fixture_for_scene("teach_back"),
        "reconnecting" => fixture_for_scene("prompt_reason"),
        _ => ActiveWorkspaceView {
            header: base_header(
                TrackPhase::DeepStudySession,
                SessionStage::FrontierClimb,
                Some("aliasing-and-borrowing"),
                TurnMode::Normal,
            ),
            surface: SemanticSurface::PromptAndReasonSurface {
                prompt_markdown: "## Frontier Climb: Shared vs Exclusive Borrows\n\n\
                    Suppose a function holds an immutable reference `r = &v[0]` into a `Vec<i32>` and then calls `v.push(42)` before reading `*r` again.\n\n\
                    Why does Rust reject this at compile time, and what memory hazard would occur if it compiled?"
                    .to_owned(),
                scaffold_card: Some(
                    "Think about what `Vec::push` may do to the heap buffer when `len == capacity`."
                        .to_owned(),
                ),
                explanation_card: None,
                timer_seconds: Some(120),
                hint_locked: false,
            },
            last_feedback: None,
        },
    }
}

fn skill_map_surface(placement_review: bool) -> SemanticSurface {
    SemanticSurface::SkillMapSurface {
        nodes: vec![
            SkillMapNode {
                id: subskill("stack-vs-heap"),
                title: "Stack vs Heap Allocation".to_owned(),
                mastery_level: MasteryLevel::INDEPENDENT,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.94,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("move-semantics"),
                title: "Move Semantics & Drop".to_owned(),
                mastery_level: MasteryLevel::INDEPENDENT,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.88,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("aliasing-and-borrowing"),
                title: "Aliasing & Borrowing (NLL)".to_owned(),
                mastery_level: MasteryLevel::DEVELOPING,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.72,
                on_frontier: true,
                active_misconceptions: vec![
                    "Conflated lexical scope with NLL live region".to_owned(),
                ],
            },
            SkillMapNode {
                id: subskill("lifetime-elision"),
                title: "Lifetime Elision Rules".to_owned(),
                mastery_level: MasteryLevel::GUIDED,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.54,
                on_frontier: true,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("interior-mutability"),
                title: "Interior Mutability (Cell / RefCell)".to_owned(),
                mastery_level: MasteryLevel::UNSEEN,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.0,
                on_frontier: false,
                active_misconceptions: vec![],
            },
        ],
        edges: vec![
            SkillMapEdge {
                from: subskill("stack-vs-heap"),
                to: subskill("move-semantics"),
                weight: 0.8,
            },
            SkillMapEdge {
                from: subskill("move-semantics"),
                to: subskill("aliasing-and-borrowing"),
                weight: 1.0,
            },
            SkillMapEdge {
                from: subskill("aliasing-and-borrowing"),
                to: subskill("lifetime-elision"),
                weight: 0.9,
            },
            SkillMapEdge {
                from: subskill("aliasing-and-borrowing"),
                to: subskill("interior-mutability"),
                weight: 0.85,
            },
        ],
        proposed_focus: Some(subskill("aliasing-and-borrowing")),
        placement_review,
    }
}

fn skill_map_large_surface() -> SemanticSurface {
    SemanticSurface::SkillMapSurface {
        nodes: vec![
            SkillMapNode {
                id: subskill("distributed-systems-basics"),
                title: "Distributed Systems Basics".to_owned(),
                mastery_level: MasteryLevel::INDEPENDENT,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.93,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("leader-election"),
                title: "Leader Election".to_owned(),
                mastery_level: MasteryLevel::GUIDED,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.71,
                on_frontier: true,
                active_misconceptions: vec![
                    "Assumed any follower can become leader at any time".to_owned(),
                ],
            },
            SkillMapNode {
                id: subskill("raft-consensus-mechanics"),
                title: "Raft Consensus Mechanics".to_owned(),
                mastery_level: MasteryLevel::DEVELOPING,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.64,
                on_frontier: true,
                active_misconceptions: vec![
                    "Confused a majority of the cluster with a majority of reachable nodes"
                        .to_owned(),
                ],
            },
            SkillMapNode {
                id: subskill("log-replication"),
                title: "Log Replication".to_owned(),
                mastery_level: MasteryLevel::GUIDED,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.58,
                on_frontier: true,
                active_misconceptions: vec![
                    "Believed followers persist an entry before the leader commits it".to_owned(),
                ],
            },
            SkillMapNode {
                id: subskill("log-compaction"),
                title: "Log Compaction".to_owned(),
                mastery_level: MasteryLevel::UNSEEN,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.0,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("term-and-election-safety"),
                title: "Term & Election Safety".to_owned(),
                mastery_level: MasteryLevel::NOVICE,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.42,
                on_frontier: false,
                active_misconceptions: vec![
                    "Assumed a leader can commit an entry from a previous term immediately"
                        .to_owned(),
                ],
            },
            SkillMapNode {
                id: subskill("commit-rules"),
                title: "Commit Rules".to_owned(),
                mastery_level: MasteryLevel::UNSEEN,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.0,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("cluster-membership"),
                title: "Cluster Membership Changes".to_owned(),
                mastery_level: MasteryLevel::GUIDED,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.67,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("network-partitions"),
                title: "Network Partitions".to_owned(),
                mastery_level: MasteryLevel::INDEPENDENT,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.86,
                on_frontier: false,
                active_misconceptions: vec![],
            },
            SkillMapNode {
                id: subskill("snapshot-installation"),
                title: "Snapshot Installation".to_owned(),
                mastery_level: MasteryLevel::UNSEEN,
                target_level: MasteryLevel::INDEPENDENT,
                retrievability: 0.0,
                on_frontier: false,
                active_misconceptions: vec![],
            },
        ],
        edges: vec![
            SkillMapEdge {
                from: subskill("distributed-systems-basics"),
                to: subskill("leader-election"),
                weight: 0.9,
            },
            SkillMapEdge {
                from: subskill("distributed-systems-basics"),
                to: subskill("network-partitions"),
                weight: 0.7,
            },
            SkillMapEdge {
                from: subskill("leader-election"),
                to: subskill("raft-consensus-mechanics"),
                weight: 1.0,
            },
            SkillMapEdge {
                from: subskill("leader-election"),
                to: subskill("term-and-election-safety"),
                weight: 0.85,
            },
            SkillMapEdge {
                from: subskill("raft-consensus-mechanics"),
                to: subskill("log-replication"),
                weight: 0.95,
            },
            SkillMapEdge {
                from: subskill("log-replication"),
                to: subskill("commit-rules"),
                weight: 0.9,
            },
            SkillMapEdge {
                from: subskill("log-replication"),
                to: subskill("log-compaction"),
                weight: 0.8,
            },
            SkillMapEdge {
                from: subskill("log-compaction"),
                to: subskill("snapshot-installation"),
                weight: 0.75,
            },
            SkillMapEdge {
                from: subskill("network-partitions"),
                to: subskill("cluster-membership"),
                weight: 0.65,
            },
        ],
        proposed_focus: Some(subskill("raft-consensus-mechanics")),
        placement_review: false,
    }
}

/// Launcher data for `--fixture launcher*`. `None` means the name is a session scene.
/// The canned provider list the offline app serves: the daemon's eight real providers, two
/// ready and six that are not, so the panel's muted rows and its scrolling are visible in
/// `--snap`. The tutor runs on the strong model and the helpers on cheaper ones.
pub fn fixture_settings() -> SettingsResult {
    let wire = |tutor_and_planner: &str, writer: &str, notes: &str| RoleModelsWire {
        tutor: tutor_and_planner.to_owned(),
        architect: tutor_and_planner.to_owned(),
        author: writer.to_owned(),
        extractor: notes.to_owned(),
        ingestion: notes.to_owned(),
    };
    let efforts = || RoleEffortsWire {
        tutor: "high".to_owned(),
        architect: "high".to_owned(),
        author: "medium".to_owned(),
        extractor: "low".to_owned(),
    };
    let levels = |levels: &[&str]| -> Vec<String> {
        levels.iter().map(|level| (*level).to_owned()).collect()
    };
    let provider = |id: &str,
                    kind: ProviderKind,
                    reason: Option<&str>,
                    models: &[&str],
                    split: Option<RoleModelsWire>,
                    effort_levels: Vec<String>| ProviderInfo {
        id: id.to_owned(),
        kind,
        available: reason.is_none(),
        unavailable_reason: reason.map(str::to_owned),
        suggested_models: models.iter().map(|m| (*m).to_owned()).collect(),
        recommended_models: split,
        recommended_efforts: (!effort_levels.is_empty()).then(efforts),
        effort_levels,
        api_key: (kind == ProviderKind::Http).then_some(ApiKeyStatus::Missing),
    };
    let one = "opencode/deepseek-v4.1-flash-free";
    let all = ["low", "medium", "high", "xhigh", "max"];
    SettingsResult {
        default_provider: "claude-code".to_owned(),
        models: wire("opus", "sonnet", "haiku"),
        efforts: efforts(),
        providers: vec![
            provider(
                "claude-code",
                ProviderKind::CliHarness,
                None,
                &["sonnet", "opus", "haiku", "fable"],
                Some(wire("opus", "sonnet", "haiku")),
                levels(&all),
            ),
            provider(
                "opencode-cli",
                ProviderKind::CliHarness,
                None,
                &[one],
                Some(wire(one, one, one)),
                Vec::new(),
            ),
            provider(
                "agy",
                ProviderKind::CliHarness,
                Some("agy not found on PATH"),
                &[],
                None,
                levels(&all),
            ),
            provider(
                "anthropic",
                ProviderKind::Http,
                Some("ANTHROPIC_API_KEY is not set"),
                &["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"],
                Some(wire(
                    "claude-opus-5-5",
                    "claude-sonnet-5-5",
                    "claude-haiku-5-5",
                )),
                levels(&all),
            ),
            provider(
                "codex",
                ProviderKind::CliHarness,
                Some("codex not found on PATH"),
                &[],
                None,
                levels(&["low", "medium", "high"]),
            ),
            provider(
                "openai",
                ProviderKind::Http,
                Some("OPENAI_API_KEY is not set"),
                &[],
                None,
                Vec::new(),
            ),
            provider(
                "opencode",
                ProviderKind::Http,
                Some("OPENCODE_API_KEY is not set"),
                &[],
                None,
                Vec::new(),
            ),
            provider(
                "openrouter",
                ProviderKind::Http,
                Some("OPENROUTER_API_KEY is not set"),
                &[],
                None,
                Vec::new(),
            ),
        ],
    }
}

fn fixture_models(settings: &SettingsResult, provider: String) -> TransportEvent {
    let model = |id: &str, label: &str, levels: &[&str]| ModelInfo {
        id: id.to_owned(),
        label: label.to_owned(),
        effort_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
    };
    let models = match provider.as_str() {
        "claude-code" => [
            ("opus", "Opus"),
            ("sonnet", "Sonnet"),
            ("haiku", "Haiku"),
            ("fable", "Fable"),
        ]
        .map(|(id, label)| model(id, label, &["low", "medium", "high", "xhigh", "max"]))
        .to_vec(),
        "agy" => vec![
            model(
                "gemini-4-neon",
                "Gemini 4 Neon",
                &["low", "medium", "high", "xhigh"],
            ),
            model(
                "gemini-4-hydrogen",
                "Gemini 4 Hydrogen",
                &["low", "medium", "high", "xhigh"],
            ),
            model("gemini-pro-orchestrator", "Orchestrator (Carbon)", &[]),
            model(
                "claude-opus-5-5",
                "Claude Opus 5.5",
                &["low", "medium", "high"],
            ),
        ],
        id => settings
            .providers
            .iter()
            .filter(|info| info.id == id)
            .flat_map(|info| &info.suggested_models)
            .map(|id| model(id, id, &[]))
            .collect(),
    };
    TransportEvent::ModelsListed(ListModelsResult {
        provider,
        models,
        error: None,
    })
}

fn fixture_api_key(settings: &mut SettingsResult, params: &SetApiKeyParams) -> TransportEvent {
    let saved = !params.key.trim().is_empty();
    for info in &mut settings.providers {
        if info.id == params.provider {
            info.available = saved;
            info.unavailable_reason = (!saved).then(|| "The API key is not set".to_owned());
            info.api_key = Some(if saved {
                ApiKeyStatus::Stored
            } else {
                ApiKeyStatus::Missing
            });
        }
    }
    TransportEvent::ApiKeySaved(settings.clone())
}

/// What the fixture "daemon" does with an update, in the daemon's own terms: an unknown or
/// unavailable provider is `InvalidParams`; an effort the resulting provider does not list is
/// `InvalidParams`; a provider switch that names no model takes the new provider's
/// recommendation (else the provider default); anything else lands in the canned state.
fn apply_fixture_settings(
    settings: &mut SettingsResult,
    params: UpdateSettingsParams,
) -> TransportEvent {
    let invalid = |message: String| {
        TransportEvent::SettingsUpdateFailed(ResponseError::Typed(RpcError::InvalidParams {
            message,
        }))
    };
    let provider_id = params
        .default_provider
        .clone()
        .unwrap_or_else(|| settings.default_provider.clone());
    let Some(info) = settings
        .providers
        .iter()
        .find(|provider| provider.id == provider_id)
        .cloned()
    else {
        return invalid(format!("unknown provider `{provider_id}`"));
    };
    if params.default_provider.is_some() && !info.available {
        return invalid(format!("provider `{provider_id}` is not available"));
    }
    let switching = provider_id != settings.default_provider;
    let efforts = params.efforts.clone().unwrap_or_default();
    for value in [
        &efforts.tutor,
        &efforts.architect,
        &efforts.extractor,
        &efforts.author,
    ]
    .into_iter()
    .flatten()
    {
        if !value.is_empty() && !info.effort_levels.contains(value) {
            return invalid(format!(
                "`{value}` is not an effort level `{provider_id}` accepts"
            ));
        }
    }

    if switching {
        settings.default_provider = provider_id;
        let split = info.recommended_models.clone().unwrap_or(RoleModelsWire {
            tutor: String::new(),
            architect: String::new(),
            extractor: String::new(),
            ingestion: String::new(),
            author: String::new(),
        });
        if params.model.is_none() {
            settings.models = split;
            settings.efforts = info.recommended_efforts.clone().unwrap_or_default();
        } else {
            settings.efforts = RoleEffortsWire::default();
        }
    }
    if let Some(model) = params.model {
        settings.models = RoleModelsWire {
            tutor: model.clone(),
            architect: model.clone(),
            extractor: model.clone(),
            ingestion: model.clone(),
            author: model,
        };
    }
    if let Some(models) = params.models {
        let set = |slot: &mut String, value: Option<String>| {
            if let Some(value) = value {
                *slot = value.trim().to_owned();
            }
        };
        set(&mut settings.models.tutor, models.tutor);
        set(&mut settings.models.architect, models.architect);
        set(&mut settings.models.extractor, models.extractor);
        set(&mut settings.models.ingestion, models.ingestion);
        set(&mut settings.models.author, models.author);
    }
    let set = |slot: &mut String, value: Option<String>| {
        if let Some(value) = value {
            *slot = value.trim().to_owned();
        }
    };
    set(&mut settings.efforts.tutor, efforts.tutor);
    set(&mut settings.efforts.architect, efforts.architect);
    set(&mut settings.efforts.extractor, efforts.extractor);
    set(&mut settings.efforts.author, efforts.author);
    TransportEvent::SettingsUpdated(settings.clone())
}

pub fn launcher_fixture(name: &str) -> Option<LauncherFixture> {
    let populated = || {
        let at = Utc
            .with_ymd_and_hms(2026, 12, 8, 12, 0, 0)
            .single()
            .expect("valid fixture timestamp");
        LauncherFixture {
            sessions: vec![
                SessionSummary {
                    session_id: SessionId::new("sess-00000001").expect("valid session id"),
                    kind: SessionKind::Study,
                    topic: Some(topic("raft-consensus")),
                    phase: TrackPhase::DeepStudySession,
                    stage: SessionStage::FrontierClimb,
                    paused: false,
                    last_activity_at: at,
                    visible_focus: Some(subskill("raft-consensus-mechanics")),
                    attached_clients: 1,
                },
                SessionSummary {
                    session_id: SessionId::new("rev-00000002").expect("valid review id"),
                    kind: SessionKind::Review,
                    topic: Some(topic("rust-ownership")),
                    phase: TrackPhase::Review,
                    stage: SessionStage::ColdRecall,
                    paused: true,
                    last_activity_at: at,
                    visible_focus: Some(subskill("lifetime-elision")),
                    attached_clients: 0,
                },
            ],
            captures: vec![
                CaptureItem {
                    id: CaptureId::new("cap-00000001").expect("valid capture id"),
                    concept: "log compaction".to_owned(),
                    source: Some(SourceRef {
                        path: "notes/raft.md".to_owned(),
                        line: Some(12),
                    }),
                    captured_at: at,
                    status: CaptureStatus::Pending,
                },
                CaptureItem {
                    id: CaptureId::new("cap-00000002").expect("valid capture id"),
                    concept: "interior mutability trade-offs".to_owned(),
                    source: Some(SourceRef {
                        path: "notes/rust-ownership.md".to_owned(),
                        line: Some(48),
                    }),
                    captured_at: at,
                    status: CaptureStatus::Pending,
                },
            ],
            topics: vec![
                TopicSummary {
                    topic_id: topic("raft-consensus"),
                    title: "Raft Consensus".to_owned(),
                    target_level: MasteryLevel::INDEPENDENT,
                    subskill_count: 4,
                    parent_topic: None,
                    sources: Vec::new(),
                    is_book_container: false,
                },
                TopicSummary {
                    topic_id: topic("rust-ownership"),
                    title: "Rust Ownership".to_owned(),
                    target_level: MasteryLevel::GUIDED,
                    subskill_count: 6,
                    parent_topic: None,
                    sources: Vec::new(),
                    is_book_container: false,
                },
            ],
            sources: vec![
                SourceSummary {
                    source_id: SourceId::new("raft-consensus-paper").expect("valid source id"),
                    title: "Raft consensus paper".to_owned(),
                    kind: SourceKind::Pdf,
                    origin_path: "/notes/raft-consensus.pdf".to_owned(),
                    chunk_count: 12,
                    ingested_at: at,
                    topics: vec![topic("raft-consensus")],
                },
                SourceSummary {
                    source_id: SourceId::new("intersect-core").expect("valid source id"),
                    title: "intersect-core".to_owned(),
                    kind: SourceKind::Codebase,
                    origin_path: "/src/intersect".to_owned(),
                    chunk_count: 84,
                    ingested_at: at,
                    topics: Vec::new(),
                },
            ],
            notice: None,
            selected_sources: Vec::new(),
            outlines: Vec::new(),
            selected_chapters: BTreeSet::new(),
        }
    };

    match name {
        "launcher" | "launcher_add_source" | "launcher_settings_maintenance" => Some(populated()),
        "launcher_empty" => Some(LauncherFixture::default()),
        "launcher_connecting" => Some(LauncherFixture::default()),
        "launcher_many_chapters" => Some(launcher_many_chapters()),
        scene if scene.starts_with("launcher_removal") => Some(launcher_removal()),
        "launcher_long_list" => Some(launcher_long_list()),
        "launcher_nothing_due" => {
            let mut fixture = populated();
            fixture.notice = Some("Nothing is due for review.".to_owned());
            Some(fixture)
        }
        _ => None,
    }
}

const BOOK_SOURCE: &str = "distributed-systems-handbook";
const BOOK_TOPIC: &str = "distributed-systems";

/// Fifteen realistic long chapter titles for the bounded chapter chooser.
const BOOK_CHAPTERS: [&str; 15] = [
    "Chapter 1: Foundations of Distributed Consensus and Fault Models",
    "Chapter 2: Reliable Message Delivery and Failure Detectors",
    "Chapter 3: Leader Election and Terms in Partial Synchrony",
    "Chapter 4: Log Replication Under Network Partitions",
    "Chapter 5: Quorum Intersection and Commitment Safety",
    "Chapter 6: Membership Changes Without Split Brain",
    "Chapter 7: Snapshot Installation and Log Compaction",
    "Chapter 8: Client Sessions, Linearizability, and Exactly-Once Semantics",
    "Chapter 9: Byzantine Fault Tolerance and Authenticated Channels",
    "Chapter 10: Clock Skew, Linearizable Reads, and Lease Invariants",
    "Chapter 11: Multi-Raft, Sharding, and Cross-Shard Transactions",
    "Chapter 12: Testing Distributed Systems with Deterministic Simulation",
    "Chapter 13: Observability, Tracing, and Debugging Liveness Failures",
    "Chapter 14: Disaster Recovery, Backups, and Restore Verification",
    "Chapter 15: Operationalizing Replicated State Machines at Scale",
];

fn fixture_at() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 8, 12, 0, 0)
        .single()
        .expect("valid fixture timestamp")
}

fn book_source_summary(topics: Vec<TopicId>) -> SourceSummary {
    SourceSummary {
        source_id: SourceId::new(BOOK_SOURCE).expect("valid source id"),
        title: "Distributed systems handbook".to_owned(),
        kind: SourceKind::Pdf,
        origin_path: "/books/distributed-systems.pdf".to_owned(),
        chunk_count: 300,
        ingested_at: fixture_at(),
        topics,
    }
}

/// A topic list longer than the window, with the chapter chooser open: the worst case for the
/// floating card covering the end of the list.
fn launcher_long_list() -> LauncherFixture {
    let mut fixture = launcher_many_chapters();
    for (index, title) in [
        "Linearizability",
        "Consistent hashing",
        "Paxos made simple",
        "Vector clocks",
        "Gossip protocols",
        "CRDTs",
        "Two-phase commit",
        "Write-ahead logging",
    ]
    .iter()
    .enumerate()
    {
        fixture.topics.push(TopicSummary {
            topic_id: TopicId::new(format!("extra-topic-{index}")).expect("valid topic id"),
            title: (*title).to_owned(),
            target_level: MasteryLevel::GUIDED,
            subskill_count: 0,
            parent_topic: None,
            sources: Vec::new(),
            is_book_container: false,
        });
    }
    fixture
}

fn launcher_many_chapters() -> LauncherFixture {
    let book = TopicId::new(BOOK_TOPIC).expect("valid book topic id");
    let source = SourceId::new(BOOK_SOURCE).expect("valid source id");
    let chapter = |index: usize, title: &str, subskill_count: usize| TopicSummary {
        topic_id: TopicId::new(format!("{BOOK_TOPIC}-ch{:02}-chapter", index + 1))
            .expect("valid chapter topic id"),
        title: title.to_owned(),
        target_level: MasteryLevel::GUIDED,
        subskill_count,
        parent_topic: Some(book.clone()),
        sources: vec![source.clone()],
        is_book_container: false,
    };
    LauncherFixture {
        sessions: Vec::new(),
        captures: Vec::new(),
        topics: vec![
            TopicSummary {
                topic_id: book.clone(),
                title: "Distributed systems".to_owned(),
                target_level: MasteryLevel::INDEPENDENT,
                subskill_count: 0,
                parent_topic: None,
                sources: vec![source.clone()],
                is_book_container: true,
            },
            chapter(0, "Foundations of consensus", 4),
            chapter(1, "Fault models and failure detectors", 0),
            chapter(2, "Replication and log compaction", 0),
            TopicSummary {
                topic_id: topic("raft-consensus"),
                title: "Raft Consensus".to_owned(),
                target_level: MasteryLevel::INDEPENDENT,
                subskill_count: 4,
                parent_topic: None,
                sources: Vec::new(),
                is_book_container: false,
            },
        ],
        sources: vec![
            book_source_summary(vec![book]),
            SourceSummary {
                source_id: SourceId::new("raft-consensus-paper").expect("valid source id"),
                title: "Raft consensus paper".to_owned(),
                kind: SourceKind::Pdf,
                origin_path: "/notes/raft-consensus.pdf".to_owned(),
                chunk_count: 12,
                ingested_at: fixture_at(),
                topics: vec![topic("raft-consensus")],
            },
        ],
        selected_sources: vec![source],
        outlines: vec![book_outline()],
        selected_chapters: BTreeSet::from([1, 3]),
        notice: None,
    }
}

fn section(
    source_id: &SourceId,
    index: u32,
    title: &str,
    page_start: u32,
    page_end: u32,
) -> SourceSection {
    SourceSection {
        source_id: source_id.clone(),
        section_index: index,
        title: title.to_owned(),
        level: 1,
        page_start: Some(page_start),
        page_end: Some(page_end),
        chunk_start: page_start.saturating_sub(1),
        chunk_end: page_end.saturating_sub(1),
    }
}

fn book_outline() -> GetSourceOutlineResult {
    let source_id = SourceId::new(BOOK_SOURCE).expect("valid source id");
    let sections = BOOK_CHAPTERS
        .iter()
        .enumerate()
        .map(|(index, title)| {
            let first_page = index as u32 * 20 + 1;
            section(&source_id, index as u32, title, first_page, first_page + 19)
        })
        .collect();
    GetSourceOutlineResult {
        source: book_source_summary(vec![TopicId::new(BOOK_TOPIC).expect("valid book topic id")]),
        sections,
    }
}

/// A deterministic outline for every fixture source, so the chapter chooser works offline.
fn fixture_outline(
    sources: &[SourceSummary],
    source_id: &SourceId,
) -> Option<GetSourceOutlineResult> {
    let source = sources
        .iter()
        .find(|source| &source.source_id == source_id)?
        .clone();
    let sections = match source_id.as_str() {
        BOOK_SOURCE => book_outline().sections,
        "raft-consensus-paper" => vec![
            section(source_id, 0, "Introduction and problem statement", 1, 3),
            section(source_id, 1, "Leader election and log replication", 4, 8),
            section(source_id, 2, "Safety proof and cluster changes", 9, 12),
        ],
        "intersect-core" => vec![
            section(source_id, 0, "Source ingestion and chunking", 0, 0),
            section(source_id, 1, "Retrieval and grounded tutoring", 0, 0),
            section(source_id, 2, "Vault storage and recovery", 0, 0),
        ],
        _ if matches!(source.kind, SourceKind::Pdf | SourceKind::Markdown) => {
            ["Introduction", "Foundations", "Applications", "Summary"]
                .iter()
                .enumerate()
                .map(|(index, title)| {
                    let first_page = index as u32 * 10 + 1;
                    section(source_id, index as u32, title, first_page, first_page + 9)
                })
                .collect()
        }
        _ => return None,
    };
    Some(GetSourceOutlineResult { source, sections })
}

fn slugify(raw: &str) -> String {
    let mut slug = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.trim_end_matches('-').to_owned()
}

/// The canned `ingest_source`: the kind follows the path's extension (no extension is a
/// folder), the chunk count is fixed per kind, and a folder reports two skipped entries so
/// the skipped list is visible offline. An archive or an executable is refused.
fn fixture_ingest(inner: &mut FixtureInner, params: IngestSourceParams) -> TransportEvent {
    let path = std::path::Path::new(&params.path);
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let (kind, chunk_count, skipped) = match extension.as_str() {
        "pdf" => (SourceKind::Pdf, 120, Vec::new()),
        "md" | "markdown" => (SourceKind::Markdown, 18, Vec::new()),
        "" => (
            SourceKind::Codebase,
            64,
            vec![
                "assets/logo.png: unsupported file type".to_owned(),
                "notes/draft.docx: unsupported file type".to_owned(),
            ],
        ),
        "txt" | "rs" | "py" | "ts" | "js" | "toml" => (SourceKind::File, 6, Vec::new()),
        other => {
            return TransportEvent::SourceIngestFailed(ResponseError::Typed(
                RpcError::InvalidParams {
                    message: format!("unsupported source type `.{other}`"),
                },
            ));
        }
    };
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("source");
    let title = params
        .title
        .clone()
        .unwrap_or_else(|| stem.replace(['-', '_'], " "));
    let id = params
        .source_id
        .clone()
        .or_else(|| SourceId::new(slugify(stem)).ok())
        .unwrap_or_else(|| SourceId::new("source").expect("valid source id"));
    let existing = inner
        .launcher
        .sources
        .iter()
        .find(|source| source.source_id == id)
        .cloned();
    let reused_existing = existing.is_some();
    let source = existing.unwrap_or_else(|| {
        let source = SourceSummary {
            source_id: id,
            title,
            kind,
            origin_path: params.path.clone(),
            chunk_count,
            ingested_at: fixture_at(),
            topics: Vec::new(),
        };
        inner.launcher.sources.push(source.clone());
        inner.vectors += chunk_count;
        source
    });
    TransportEvent::SourceIngested(IngestSourceResult {
        chunk_count: source.chunk_count,
        source,
        reused_existing,
        skipped,
    })
}

/// The canned `plan_book`: one chapter per outline section (or per requested section), a
/// book container, and the topic list updated so a refresh shows them.
fn fixture_plan_book(inner: &mut FixtureInner, params: PlanBookParams) -> TransportEvent {
    let failed = |error: RpcError| TransportEvent::BookPlanFailed(ResponseError::Typed(error));
    if let Some(code) = &params.study_language
        && !matches!(code.as_str(), "en" | "sv")
    {
        return failed(RpcError::InvalidParams {
            message: format!("unknown study language `{code}`; use `en` or `sv`"),
        });
    }
    let Some(outline) = fixture_outline(&inner.launcher.sources, &params.source_id) else {
        return failed(RpcError::NotFound {
            what: format!("source {}", params.source_id),
        });
    };
    let sections: Vec<&SourceSection> = outline
        .sections
        .iter()
        .filter(|section| {
            params.section_indices.is_empty()
                || params.section_indices.contains(&section.section_index)
        })
        .collect();
    if sections.is_empty() {
        return failed(RpcError::InvalidParams {
            message: "source has no extracted outline sections".to_owned(),
        });
    }
    let title = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| outline.source.title.clone());
    let level = params.target_level.unwrap_or(MasteryLevel::GUIDED);
    let book_id = TopicId::new(slugify(&title)).unwrap_or_else(|_| topic("book"));
    let parent = TopicSummary {
        topic_id: book_id.clone(),
        title: title.clone(),
        target_level: level,
        subskill_count: 0,
        parent_topic: None,
        sources: vec![params.source_id.clone()],
        is_book_container: true,
    };
    let chapters: Vec<TopicSummary> = sections
        .iter()
        .enumerate()
        .map(|(index, section)| TopicSummary {
            topic_id: TopicId::new(format!(
                "{}-ch{:02}-{}",
                book_id.as_str(),
                index + 1,
                slugify(&section.title)
            ))
            .unwrap_or_else(|_| topic("chapter")),
            title: section.title.clone(),
            target_level: level,
            subskill_count: 0,
            parent_topic: Some(book_id.clone()),
            sources: vec![params.source_id.clone()],
            is_book_container: false,
        })
        .collect();
    let topics = &mut inner.launcher.topics;
    topics.retain(|existing| {
        existing.topic_id != book_id && existing.parent_topic.as_ref() != Some(&book_id)
    });
    topics.push(parent.clone());
    topics.extend(chapters.iter().cloned());
    if let Some(source) = inner
        .launcher
        .sources
        .iter_mut()
        .find(|source| source.source_id == params.source_id)
        && !source.topics.contains(&book_id)
    {
        source.topics.push(book_id);
    }
    TransportEvent::BookPlanned(PlanBookResult {
        parent_topic: parent,
        chapter_topics: chapters,
    })
}

// ---- Delete and start over -------------------------------------------------------------------

/// The fixture desk for the delete and start-over scenes: a three-chapter book with its source,
/// a stand-alone track with its paper, an open session and two captured concepts.
fn launcher_removal() -> LauncherFixture {
    let mut fixture = launcher_many_chapters();
    if let Some(populated) = launcher_fixture("launcher") {
        fixture.sessions = populated.sessions;
        fixture.captures = populated.captures;
    }
    fixture.selected_sources.clear();
    fixture.outlines.clear();
    fixture.selected_chapters.clear();
    fixture
}

/// What a removal would change on the canned desk named `scene`, for the snapshot scenes that
/// open a confirm card without a transport round trip.
pub fn fixture_removal_preview(scene: &str, target: &RemovalTarget) -> Option<RemovalPreview> {
    let launcher = launcher_fixture(scene)?;
    fixture_removal_plan(&launcher, target)
        .ok()
        .map(|plan| plan.preview)
}

struct FixtureRemovalPlan {
    preview: RemovalPreview,
    topics: BTreeSet<TopicId>,
    /// Sources removed along with the topics (only when asked to).
    sources: BTreeSet<SourceId>,
}

/// Counts what a removal changes from the canned desk, the way the daemon counts it from the
/// vault, so the fixture desk lets the same confirm flow run offline.
fn fixture_removal_plan(
    launcher: &LauncherFixture,
    target: &RemovalTarget,
) -> Result<FixtureRemovalPlan, RpcError> {
    let not_found = |what: &str| RpcError::NotFound {
        what: what.to_owned(),
    };
    let blank = |operation, target: String, title: String| RemovalPreview {
        operation,
        target,
        title,
        is_book: false,
        chapters: 0,
        skills: 0,
        shared_skills_kept: 0,
        sessions: 0,
        beliefs: 0,
        sources: 0,
        removable_sources: 0,
        blocked_by: Vec::new(),
    };
    match target {
        RemovalTarget::Topic {
            topic_id,
            delete_sources,
        } => topic_plan(launcher, topic_id, *delete_sources, false),
        RemovalTarget::ResetTopic { topic_id } => topic_plan(launcher, topic_id, false, true),
        RemovalTarget::Session { session_id } => {
            let session = launcher
                .sessions
                .iter()
                .find(|session| &session.session_id == session_id)
                .ok_or_else(|| not_found(&format!("session {session_id}")))?;
            let title = session
                .topic
                .as_ref()
                .and_then(|id| launcher.topics.iter().find(|topic| &topic.topic_id == id))
                .map_or_else(|| "Session".to_owned(), |topic| topic.title.clone());
            let mut preview = blank(
                RemovalOperation::DeleteSession,
                session_id.to_string(),
                title,
            );
            preview.sessions = 1;
            Ok(FixtureRemovalPlan {
                preview,
                topics: BTreeSet::new(),
                sources: BTreeSet::new(),
            })
        }
        RemovalTarget::Source { source_id } => {
            let source = launcher
                .sources
                .iter()
                .find(|source| &source.source_id == source_id)
                .ok_or_else(|| not_found(&format!("source {source_id}")))?;
            let mut preview = blank(
                RemovalOperation::DeleteSource,
                source_id.to_string(),
                source.title.clone(),
            );
            preview.sources = 1;
            preview.blocked_by = launcher
                .topics
                .iter()
                .filter(|topic| source.topics.contains(&topic.topic_id))
                .map(|topic| intersect_protocol::TopicRef {
                    topic_id: topic.topic_id.clone(),
                    title: topic.title.clone(),
                })
                .collect();
            Ok(FixtureRemovalPlan {
                preview,
                topics: BTreeSet::new(),
                sources: BTreeSet::from([source_id.clone()]),
            })
        }
        RemovalTarget::Capture { capture_id } => {
            let capture = launcher
                .captures
                .iter()
                .find(|capture| &capture.id == capture_id)
                .ok_or_else(|| not_found(&format!("capture {capture_id}")))?;
            Ok(FixtureRemovalPlan {
                preview: blank(
                    RemovalOperation::DeleteCapture,
                    capture_id.to_string(),
                    capture.concept.clone(),
                ),
                topics: BTreeSet::new(),
                sources: BTreeSet::new(),
            })
        }
    }
}

fn topic_plan(
    launcher: &LauncherFixture,
    topic_id: &TopicId,
    delete_sources: bool,
    reset: bool,
) -> Result<FixtureRemovalPlan, RpcError> {
    let root = launcher
        .topics
        .iter()
        .find(|topic| &topic.topic_id == topic_id)
        .ok_or_else(|| RpcError::NotFound {
            what: format!("topic {topic_id}"),
        })?;
    let mut topics = BTreeSet::from([topic_id.clone()]);
    for topic in &launcher.topics {
        if topic.parent_topic.as_ref() == Some(topic_id) {
            topics.insert(topic.topic_id.clone());
        }
    }
    let affected = || {
        launcher
            .topics
            .iter()
            .filter(|topic| topics.contains(&topic.topic_id))
    };
    let removable: BTreeSet<SourceId> = launcher
        .sources
        .iter()
        .filter(|source| {
            !source.topics.is_empty() && source.topics.iter().all(|id| topics.contains(id))
        })
        .map(|source| source.source_id.clone())
        .collect();
    let preview = RemovalPreview {
        operation: if reset {
            RemovalOperation::ResetTopic
        } else {
            RemovalOperation::DeleteTopic
        },
        target: topic_id.to_string(),
        title: root.title.clone(),
        is_book: root.is_book_container,
        chapters: if root.is_book_container {
            topics.len() - 1
        } else {
            0
        },
        skills: affected().map(|topic| topic.subskill_count).sum(),
        shared_skills_kept: 0,
        sessions: launcher
            .sessions
            .iter()
            .filter(|session| {
                session
                    .topic
                    .as_ref()
                    .is_some_and(|topic| topics.contains(topic))
            })
            .count(),
        beliefs: 0,
        sources: if delete_sources && !reset {
            removable.len()
        } else {
            0
        },
        removable_sources: if reset { 0 } else { removable.len() },
        blocked_by: Vec::new(),
    };
    Ok(FixtureRemovalPlan {
        preview,
        topics,
        sources: if delete_sources && !reset {
            removable
        } else {
            BTreeSet::new()
        },
    })
}

/// Applies a removal to the canned desk and answers like the daemon: the counts, and a trash
/// folder the files would have gone to.
fn fixture_remove(launcher: &mut LauncherFixture, target: &RemovalTarget) -> TransportEvent {
    let plan = match fixture_removal_plan(launcher, target) {
        Ok(plan) => plan,
        Err(error) => return TransportEvent::RemovalFailed(ResponseError::Typed(error)),
    };
    if !plan.preview.blocked_by.is_empty() {
        return TransportEvent::RemovalFailed(ResponseError::Typed(RpcError::Engine {
            message: "This source is still used by a track. Delete or start those over first."
                .to_owned(),
        }));
    }
    match target {
        RemovalTarget::Topic { .. } => {
            launcher
                .topics
                .retain(|topic| !plan.topics.contains(&topic.topic_id));
            launcher.sessions.retain(|session| {
                !session
                    .topic
                    .as_ref()
                    .is_some_and(|topic| plan.topics.contains(topic))
            });
            launcher
                .sources
                .retain(|source| !plan.sources.contains(&source.source_id));
            for source in &mut launcher.sources {
                source.topics.retain(|topic| !plan.topics.contains(topic));
            }
        }
        RemovalTarget::ResetTopic { .. } => {
            launcher.sessions.retain(|session| {
                !session
                    .topic
                    .as_ref()
                    .is_some_and(|topic| plan.topics.contains(topic))
            });
        }
        RemovalTarget::Session { session_id } => {
            launcher
                .sessions
                .retain(|session| &session.session_id != session_id);
        }
        RemovalTarget::Source { source_id } => {
            launcher
                .sources
                .retain(|source| &source.source_id != source_id);
        }
        RemovalTarget::Capture { capture_id } => {
            launcher
                .captures
                .retain(|capture| &capture.id != capture_id);
        }
    }
    TransportEvent::RemovalDone(RemovalResult {
        trash_path: format!("~/Vault/.trash/20261208T120000Z-{}", plan.preview.target),
        preview: plan.preview,
    })
}
