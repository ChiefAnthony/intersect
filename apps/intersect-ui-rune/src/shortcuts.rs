use intersect_domain::{DifficultyDirection, SemanticSurface, TrackPhase};
use rune::{Key, KeyEvent, Tx};

use crate::app::{DebriefMode, UiAppState, debrief_mode};

/// One study-desk context in the `Cmd+Enter` / `Cmd+Shift+Enter` table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionContext {
    Launcher,
    IntentGuard,
    Answering,
    SandboxExercise,
    PlacementReview,
    SkillMap,
    BlockDebrief,
    TrackDebrief,
    CompletedReview,
}

/// The action a table row runs. `SubmitAnswer` and `SubmitFinal` both go through the
/// surface's syntactic validation; only the sandbox flag differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryCommand {
    ActivateLauncherRow,
    ConfirmIntent { mastery_track: bool },
    SubmitAnswer,
    SubmitFinal,
    RunTests,
    ConfirmPlacement,
    ReturnToStudy,
    StartNextBlock,
    EndBlock,
    ReturnToLauncher,
}

/// A row of the primary-action table. The cheat sheet and the key router both read this
/// one table, so the documented chords cannot drift from the dispatched commands.
#[derive(Debug)]
pub struct PrimaryActionRow {
    pub context: ActionContext,
    pub label: &'static str,
    pub primary: PrimaryCommand,
    pub primary_description: &'static str,
    pub secondary: Option<(PrimaryCommand, &'static str)>,
}

pub const PRIMARY_ACTIONS: &[PrimaryActionRow] = &[
    PrimaryActionRow {
        context: ActionContext::IntentGuard,
        label: "Intent guard",
        primary: PrimaryCommand::ConfirmIntent {
            mastery_track: true,
        },
        primary_description: "Confirm the full mastery track",
        secondary: Some((
            PrimaryCommand::ConfirmIntent {
                mastery_track: false,
            },
            "Skip the mastery track",
        )),
    },
    PrimaryActionRow {
        context: ActionContext::Answering,
        label: "Answer surfaces",
        primary: PrimaryCommand::SubmitAnswer,
        primary_description: "Submit your answer",
        secondary: None,
    },
    PrimaryActionRow {
        context: ActionContext::SandboxExercise,
        label: "Sandbox exercise",
        primary: PrimaryCommand::SubmitFinal,
        primary_description: "Submit the final solution",
        secondary: Some((PrimaryCommand::RunTests, "Run the tests without submitting")),
    },
    PrimaryActionRow {
        context: ActionContext::PlacementReview,
        label: "Placement review",
        primary: PrimaryCommand::ConfirmPlacement,
        primary_description: "Confirm the placement focus",
        secondary: None,
    },
    PrimaryActionRow {
        context: ActionContext::SkillMap,
        label: "Skill map",
        primary: PrimaryCommand::ReturnToStudy,
        primary_description: "Return to study",
        secondary: None,
    },
    PrimaryActionRow {
        context: ActionContext::BlockDebrief,
        label: "Block debrief",
        primary: PrimaryCommand::StartNextBlock,
        primary_description: "Start the next block",
        secondary: Some((PrimaryCommand::EndBlock, "End the block")),
    },
    PrimaryActionRow {
        context: ActionContext::TrackDebrief,
        label: "Completed track",
        primary: PrimaryCommand::ReturnToLauncher,
        primary_description: "Return to the study desk",
        secondary: None,
    },
    PrimaryActionRow {
        context: ActionContext::CompletedReview,
        label: "Completed review",
        primary: PrimaryCommand::ReturnToLauncher,
        primary_description: "Return to the study desk",
        secondary: None,
    },
    PrimaryActionRow {
        context: ActionContext::Launcher,
        label: "Study desk",
        primary: PrimaryCommand::ActivateLauncherRow,
        primary_description: "Open the focused row",
        secondary: None,
    },
];

/// The active context, or `None` when no surface is bound.
pub fn action_context(state: &UiAppState) -> Option<ActionContext> {
    if state.shows_launcher() {
        return Some(ActionContext::Launcher);
    }
    let view = state.active_view.as_ref()?;
    if view.header.phase == TrackPhase::IntentGuard {
        return Some(ActionContext::IntentGuard);
    }
    if view.header.phase == TrackPhase::CurriculumMapping {
        // The mapping screen takes no learner input.
        return None;
    }
    match &view.surface {
        SemanticSurface::SkillMapSurface {
            placement_review, ..
        } => {
            if *placement_review || view.header.phase == TrackPhase::PlacementReview {
                Some(ActionContext::PlacementReview)
            } else {
                Some(ActionContext::SkillMap)
            }
        }
        SemanticSurface::SessionDebriefSurface {
            track_completed, ..
        } => Some(
            match debrief_mode(view.header.phase, view.header.stage, *track_completed) {
                DebriefMode::BlockDebrief => ActionContext::BlockDebrief,
                DebriefMode::TrackCompleted => ActionContext::TrackDebrief,
                DebriefMode::ReviewCompleted => ActionContext::CompletedReview,
            },
        ),
        SemanticSurface::SandboxExerciseSurface { .. } => Some(ActionContext::SandboxExercise),
        SemanticSurface::PromptAndReasonSurface { .. }
        | SemanticSurface::FlawSpotterSurface { .. }
        | SemanticSurface::TeachBackSurface { .. }
        | SemanticSurface::ExcerptInterrogationSurface { .. } => Some(ActionContext::Answering),
    }
}

/// Exhaustive mapping from every `ActionContext` variant to its table row. Adding a new
/// `ActionContext` variant without a table entry fails at compile time.
pub const fn primary_action_row_for(context: ActionContext) -> &'static PrimaryActionRow {
    match context {
        ActionContext::IntentGuard => &PRIMARY_ACTIONS[0],
        ActionContext::Answering => &PRIMARY_ACTIONS[1],
        ActionContext::SandboxExercise => &PRIMARY_ACTIONS[2],
        ActionContext::PlacementReview => &PRIMARY_ACTIONS[3],
        ActionContext::SkillMap => &PRIMARY_ACTIONS[4],
        ActionContext::BlockDebrief => &PRIMARY_ACTIONS[5],
        ActionContext::TrackDebrief => &PRIMARY_ACTIONS[6],
        ActionContext::CompletedReview => &PRIMARY_ACTIONS[7],
        ActionContext::Launcher => &PRIMARY_ACTIONS[8],
    }
}

/// The table row for the current context.
pub fn primary_action_row(state: &UiAppState) -> Option<&'static PrimaryActionRow> {
    let context = action_context(state)?;
    Some(primary_action_row_for(context))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    /// Run the table row's `Cmd+Enter` action.
    Primary,
    /// Run the table row's `Cmd+Shift+Enter` action.
    Secondary,
    ToggleProgress,
    DifficultyHarder,
    DifficultyEasier,
    JustTellMe,
    TogglePause,
    ToggleShortcutHelp,
    ToggleSidebar,
    ToggleSettings,
    ApplySettings,
    LauncherNext,
    LauncherPrev,
    ReturnToLauncher,
}

/// Pure key-event-to-action router enforcing pause, placement-review, and hint_locked guards.
pub fn route_key_event(state: &UiAppState, ev: &KeyEvent) -> Option<ShortcutAction> {
    if ev.is_command('/') {
        return Some(ShortcutAction::ToggleShortcutHelp);
    }

    // The settings panel never opens over the delete and start-over card, and the card never
    // opens over the panel, so Esc and Cmd+Enter always act on the one overlay that is open.
    if ev.is_command(',') && !ev.mods.shift && state.removal.confirm.is_none() {
        return Some(ShortcutAction::ToggleSettings);
    }

    // The settings panel is modal: it owns the keyboard until it closes.
    if state.settings.open {
        if ev.key == Key::Enter && ev.mods.cmd && !ev.mods.shift {
            return Some(ShortcutAction::ApplySettings);
        }
        return None;
    }

    // The delete and start-over card is modal too: Esc and its buttons are the only way out.
    if state.removal.confirm.is_some() {
        return None;
    }

    if ev.is_command('\\') && !ev.mods.shift {
        return Some(ShortcutAction::ToggleSidebar);
    }

    if state.shows_launcher() {
        if ev.key == Key::Down || (ev.key == Key::Tab && !ev.mods.shift) {
            return Some(ShortcutAction::LauncherNext);
        }
        if ev.key == Key::Up || (ev.key == Key::Tab && ev.mods.shift) {
            return Some(ShortcutAction::LauncherPrev);
        }
        if ev.key == Key::Enter {
            // The launcher's table row has no secondary action.
            return (!ev.mods.shift).then_some(ShortcutAction::Primary);
        }
        return None;
    }

    let _view = state.active_view.as_ref()?;

    if ev.is_command('l') && !ev.mods.shift {
        return Some(ShortcutAction::ReturnToLauncher);
    }

    if ev.is_command('p') && ev.mods.shift {
        return Some(ShortcutAction::TogglePause);
    }

    if state.is_paused() {
        return None;
    }

    if ev.key == Key::Enter && ev.mods.cmd {
        if state.awaiting_response() {
            return None;
        }
        let row = primary_action_row(state)?;
        if ev.mods.shift {
            return row.secondary.is_some().then_some(ShortcutAction::Secondary);
        }
        return Some(ShortcutAction::Primary);
    }

    if ev.is_command('m') && !ev.mods.shift {
        if !state.can_toggle_skill_map() {
            return None;
        }
        return Some(ShortcutAction::ToggleProgress);
    }

    if ev.is_command(']') && !ev.mods.shift {
        if !state.difficulty_ready() {
            return None;
        }
        return Some(ShortcutAction::DifficultyHarder);
    }

    if ev.is_command('[') && !ev.mods.shift {
        if !state.difficulty_ready() {
            return None;
        }
        return Some(ShortcutAction::DifficultyEasier);
    }

    if ev.is_command('t') && ev.mods.shift {
        if state.awaiting_response() || !state.can_just_tell_me() {
            return None;
        }
        return Some(ShortcutAction::JustTellMe);
    }

    None
}

/// Window-level `AppSpec::on_key` handler that executes routed shortcut actions.
pub fn handle_key_event(state: &mut UiAppState, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let Some(action) = route_key_event(state, ev) else {
        return false;
    };

    match action {
        ShortcutAction::Primary => state.run_primary_action(),
        ShortcutAction::Secondary => state.run_secondary_action(),
        ShortcutAction::ToggleProgress => {
            let on_skill_map = state
                .active_view
                .as_ref()
                .is_some_and(|v| matches!(v.surface, SemanticSurface::SkillMapSurface { .. }));
            if on_skill_map {
                state.dispatch_command(intersect_domain::Command::ReturnToStudy);
            } else {
                state.dispatch_command(intersect_domain::Command::ShowProgress);
            }
        }
        ShortcutAction::DifficultyHarder => {
            state.dispatch_command(intersect_domain::Command::SetDifficulty {
                direction: DifficultyDirection::Harder,
            })
        }
        ShortcutAction::DifficultyEasier => {
            state.dispatch_command(intersect_domain::Command::SetDifficulty {
                direction: DifficultyDirection::Easier,
            })
        }
        ShortcutAction::JustTellMe => state.dispatch_command(intersect_domain::Command::JustTellMe),
        ShortcutAction::TogglePause => {
            if state.is_paused() {
                state.dispatch_command(intersect_domain::Command::ResumeSession);
            } else {
                state.dispatch_command(intersect_domain::Command::PauseSession);
            }
        }
        ShortcutAction::ToggleShortcutHelp => {
            state.show_shortcut_help = !state.show_shortcut_help;
        }
        ShortcutAction::ToggleSidebar => state.toggle_sidebar(),
        ShortcutAction::ToggleSettings => state.toggle_settings(),
        ShortcutAction::ApplySettings => state.apply_settings(),
        ShortcutAction::LauncherNext => state.launcher_focus_next(),
        ShortcutAction::LauncherPrev => state.launcher_focus_prev(),
        ShortcutAction::ReturnToLauncher => state.return_to_launcher(),
    }

    true
}

/// Quick-access chord hints for the non-table shortcuts shown above the primary-action table.
pub const OTHER_SHORTCUTS: &[(&str, &str)] = &[
    ("Cmd + M", "Skill map, or back to the session"),
    ("Cmd + ] / Cmd + [", "Harder or easier"),
    ("Cmd + Shift + T", "Just tell me (when unlocked)"),
    ("Cmd + Shift + P", "Pause or resume"),
    ("Cmd + /", "Show or hide shortcuts"),
    ("Cmd + L", "Back to the study desk"),
    ("Cmd + \\", "Show or hide the sidebar"),
    ("Cmd + ,", "Provider and model"),
];

/// One line of the cheat sheet's primary-action section, generated from the table.
pub struct CheatSheetRow {
    pub label: &'static str,
    pub primary: (&'static str, &'static str),
    pub secondary: Option<(&'static str, &'static str)>,
}

pub fn cheat_sheet_rows() -> impl Iterator<Item = CheatSheetRow> {
    PRIMARY_ACTIONS.iter().map(|row| CheatSheetRow {
        label: row.label,
        primary: ("Cmd + Enter", row.primary_description),
        secondary: row
            .secondary
            .map(|(_, description)| ("Cmd + Shift + Enter", description)),
    })
}

#[cfg(test)]
mod tests {
    use rune::{Key, KeyEvent, Mods, Tx};

    use super::*;
    use crate::transport::fixture::FixtureTransport;

    fn backslash(shift: bool) -> KeyEvent {
        KeyEvent {
            key: Key::Command('\\'),
            mods: Mods {
                cmd: true,
                shift,
                ..Mods::default()
            },
        }
    }

    #[test]
    fn cmd_backslash_toggles_the_sidebar_in_a_session_and_on_the_launcher() {
        for scene in ["prompt_reason", "launcher"] {
            let mut state = UiAppState::new(std::sync::Arc::new(FixtureTransport::new(scene)));
            assert!(state.sidebar_open);
            assert_eq!(
                route_key_event(&state, &backslash(false)),
                Some(ShortcutAction::ToggleSidebar)
            );
            assert_eq!(route_key_event(&state, &backslash(true)), None);
            let mut tx = Tx::default();
            assert!(handle_key_event(&mut state, &backslash(false), &mut tx));
            assert!(!state.sidebar_open);
            assert!(handle_key_event(&mut state, &backslash(false), &mut tx));
            assert!(state.sidebar_open);
        }
    }
}
