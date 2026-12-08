use intersect_domain::{Command, DifficultyDirection, SemanticSurface};
use rune::{Key, KeyEvent, Tx};

use crate::app::UiAppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    Submit,
    RunSandboxTests,
    ToggleProgress,
    DifficultyHarder,
    DifficultyEasier,
    JustTellMe,
    TogglePause,
    ToggleShortcutHelp,
    LauncherNext,
    LauncherPrev,
    LauncherActivate,
    ReturnToLauncher,
}

/// Pure key-event-to-action router enforcing pause, placement-review, and hint_locked guards.
pub fn route_key_event(state: &UiAppState, ev: &KeyEvent) -> Option<ShortcutAction> {
    if ev.is_command('/') {
        return Some(ShortcutAction::ToggleShortcutHelp);
    }

    if state.shows_launcher() {
        if ev.key == Key::Down || (ev.key == Key::Tab && !ev.mods.shift) {
            return Some(ShortcutAction::LauncherNext);
        }
        if ev.key == Key::Up || (ev.key == Key::Tab && ev.mods.shift) {
            return Some(ShortcutAction::LauncherPrev);
        }
        if ev.key == Key::Enter {
            return Some(ShortcutAction::LauncherActivate);
        }
        return None;
    }

    let view = state.active_view.as_ref()?;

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
        if ev.mods.shift {
            return matches!(view.surface, SemanticSurface::SandboxExerciseSurface { .. })
                .then_some(ShortcutAction::RunSandboxTests);
        }
        return Some(ShortcutAction::Submit);
    }

    if ev.is_command('m') && !ev.mods.shift {
        if !state.can_toggle_skill_map() {
            return None;
        }
        return Some(ShortcutAction::ToggleProgress);
    }

    if ev.is_command(']') && !ev.mods.shift {
        if !state.can_adjust_difficulty() {
            return None;
        }
        return Some(ShortcutAction::DifficultyHarder);
    }

    if ev.is_command('[') && !ev.mods.shift {
        if !state.can_adjust_difficulty() {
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
        ShortcutAction::Submit => state.submit_active_surface(),
        ShortcutAction::RunSandboxTests => state.run_sandbox_tests(),
        ShortcutAction::ToggleProgress => {
            let on_skill_map = state
                .active_view
                .as_ref()
                .is_some_and(|v| matches!(v.surface, SemanticSurface::SkillMapSurface { .. }));
            if on_skill_map {
                state.dispatch_command(Command::ReturnToStudy);
            } else {
                state.dispatch_command(Command::ShowProgress);
            }
        }
        ShortcutAction::DifficultyHarder => state.dispatch_command(Command::SetDifficulty {
            direction: DifficultyDirection::Harder,
        }),
        ShortcutAction::DifficultyEasier => state.dispatch_command(Command::SetDifficulty {
            direction: DifficultyDirection::Easier,
        }),
        ShortcutAction::JustTellMe => state.dispatch_command(Command::JustTellMe),
        ShortcutAction::TogglePause => {
            if state.is_paused() {
                state.dispatch_command(Command::ResumeSession);
            } else {
                state.dispatch_command(Command::PauseSession);
            }
        }
        ShortcutAction::ToggleShortcutHelp => {
            state.show_shortcut_help = !state.show_shortcut_help;
        }
        ShortcutAction::LauncherNext => state.launcher_focus_next(),
        ShortcutAction::LauncherPrev => state.launcher_focus_prev(),
        ShortcutAction::LauncherActivate => state.activate_launcher_row(),
        ShortcutAction::ReturnToLauncher => state.return_to_launcher(),
    }

    true
}
