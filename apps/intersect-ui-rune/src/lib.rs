#![forbid(unsafe_code)]

pub mod app;
pub mod components;
pub mod launcher;
pub mod settings;
pub mod shortcuts;
pub mod surfaces;
pub mod theme;
pub mod transport;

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
        GetSourceOutlineResult, ListCapturesResult, ListSessionsResult, ListTopicsResult,
        RequestId, RpcError, SessionAccepted, SettingsResult, StartTrackParams,
        UpdateSettingsParams,
    };
    use rune::{Key, KeyEvent, Mods, TextEdit, Tx};

    use crate::app::{ProtocolMismatchInfo, SurfaceDraft, UiAppState, coalesce_line_spans};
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
        ConnectionStatus, ResponseError, TransportError, TransportEvent, WorkspaceTransport,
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
        });
        assert!(state.session_busy);

        state.apply_transport_event(TransportEvent::SessionStatus {
            busy: false,
            view_seq: 2,
        });
        assert!(!state.session_busy);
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

    fn settings_state() -> (UiAppState, Arc<RecordingTransport>) {
        let (mut state, recorder) = launcher_state();
        state.apply_transport_event(TransportEvent::SettingsLoaded(fixture_settings()));
        let _ = recorder.take_requests();
        (state, recorder)
    }

    fn with_provider(result: &SettingsResult, provider: &str, model: &str) -> SettingsResult {
        let mut next = result.clone();
        next.default_provider = provider.to_owned();
        next.models.tutor = model.to_owned();
        next
    }

    #[test]
    fn settings_line_shows_the_provider_and_tutor_model() {
        let (state, _) = settings_state();
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("claude-code · sonnet")
        );
        let (bare, _) = launcher_state();
        assert_eq!(
            bare.settings.summary(),
            None,
            "no line until the daemon answers"
        );
    }

    #[test]
    fn opening_the_settings_panel_drafts_the_current_state() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        assert!(state.settings.open);
        assert_eq!(state.settings.provider.as_deref(), Some("claude-code"));
        assert_eq!(state.settings.model.text, "sonnet");
        assert!(!state.settings.can_apply(), "nothing changed yet");
        assert!(
            recorder.take_requests().is_empty(),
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
        assert_eq!(state.settings.model.text, "sonnet");
    }

    #[test]
    fn picking_a_provider_moves_a_preset_model_and_keeps_typed_text() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.pick_settings_provider("opencode-cli");
        assert_eq!(state.settings.provider.as_deref(), Some("opencode-cli"));
        assert_eq!(
            state.settings.model.text,
            "opencode/deepseek-v4.1-flash-free"
        );
        assert!(state.settings.can_apply());

        state.settings.model = TextEdit::new("my-own-model");
        state.pick_settings_provider("claude-code");
        assert_eq!(state.settings.model.text, "my-own-model");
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
    fn picking_a_suggested_model_fills_the_field() {
        let (mut state, _) = settings_state();
        state.open_settings();
        assert_eq!(
            state.settings.suggestions(),
            ["sonnet", "opus", "haiku", "fable"]
        );
        state.pick_settings_model("opus");
        assert_eq!(state.settings.model.text, "opus");
        assert!(state.settings.can_apply());
    }

    #[test]
    fn apply_sends_only_what_changed_and_shows_the_returned_state() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        state.pick_settings_provider("opencode-cli");
        state.apply_settings();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::UpdateSettings(UpdateSettingsParams {
                default_provider: Some("opencode-cli".to_owned()),
                model: Some("opencode/deepseek-v4.1-flash-free".to_owned()),
                models: None,
            })]
        );
        assert!(state.settings.applying);
        assert!(
            !state.settings.can_apply(),
            "no double apply while in flight"
        );

        let returned = with_provider(
            &fixture_settings(),
            "opencode-cli",
            "opencode/deepseek-v4.1-flash-free",
        );
        state.apply_transport_event(TransportEvent::SettingsUpdated(returned));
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
    fn a_model_only_change_leaves_the_provider_out_of_the_request() {
        let (mut state, recorder) = settings_state();
        state.open_settings();
        state.pick_settings_model("opus");
        state.apply_settings();
        assert_eq!(
            recorder.take_requests(),
            vec![RecordedRequest::UpdateSettings(UpdateSettingsParams {
                default_provider: None,
                model: Some("opus".to_owned()),
                models: None,
            })]
        );
    }

    #[test]
    fn apply_error_shows_inline_and_keeps_the_draft() {
        let (mut state, _) = settings_state();
        state.open_settings();
        state.pick_settings_model("opus");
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
            state.settings.model.text, "opus",
            "the draft survives the error"
        );
        assert!(state.settings.can_apply(), "the learner can retry");
        assert_eq!(
            state.settings.summary().as_deref(),
            Some("claude-code · sonnet"),
            "the shown state is still what the daemon reported"
        );
        state.pick_settings_model("haiku");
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
        state.pick_settings_model("opus");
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

        state.pick_settings_model("opus");
        assert!(handle_key_event(&mut state, &cmd_enter, &mut tx));
        assert_eq!(recorder.take_requests().len(), 1);

        assert!(handle_key_event(&mut state, &comma, &mut tx));
        assert!(!state.settings.open);
    }

    #[test]
    fn the_fixture_serves_canned_settings_and_applies_an_update() {
        let state = UiAppState::new(Arc::new(FixtureTransport::new("launcher")));
        assert_eq!(state.settings.current, Some(fixture_settings()));

        let transport = FixtureTransport::new("launcher");
        transport
            .update_settings(UpdateSettingsParams {
                default_provider: Some("opencode-cli".to_owned()),
                model: Some("m".to_owned()),
                models: None,
            })
            .expect("fixture update");
        let mut updated = None;
        while let Some(event) = transport.try_recv() {
            if let TransportEvent::SettingsUpdated(result) = event {
                updated = Some(result);
            }
        }
        let updated = updated.expect("settings update event");
        assert_eq!(updated.default_provider, "opencode-cli");
        assert_eq!(updated.models.tutor, "m");

        transport
            .update_settings(UpdateSettingsParams {
                default_provider: Some("codex".to_owned()),
                ..UpdateSettingsParams::default()
            })
            .expect("fixture update");
        let failed = std::iter::from_fn(|| transport.try_recv())
            .any(|event| matches!(event, TransportEvent::SettingsUpdateFailed(_)));
        assert!(failed, "an unavailable provider is rejected");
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
}
