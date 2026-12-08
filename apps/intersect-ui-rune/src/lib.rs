#![forbid(unsafe_code)]

pub mod app;
pub mod components;
pub mod shortcuts;
pub mod surfaces;
pub mod theme;
pub mod transport;

pub use app::{SurfaceDraft, UiAppState, app_spec, coalesce_line_spans, configure_initial_transport};

#[cfg(test)]
mod tests {
    use std::collections::{BTreeSet, VecDeque};
    use std::sync::{Arc, Mutex};

    use intersect_domain::{
        CodeSpan, Command, DifficultyBias, DifficultyDirection, FlawSpotterArtifact,
        SchedulerConfig, SemanticSurface, SessionId, SessionStage, TrackPhase,
        validate_flaw_artifact,
    };
    use rune::{Key, KeyEvent, Mods, TextEdit};

    use crate::app::{SurfaceDraft, UiAppState, coalesce_line_spans};
    use crate::shortcuts::{ShortcutAction, route_key_event};
    use crate::surfaces::flaw_spotter::strip_line_number_prefix;
    use crate::transport::fixture::{FixtureTransport, fixture_for_scene};
    use crate::transport::{ConnectionStatus, TransportError, TransportEvent, WorkspaceTransport};

    struct RecordingTransport {
        dispatched: Mutex<Vec<Command>>,
        queue: Mutex<VecDeque<TransportEvent>>,
    }

    impl RecordingTransport {
        fn new() -> Self {
            Self {
                dispatched: Mutex::new(Vec::new()),
                queue: Mutex::new(VecDeque::new()),
            }
        }

        fn dispatched(&self) -> Vec<Command> {
            self.dispatched.lock().expect("recording lock").clone()
        }
    }

    impl WorkspaceTransport for RecordingTransport {
        fn dispatch(&self, cmd: Command) -> Result<(), TransportError> {
            self.dispatched.lock().expect("recording lock").push(cmd);
            Ok(())
        }

        fn try_recv(&self) -> Option<TransportEvent> {
            self.queue.lock().expect("recording lock").pop_front()
        }

        fn set_waker(&self, _waker: rune::Waker) {}

        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Fixture
        }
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
        terminal.submit_active_surface();
        assert_eq!(
            terminal_transport.dispatched(),
            vec![Command::ReturnToStudy]
        );

        let (mut review_done, review_transport) = debrief_state(TrackPhase::Completed, false);
        review_done.submit_active_surface();
        assert!(review_transport.dispatched().is_empty());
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
            Some(ShortcutAction::Submit)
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
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Enter, true)),
            None
        );

        // When paused, only TogglePause and ToggleShortcutHelp remain active.
        state.dispatch_command(Command::PauseSession);
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Enter, false)),
            None
        );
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
            Some(ShortcutAction::RunSandboxTests)
        );

        // hint_locked blocks JustTellMe.
        state.set_scene("prompt_reason");
        state.dispatch_command(Command::JustTellMe);
        assert_eq!(
            route_key_event(&state, &cmd_event(Key::Command('t'), true)),
            None
        );
    }
}
