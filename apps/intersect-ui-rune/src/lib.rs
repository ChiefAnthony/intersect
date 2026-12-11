#![forbid(unsafe_code)]

pub mod app;
pub mod components;
pub mod launcher;
pub mod library;
pub mod removal;
pub mod settings;
pub mod shortcuts;
pub mod surfaces;
pub mod theme;
pub mod transport;
pub mod update;

pub use app::{
    SurfaceDraft, UiAppState, app_spec, coalesce_line_spans, configure_initial_transport,
};

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, VecDeque};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use intersect_domain::{
        ActiveWorkspaceView, CodeSpan, Command, ConfidencePct, DifficultyBias, DifficultyDirection,
        FlawSpotterArtifact, MasteryLevel, SchedulerConfig, SemanticSurface, SessionId,
        SessionStage, SourceId, SourceScope, SourceSection, TrackPhase, UserSubmission,
        validate_flaw_artifact,
    };
    use intersect_protocol::{
        AUTO_EMBEDDER, ApiKeyStatus, BackfillEmbeddingsResult, CreateCaptureParams,
        CreateCaptureResult, GetSourceOutlineResult, IngestSourceParams, IngestSourceResult,
        ListCapturesResult, ListModelsResult, ListSessionsResult, ListTopicsResult, ModelInfo,
        PlanBookParams, PlanBookResult, RebuildVaultResult, RequestId, RpcError, SessionAccepted,
        SetApiKeyParams, SettingsResult, StartTrackParams, UpdateSettingsParams,
    };
    use rune::{Key, KeyEvent, Mods, TextEdit, Tx};

    use crate::app::{ProtocolMismatchInfo, SurfaceDraft, UiAppState, coalesce_line_spans};
    use crate::library::{IngestOutcome, StudyLanguageChoice, can_plan_book};
    use crate::shortcuts::{
        ActionContext, PRIMARY_ACTIONS, PrimaryCommand, ShortcutAction, handle_key_event,
        route_key_event,
    };
    use crate::surfaces::flaw_spotter::strip_line_number_prefix;
    use crate::surfaces::launcher::{topic_groups, topic_meta};
    use crate::transport::fixture::{
        FixtureTransport, fixture_for_scene, fixture_settings, launcher_fixture,
    };
    use crate::transport::{
        ConnectionStatus, MaintenanceAction, ResponseError, TransportError, TransportEvent,
        WorkspaceTransport,
    };

    #[derive(Debug, Clone, PartialEq)]
    enum RecordedRequest {
        Dispatch(Command),
        Attach(SessionId),
        ListSessions,
        ListCaptures,
        ListTopics,
        StartTrack(StartTrackParams),
        ResumeSession(Option<SessionId>),
        StartReview(bool),
        GetSourceOutline(SourceId),
        GetSettings,
        UpdateSettings(UpdateSettingsParams),
        ListModels(String),
        SetApiKey(SetApiKeyParams),
        ListSources,
        IngestSource(IngestSourceParams),
        PlanBook(PlanBookParams),
        CreateCapture(CreateCaptureParams),
        RebuildVault,
        BackfillEmbeddings,
        Detach,
    }

    struct RecordingTransport {
        dispatched: Mutex<Vec<Command>>,
        requests: Mutex<Vec<RecordedRequest>>,
        queue: Mutex<VecDeque<TransportEvent>>,
        next_id: AtomicU64,
    }

    impl RecordingTransport {
        fn new() -> Self {
            Self {
                dispatched: Mutex::new(Vec::new()),
                requests: Mutex::new(Vec::new()),
                queue: Mutex::new(VecDeque::new()),
                next_id: AtomicU64::new(1),
            }
        }

        fn dispatched(&self) -> Vec<Command> {
            self.dispatched.lock().expect("recording lock").clone()
        }

        fn record(&self, request: RecordedRequest) -> Result<RequestId, TransportError> {
            self.requests.lock().expect("recording lock").push(request);
            Ok(RequestId::Number(
                self.next_id.fetch_add(1, Ordering::Relaxed),
            ))
        }

        fn take_requests(&self) -> Vec<RecordedRequest> {
            std::mem::take(&mut *self.requests.lock().expect("recording lock"))
        }
    }

    impl WorkspaceTransport for RecordingTransport {
        fn dispatch(&self, cmd: Command) -> Result<RequestId, TransportError> {
            self.dispatched
                .lock()
                .expect("recording lock")
                .push(cmd.clone());
            self.record(RecordedRequest::Dispatch(cmd))
        }

        fn attach_session(&self, session_id: SessionId) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::Attach(session_id))
        }

        fn list_sessions(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::ListSessions)
        }

        fn list_captures(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::ListCaptures)
        }

        fn list_topics(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::ListTopics)
        }

        fn start_track(&self, params: StartTrackParams) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::StartTrack(params))
        }

        fn resume_session(
            &self,
            session_id: Option<SessionId>,
        ) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::ResumeSession(session_id))
        }

        fn start_review(&self, quick: bool) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::StartReview(quick))
        }

        fn get_source_outline(&self, source_id: SourceId) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::GetSourceOutline(source_id))
        }

        fn get_settings(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::GetSettings)
        }

        fn update_settings(
            &self,
            params: UpdateSettingsParams,
        ) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::UpdateSettings(params))
        }

        fn list_models(&self, provider: &str) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::ListModels(provider.to_owned()))
        }

        fn set_api_key(&self, params: SetApiKeyParams) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::SetApiKey(params))
        }

        fn list_sources(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::ListSources)
        }

        fn ingest_source(&self, params: IngestSourceParams) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::IngestSource(params))
        }

        fn plan_book(&self, params: PlanBookParams) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::PlanBook(params))
        }

        fn create_capture(&self, params: CreateCaptureParams) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::CreateCapture(params))
        }

        fn rebuild_vault(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::RebuildVault)
        }

        fn backfill_embeddings(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::BackfillEmbeddings)
        }

        fn detach_session(&self) -> Result<RequestId, TransportError> {
            self.record(RecordedRequest::Detach)
        }

        fn try_recv(&self) -> Option<TransportEvent> {
            self.queue.lock().expect("recording lock").pop_front()
        }

        fn set_waker(&self, _waker: rune::Waker) {}

        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Fixture
        }
    }

    fn launcher_state() -> (UiAppState, Arc<RecordingTransport>) {
        let recorder = Arc::new(RecordingTransport::new());
        let transport: Arc<dyn WorkspaceTransport> = recorder.clone();
        let mut state = UiAppState::new(transport);
        let fixture = launcher_fixture("launcher").expect("launcher fixture");
        state.apply_transport_event(TransportEvent::SessionsListed(ListSessionsResult {
            sessions: fixture.sessions,
        }));
        state.apply_transport_event(TransportEvent::CapturesListed(ListCapturesResult {
            captures: fixture.captures,
        }));
        state.apply_transport_event(TransportEvent::TopicsListed(ListTopicsResult {
            topics: fixture.topics,
        }));
        state.apply_transport_event(TransportEvent::SourcesListed(
            intersect_protocol::ListSourcesResult {
                sources: fixture.sources,
            },
        ));
        let _ = recorder.take_requests();
        (state, recorder)
    }

    fn state_with_view(scene: &str) -> (UiAppState, Arc<RecordingTransport>) {
        let recorder = Arc::new(RecordingTransport::new());
        let transport: Arc<dyn WorkspaceTransport> = recorder.clone();
        let mut state = UiAppState::new(transport);
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: fixture_for_scene(scene),
            is_header_only: false,
            view_seq: 1,
        });
        (state, recorder)
    }

    fn write_prompt_draft(state: &mut UiAppState, text: &str) {
        let SurfaceDraft::PromptAndReason { final_answer, .. } = &mut state.draft else {
            panic!("expected PromptAndReason draft");
        };
        *final_answer = TextEdit::new(text);
    }

    fn draft_final_answer(state: &UiAppState) -> &str {
        let SurfaceDraft::PromptAndReason { final_answer, .. } = &state.draft else {
            panic!("expected PromptAndReason draft");
        };
        final_answer.text.as_str()
    }

    fn pending_id(state: &UiAppState) -> RequestId {
        state
            .pending_request
            .clone()
            .expect("a dispatched request is pending")
    }

    fn debrief_state(
        phase: TrackPhase,
        track_completed: bool,
    ) -> (UiAppState, Arc<RecordingTransport>) {
        let recorder = Arc::new(RecordingTransport::new());
        let transport: Arc<dyn WorkspaceTransport> = recorder.clone();
        let mut state = UiAppState::new(transport);
        let mut view = fixture_for_scene("debrief");
        view.header.phase = phase;
        if let SemanticSurface::SessionDebriefSurface {
            track_completed: completed,
            ..
        } = &mut view.surface
        {
            *completed = track_completed;
        }
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view,
            is_header_only: false,
            view_seq: 1,
        });
        (state, recorder)
    }

    fn cmd_event(key: Key, shift: bool) -> KeyEvent {
        KeyEvent {
            key,
            mods: Mods {
                cmd: true,
                shift,
                ..Mods::default()
            },
        }
    }

    fn state_for_context(context: ActionContext) -> (UiAppState, Arc<RecordingTransport>) {
        let (state, recorder) = match context {
            ActionContext::Launcher => launcher_state(),
            ActionContext::IntentGuard => state_with_view("intent_guard"),
            ActionContext::Answering => {
                let (mut state, recorder) = state_with_view("prompt_reason");
                write_prompt_draft(&mut state, "table answer");
                (state, recorder)
            }
            ActionContext::SandboxExercise => state_with_view("sandbox_exercise"),
            ActionContext::PlacementReview => state_with_view("placement_review"),
            ActionContext::SkillMap => state_with_view("skill_map"),
            ActionContext::BlockDebrief => debrief_state(TrackPhase::DeepStudySession, false),
            ActionContext::TrackDebrief => debrief_state(TrackPhase::Completed, true),
            ActionContext::CompletedReview => debrief_state(TrackPhase::Completed, false),
        };
        let _ = recorder.take_requests();
        (state, recorder)
    }

    fn assert_table_outcome(
        context: ActionContext,
        command: PrimaryCommand,
        recorder: &Arc<RecordingTransport>,
    ) {
        let expected_submission = |submit_final: bool| {
            let SemanticSurface::SandboxExerciseSurface {
                starter_artifact, ..
            } = &fixture_for_scene("sandbox_exercise").surface
            else {
                panic!("sandbox fixture lost its surface");
            };
            Command::SubmitAnswer {
                submission: UserSubmission::SandboxExercise {
                    submitted_artifact: starter_artifact.clone(),
                    submit_final,
                    confidence_pct: ConfidencePct::new(50).expect("valid confidence"),
                },
            }
        };
        match command {
            PrimaryCommand::ActivateLauncherRow => {
                assert_eq!(
                    recorder.take_requests(),
                    vec![RecordedRequest::ResumeSession(Some(
                        SessionId::new("sess-00000001").expect("valid session id")
                    ))],
                    "{context:?} should open the focused row"
                );
                assert!(recorder.dispatched().is_empty());
            }
            PrimaryCommand::ReturnToLauncher => {
                assert_eq!(
                    recorder.take_requests(),
                    vec![RecordedRequest::Detach],
                    "{context:?} should return to the desk"
                );
                assert!(recorder.dispatched().is_empty());
            }
            PrimaryCommand::ConfirmIntent { mastery_track } => assert_eq!(
                recorder.dispatched(),
                vec![Command::ConfirmIntent { mastery_track }]
            ),
            PrimaryCommand::SubmitAnswer => assert_eq!(
                recorder.dispatched(),
                vec![Command::SubmitAnswer {
                    submission: UserSubmission::PromptAndReason {
                        reasoning_scratchpad: String::new(),
                        final_answer: "table answer".to_owned(),
                        confidence_pct: ConfidencePct::new(50).expect("valid confidence"),
                    },
                }]
            ),
            PrimaryCommand::SubmitFinal => {
                assert_eq!(recorder.dispatched(), vec![expected_submission(true)])
            }
            PrimaryCommand::RunTests => {
                assert_eq!(recorder.dispatched(), vec![expected_submission(false)])
            }
            PrimaryCommand::ConfirmPlacement => assert_eq!(
                recorder.dispatched(),
                vec![Command::ConfirmPlacement {
                    override_focus: None
                }]
            ),
            PrimaryCommand::ReturnToStudy => {
                assert_eq!(recorder.dispatched(), vec![Command::ReturnToStudy])
            }
            PrimaryCommand::StartNextBlock => {
                assert_eq!(recorder.dispatched(), vec![Command::StartNextBlock])
            }
            PrimaryCommand::EndBlock => {
                assert_eq!(recorder.dispatched(), vec![Command::EndBlock])
            }
        }
    }

    #[test]
    fn coalesce_line_spans_merges_contiguous_ranges() {
        let lines = BTreeSet::from([2, 3, 4, 7, 9, 10]);
        let spans = coalesce_line_spans(&lines);
        assert_eq!(
            spans,
            vec![
                CodeSpan {
                    start_line: 2,
                    end_line: 4
                },
                CodeSpan {
                    start_line: 7,
                    end_line: 7
                },
                CodeSpan {
                    start_line: 9,
                    end_line: 10
                },
            ]
        );
        assert!(coalesce_line_spans(&BTreeSet::new()).is_empty());
    }

    #[test]
    fn header_only_updates_preserve_draft_while_surface_changes_reset_it() {
        let transport = Arc::new(FixtureTransport::new("prompt_reason"));
        let mut state = UiAppState::new(transport);
        let initial_rev = state.view_revision;

        if let SurfaceDraft::PromptAndReason {
            scratchpad,
            final_answer,
            confidence_pct,
            ..
        } = &mut state.draft
        {
            *scratchpad = TextEdit::new("Vec reallocation moves heap buffer");
            *final_answer = TextEdit::new("Dangling pointer after push");
            *confidence_pct = 82;
        } else {
            panic!("expected PromptAndReason draft");
        }

        // Difficulty change is header-only: draft & view_revision must remain intact.
        state.dispatch_command(Command::SetDifficulty {
            direction: DifficultyDirection::Harder,
        });
        assert_eq!(state.view_revision, initial_rev);
        assert_eq!(
            state.active_view.as_ref().unwrap().header.difficulty,
            DifficultyBias::Harder
        );
        if let SurfaceDraft::PromptAndReason {
            final_answer,
            confidence_pct,
            ..
        } = &state.draft
        {
            assert_eq!(final_answer.text, "Dangling pointer after push");
            assert_eq!(*confidence_pct, 82);
        } else {
            panic!("draft should stay PromptAndReason");
        }

        // Pause & Resume are header-only: draft must remain intact.
        state.dispatch_command(Command::PauseSession);
        assert!(state.is_paused());
        assert_eq!(state.view_revision, initial_rev);
        state.dispatch_command(Command::ResumeSession);
        assert!(!state.is_paused());
        assert_eq!(state.view_revision, initial_rev);

        // Switching surface to SkillMap increments view_revision and resets draft.
        state.dispatch_command(Command::ShowProgress);
        assert_eq!(state.view_revision, initial_rev + 1);
        assert!(matches!(state.draft, SurfaceDraft::SkillMap { .. }));
    }

    #[test]
    fn empty_draft_sets_validation_error_without_dispatching() {
        let transport = Arc::new(FixtureTransport::new("prompt_reason"));
        let mut state = UiAppState::new(transport);
        let rev_before = state.view_revision;

        state.submit_active_surface();
        assert!(state.validation_error.is_some());
        assert_eq!(state.view_revision, rev_before);

        if let SurfaceDraft::PromptAndReason { final_answer, .. } = &mut state.draft {
            *final_answer = TextEdit::new("push may reallocate and invalidate &v[0]");
        }
        state.submit_active_surface();
        assert!(state.validation_error.is_none());
        assert_eq!(state.view_revision, rev_before + 1);
        assert!(matches!(
            state.active_view.as_ref().unwrap().surface,
            SemanticSurface::FlawSpotterSurface { .. }
        ));
    }

    #[test]
    fn debrief_submission_dispatches_the_block_command_for_the_completion_state() {
        let (mut nonterminal, nonterminal_transport) =
            debrief_state(TrackPhase::DeepStudySession, false);
        nonterminal.submit_active_surface();
        assert_eq!(
            nonterminal_transport.dispatched(),
            vec![Command::StartNextBlock]
        );

        let (mut terminal, terminal_transport) = debrief_state(TrackPhase::Completed, true);
        let _ = terminal_transport.take_requests();
        terminal.submit_active_surface();
        assert!(terminal_transport.dispatched().is_empty());
        assert_eq!(
            terminal_transport.take_requests(),
            vec![RecordedRequest::Detach]
        );

        let (mut review_done, review_transport) = debrief_state(TrackPhase::Completed, false);
        let _ = review_transport.take_requests();
        review_done.submit_active_surface();
        assert!(review_transport.dispatched().is_empty());
        assert_eq!(
            review_transport.take_requests(),
            vec![RecordedRequest::Detach]
        );
    }

    #[test]
    fn flaw_spotter_strips_m2_line_prefixes_and_fixture_matches_domain_validator() {
        assert_eq!(strip_line_number_prefix("1: let x = 1;", 1), "let x = 1;");
        assert_eq!(strip_line_number_prefix("2:", 2), "");
        assert_eq!(strip_line_number_prefix("plain line", 3), "plain line");
        assert_eq!(strip_line_number_prefix("1:wrong", 1), "1:wrong");

        let view = fixture_for_scene("flaw_spotter");
        let SemanticSurface::FlawSpotterSurface {
            numbered_artifact,
            language_or_domain,
            prompt_question,
        } = view.surface
        else {
            panic!("expected FlawSpotterSurface");
        };
        let artifact = FlawSpotterArtifact {
            numbered_artifact,
            language_or_domain,
            prompt_question,
            flaw_spans: vec![CodeSpan {
                start_line: 2,
                end_line: 3,
            }],
            answer_explanation: "push may reallocate while first borrows items[0]".to_owned(),
        };
        assert_eq!(validate_flaw_artifact(&artifact), Ok(()));
    }

    #[test]
    fn fixture_m2_commands_and_review_phase_guards_match_engine_rules() {
        let transport = Arc::new(FixtureTransport::new("debrief"));
        let mut state = UiAppState::new(transport);

        state.dispatch_command(Command::EndBlock);
        assert!(state.is_paused());

        state.dispatch_command(Command::ResumeSession);
        state.dispatch_command(Command::StartNextBlock);
        let view = state.active_view.as_ref().unwrap();
        assert_eq!(view.header.phase, TrackPhase::DeepStudySession);
        assert_eq!(view.header.stage, SessionStage::FrontierClimb);
        assert!(matches!(
            view.surface,
            SemanticSurface::PromptAndReasonSurface { .. }
        ));

        state.dispatch_command(Command::StartReview {
            session_id: SessionId::new("rev-test").unwrap(),
            quick: true,
            scheduler: SchedulerConfig::default(),
        });
        let review_view = state.active_view.as_ref().unwrap();
        assert_eq!(review_view.header.phase, TrackPhase::Review);
        assert_eq!(review_view.header.stage, SessionStage::ColdRecall);
        assert!(matches!(
            review_view.surface,
            SemanticSurface::PromptAndReasonSurface {
                scaffold_card: None,
                hint_locked: true,
                ..
            }
        ));
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('m'), false)),
            None
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command(']'), false)),
            None
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('['), false)),
            None
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('t'), true)),
            None
        );

        // Non-FrontierClimb stage blocks JustTellMe even on non-prompt surfaces.
        state.set_scene("teach_back");
        assert_eq!(
            state.active_view.as_ref().unwrap().header.stage,
            SessionStage::CompressedSynthesis
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('t'), true)),
            None
        );
    }

    #[test]
    fn shortcut_routing_respects_pause_placement_and_hint_lock_guards() {
        let transport = Arc::new(FixtureTransport::new("prompt_reason"));
        let mut state = UiAppState::new(transport);

        // Normal PromptAndReason shortcuts.
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Enter, false)),
            Some(ShortcutAction::Primary)
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('m'), false)),
            Some(ShortcutAction::ToggleProgress)
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command(']'), false)),
            Some(ShortcutAction::DifficultyHarder)
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('['), false)),
            Some(ShortcutAction::DifficultyEasier)
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('t'), true)),
            Some(ShortcutAction::JustTellMe)
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('/'), false)),
            Some(ShortcutAction::ToggleShortcutHelp)
        );
        // Cmd+Shift+Enter only fires on SandboxExercise.
        assert_eq!(route_key_event(&state, &cmd_event(Key::Enter, true)), None);

        // When paused, only TogglePause and ToggleShortcutHelp remain active.
        state.dispatch_command(Command::PauseSession);
        assert_eq!(route_key_event(&state, &cmd_event(Key::Enter, false)), None);
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('p'), true)),
            Some(ShortcutAction::TogglePause)
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('/'), false)),
            Some(ShortcutAction::ToggleShortcutHelp)
        );

        // PlacementReview disables Cmd+M.
        state.set_scene("placement_review");
        assert_eq!(
            state.active_view.as_ref().unwrap().header.phase,
            TrackPhase::PlacementReview
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('m'), false)),
            None
        );

        // SandboxExercise enables Cmd+Shift+Enter for running tests.
        state.set_scene("sandbox_exercise");
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Enter, true)),
            Some(ShortcutAction::Secondary)
        );

        // hint_locked blocks JustTellMe.
        state.set_scene("prompt_reason");
        state.dispatch_command(Command::JustTellMe);
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('t'), true)),
            None
        );
    }

    #[test]
    fn broadcast_does_not_clear_pending_but_the_matching_response_does() {
        let (mut state, recorder) = state_with_view("prompt_reason");
        state.dispatch_command(Command::PauseSession);
        let pending = pending_id(&state);
        assert_eq!(recorder.dispatched(), vec![Command::PauseSession]);

        // Another client's broadcast arrives before our own response.
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: fixture_for_scene("prompt_reason"),
            is_header_only: false,
            view_seq: 2,
        });
        assert_eq!(state.pending_request, Some(pending.clone()));

        // A response carrying a different id belongs to an older request.
        state.apply_transport_event(TransportEvent::Response {
            id: RequestId::Number(999),
            error: None,
        });
        assert_eq!(state.pending_request, Some(pending.clone()));

        state.apply_transport_event(TransportEvent::Response {
            id: pending,
            error: None,
        });
        assert!(!state.awaiting_response());
    }

    #[test]
    fn header_only_update_keeps_the_draft() {
        let (mut state, _) = state_with_view("prompt_reason");
        write_prompt_draft(&mut state, "keep me through a difficulty change");
        let revision = state.view_revision;

        let mut view = fixture_for_scene("prompt_reason");
        view.header.difficulty = DifficultyBias::Harder;
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view,
            is_header_only: true,
            view_seq: 2,
        });

        assert_eq!(state.view_revision, revision);
        assert_eq!(
            draft_final_answer(&state),
            "keep me through a difficulty change"
        );
        assert!(state.unsent_answer.is_none());
    }

    #[test]
    fn same_view_seq_snapshot_keeps_the_draft() {
        let (mut state, _) = state_with_view("prompt_reason");
        write_prompt_draft(&mut state, "keep me through a hydration");
        let revision = state.view_revision;

        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: fixture_for_scene("prompt_reason"),
            is_header_only: false,
            view_seq: 1,
        });

        assert_eq!(state.view_revision, revision);
        assert_eq!(draft_final_answer(&state), "keep me through a hydration");
        assert!(state.unsent_answer.is_none());
    }

    #[test]
    fn new_surface_reseeds_the_draft_and_keeps_it_as_an_unsent_note() {
        let (mut state, _) = state_with_view("prompt_reason");
        write_prompt_draft(&mut state, "my unsent proof");
        let revision = state.view_revision;

        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: fixture_for_scene("flaw_spotter"),
            is_header_only: false,
            view_seq: 2,
        });

        assert_eq!(state.view_revision, revision + 1);
        assert!(matches!(state.draft, SurfaceDraft::FlawSpotter { .. }));
        assert_eq!(
            state.unsent_answer.as_ref().map(|note| note.text.as_str()),
            Some("my unsent proof")
        );

        state.dismiss_unsent_answer();
        assert!(state.unsent_answer.is_none());
    }

    #[test]
    fn stale_view_keeps_the_draft_as_an_unsent_note() {
        let (mut state, _) = state_with_view("prompt_reason");
        write_prompt_draft(&mut state, "stale draft");
        state.dispatch_command(Command::PauseSession);

        state.apply_transport_event(TransportEvent::Response {
            id: pending_id(&state),
            error: Some(ResponseError::Typed(RpcError::StaleView { current_seq: 7 })),
        });

        assert!(!state.awaiting_response());
        assert!(
            state
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("view moved on")
        );
        assert_eq!(draft_final_answer(&state), "stale draft");
        assert_eq!(
            state.unsent_answer.as_ref().map(|note| note.text.as_str()),
            Some("stale draft")
        );

        // The authoritative snapshot reseeds the draft; the note survives.
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: fixture_for_scene("teach_back"),
            is_header_only: false,
            view_seq: 8,
        });
        assert!(matches!(state.draft, SurfaceDraft::TeachBack { .. }));
        assert_eq!(
            state.unsent_answer.as_ref().map(|note| note.text.as_str()),
            Some("stale draft")
        );
    }

    #[test]
    fn typed_errors_map_to_status_messages_and_protocol_mismatch_blocks_dispatch() {
        let cases = [
            (RpcError::Busy, "Tutor is still thinking…"),
            (
                RpcError::NotAttached,
                "No session is attached. Return to the launcher to continue.",
            ),
            (RpcError::NothingDue, "Nothing is due for review."),
        ];
        for (error, expected) in cases {
            let (mut state, _) = state_with_view("prompt_reason");
            state.dispatch_command(Command::PauseSession);
            state.apply_transport_event(TransportEvent::Response {
                id: pending_id(&state),
                error: Some(ResponseError::Typed(error)),
            });
            assert_eq!(state.last_error.as_deref(), Some(expected));
        }

        let (mut state, _) = state_with_view("prompt_reason");
        state.dispatch_command(Command::PauseSession);
        state.apply_transport_event(TransportEvent::Response {
            id: pending_id(&state),
            error: Some(ResponseError::Typed(RpcError::ProtocolMismatch {
                client_version: 1,
                server_version: 3,
            })),
        });
        assert_eq!(
            state.protocol_mismatch,
            Some(ProtocolMismatchInfo {
                client_version: 1,
                server_version: 3,
            })
        );

        let (mut state, recorder) = state_with_view("prompt_reason");
        state.apply_transport_event(TransportEvent::ProtocolMismatch {
            client_version: 1,
            server_version: 2,
        });
        assert_eq!(
            state.protocol_mismatch,
            Some(ProtocolMismatchInfo {
                client_version: 1,
                server_version: 2,
            })
        );
        assert!(!state.dispatch_enabled());
        state.dispatch_command(Command::PauseSession);
        assert!(recorder.dispatched().is_empty());
        assert!(!state.awaiting_response());

        let (mut state, _) = state_with_view("prompt_reason");
        state.dispatch_command(Command::PauseSession);
        state.apply_transport_event(TransportEvent::Response {
            id: pending_id(&state),
            error: Some(ResponseError::Message("framing broke".to_owned())),
        });
        assert_eq!(state.last_error.as_deref(), Some("framing broke"));
    }

    #[test]
    fn session_status_busy_drives_the_thinking_indicator() {
        let (mut state, _) = state_with_view("prompt_reason");
        assert!(!state.session_busy);

        state.apply_transport_event(TransportEvent::SessionStatus {
            busy: true,
            view_seq: 1,
            error: None,
        });
        assert!(state.session_busy);

        state.apply_transport_event(TransportEvent::SessionStatus {
            busy: false,
            view_seq: 2,
            error: None,
        });
        assert!(!state.session_busy);
    }

    #[test]
    fn a_failed_step_shows_its_error_and_retry_resumes_the_session() {
        let (mut state, recorder) = state_with_view("mapping_busy");
        let session = SessionId::new("sess-1517a38a").expect("session id");
        state.apply_transport_event(TransportEvent::SessionBound(SessionAccepted {
            session_id: session.clone(),
            view_seq: 1,
        }));
        state.apply_transport_event(TransportEvent::SessionStatus {
            busy: false,
            view_seq: 1,
            error: Some("agy failed: not signed in".to_owned()),
        });
        assert!(!state.session_busy);
        assert_eq!(
            state.session_error.as_deref(),
            Some("agy failed: not signed in")
        );

        recorder.take_requests();
        state.retry_session();
        state.retry_session();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::ResumeSession(Some(session))],
            "a second press while the first is in flight sends nothing"
        );

        // A refused retry keeps the error and the button.
        state.apply_transport_event(TransportEvent::RequestFailed(ResponseError::Message(
            "session actor is gone".to_owned(),
        )));
        assert!(state.session_error.is_some());
        state.retry_session();
        assert_eq!(recorder.take_requests().len(), 1);

        state.apply_transport_event(TransportEvent::SessionStatus {
            busy: true,
            view_seq: 1,
            error: None,
        });
        assert!(state.session_busy);
        assert!(state.session_error.is_none());
    }

    #[test]
    fn leaving_a_failed_session_drops_its_error() {
        let (mut state, _) = state_with_view("mapping_busy");
        state.session_error = Some("agy failed".to_owned());
        state.show_launcher();
        assert!(state.session_error.is_none());
    }

    #[test]
    fn dispatch_while_reconnecting_is_refused_with_a_visible_reason() {
        let reconnecting = ConnectionStatus::Reconnecting {
            attempt: 2,
            delay_ms: 500,
        };
        assert!(reconnecting.label().contains("attempt 2"));
        assert!(reconnecting.label().contains("500 ms"));
        assert!(reconnecting.label().contains("Daemon not reachable"));

        let (mut state, recorder) = state_with_view("prompt_reason");
        state.apply_transport_event(TransportEvent::ConnectionChanged(reconnecting));
        state.dispatch_command(Command::PauseSession);

        assert!(recorder.dispatched().is_empty());
        assert!(!state.awaiting_response());
        assert!(
            state
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("Waiting for the daemon connection")
        );

        state.apply_transport_event(TransportEvent::ConnectionChanged(
            ConnectionStatus::Disconnected {
                reason:
                    "/Users/learner/.intersect/run/abc.sock: No such file or directory (os error 2)"
                        .to_owned(),
            },
        ));
        assert!(state.last_error.is_none());
        assert_eq!(state.connection.label(), "Study daemon not reachable");
        assert!(
            state
                .connection
                .detail()
                .unwrap_or_default()
                .contains(".sock")
        );

        state.apply_transport_event(TransportEvent::ConnectionChanged(
            ConnectionStatus::Connected,
        ));
        assert!(state.last_error.is_none());
        state.dispatch_command(Command::PauseSession);
        assert_eq!(recorder.dispatched(), vec![Command::PauseSession]);
    }

    #[test]
    fn connection_labels_stay_calm_and_never_show_a_socket_path() {
        let cases = [
            ConnectionStatus::Connecting,
            ConnectionStatus::Connected,
            ConnectionStatus::Reconnecting {
                attempt: 3,
                delay_ms: 2000,
            },
            ConnectionStatus::Disconnected {
                reason:
                    "/Users/learner/.intersect/run/abc.sock: No such file or directory (os error 2)"
                        .to_owned(),
            },
        ];
        for status in cases {
            let label = status.label();
            assert!(!label.contains("/Users"), "{label}");
            assert!(!label.contains(".sock"), "{label}");
            assert!(!label.contains("os error"), "{label}");
        }
        assert_eq!(
            ConnectionStatus::Reconnecting {
                attempt: 3,
                delay_ms: 2000
            }
            .label(),
            "Daemon not reachable, retrying in 2 s (attempt 3)…"
        );
    }

    #[test]
    fn launcher_actions_send_the_right_rpc_params() {
        let (mut state, recorder) = launcher_state();
        assert!(state.shows_launcher());
        assert_eq!(state.launcher.sessions.len(), 2);
        assert_eq!(state.launcher.captures.len(), 2);

        state.launcher.topic_input = TextEdit::new("Raft Consensus");
        state.set_launcher_target_level(Some(MasteryLevel::INDEPENDENT));
        state.start_track_from_form();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::StartTrack(StartTrackParams {
                topic: Some("Raft Consensus".to_owned()),
                capture_id: None,
                target_level: Some(MasteryLevel::INDEPENDENT),
                ambiguous: false,
                source_ids: Vec::new(),
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            })]
        );
        state.launcher.binding = false;

        // The default target level is omitted so the daemon applies the vault default.
        state.launcher.topic_input = TextEdit::new("Ownership");
        state.set_launcher_target_level(None);
        state.start_track_from_form();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::StartTrack(StartTrackParams {
                topic: Some("Ownership".to_owned()),
                capture_id: None,
                target_level: None,
                ambiguous: false,
                source_ids: Vec::new(),
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            })]
        );
        state.launcher.binding = false;

        let capture_id = state.launcher.captures[0].id.clone();
        state.start_track_from_capture(capture_id.clone());
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::StartTrack(StartTrackParams {
                topic: None,
                capture_id: Some(capture_id),
                target_level: None,
                ambiguous: false,
                source_ids: Vec::new(),
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            })]
        );
        state.launcher.binding = false;

        state.start_review(true);
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::StartReview(true)]
        );
        state.launcher.binding = false;
        state.start_review(false);
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::StartReview(false)]
        );
        state.launcher.binding = false;

        // Every row resumes through one idempotent call, open or paused.
        state.launcher.focus = 0;
        state.activate_launcher_row();
        let live = state.launcher.sessions[0].session_id.clone();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::ResumeSession(Some(live))]
        );
        state.launcher.binding = false;

        state.launcher.focus = 1;
        state.activate_launcher_row();
        let paused = state.launcher.sessions[1].session_id.clone();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::ResumeSession(Some(paused))]
        );
        assert!(
            recorder.dispatched().is_empty(),
            "resume_session alone delivers the active session"
        );
    }

    #[test]
    fn source_chips_toggle_and_travel_with_start_track_then_clear_on_bind() {
        let (mut state, recorder) = launcher_state();
        let ids: Vec<SourceId> = state
            .launcher
            .sources
            .iter()
            .map(|source| source.source_id.clone())
            .collect();
        assert_eq!(ids.len(), 2);

        state.toggle_launcher_source(ids[0].clone());
        state.toggle_launcher_source(ids[1].clone());
        state.toggle_launcher_source(ids[0].clone());
        assert_eq!(
            state.launcher.selected_sources,
            vec![ids[1].clone()],
            "selection keeps order and toggles membership"
        );
        assert_eq!(
            recorder.take_requests(),
            vec![
                RecordedRequest::GetSourceOutline(ids[0].clone()),
                RecordedRequest::GetSourceOutline(ids[1].clone()),
            ],
            "each sole selected source asks for its outline"
        );

        state.launcher.topic_input = TextEdit::new("Raft Consensus");
        state.start_track_from_form();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::StartTrack(StartTrackParams {
                topic: Some("Raft Consensus".to_owned()),
                capture_id: None,
                target_level: None,
                ambiguous: false,
                source_ids: vec![ids[1].clone()],
                topic_id: None,
                source_scopes: Vec::new(),
                parent_topic: None,
            })]
        );
        state.apply_transport_event(TransportEvent::SessionBound(SessionAccepted {
            session_id: SessionId::new("sess-sources").unwrap(),
            view_seq: 3,
        }));
        assert!(
            state.launcher.selected_sources.is_empty(),
            "a bound session clears the launcher selection"
        );

        // A list refresh prunes ids the vault no longer has.
        state.launcher.selected_sources = ids.clone();
        state.apply_transport_event(TransportEvent::SourcesListed(
            intersect_protocol::ListSourcesResult {
                sources: vec![state.launcher.sources[1].clone()],
            },
        ));
        assert_eq!(state.launcher.selected_sources, vec![ids[1].clone()]);
    }

    #[test]
    fn launcher_topic_press_starts_that_exact_topic_id() {
        let (mut state, recorder) = launcher_state();
        let topic = state.launcher.topics[0].clone();
        state.start_track_from_topic(0);
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::StartTrack(StartTrackParams {
                topic: Some(topic.title.clone()),
                capture_id: None,
                target_level: None,
                ambiguous: false,
                source_ids: Vec::new(),
                topic_id: Some(topic.topic_id.clone()),
                source_scopes: Vec::new(),
                parent_topic: None,
            })]
        );
    }

    #[test]
    fn book_container_groups_chapters_and_unmapped_chapters_say_not_started() {
        let (mut state, recorder) = launcher_state();
        let fixture = launcher_fixture("launcher_many_chapters").expect("many-chapters fixture");
        state.apply_transport_event(TransportEvent::TopicsListed(ListTopicsResult {
            topics: fixture.topics.clone(),
        }));
        let groups = topic_groups(&state.launcher.topics);
        assert_eq!(groups.len(), 2);
        assert!(state.launcher.topics[groups[0].root].is_book_container);
        assert_eq!(groups[0].children, vec![1, 2, 3]);
        assert_eq!(groups[1].children, Vec::<usize>::new());

        // The container itself never starts a track.
        state.start_track_from_topic(groups[0].root);
        assert!(recorder.take_requests().is_empty());

        let unmapped = topic_meta(&state, &state.launcher.topics[2]);
        assert_eq!(unmapped, "Not started");
        assert!(!unmapped.contains("0 skills"));
        assert!(
            topic_meta(&state, &state.launcher.topics[1]).starts_with("4 skills"),
            "a mapped chapter keeps its skill count"
        );

        let child_id = state.launcher.topics[1].topic_id.clone();
        state.start_track_from_topic(1);
        let requests = recorder.take_requests();
        let [RecordedRequest::StartTrack(params)] = requests.as_slice() else {
            panic!("expected one start_track request, got {requests:?}");
        };
        assert_eq!(params.topic_id, Some(child_id));
    }

    #[test]
    fn chapter_selection_populates_sorted_source_scopes_and_clears_on_bind_or_switch() {
        let (mut state, recorder) = launcher_state();
        let source = state.launcher.sources[0].clone();
        state.toggle_launcher_source(source.source_id.clone());
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::GetSourceOutline(source.source_id.clone())],
            "selecting one source asks for its outline once"
        );

        let sections = (0..4)
            .map(|index| SourceSection {
                source_id: source.source_id.clone(),
                section_index: index,
                title: format!("Chapter {}", index + 1),
                level: 1,
                page_start: Some(index * 10 + 1),
                page_end: Some(index * 10 + 10),
                chunk_start: index * 10,
                chunk_end: index * 10 + 9,
            })
            .collect();
        state.apply_transport_event(TransportEvent::SourceOutlineLoaded(
            GetSourceOutlineResult {
                source: source.clone(),
                sections,
            },
        ));
        assert!(state.launcher.selected_outline().is_some());

        state.toggle_launcher_chapter(3);
        state.toggle_launcher_chapter(1);
        state.launcher.topic_input = TextEdit::new("Raft Consensus");
        state.start_track_from_form();
        let requests = recorder.take_requests();
        let [RecordedRequest::StartTrack(params)] = requests.as_slice() else {
            panic!("expected one start_track request, got {requests:?}");
        };
        assert_eq!(params.source_ids, vec![source.source_id.clone()]);
        assert_eq!(
            params.source_scopes,
            vec![SourceScope {
                source_id: source.source_id.clone(),
                source_content_hash: String::new(),
                section_indices: vec![1, 3],
                page_start: None,
                page_end: None,
            }],
            "toggled chapter indices travel sorted"
        );

        state.apply_transport_event(TransportEvent::SessionBound(SessionAccepted {
            session_id: SessionId::new("sess-chapters").unwrap(),
            view_seq: 4,
        }));
        assert!(state.launcher.selected_chapters.is_empty());
        assert!(state.launcher.chapter_source.is_none());

        // Re-selecting the first source reuses the cached outline; a second source hides
        // the chooser and clears the merged scope.
        state.toggle_launcher_source(source.source_id.clone());
        assert!(state.launcher.selected_outline().is_some());
        let other = state.launcher.sources[1].source_id.clone();
        state.toggle_launcher_source(other.clone());
        assert!(state.launcher.chapter_source.is_none());
        assert!(state.launcher.selected_chapters.is_empty());
        assert!(state.launcher.selected_outline().is_none());

        // Only the other source remains, so its own outline is requested.
        state.toggle_launcher_source(source.source_id.clone());
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::GetSourceOutline(other)]
        );
    }

    #[test]
    fn unavailable_outline_degrades_to_no_chapters_without_blocking_the_source() {
        let (mut state, recorder) = launcher_state();
        let source = state.launcher.sources[0].source_id.clone();
        state.toggle_launcher_source(source.clone());
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::GetSourceOutline(source.clone())]
        );

        state.apply_transport_event(TransportEvent::SourceOutlineUnavailable(source.clone()));
        assert!(state.launcher.outline_pending.is_none());
        assert!(state.launcher.selected_outline().is_none());
        assert!(state.last_error.is_none(), "an old daemon is not an error");

        state.launcher.topic_input = TextEdit::new("Raft Consensus");
        state.start_track_from_form();
        let requests = recorder.take_requests();
        let [RecordedRequest::StartTrack(params)] = requests.as_slice() else {
            panic!("expected one start_track request, got {requests:?}");
        };
        assert_eq!(params.source_ids, vec![source.clone()]);
        assert!(params.source_scopes.is_empty());

        // The failed source is remembered, so toggling it off and on does not spam the daemon.
        state.launcher.binding = false;
        state.toggle_launcher_source(source.clone());
        state.toggle_launcher_source(source);
        assert!(recorder.take_requests().is_empty());
    }

    #[test]
    fn reconnect_retries_a_lost_outline_and_clears_failed_state() {
        let (mut state, recorder) = launcher_state();
        let source = state.launcher.sources[0].source_id.clone();
        state.toggle_launcher_source(source.clone());
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::GetSourceOutline(source.clone())]
        );

        state.apply_transport_event(TransportEvent::SourceOutlineUnavailable(source.clone()));
        assert!(state.launcher.outline_failed.contains(&source));

        state.apply_transport_event(TransportEvent::ConnectionChanged(
            ConnectionStatus::Disconnected {
                reason: "socket closed".to_owned(),
            },
        ));
        assert!(state.launcher.outline_pending.is_none());
        assert!(state.launcher.outline_failed.is_empty());

        let outline_requests = |requests: &[RecordedRequest]| {
            requests
                .iter()
                .filter(|request| {
                    matches!(request, RecordedRequest::GetSourceOutline(id) if id == &source)
                })
                .count()
        };

        state.apply_transport_event(TransportEvent::ConnectionChanged(
            ConnectionStatus::Connected,
        ));
        assert_eq!(outline_requests(&recorder.take_requests()), 1);
        assert_eq!(state.launcher.outline_pending.as_ref(), Some(&source));

        // An in-flight request also dies with the connection and is retried once.
        state.apply_transport_event(TransportEvent::ConnectionChanged(
            ConnectionStatus::Reconnecting {
                attempt: 1,
                delay_ms: 250,
            },
        ));
        assert!(state.launcher.outline_pending.is_none());
        state.apply_transport_event(TransportEvent::ConnectionChanged(
            ConnectionStatus::Connected,
        ));
        assert_eq!(outline_requests(&recorder.take_requests()), 1);
        assert_eq!(state.launcher.outline_pending.as_ref(), Some(&source));
    }

    #[test]
    fn many_chapters_fixture_has_fifteen_sections_and_a_book_group() {
        let fixture = launcher_fixture("launcher_many_chapters").expect("many-chapters fixture");
        assert_eq!(fixture.outlines.len(), 1);
        assert_eq!(
            fixture.outlines[0].sections.len(),
            15,
            "the chooser fixture must exercise a 15-chapter book"
        );
        assert_eq!(fixture.selected_sources.len(), 1);
        assert_eq!(fixture.selected_chapters, BTreeSet::from([1, 3]));
        let container = fixture
            .topics
            .iter()
            .find(|topic| topic.is_book_container)
            .expect("book container");
        assert_eq!(
            fixture
                .topics
                .iter()
                .filter(|topic| topic.parent_topic.as_ref() == Some(&container.topic_id))
                .count(),
            3
        );
    }

    fn sandbox_fields(
        view: &ActiveWorkspaceView,
    ) -> (String, String, String, Vec<intersect_domain::TestSpec>) {
        match &view.surface {
            SemanticSurface::SandboxExerciseSurface {
                starter_artifact,
                language,
                exercise_prompt,
                test_specs,
                ..
            } => (
                starter_artifact.clone(),
                language.clone(),
                exercise_prompt.clone(),
                test_specs.clone(),
            ),
            other => panic!("expected sandbox surface, got {other:?}"),
        }
    }

    #[test]
    fn sandbox_rerun_preserves_code_and_confidence_without_an_unsent_note() {
        let (mut state, _) = state_with_view("sandbox_exercise");
        let current = state.active_view.clone().expect("sandbox view");
        let (_, language, exercise_prompt, test_specs) = sandbox_fields(&current);
        state.draft = SurfaceDraft::SandboxExercise {
            artifact_draft: TextEdit::new("SELECT count(*) FROM votes;"),
            confidence_pct: 75,
        };
        state.unsent_answer = None;

        let mut echoed = current.clone();
        echoed.surface = SemanticSurface::SandboxExerciseSurface {
            starter_artifact: "SELECT count(*) FROM votes;".to_owned(),
            language,
            exercise_prompt,
            test_specs,
            last_runner_output: Some("FAIL: expected [[2]]".to_owned()),
        };
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: echoed,
            is_header_only: false,
            view_seq: state.last_view_seq.unwrap_or(0) + 1,
        });

        match &state.draft {
            SurfaceDraft::SandboxExercise {
                artifact_draft,
                confidence_pct,
            } => {
                assert_eq!(artifact_draft.text, "SELECT count(*) FROM votes;");
                assert_eq!(*confidence_pct, 75);
            }
            other => panic!("expected sandbox draft, got {other:?}"),
        }
        assert!(
            state.unsent_answer.is_none(),
            "running tests must not turn the learner's code into an unsent answer"
        );
    }

    #[test]
    fn sandbox_rerun_keeps_local_edit_even_when_echo_carries_original_starter() {
        let (mut state, _) = state_with_view("sandbox_exercise");
        let current = state.active_view.clone().expect("sandbox view");
        let (starter_artifact, language, exercise_prompt, test_specs) = sandbox_fields(&current);
        let local_edit = "pub fn split_first_mut<T>(slice: &mut [T]) -> Option<(&mut T, &mut [T])> { slice.split_first_mut() }";
        assert_ne!(starter_artifact, local_edit);
        state.draft = SurfaceDraft::SandboxExercise {
            artifact_draft: TextEdit::new(local_edit),
            confidence_pct: 82,
        };
        state.unsent_answer = None;

        let mut echoed = current.clone();
        echoed.surface = SemanticSurface::SandboxExerciseSurface {
            starter_artifact,
            language,
            exercise_prompt,
            test_specs,
            last_runner_output: Some("PASS: 2/2".to_owned()),
        };
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: echoed,
            is_header_only: false,
            view_seq: state.last_view_seq.unwrap_or(0) + 1,
        });

        match &state.draft {
            SurfaceDraft::SandboxExercise {
                artifact_draft,
                confidence_pct,
            } => {
                assert_eq!(artifact_draft.text, local_edit);
                assert_eq!(*confidence_pct, 82);
            }
            other => panic!("expected sandbox draft, got {other:?}"),
        }
        assert!(state.unsent_answer.is_none());
    }

    #[test]
    fn sandbox_transition_to_a_different_exercise_keeps_the_displaced_draft() {
        let (mut state, _) = state_with_view("sandbox_exercise");
        let current = state.active_view.clone().expect("sandbox view");
        let (_, language, _, test_specs) = sandbox_fields(&current);
        state.draft = SurfaceDraft::SandboxExercise {
            artifact_draft: TextEdit::new("SELECT 1;"),
            confidence_pct: 75,
        };
        state.unsent_answer = None;

        let mut next = current.clone();
        next.surface = SemanticSurface::SandboxExerciseSurface {
            starter_artifact: "SELECT 0;".to_owned(),
            language,
            exercise_prompt: "Write a different query.".to_owned(),
            test_specs,
            last_runner_output: None,
        };
        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: next,
            is_header_only: false,
            view_seq: state.last_view_seq.unwrap_or(0) + 1,
        });

        match &state.draft {
            SurfaceDraft::SandboxExercise {
                artifact_draft,
                confidence_pct,
            } => {
                assert_eq!(artifact_draft.text, "SELECT 0;");
                assert_eq!(*confidence_pct, 50, "a different surface resets confidence");
            }
            other => panic!("expected sandbox draft, got {other:?}"),
        }
        assert!(
            state
                .unsent_answer
                .as_ref()
                .is_some_and(|note| note.text.contains("SELECT 1;")),
            "a different exercise must preserve the displaced code as an unsent note"
        );
    }

    #[test]
    fn a_launcher_row_resumes_with_a_single_call() {
        let (mut state, recorder) = launcher_state();
        state.launcher.focus = 1;
        let paused = state.launcher.sessions[1].session_id.clone();
        state.activate_launcher_row();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::ResumeSession(Some(paused.clone()))],
            "a row resumes through one idempotent call"
        );
        assert!(state.launcher.binding);

        state.apply_transport_event(TransportEvent::RequestFailed(ResponseError::Typed(
            RpcError::NotFound {
                what: format!("session {paused}"),
            },
        )));
        assert_eq!(
            recorder.take_requests(),
            Vec::new(),
            "a failed resume is reported, not retried through another attach"
        );
        assert!(!state.launcher.binding);
        assert!(state.shows_launcher());
    }

    #[test]
    fn difficulty_can_be_changed_while_the_session_asks_questions() {
        let (mut state, _) = state_with_view("prompt_reason");
        for (phase, adjustable) in [
            (TrackPhase::Diagnostic, true),
            (TrackPhase::DeepStudySession, true),
            (TrackPhase::CurriculumMapping, false),
            (TrackPhase::Review, false),
        ] {
            state.active_view.as_mut().expect("view").header.phase = phase;
            assert_eq!(state.can_adjust_difficulty(), adjustable, "{phase:?}");
            assert_eq!(state.difficulty_ready(), adjustable, "{phase:?}");
        }
        state.active_view.as_mut().expect("view").header.phase = TrackPhase::Diagnostic;
        state.session_busy = true;
        assert!(!state.difficulty_ready());
    }

    #[test]
    fn completed_sessions_hide_controls_the_engine_rejects() {
        let (state, _) = state_with_view("quick_exit_debrief");
        assert_eq!(
            state
                .active_view
                .as_ref()
                .expect("completed view")
                .header
                .phase,
            TrackPhase::Completed
        );
        assert!(!state.can_adjust_difficulty());
        assert!(!state.can_pause());

        let (deep_study, _) = state_with_view("debrief");
        assert!(deep_study.can_adjust_difficulty());
        assert!(deep_study.can_pause());
    }

    #[test]
    fn nothing_due_stays_on_the_launcher_with_a_calm_message() {
        let (mut state, _) = launcher_state();
        state.start_review(true);
        state.apply_transport_event(TransportEvent::RequestFailed(ResponseError::Typed(
            RpcError::NothingDue,
        )));

        assert!(state.shows_launcher());
        assert!(!state.launcher.binding);
        assert!(
            state
                .launcher
                .notice
                .as_deref()
                .unwrap_or_default()
                .contains("Nothing is due for review")
        );
        assert!(
            state
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("Nothing is due for review")
        );
    }

    #[test]
    fn not_attached_returns_to_the_launcher() {
        let (mut state, _) = state_with_view("prompt_reason");
        assert!(!state.shows_launcher());

        state.apply_transport_event(TransportEvent::RequestFailed(ResponseError::Typed(
            RpcError::NotAttached,
        )));

        assert!(state.shows_launcher());
        assert!(state.active_view.is_none());
        assert!(state.bound_session.is_none());
        assert!(
            state
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("No session is attached")
        );
    }

    #[test]
    fn detach_clears_the_session_and_shows_the_launcher() {
        let (mut state, recorder) = launcher_state();
        let session = SessionId::new("sess-00000009").expect("valid session id");
        state.apply_transport_event(TransportEvent::SessionBound(SessionAccepted {
            session_id: session.clone(),
            view_seq: 3,
        }));
        assert_eq!(state.bound_session, Some(session.clone()));

        state.return_to_launcher();
        assert_eq!(recorder.take_requests(), vec![RecordedRequest::Detach]);

        state.apply_transport_event(TransportEvent::SessionDetached(session.clone()));
        assert!(state.shows_launcher());
        assert!(state.bound_session.is_none());
        let refreshed = recorder.take_requests();
        assert!(refreshed.contains(&RecordedRequest::ListSessions));
        assert!(refreshed.contains(&RecordedRequest::ListCaptures));
        assert!(refreshed.contains(&RecordedRequest::ListTopics));
    }

    #[test]
    fn launcher_focus_moves_across_rows_and_keyboard_activates() {
        let (mut state, _) = launcher_state();
        let count = state.launcher.row_count();
        assert_eq!(state.launcher.focus, 0);

        for _ in 0..count {
            state.launcher_focus_next();
        }
        assert_eq!(state.launcher.focus, 0);

        state.launcher_focus_prev();
        assert_eq!(state.launcher.focus, count - 1);

        assert_eq!(
            route_key_event(
                &state,
                &KeyEvent {
                    key: Key::Down,
                    mods: Mods::default(),
                }
            ),
            Some(ShortcutAction::LauncherNext)
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Enter, false)),
            Some(ShortcutAction::Primary)
        );
        assert_eq!(
            route_key_event(
                &state,
                &KeyEvent {
                    key: Key::Enter,
                    mods: Mods::default(),
                }
            ),
            Some(ShortcutAction::Primary)
        );
    }

    #[test]
    fn launcher_session_rows_expose_only_visible_focus() {
        let fixture = launcher_fixture("launcher").expect("launcher fixture");
        assert_eq!(
            fixture.sessions[0]
                .visible_focus
                .as_ref()
                .map(|focus| focus.as_str()),
            Some("raft-consensus-mechanics")
        );
        // `SessionSummary` has no hidden focus field; `visible_focus` is the only one to render.
    }

    #[test]
    fn cmd_l_returns_to_the_study_desk() {
        let (mut state, recorder) = state_with_view("prompt_reason");
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('l'), false)),
            Some(ShortcutAction::ReturnToLauncher)
        );

        state.return_to_launcher();
        assert!(recorder.take_requests().contains(&RecordedRequest::Detach));
    }

    #[test]
    fn primary_action_table_dispatches_every_row() {
        for row in PRIMARY_ACTIONS {
            let (mut state, recorder) = state_for_context(row.context);
            let mut tx = Tx::default();
            assert!(
                handle_key_event(&mut state, &cmd_event(Key::Enter, false), &mut tx),
                "{}: Cmd+Enter should be handled",
                row.label
            );
            assert_table_outcome(row.context, row.primary, &recorder);

            let (mut state, recorder) = state_for_context(row.context);
            let mut tx = Tx::default();
            let handled = handle_key_event(&mut state, &cmd_event(Key::Enter, true), &mut tx);
            match row.secondary {
                Some((command, _)) => {
                    assert!(handled, "{}: Cmd+Shift+Enter should be handled", row.label);
                    assert_table_outcome(row.context, command, &recorder);
                }
                None => {
                    assert!(!handled, "{}: no secondary action", row.label);
                    assert!(recorder.dispatched().is_empty());
                    assert!(recorder.take_requests().is_empty());
                }
            }
        }
    }

    #[test]
    fn intent_guard_submit_confirms_the_intent_instead_of_answering() {
        let (mut state, recorder) = state_with_view("intent_guard");
        state.submit_active_surface();
        assert_eq!(
            recorder.dispatched(),
            vec![Command::ConfirmIntent {
                mastery_track: true
            }]
        );

        let (mut state, recorder) = state_with_view("intent_guard");
        state.run_secondary_action();
        assert_eq!(
            recorder.dispatched(),
            vec![Command::ConfirmIntent {
                mastery_track: false
            }]
        );

        // The study shortcuts that write to a track are not offered during the intent guard.
        let (state, _) = state_with_view("intent_guard");
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('m'), false)),
            None
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command(']'), false)),
            None
        );
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('t'), true)),
            None
        );
    }

    #[test]
    fn direct_shortcuts_dispatch_exact_commands() {
        let cases = [
            (cmd_event(Key::Command('m'), false), Command::ShowProgress),
            (
                cmd_event(Key::Command(']'), false),
                Command::SetDifficulty {
                    direction: DifficultyDirection::Harder,
                },
            ),
            (
                cmd_event(Key::Command('['), false),
                Command::SetDifficulty {
                    direction: DifficultyDirection::Easier,
                },
            ),
            (cmd_event(Key::Command('p'), true), Command::PauseSession),
            (cmd_event(Key::Command('t'), true), Command::JustTellMe),
        ];
        for (event, expected) in cases {
            let (mut state, recorder) = state_with_view("prompt_reason");
            let mut tx = Tx::default();
            assert!(handle_key_event(&mut state, &event, &mut tx));
            assert_eq!(recorder.dispatched(), vec![expected]);
        }
    }

    #[test]
    fn cheat_sheet_rows_are_generated_from_the_primary_action_table() {
        let rows: Vec<_> = crate::shortcuts::cheat_sheet_rows().collect();
        assert_eq!(rows.len(), PRIMARY_ACTIONS.len());
        for (row, table) in rows.iter().zip(PRIMARY_ACTIONS) {
            assert_eq!(row.label, table.label);
            assert_eq!(row.primary.0, "Cmd + Enter");
            assert_eq!(row.primary.1, table.primary_description);
            assert_eq!(
                row.secondary.map(|(chord, _)| chord),
                table.secondary.map(|_| "Cmd + Shift + Enter")
            );
        }
    }

    #[test]
    fn busy_reconnect_and_stale_states_keep_the_draft() {
        let (mut state, _) = state_with_view("prompt_reason");
        write_prompt_draft(&mut state, "keep through busy");
        state.dispatch_command(Command::PauseSession);
        state.apply_transport_event(TransportEvent::Response {
            id: pending_id(&state),
            error: Some(ResponseError::Typed(RpcError::Busy)),
        });
        assert_eq!(
            state.last_error.as_deref(),
            Some("Tutor is still thinking…")
        );
        assert_eq!(draft_final_answer(&state), "keep through busy");

        state.apply_transport_event(TransportEvent::SessionStatus {
            busy: true,
            view_seq: 2,
            error: None,
        });
        assert!(state.session_busy);
        assert_eq!(draft_final_answer(&state), "keep through busy");

        state.apply_transport_event(TransportEvent::ConnectionChanged(
            ConnectionStatus::Reconnecting {
                attempt: 3,
                delay_ms: 2000,
            },
        ));
        assert_eq!(draft_final_answer(&state), "keep through busy");
        assert!(state.last_error.is_none());
        assert!(state.connection.label().contains("retrying in 2 s"));
    }

    #[test]
    fn mapping_takes_no_primary_action() {
        let (mut state, recorder) = state_with_view("mapping_busy");
        state.session_busy = true;
        assert!(crate::shortcuts::primary_action_row(&state).is_none());
        let mut tx = Tx::default();
        assert!(!handle_key_event(
            &mut state,
            &cmd_event(Key::Enter, false),
            &mut tx
        ));
        assert!(recorder.dispatched().is_empty());
    }

    #[test]
    fn scene_stale_view_note_keeps_the_prior_answer_as_a_note() {
        let (mut state, _) = state_with_view("prompt_reason");
        state.scene_stale_view_note();
        assert!(matches!(
            state.active_view.as_ref().map(|view| &view.surface),
            Some(SemanticSurface::TeachBackSurface { .. })
        ));
        assert!(
            state
                .unsent_answer
                .as_ref()
                .map(|note| note.text.as_str())
                .unwrap_or_default()
                .contains("My unsent answer")
        );
        assert!(
            state
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("view moved on")
        );
    }

    #[test]
    fn the_thinking_pill_says_what_is_happening_and_counts_the_wait() {
        use crate::components::shell::{thinking_label, thinking_time};
        let (mut state, _) = state_with_view("prompt_reason");
        let mut tx = Tx::default();
        assert_eq!(thinking_label(&state), None);
        state.poll_frame(100.0, &mut tx);
        state.session_busy = true;
        assert_eq!(thinking_label(&state), Some("Tutor is thinking…"));
        state.poll_frame(160.0, &mut tx);
        assert_eq!(state.busy_secs, 0, "time spent idle does not count");
        assert!(state.poll_frame(235.5, &mut tx));
        assert_eq!(state.busy_secs, 75);
        assert_eq!(thinking_time(75).as_deref(), Some("1:15"));
        assert_eq!(thinking_time(2), None);
        state.session_error = Some("failed".to_owned());
        assert_eq!(thinking_label(&state), None);
        state.session_busy = false;
        state.poll_frame(236.0, &mut tx);
        assert_eq!(state.busy_secs, 0);
    }

    #[test]
    fn scene_evaluating_keeps_a_real_draft_while_busy() {
        let (mut state, _) = state_with_view("prompt_reason");
        state.scene_evaluating();
        assert!(state.session_busy);
        assert_eq!(
            state.active_view.as_ref().map(|view| view.header.phase),
            Some(TrackPhase::FinalAssessment)
        );
        assert_eq!(
            crate::components::evaluating_label(TrackPhase::FinalAssessment),
            Some("Scoring your final assessment…")
        );
        assert!(!draft_final_answer(&state).is_empty());
    }

    #[test]
    fn quick_exit_debrief_returns_to_the_study_desk_without_a_domain_command() {
        let (mut state, recorder) = state_with_view("quick_exit_debrief");
        let view = state.active_view.as_ref().expect("quick-exit scene");
        assert_eq!(view.header.phase, TrackPhase::Completed);
        assert_eq!(view.header.stage, SessionStage::FrontierClimb);
        let SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed,
        } = &view.surface
        else {
            panic!("expected the quick-exit debrief");
        };
        assert!(*track_completed);
        assert!(
            debrief
                .summary_markdown
                .contains("Exited before mastery track initialization")
        );

        let _ = recorder.take_requests();
        state.submit_active_surface();
        assert!(recorder.dispatched().is_empty());
        assert_eq!(recorder.take_requests(), vec![RecordedRequest::Detach]);
    }

    #[test]
    fn fixture_headers_match_their_content_and_engine_stages() {
        let topic_of = |scene: &str| {
            fixture_for_scene(scene)
                .header
                .topic_id
                .as_ref()
                .map(|topic| topic.as_str().to_owned())
        };
        for scene in [
            "intent_guard",
            "mapping_busy",
            "skill_map_large",
            "evaluating",
            "quick_exit_debrief",
        ] {
            assert_eq!(
                topic_of(scene).as_deref(),
                Some("raft-consensus"),
                "{scene}"
            );
        }
        for scene in [
            "prompt_reason",
            "flaw_spotter",
            "teach_back",
            "skill_map",
            "placement_review",
            "debrief",
            "sandbox_exercise",
            "excerpt_interrogation",
        ] {
            assert_eq!(
                topic_of(scene).as_deref(),
                Some("rust-ownership"),
                "{scene}"
            );
        }

        // Stages mirror the reducer: StartTrack, CurriculumMapped, Diagnostic, the diagnostic
        // PlacementReview hand-off, and FinalAssessment all stay on FrontierClimb; only the
        // completed-track debrief moves to Debrief.
        for scene in [
            "intent_guard",
            "mapping_busy",
            "placement_review",
            "evaluating",
            "quick_exit_debrief",
        ] {
            assert_eq!(
                fixture_for_scene(scene).header.stage,
                SessionStage::FrontierClimb,
                "{scene}"
            );
        }
        assert_eq!(
            fixture_for_scene("debrief").header.stage,
            SessionStage::Debrief
        );
    }

    #[test]
    fn skill_map_large_holds_the_curriculum_maximum_and_projected_misconceptions() {
        let view = fixture_for_scene("skill_map_large");
        let SemanticSurface::SkillMapSurface {
            nodes,
            edges,
            proposed_focus,
            placement_review,
        } = view.surface
        else {
            panic!("expected SkillMapSurface");
        };
        assert_eq!(nodes.len(), 10, "the curriculum maximum");
        assert_eq!(edges.len(), 9);
        assert!(!placement_review);
        assert_eq!(
            proposed_focus.as_ref().map(|focus| focus.as_str()),
            Some("raft-consensus-mechanics")
        );
        let ids: BTreeSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids.len(), nodes.len(), "node ids are unique");
        let misconceptions: Vec<&str> = nodes
            .iter()
            .flat_map(|node| node.active_misconceptions.iter().map(String::as_str))
            .collect();
        assert!(
            misconceptions.len() >= 4,
            "the large map projects active misconceptions"
        );
    }

    #[test]
    fn sidebar_keeps_the_last_skill_map_for_the_same_topic() {
        let (mut state, _) = state_with_view("skill_map");
        let snapshot = state
            .skill_snapshot
            .as_ref()
            .expect("skill map is remembered");
        assert!(!snapshot.nodes.is_empty());
        let topic = snapshot.topic_id.clone();

        state.apply_transport_event(TransportEvent::ViewUpdated {
            view: fixture_for_scene("prompt_reason"),
            is_header_only: false,
            view_seq: 2,
        });
        assert_eq!(
            state.skill_snapshot.as_ref().map(|s| s.topic_id.clone()),
            Some(topic),
            "leaving the skill map keeps its snapshot"
        );

        state.set_scene("prompt_reason");
        assert!(
            state.skill_snapshot.is_none(),
            "scenes start without a remembered skill map"
        );
    }
    // ---- Provider and model settings -------------------------------------------------------

    use crate::settings::Job;
    use intersect_protocol::{
        PartialRoleEfforts, PartialRoleModels, RoleEffortsWire, RoleModelsWire,
    };

    fn settings_state() -> (UiAppState, Arc<RecordingTransport>) {
        let (mut state, recorder) = launcher_state();
        state.apply_transport_event(TransportEvent::SettingsLoaded(fixture_settings()));
        let _ = recorder.take_requests();
        (state, recorder)
    }

    /// The daemon's state with these models (tutor, planner, writer, note-taker) and efforts.
    fn daemon_settings(provider: &str, models: [&str; 4], efforts: [&str; 4]) -> SettingsResult {
        let mut next = fixture_settings();
        next.default_provider = provider.to_owned();
        next.models = RoleModelsWire {
            tutor: models[0].to_owned(),
            architect: models[1].to_owned(),
            author: models[2].to_owned(),
            extractor: models[3].to_owned(),
            ingestion: models[3].to_owned(),
        };
        next.efforts = RoleEffortsWire {
            tutor: efforts[0].to_owned(),
            architect: efforts[1].to_owned(),
            author: efforts[2].to_owned(),
            extractor: efforts[3].to_owned(),
        };
        next
    }

    fn models_patch(patch: impl FnOnce(&mut PartialRoleModels)) -> Option<PartialRoleModels> {
        let mut models = PartialRoleModels::default();
        patch(&mut models);
        Some(models)
    }

    fn efforts_patch(patch: impl FnOnce(&mut PartialRoleEfforts)) -> Option<PartialRoleEfforts> {
        let mut efforts = PartialRoleEfforts::default();
        patch(&mut efforts);
        Some(efforts)
    }

    fn sent(recorder: &RecordingTransport) -> Vec<UpdateSettingsParams> {
        recorder
            .take_requests()
            .into_iter()
            .filter_map(|request| match request {
                RecordedRequest::UpdateSettings(params) => Some(params),
                _ => None,
            })
            .collect()
    }

    fn model_ids(state: &UiAppState) -> Vec<String> {
        let models = state.settings.models();
        models.into_iter().map(|model| model.id).collect()
    }

    fn drafted(state: &UiAppState) -> [String; 4] {
        Job::ALL.map(|job| state.settings.draft_model(job).to_owned())
    }

    fn drafted_efforts(state: &UiAppState) -> [String; 4] {
        Job::ALL.map(|job| state.settings.draft_effort(job).to_owned())
    }

    fn strings(values: [&str; 4]) -> [String; 4] {
        values.map(str::to_owned)
    }

    #[test]
    fn the_settings_line_names_the_tutor_and_says_when_helpers_differ() {
        let (mut state, _) = settings_state();
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("claude-code · opus + helpers"),
            "the fixture runs a strong tutor over cheaper helpers"
        );
        state.apply_transport_event(TransportEvent::SettingsLoaded(daemon_settings(
            "claude-code",
            ["opus"; 4],
            [""; 4],
        )));
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("claude-code · opus")
        );
        state.apply_transport_event(TransportEvent::SettingsLoaded(daemon_settings(
            "opencode-cli",
            [""; 4],
            [""; 4],
        )));
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("opencode-cli · provider default")
        );
        state.apply_transport_event(TransportEvent::SettingsLoaded(daemon_settings(
            "claude-code",
            ["opus", "opus", "opus", ""],
            [""; 4],
        )));
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("claude-code · opus + helpers"),
            "one helper on the default is still a different helper"
        );
        let (bare, _) = launcher_state();
        assert_eq!(
            bare.settings.summary(),
            None,
            "no line until the daemon answers"
        );
    }

    #[test]
    fn opening_the_settings_panel_drafts_every_job_from_the_daemon() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        assert!(state.settings.open);
        assert_eq!(state.settings.provider.as_deref(), Some("claude-code"));
        assert_eq!(
            drafted(&state),
            strings(["opus", "opus", "sonnet", "haiku"])
        );
        assert_eq!(
            drafted_efforts(&state),
            strings(["high", "high", "medium", "low"])
        );
        assert!(!state.settings.can_apply(), "nothing changed yet");
        assert_eq!(
            recorder.take_requests(),
            [RecordedRequest::ListModels("claude-code".to_owned())],
            "settings are already known"
        );
        state.close_settings();
        assert!(!state.settings.open);
    }

    #[test]
    fn opening_before_the_daemon_answered_asks_for_the_settings() {
        let (mut state, recorder) = launcher_state();
        state.open_settings();
        assert_eq!(recorder.take_requests(), vec![RecordedRequest::GetSettings]);
        state.apply_transport_event(TransportEvent::SettingsLoaded(fixture_settings()));
        assert_eq!(state.settings.provider.as_deref(), Some("claude-code"));
        assert_eq!(state.settings.draft_model(Job::Tutor), "opus");
    }

    #[test]
    fn changing_only_the_note_taker_leaves_the_other_jobs_out_of_the_request() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        state.pick_settings_model(Job::NoteTaker, "sonnet");
        assert!(state.settings.can_apply());
        state.apply_settings();
        assert_eq!(
            sent(&recorder),
            vec![UpdateSettingsParams {
                default_provider: None,
                model: None,
                models: models_patch(|m| m.extractor = Some("sonnet".to_owned())),
                efforts: None,
            }]
        );
    }

    #[test]
    fn apply_never_sends_the_one_model_for_every_role() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        for job in Job::ALL {
            state.pick_settings_model(job, "fable");
        }
        state.pick_settings_provider("opencode-cli");
        state.apply_settings();
        for params in sent(&recorder) {
            assert_eq!(params.model, None, "{params:?}");
        }
    }

    #[test]
    fn an_effort_change_travels_as_efforts_and_leaves_models_out() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        state.pick_settings_effort(Job::Writer, "high");
        state.pick_settings_effort(Job::NoteTaker, "");
        state.apply_settings();
        assert_eq!(
            sent(&recorder),
            vec![UpdateSettingsParams {
                efforts: efforts_patch(|e| {
                    e.author = Some("high".to_owned());
                    e.extractor = Some(String::new());
                }),
                ..UpdateSettingsParams::default()
            }]
        );
    }

    #[test]
    fn emptying_a_model_field_asks_for_the_provider_default() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        state.settings.type_model(Job::Planner, "  ");
        state.apply_settings();
        assert_eq!(
            sent(&recorder),
            vec![UpdateSettingsParams {
                models: models_patch(|m| m.architect = Some(String::new())),
                ..UpdateSettingsParams::default()
            }]
        );
    }

    #[test]
    fn use_recommended_fills_every_job_from_the_daemons_split() {
        let (mut state, recorder) = settings_state();
        state.apply_transport_event(TransportEvent::SettingsLoaded(daemon_settings(
            "claude-code",
            ["sonnet"; 4],
            [""; 4],
        )));
        state.open_settings();
        assert!(state.settings.can_use_recommended());
        state.use_recommended_settings();
        assert_eq!(
            drafted(&state),
            strings(["opus", "opus", "sonnet", "haiku"])
        );
        assert_eq!(
            drafted_efforts(&state),
            strings(["high", "high", "medium", "low"])
        );
        state.apply_settings();
        assert_eq!(
            sent(&recorder),
            vec![UpdateSettingsParams {
                models: models_patch(|m| {
                    m.tutor = Some("opus".to_owned());
                    m.architect = Some("opus".to_owned());
                    m.extractor = Some("haiku".to_owned());
                }),
                efforts: efforts_patch(|e| {
                    e.tutor = Some("high".to_owned());
                    e.architect = Some("high".to_owned());
                    e.author = Some("medium".to_owned());
                    e.extractor = Some("low".to_owned());
                }),
                ..UpdateSettingsParams::default()
            }],
            "only the jobs whose model changed are named; every effort changed"
        );
    }

    #[test]
    fn use_recommended_is_hidden_when_the_provider_recommends_nothing() {
        let (mut state, _) = settings_state();
        let mut settings = fixture_settings();
        for provider in &mut settings.providers {
            if provider.id == "claude-code" {
                provider.recommended_models = None;
                provider.recommended_efforts = None;
            }
        }
        state.apply_transport_event(TransportEvent::SettingsLoaded(settings));
        state.open_settings();
        assert!(!state.settings.can_use_recommended());
        let before = drafted(&state);
        state.use_recommended_settings();
        assert_eq!(drafted(&state), before, "nothing to apply");
    }

    #[test]
    fn picking_a_provider_fills_each_job_from_its_recommendation() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        state.pick_settings_provider("opencode-cli");
        assert_eq!(state.settings.provider.as_deref(), Some("opencode-cli"));
        let one = "opencode/deepseek-v4.1-flash-free";
        assert_eq!(drafted(&state), strings([one; 4]));
        assert!(
            state.settings.effort_levels().is_empty(),
            "opencode-cli takes no effort, so the effort choice is hidden"
        );
        assert_eq!(drafted_efforts(&state), strings([""; 4]));
        assert!(state.settings.can_apply());
        state.apply_settings();
        let requests = sent(&recorder);
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].default_provider.as_deref(),
            Some("opencode-cli")
        );
        assert_eq!(
            requests[0].models,
            models_patch(|m| {
                m.tutor = Some(one.to_owned());
                m.architect = Some(one.to_owned());
                m.author = Some(one.to_owned());
                m.extractor = Some(one.to_owned());
            })
        );
        assert_eq!(
            requests[0].efforts,
            efforts_patch(|e| {
                e.tutor = Some(String::new());
                e.architect = Some(String::new());
                e.author = Some(String::new());
                e.extractor = Some(String::new());
            }),
            "the old provider's efforts are cleared, not carried over"
        );
    }

    #[test]
    fn a_provider_with_no_known_models_empties_the_rows() {
        let (mut state, _) = settings_state();
        let mut settings = fixture_settings();
        for provider in &mut settings.providers {
            if provider.id == "codex" {
                provider.available = true;
                provider.unavailable_reason = None;
            }
        }
        state.apply_transport_event(TransportEvent::SettingsLoaded(settings));
        state.open_settings();
        state.pick_settings_provider("codex");
        assert_eq!(drafted(&state), strings([""; 4]), "provider default");
        assert_eq!(state.settings.effort_levels(), ["low", "medium", "high"]);
        assert_eq!(
            drafted_efforts(&state),
            strings(["high", "high", "medium", "low"]),
            "codex takes the efforts"
        );
    }

    #[test]
    fn a_provider_switch_keeps_typed_text_and_drops_unsupported_efforts() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.pick_settings_effort(Job::Tutor, "max");
        state.settings.type_model(Job::NoteTaker, "my-own-model");
        state.pick_settings_provider("opencode-cli");
        assert_eq!(state.settings.draft_model(Job::NoteTaker), "my-own-model");
        assert_eq!(
            state.settings.draft_model(Job::Tutor),
            "opencode/deepseek-v4.1-flash-free"
        );
        assert_eq!(state.settings.draft_effort(Job::Tutor), "");

        // Back on the provider the daemon is using, untouched rows return to what it reported.
        state.pick_settings_provider("claude-code");
        assert_eq!(state.settings.draft_model(Job::NoteTaker), "my-own-model");
        assert_eq!(state.settings.draft_model(Job::Tutor), "opus");
        assert_eq!(state.settings.draft_effort(Job::Tutor), "high");
    }

    #[test]
    fn switching_back_to_the_provider_in_use_leaves_nothing_to_apply() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.pick_settings_provider("opencode-cli");
        assert!(state.settings.can_apply());
        state.pick_settings_provider("claude-code");
        assert!(!state.settings.can_apply());
    }

    #[test]
    fn unavailable_providers_cannot_be_picked() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.pick_settings_provider("anthropic");
        state.pick_settings_provider("codex");
        state.pick_settings_provider("no-such-provider");
        assert_eq!(state.settings.provider.as_deref(), Some("claude-code"));
    }

    #[test]
    fn each_job_offers_the_provider_suggestions_and_the_effort_levels() {
        let (mut state, _) = settings_state();
        state.open_settings();
        assert_eq!(
            model_ids(&state),
            ["sonnet", "opus", "haiku", "fable"],
            "the daemon's suggestions, until the provider's own list arrives"
        );
        assert_eq!(
            state.settings.effort_levels(),
            ["low", "medium", "high", "xhigh", "max"]
        );
        state.pick_settings_model(Job::Writer, "fable");
        assert_eq!(state.settings.draft_model(Job::Writer), "fable");
        assert_eq!(state.settings.draft_model(Job::Tutor), "opus");
        state.pick_settings_effort(Job::Tutor, "xhigh");
        assert_eq!(state.settings.draft_effort(Job::Tutor), "xhigh");
        state.pick_settings_effort(Job::Tutor, "turbo");
        assert_eq!(
            state.settings.draft_effort(Job::Tutor),
            "xhigh",
            "a level the provider does not list is ignored"
        );
        assert!(state.settings.can_apply());
    }

    fn model(id: &str, label: &str, levels: &[&str]) -> ModelInfo {
        ModelInfo {
            id: id.to_owned(),
            label: label.to_owned(),
            effort_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
        }
    }

    #[test]
    fn the_panel_asks_each_provider_once_for_its_models() {
        let (mut state, recorder) = settings_state();
        let listed = |recorder: &RecordingTransport| {
            let requests = recorder.take_requests();
            requests
                .into_iter()
                .filter(|request| matches!(request, RecordedRequest::ListModels(_)))
                .collect::<Vec<_>>()
        };
        state.open_settings();
        assert_eq!(
            listed(&recorder),
            [RecordedRequest::ListModels("claude-code".to_owned())]
        );
        state.apply_transport_event(TransportEvent::ModelsListed(ListModelsResult {
            provider: "claude-code".to_owned(),
            models: vec![model("opus", "Opus", &["low", "max"])],
            error: None,
        }));
        assert_eq!(model_ids(&state), ["opus"]);
        assert_eq!(state.settings.model_label(Job::Tutor), "Opus");
        state.close_settings();
        state.open_settings();
        assert!(listed(&recorder).is_empty(), "the answer is kept");
        state.pick_settings_provider("opencode-cli");
        assert_eq!(
            listed(&recorder),
            [RecordedRequest::ListModels("opencode-cli".to_owned())]
        );
        state.apply_transport_event(TransportEvent::ModelsUnavailable("opencode-cli".to_owned()));
        assert_eq!(model_ids(&state), ["opencode/deepseek-v4.1-flash-free"]);
    }

    #[test]
    fn a_job_offers_only_the_efforts_its_model_takes() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.apply_transport_event(TransportEvent::ModelsListed(ListModelsResult {
            provider: "claude-code".to_owned(),
            models: vec![
                model("opus", "Opus", &["low", "high", "max"]),
                model("small", "Small", &["low", "high"]),
                model("plain", "Plain", &[]),
            ],
            error: None,
        }));
        state.pick_settings_effort(Job::Tutor, "max");
        assert_eq!(state.settings.draft_effort(Job::Tutor), "max");
        state.pick_settings_model(Job::Tutor, "small");
        assert_eq!(
            state.settings.job_effort_levels(Job::Tutor),
            ["low", "high"]
        );
        assert_eq!(state.settings.draft_effort(Job::Tutor), "");
        state.pick_settings_model(Job::Tutor, "plain");
        assert!(state.settings.job_effort_levels(Job::Tutor).is_empty());
        state.pick_settings_model(Job::Tutor, "");
        assert_eq!(
            state.settings.job_effort_levels(Job::Tutor),
            ["low", "high"],
            "the provider may choose any model, so only what all of them take"
        );
    }

    #[test]
    fn the_model_search_narrows_the_list_and_takes_an_unlisted_name() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.toggle_model_picker(Job::Writer);
        state.settings.model_search = TextEdit::new("son");
        assert_eq!(state.settings.matching_models().len(), 1);
        state.submit_model_search();
        assert_eq!(state.settings.draft_model(Job::Writer), "sonnet");
        assert_eq!(state.settings.picker, None);

        state.toggle_model_picker(Job::Writer);
        assert!(state.settings.model_search.text.is_empty());
        state.settings.model_search = TextEdit::new(" my-model ");
        assert_eq!(state.settings.custom_model(), Some("my-model"));
        state.submit_model_search();
        assert_eq!(state.settings.draft_model(Job::Writer), "my-model");
    }

    #[test]
    fn saving_an_api_key_makes_its_provider_pickable_and_forgets_the_key() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        let _ = recorder.take_requests();
        state.open_key_entry("claude-code");
        assert_eq!(state.settings.key_entry.provider, None, "it takes no key");

        state.open_key_entry("anthropic");
        state.settings.key_entry.text = TextEdit::new(" sk-secret ");
        assert!(!format!("{:?}", state.settings).contains("sk-secret"));
        state.save_api_key();
        state.save_api_key();
        assert_eq!(
            recorder.take_requests(),
            [RecordedRequest::SetApiKey(SetApiKeyParams {
                provider: "anthropic".to_owned(),
                key: "sk-secret".to_owned(),
            })],
            "sent once"
        );

        let mut saved = fixture_settings();
        for provider in &mut saved.providers {
            if provider.id == "anthropic" {
                provider.available = true;
                provider.api_key = Some(ApiKeyStatus::Stored);
            }
        }
        state.apply_transport_event(TransportEvent::ApiKeySaved(saved));
        assert_eq!(state.settings.key_entry.provider, None);
        assert!(state.settings.key_entry.text.text.is_empty());
        assert_eq!(state.settings.provider.as_deref(), Some("anthropic"));
        assert!(state.settings.can_apply());
        state.pick_settings_model(Job::Tutor, "");
        assert!(
            !state.settings.can_apply(),
            "an HTTP provider needs a model"
        );

        // Removing it leaves the panel on the provider in use.
        state.open_key_entry("anthropic");
        state.remove_api_key();
        state.apply_transport_event(TransportEvent::ApiKeySaved(fixture_settings()));
        assert_eq!(state.settings.provider.as_deref(), Some("claude-code"));
    }

    #[test]
    fn a_refused_api_key_says_why_and_esc_steps_back_out() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.open_key_entry("anthropic");
        state.settings.key_entry.text = TextEdit::new("bad key");
        state.save_api_key();
        state.apply_transport_event(TransportEvent::ApiKeyFailed(ResponseError::Message(
            "no spaces".to_owned(),
        )));
        assert_eq!(state.settings.key_entry.error.as_deref(), Some("no spaces"));
        state.toggle_model_picker(Job::Tutor);
        state.escape_settings();
        assert_eq!(state.settings.key_entry.provider, None);
        state.escape_settings();
        assert_eq!(state.settings.picker, None);
        assert!(state.settings.open);
        state.escape_settings();
        assert!(!state.settings.open);
    }

    #[test]
    fn books_start_folded_and_a_press_unfolds_one() {
        let mut state = UiAppState::new(Arc::new(FixtureTransport::new("launcher")));
        state.set_scene("launcher_many_chapters");
        let book = state.launcher.topics[0].topic_id.clone();
        assert!(!state.launcher.open_books.contains(&book));
        state.launcher.toggle_book(&book);
        assert!(state.launcher.open_books.contains(&book));
        state.launcher.toggle_book(&book);
        assert!(state.launcher.open_books.is_empty());
    }

    #[test]
    fn apply_sends_the_switch_and_shows_the_returned_state() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        state.pick_settings_provider("opencode-cli");
        state.apply_settings();
        assert_eq!(sent(&recorder).len(), 1);
        assert!(state.settings.applying);
        assert!(
            !state.settings.can_apply(),
            "no double apply while in flight"
        );

        let one = "opencode/deepseek-v4.1-flash-free";
        state.apply_transport_event(TransportEvent::SettingsUpdated(daemon_settings(
            "opencode-cli",
            [one; 4],
            [""; 4],
        )));
        assert!(!state.settings.applying);
        assert!(state.settings.applied);
        assert_eq!(state.settings.error, None);
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("opencode-cli · opencode/deepseek-v4.1-flash-free")
        );
        assert!(
            state.settings.open,
            "the panel stays open on the returned state"
        );
        assert!(!state.settings.can_apply());
    }

    #[test]
    fn apply_error_shows_inline_and_keeps_the_draft() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.pick_settings_model(Job::Tutor, "fable");
        state.apply_settings();
        state.apply_transport_event(TransportEvent::SettingsUpdateFailed(ResponseError::Typed(
            RpcError::InvalidParams {
                message: "unknown provider `x`".to_owned(),
            },
        )));
        assert!(!state.settings.applying);
        assert!(!state.settings.applied);
        assert_eq!(
            state.settings.error.as_deref(),
            Some("unknown provider `x`")
        );
        assert_eq!(
            state.settings.draft_model(Job::Tutor),
            "fable",
            "the draft survives the error"
        );
        assert!(state.settings.can_apply(), "the learner can retry");
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("claude-code · opus + helpers"),
            "the shown state is still what the daemon reported"
        );
        state.pick_settings_model(Job::Tutor, "haiku");
        assert_eq!(state.settings.error, None, "editing clears the old error");
    }

    #[test]
    fn an_older_daemon_hides_the_settings_line() {
        let (mut state, _) = settings_state();
        state.apply_transport_event(TransportEvent::SettingsUnavailable);
        assert_eq!(state.settings.summary(), None);
    }

    #[test]
    fn apply_waits_for_the_daemon_connection() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        let _ = recorder.take_requests();
        state.pick_settings_model(Job::Tutor, "fable");
        state.connection = ConnectionStatus::Disconnected {
            reason: "gone".to_owned(),
        };
        state.apply_settings();
        assert!(recorder.take_requests().is_empty());
        assert!(!state.settings.applying);
    }

    #[test]
    fn cmd_comma_toggles_the_settings_panel_and_cmd_enter_applies() {
        let (mut state, recorder) = settings_state();
        let comma = KeyEvent {
            key: Key::Command(','),
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        };
        let cmd_enter = KeyEvent {
            key: Key::Enter,
            mods: Mods {
                cmd: true,
                ..Mods::default()
            },
        };
        let mut tx = Tx::default();
        assert_eq!(
            route_key_event(&state, &comma),
            Some(ShortcutAction::ToggleSettings)
        );
        assert!(handle_key_event(&mut state, &comma, &mut tx));
        assert!(state.settings.open);

        // The open panel owns the keyboard: no launcher navigation behind it.
        let down = KeyEvent {
            key: Key::Down,
            mods: Mods::default(),
        };
        assert_eq!(route_key_event(&state, &down), None);
        assert_eq!(
            route_key_event(&state, &cmd_enter),
            Some(ShortcutAction::ApplySettings)
        );

        let _ = recorder.take_requests();
        state.pick_settings_model(Job::Tutor, "fable");
        assert!(handle_key_event(&mut state, &cmd_enter, &mut tx));
        assert_eq!(recorder.take_requests().len(), 1);

        assert!(handle_key_event(&mut state, &comma, &mut tx));
        assert!(!state.settings.open);
    }

    #[test]
    fn a_lesson_can_start_its_chapter_or_whole_book_over() {
        use crate::removal::{RemovalAction, RemovalItem, TopicKind};
        use intersect_domain::TopicId;
        use intersect_protocol::{SessionKind, SessionSummary, TopicSummary};
        let id = |id: &str| TopicId::new(id).unwrap();
        let topic = |topic_id: &str, parent: Option<&str>| TopicSummary {
            topic_id: id(topic_id),
            title: topic_id.to_owned(),
            target_level: MasteryLevel::UNSEEN,
            subskill_count: 1,
            parent_topic: parent.map(id),
            sources: Vec::new(),
            is_book_container: parent.is_none(),
        };
        let (mut state, _) = state_with_view("prompt_reason");
        assert_eq!(state.open_lesson_item(), None, "the topic is not known yet");

        state.launcher.topics = vec![topic("book", None), topic("ch1", Some("book"))];
        state.active_view.as_mut().unwrap().header.topic_id = Some(id("ch1"));
        let item = state.open_lesson_item().expect("the open chapter");
        let session = SessionId::new("sess-1").unwrap();
        state.launcher.sessions = vec![SessionSummary {
            session_id: session.clone(),
            kind: SessionKind::Study,
            topic: Some(id("ch1")),
            phase: TrackPhase::Diagnostic,
            stage: SessionStage::FrontierClimb,
            paused: false,
            last_activity_at: chrono::Utc::now(),
            visible_focus: None,
            attached_clients: 0,
        }];
        let row = RemovalItem::Session {
            session_id: session,
            title: "ch1".to_owned(),
        };
        assert_eq!(state.start_over_item(&row).as_ref(), Some(&item));

        state.ask_removal(item, RemovalAction::StartOver);
        assert_eq!(state.removal.confirm.as_ref().unwrap().scopes.len(), 2);
        state.choose_removal_scope(1);
        let confirm = state.removal.confirm.as_ref().expect("the card stays");
        assert!(matches!(
            &confirm.item,
            RemovalItem::Topic {
                kind: TopicKind::Book,
                ..
            }
        ));
        assert!(!confirm.can_confirm(), "the book is not counted yet");

        state.cancel_removal();
        state.ask_removal(row, RemovalAction::Delete);
        assert!(state.removal.confirm.as_ref().unwrap().scopes.is_empty());
    }

    #[test]
    fn the_settings_panel_and_the_removal_card_are_never_open_together() {
        use crate::removal::{RemovalAction, RemovalItem, TopicKind};
        let key = |key, shift| KeyEvent {
            key,
            mods: Mods {
                cmd: true,
                shift,
                ..Mods::default()
            },
        };
        let comma = key(Key::Command(','), false);
        let cmd_enter = key(Key::Enter, false);
        let item = || RemovalItem::Topic {
            topic_id: intersect_domain::TopicId::new("raft").unwrap(),
            title: "Raft".into(),
            kind: TopicKind::Track,
        };
        let mut tx = Tx::default();

        // The card is open: Cmd+, must not stack the settings panel on top of it, and Cmd+Enter
        // must not apply settings behind it.
        let (mut state, recorder) = settings_state();
        state.ask_removal(item(), RemovalAction::Delete);
        assert!(state.removal.confirm.is_some());
        let _ = recorder.take_requests();
        assert_eq!(route_key_event(&state, &comma), None);
        handle_key_event(&mut state, &comma, &mut tx);
        assert!(!state.settings.open);
        state.open_settings();
        assert!(!state.settings.open, "settings do not open over the card");
        assert_eq!(route_key_event(&state, &cmd_enter), None);
        assert!(state.removal.confirm.is_some());

        // The panel is open: a removal cannot be asked behind it.
        let (mut state, _) = settings_state();
        state.open_settings();
        state.ask_removal(item(), RemovalAction::Delete);
        assert!(state.removal.confirm.is_none());
        assert_eq!(
            route_key_event(&state, &cmd_enter),
            Some(ShortcutAction::ApplySettings)
        );
        assert_eq!(
            route_key_event(&state, &comma),
            Some(ShortcutAction::ToggleSettings)
        );
    }

    #[test]
    fn the_fixture_serves_canned_settings_and_applies_updates_like_the_daemon() {
        let state = UiAppState::new(Arc::new(FixtureTransport::new("launcher")));
        assert_eq!(state.settings.current, Some(fixture_settings()));
        assert_eq!(fixture_settings().providers.len(), 8);

        let transport = FixtureTransport::new("launcher");
        let update = |params: UpdateSettingsParams| {
            transport.update_settings(params).expect("fixture update");
            let mut last = None;
            while let Some(event) = transport.try_recv() {
                match event {
                    TransportEvent::SettingsUpdated(result) => last = Some(Ok(result)),
                    TransportEvent::SettingsUpdateFailed(error) => last = Some(Err(error)),
                    _ => {}
                }
            }
            last.expect("a settings answer")
        };

        let updated = update(UpdateSettingsParams {
            models: models_patch(|m| m.extractor = Some("sonnet".to_owned())),
            efforts: efforts_patch(|e| e.tutor = Some("max".to_owned())),
            ..UpdateSettingsParams::default()
        })
        .expect("a valid update");
        assert_eq!(updated.models.extractor, "sonnet");
        assert_eq!(updated.models.tutor, "opus", "only the named job changed");
        assert_eq!(updated.efforts.tutor, "max");

        let switched = update(UpdateSettingsParams {
            default_provider: Some("opencode-cli".to_owned()),
            ..UpdateSettingsParams::default()
        })
        .expect("a switch");
        assert_eq!(switched.models.tutor, "opencode/deepseek-v4.1-flash-free");
        assert_eq!(switched.efforts, RoleEffortsWire::default());

        let refused = update(UpdateSettingsParams {
            efforts: efforts_patch(|e| e.tutor = Some("high".to_owned())),
            ..UpdateSettingsParams::default()
        });
        assert!(refused.is_err(), "opencode-cli takes no effort");
        let refused = update(UpdateSettingsParams {
            default_provider: Some("codex".to_owned()),
            ..UpdateSettingsParams::default()
        });
        assert!(refused.is_err(), "an unavailable provider is rejected");
    }

    #[test]
    fn scenes_start_with_the_settings_panel_closed() {
        let mut state = UiAppState::new(Arc::new(FixtureTransport::new("launcher")));
        state.set_scene("launcher");
        state.open_settings();
        assert!(state.settings.open);
        state.set_scene("launcher");
        assert!(!state.settings.open);
        assert!(state.settings.current.is_some());
    }

    // ---- Add a source, plan a book, capture, vault upkeep ----------------------------------

    fn ingested(
        recorder: &RecordingTransport,
        title: &str,
        kind: intersect_domain::SourceKind,
    ) -> IngestSourceResult {
        let mut source = launcher_fixture("launcher").expect("fixture").sources[0].clone();
        source.source_id = SourceId::new(title.to_lowercase().replace(' ', "-")).expect("valid id");
        source.title = title.to_owned();
        source.kind = kind;
        let _ = recorder;
        IngestSourceResult {
            chunk_count: 42,
            source,
            reused_existing: false,
            skipped: Vec::new(),
        }
    }

    fn ingest_requests(requests: &[RecordedRequest]) -> Vec<String> {
        requests
            .iter()
            .filter_map(|request| match request {
                RecordedRequest::IngestSource(params) => Some(params.path.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn adding_a_file_asks_the_daemon_with_the_configured_embedder() {
        let (mut state, recorder) = launcher_state();
        state.add_sources(vec!["/books/ddia.pdf".into()]);
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::IngestSource(IngestSourceParams {
                path: "/books/ddia.pdf".to_owned(),
                source_id: None,
                title: None,
                embedder: Some(AUTO_EMBEDDER.to_owned()),
            })]
        );
        assert!(state.library.ingest.busy());
        assert_eq!(
            state.library.ingest.progress_label().as_deref(),
            Some("Adding ddia.pdf…")
        );
    }

    #[test]
    fn a_added_book_refreshes_the_lists_and_opens_the_plan_step_prefilled() {
        let (mut state, recorder) = launcher_state();
        state.add_sources(vec!["/books/ddia.pdf".into()]);
        let _ = recorder.take_requests();
        state.apply_transport_event(TransportEvent::SourceIngested(ingested(
            &recorder,
            "Designing Data Intensive Applications",
            intersect_domain::SourceKind::Pdf,
        )));
        assert!(!state.library.ingest.busy());
        let [IngestOutcome::Added(added)] = state.library.ingest.outcomes.as_slice() else {
            panic!("one added source");
        };
        assert_eq!(added.chunk_count, 42);
        let requests = recorder.take_requests();
        assert!(requests.contains(&RecordedRequest::ListSources));
        assert!(requests.contains(&RecordedRequest::ListTopics));
        let plan = state.library.plan.as_ref().expect("plan step opens");
        assert_eq!(plan.language, StudyLanguageChoice::Auto);
        assert_eq!(
            state.library.plan_title.text,
            "Designing Data Intensive Applications"
        );
    }

    #[test]
    fn a_added_folder_keeps_its_skipped_list_and_does_not_offer_a_book() {
        let (mut state, recorder) = launcher_state();
        state.add_sources(vec!["/code/intersect".into()]);
        let mut result = ingested(
            &recorder,
            "intersect",
            intersect_domain::SourceKind::Codebase,
        );
        result.skipped = vec!["assets/logo.png: unsupported file type".to_owned()];
        state.apply_transport_event(TransportEvent::SourceIngested(result));
        let [IngestOutcome::Added(added)] = state.library.ingest.outcomes.as_slice() else {
            panic!("one added source");
        };
        assert_eq!(
            added.skipped,
            vec!["assets/logo.png: unsupported file type".to_owned()]
        );
        assert!(state.library.plan.is_none(), "a codebase has no chapters");
        assert!(!can_plan_book(intersect_domain::SourceKind::Codebase));
        assert!(can_plan_book(intersect_domain::SourceKind::Markdown));
    }

    #[test]
    fn a_failed_ingest_is_shown_with_the_daemons_reason_and_can_be_dismissed() {
        let (mut state, recorder) = launcher_state();
        state.add_sources(vec!["/books/broken.pdf".into()]);
        let _ = recorder.take_requests();
        state.apply_transport_event(TransportEvent::SourceIngestFailed(ResponseError::Typed(
            RpcError::InvalidParams {
                message: "not a PDF".to_owned(),
            },
        )));
        assert!(!state.library.ingest.busy());
        let [IngestOutcome::Failed { name, message }] = state.library.ingest.outcomes.as_slice()
        else {
            panic!("one failure");
        };
        assert_eq!(name, "broken.pdf");
        assert!(message.contains("not a PDF"), "{message}");
        assert!(state.library.plan.is_none());
        state.dismiss_ingest_results();
        assert!(!state.library.ingest.has_results());
    }

    #[test]
    fn several_dropped_paths_are_added_one_at_a_time_and_the_last_book_is_planned() {
        let (mut state, recorder) = launcher_state();
        state.files_dropped(&["/a/one.md".into(), "/a/two.pdf".into()]);
        assert_eq!(
            ingest_requests(&recorder.take_requests()),
            vec!["/a/one.md".to_owned()],
            "the second waits for the first"
        );
        assert_eq!(
            state.library.ingest.progress_label().as_deref(),
            Some("Adding one.md (1 of 2)…")
        );
        state.apply_transport_event(TransportEvent::SourceIngested(ingested(
            &recorder,
            "one",
            intersect_domain::SourceKind::Markdown,
        )));
        assert_eq!(
            ingest_requests(&recorder.take_requests()),
            vec!["/a/two.pdf".to_owned()]
        );
        assert!(state.library.plan.is_none(), "not until the batch is done");
        state.apply_transport_event(TransportEvent::SourceIngested(ingested(
            &recorder,
            "two",
            intersect_domain::SourceKind::Pdf,
        )));
        assert_eq!(state.library.ingest.outcomes.len(), 2);
        assert_eq!(state.library.plan_title.text, "two");
    }

    #[test]
    fn a_failure_in_the_middle_of_a_batch_does_not_stop_the_rest() {
        let (mut state, recorder) = launcher_state();
        state.add_sources(vec!["/a/bad.pdf".into(), "/a/good.md".into()]);
        let _ = recorder.take_requests();
        state.apply_transport_event(TransportEvent::SourceIngestFailed(ResponseError::Message(
            "unreadable".to_owned(),
        )));
        assert_eq!(
            ingest_requests(&recorder.take_requests()),
            vec!["/a/good.md".to_owned()]
        );
        state.apply_transport_event(TransportEvent::SourceIngested(ingested(
            &recorder,
            "good",
            intersect_domain::SourceKind::Markdown,
        )));
        assert!(matches!(
            state.library.ingest.outcomes.as_slice(),
            [IngestOutcome::Failed { .. }, IngestOutcome::Added(_)]
        ));
    }

    #[test]
    fn dropping_files_while_a_session_is_open_does_nothing() {
        let (mut state, recorder) = state_with_view("prompt_reason");
        let _ = recorder.take_requests();
        state.files_dropped(&["/a/one.md".into()]);
        state.set_drop_hover(true);
        assert!(recorder.take_requests().is_empty());
        assert!(!state.library.drop_hover);
    }

    fn state_planning(language: StudyLanguageChoice) -> (UiAppState, Arc<RecordingTransport>) {
        let (mut state, recorder) = launcher_state();
        let source = launcher_fixture("launcher").expect("fixture").sources[0].clone();
        state.open_plan(source);
        state.set_plan_language(language);
        let _ = recorder.take_requests();
        (state, recorder)
    }

    #[test]
    fn planning_a_book_sends_the_title_and_the_chosen_study_language() {
        for (choice, code) in [
            (StudyLanguageChoice::Auto, None),
            (StudyLanguageChoice::English, Some("en")),
            (StudyLanguageChoice::Swedish, Some("sv")),
        ] {
            let (mut state, recorder) = state_planning(choice);
            state.library.plan_title = TextEdit::new("  My Book  ");
            state.submit_plan();
            let requests = recorder.take_requests();
            let [RecordedRequest::PlanBook(params)] = requests.as_slice() else {
                panic!("one plan_book request");
            };
            assert_eq!(params.title.as_deref(), Some("My Book"));
            assert_eq!(params.study_language.as_deref(), code);
            assert!(
                state
                    .library
                    .plan
                    .as_ref()
                    .is_some_and(|plan| plan.planning)
            );
            assert!(!state.can_submit_plan(), "no double submit");
        }
    }

    #[test]
    fn a_planned_book_shows_its_chapters_and_refreshes_the_topic_list() {
        let (mut state, recorder) = state_planning(StudyLanguageChoice::Swedish);
        state.submit_plan();
        let _ = recorder.take_requests();
        let topics = launcher_fixture("launcher").expect("fixture").topics;
        state.apply_transport_event(TransportEvent::BookPlanned(PlanBookResult {
            parent_topic: topics[0].clone(),
            chapter_topics: vec![topics[1].clone()],
        }));
        let plan = state.library.plan.as_ref().expect("plan step stays open");
        assert!(!plan.planning);
        assert_eq!(
            plan.result.as_ref().map(|r| r.chapter_topics.len()),
            Some(1)
        );
        assert!(
            recorder
                .take_requests()
                .contains(&RecordedRequest::ListTopics)
        );
        state.set_plan_language(StudyLanguageChoice::English);
        assert_eq!(
            state.library.plan.as_ref().map(|plan| plan.language),
            Some(StudyLanguageChoice::Swedish),
            "the language is locked once the book is planned"
        );
        state.close_plan();
        assert!(state.library.plan.is_none());
    }

    #[test]
    fn a_plan_failure_stays_inline_and_can_be_retried() {
        let (mut state, recorder) = state_planning(StudyLanguageChoice::Auto);
        state.submit_plan();
        state.apply_transport_event(TransportEvent::BookPlanFailed(ResponseError::Typed(
            RpcError::InvalidParams {
                message: "unknown study language `de`".to_owned(),
            },
        )));
        let plan = state.library.plan.as_ref().expect("plan step stays open");
        assert!(!plan.planning);
        assert!(
            plan.error.as_deref().unwrap_or_default().contains("de"),
            "{:?}",
            plan.error
        );
        assert!(state.can_submit_plan());
        let _ = recorder.take_requests();
        state.submit_plan();
        assert_eq!(recorder.take_requests().len(), 1);
    }

    #[test]
    fn plan_book_from_a_source_row_prefills_the_title_from_the_source() {
        let (mut state, _) = launcher_state();
        let source = state.launcher.sources[0].clone();
        state.plan_book_for_source(&source.source_id);
        assert_eq!(state.library.plan_title.text, source.title);
        assert_eq!(
            state
                .library
                .plan
                .as_ref()
                .map(|plan| plan.source.source_id.clone()),
            Some(source.source_id)
        );
    }

    #[test]
    fn capturing_sends_the_trimmed_concept_then_clears_the_field_and_refreshes() {
        let (mut state, recorder) = launcher_state();
        assert!(!state.can_capture(), "an empty field cannot be captured");
        state.library.capture = TextEdit::new("  idempotency keys  ");
        assert!(state.can_capture());
        state.submit_capture();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::CreateCapture(CreateCaptureParams {
                concept: "idempotency keys".to_owned(),
                source: None,
            })]
        );
        assert!(!state.can_capture(), "one capture at a time");
        let capture = launcher_fixture("launcher").expect("fixture").captures[0].clone();
        let mut capture = capture;
        capture.concept = "idempotency keys".to_owned();
        state.apply_transport_event(TransportEvent::CaptureCreated(CreateCaptureResult {
            capture,
        }));
        assert!(state.library.capture.text.is_empty());
        assert_eq!(state.library.captured.as_deref(), Some("idempotency keys"));
        assert!(
            recorder
                .take_requests()
                .contains(&RecordedRequest::ListCaptures)
        );
    }

    #[test]
    fn a_capture_failure_keeps_the_text_and_shows_the_error() {
        let (mut state, recorder) = launcher_state();
        state.library.capture = TextEdit::new("raft");
        state.submit_capture();
        let _ = recorder.take_requests();
        state.apply_transport_event(TransportEvent::CaptureFailed(ResponseError::Message(
            "vault is read-only".to_owned(),
        )));
        assert_eq!(state.library.capture.text, "raft");
        assert_eq!(
            state.library.capture_error.as_deref(),
            Some("vault is read-only")
        );
        assert!(state.can_capture(), "the learner can try again");
    }

    #[test]
    fn rebuild_index_asks_the_daemon_and_reports_the_counts() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        let _ = recorder.take_requests();
        state.rebuild_index();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::RebuildVault]
        );
        assert_eq!(
            state.settings.maintenance.running,
            Some(MaintenanceAction::RebuildIndex)
        );
        state.rebuild_index();
        state.backfill_embeddings();
        assert!(
            recorder.take_requests().is_empty(),
            "one maintenance action at a time"
        );
        state.apply_transport_event(TransportEvent::VaultRebuilt(RebuildVaultResult {
            topics: 2,
            subskills: 10,
            dag_edges: 9,
            sources: 2,
            vectors: 0,
        }));
        let message = state.settings.maintenance.message.clone().expect("message");
        assert!(message.contains("2 topics"), "{message}");
        assert!(message.contains("Backfill embeddings"), "{message}");
        assert!(state.settings.maintenance.running.is_none());
    }

    #[test]
    fn backfill_embeddings_reports_what_it_added() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        let _ = recorder.take_requests();
        state.backfill_embeddings();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::BackfillEmbeddings]
        );
        state.apply_transport_event(TransportEvent::EmbeddingsBackfilled(
            BackfillEmbeddingsResult {
                backfilled: 96,
                vectors: 96,
            },
        ));
        assert_eq!(
            state.settings.maintenance.message.as_deref(),
            Some("Backfilled 96 chunks (96 in total).")
        );
        state.backfill_embeddings();
        state.apply_transport_event(TransportEvent::EmbeddingsBackfilled(
            BackfillEmbeddingsResult {
                backfilled: 0,
                vectors: 96,
            },
        ));
        assert_eq!(
            state.settings.maintenance.message.as_deref(),
            Some("Embeddings are up to date (96 chunks).")
        );
    }

    #[test]
    fn a_refused_rebuild_shows_the_daemons_reason_and_closing_clears_it() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.rebuild_index();
        state.apply_transport_event(TransportEvent::MaintenanceFailed {
            action: MaintenanceAction::RebuildIndex,
            error: ResponseError::Typed(RpcError::Engine {
                message: "a study session is open; close it before rebuilding the index".to_owned(),
            }),
        });
        assert!(state.settings.maintenance.running.is_none());
        assert!(
            state
                .settings
                .maintenance
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("a study session is open")
        );
        state.close_settings();
        assert!(state.settings.maintenance.error.is_none());
    }

    fn drain(transport: &FixtureTransport) -> Vec<TransportEvent> {
        std::iter::from_fn(|| transport.try_recv()).collect()
    }

    #[test]
    fn the_fixture_ingests_lists_and_plans_a_book_offline() {
        let transport = FixtureTransport::new("launcher");
        let params = |path: &str| IngestSourceParams {
            path: path.to_owned(),
            source_id: None,
            title: None,
            embedder: Some(AUTO_EMBEDDER.to_owned()),
        };
        transport
            .ingest_source(params("/b/ddia.pdf"))
            .expect("ingest");
        let events = drain(&transport);
        let Some(TransportEvent::SourceIngested(result)) = events
            .iter()
            .find(|event| matches!(event, TransportEvent::SourceIngested(_)))
        else {
            panic!("ingested: {events:?}");
        };
        assert_eq!(result.chunk_count, 120);
        transport.list_sources().expect("list");
        let listed = drain(&transport);
        assert!(listed.iter().any(|event| matches!(
            event,
            TransportEvent::SourcesListed(sources)
                if sources.sources.iter().any(|s| s.source_id == result.source.source_id)
        )));

        transport
            .ingest_source(params("/b/photo.png"))
            .expect("ingest");
        assert!(
            drain(&transport)
                .iter()
                .any(|event| matches!(event, TransportEvent::SourceIngestFailed(_)))
        );

        transport
            .plan_book(PlanBookParams {
                source_id: result.source.source_id.clone(),
                title: Some("DDIA".to_owned()),
                target_level: None,
                section_indices: Vec::new(),
                study_language: Some("sv".to_owned()),
            })
            .expect("plan");
        let planned = drain(&transport);
        let Some(TransportEvent::BookPlanned(book)) = planned
            .iter()
            .find(|event| matches!(event, TransportEvent::BookPlanned(_)))
        else {
            panic!("planned: {planned:?}");
        };
        assert_eq!(book.parent_topic.title, "DDIA");
        assert!(!book.chapter_topics.is_empty());
        transport.list_topics().expect("topics");
        assert!(drain(&transport).iter().any(|event| matches!(
            event,
            TransportEvent::TopicsListed(topics)
                if topics.topics.iter().any(|t| t.topic_id == book.parent_topic.topic_id)
        )));

        transport
            .plan_book(PlanBookParams {
                source_id: result.source.source_id.clone(),
                title: None,
                target_level: None,
                section_indices: Vec::new(),
                study_language: Some("de".to_owned()),
            })
            .expect("plan");
        assert!(
            drain(&transport)
                .iter()
                .any(|event| matches!(event, TransportEvent::BookPlanFailed(_)))
        );
    }

    #[test]
    fn the_fixture_captures_and_keeps_the_vault_upkeep_counts_consistent() {
        let transport = FixtureTransport::new("launcher");
        transport
            .create_capture(CreateCaptureParams {
                concept: "gossip".to_owned(),
                source: None,
            })
            .expect("capture");
        assert!(drain(&transport).iter().any(|event| matches!(
            event,
            TransportEvent::CaptureCreated(result) if result.capture.concept == "gossip"
        )));
        transport.list_captures().expect("captures");
        assert!(drain(&transport).iter().any(|event| matches!(
            event,
            TransportEvent::CapturesListed(list)
                if list.captures.iter().any(|c| c.concept == "gossip")
        )));

        transport.rebuild_vault().expect("rebuild");
        assert!(drain(&transport).iter().any(|event| matches!(
            event,
            TransportEvent::VaultRebuilt(result) if result.vectors == 0
        )));
        transport.backfill_embeddings().expect("backfill");
        let backfilled = drain(&transport);
        let Some(TransportEvent::EmbeddingsBackfilled(result)) = backfilled.first() else {
            panic!("backfilled: {backfilled:?}");
        };
        assert!(result.backfilled > 0);
        assert_eq!(result.backfilled, result.vectors);
        transport.backfill_embeddings().expect("backfill");
        assert!(drain(&transport).iter().any(|event| matches!(
            event,
            TransportEvent::EmbeddingsBackfilled(result) if result.backfilled == 0
        )));
    }

    #[test]
    fn the_long_list_scene_has_more_topics_than_fit_and_resets_the_library() {
        let mut state = UiAppState::new(Arc::new(FixtureTransport::new("launcher")));
        state.library.capture = TextEdit::new("left over");
        state.set_scene("launcher_long_list");
        assert!(state.launcher.topics.len() > 8);
        assert!(state.library.capture.text.is_empty());
        assert!(state.library.plan.is_none());
    }
}
