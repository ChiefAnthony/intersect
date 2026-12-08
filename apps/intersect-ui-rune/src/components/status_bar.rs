use rune::{El, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use crate::app::UiAppState;
use crate::theme;
use crate::transport::ConnectionStatus;

/// Persistent bottom status bar showing connection state, in-flight indicator,
/// validation/transport errors, and keyboard shortcut hint trigger.
pub fn status_bar(state: &UiAppState, k: &Kit) -> El {
    let conn_color = match &state.connection {
        ConnectionStatus::Connected | ConnectionStatus::Fixture => theme::success_color(),
        ConnectionStatus::Connecting | ConnectionStatus::Reconnecting { .. } => {
            theme::warning_color()
        }
        ConnectionStatus::Disconnected { .. } => theme::danger_color(),
    };

    let mut bar = row()
        .key("status-bar")
        .w_full()
        .h(theme::layout::STATUS_BAR_HEIGHT)
        .px(20.0)
        .gap(12.0)
        .center_y()
        .fill(theme::panel_bg())
        .child(
            text(state.connection.label())
                .key("status-connection")
                .font(theme::caption_style(k))
                .color(conn_color),
        );

    if state.session_busy {
        bar = bar.child(
            text("Tutor is thinking…")
                .key("status-awaiting")
                .font(theme::caption_style(k))
                .color(theme::accent_color()),
        );
    }

    if let Some(err) = state
        .validation_error
        .as_deref()
        .or(state.last_error.as_deref())
    {
        bar = bar.child(
            text(err)
                .key("status-error")
                .font(theme::caption_style(k))
                .color(theme::danger_color()),
        );
    }

    let shortcut_hint = if state.shows_launcher() {
        "Enter Open · Up/Down Move · Cmd+/ Shortcuts".to_owned()
    } else {
        let primary = crate::shortcuts::primary_action_row(state)
            .map(|row| row.primary.short_label())
            .unwrap_or("Submit");
        let mut hint = format!("Cmd+Enter {primary}");
        if state.can_toggle_skill_map() {
            hint.push_str(" · Cmd+M Skill Map");
        }
        if state.can_adjust_difficulty() {
            hint.push_str(" · Cmd+[ / ] Difficulty");
        }
        hint
    };
    bar.child(spacer())
        .child(
            text(shortcut_hint)
                .font(theme::caption_style(k))
                .color(theme::text_muted()),
        )
        .child(
            Button::new("Shortcuts")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Mini)
                .shortcut("cmd+/")
                .on_press(|s: &mut UiAppState| s.show_shortcut_help = !s.show_shortcut_help)
                .build(k)
                .key("btn-shortcuts"),
        )
}
