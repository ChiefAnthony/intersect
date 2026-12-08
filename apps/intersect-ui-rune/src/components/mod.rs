pub mod confidence;
pub mod header;
pub mod markdown_view;
pub mod status_bar;

use intersect_domain::Command;
use rune::{El, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use crate::app::{ProtocolMismatchInfo, UiAppState, UnsentAnswer};
use crate::theme;

/// Full-viewport pause curtain blocking submission until the learner resumes.
pub fn pause_overlay(k: &Kit) -> El {
    col()
        .key("pause-overlay")
        .role("dialog")
        .label("Session Paused")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(rune::oklcha(0.10, 0.01, 255.0, 0.84))
        .child(
            col()
                .key("pause-card")
                .w(400.0)
                .padding(24.0)
                .gap(14.0)
                .center()
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::panel_bg())
                .border(1.0, theme::border_subtle())
                .child(
                    text("Session Paused")
                        .font(theme::title_style(k))
                        .color(theme::text_primary()),
                )
                .child(
                    text("Your current draft is preserved. Resume whenever you are ready to continue.")
                        .w_full()
                        .wrap()
                        .font(theme::body_style(k))
                        .color(theme::text_secondary()),
                )
                .child(
                    Button::new("Resume Session")
                        .variant(ButtonVariant::Submit)
                        .control_size(ControlSize::Large)
                        .shortcut("cmd+shift+p")
                        .show_shortcut()
                        .on_press(|s: &mut UiAppState| s.dispatch_command(Command::ResumeSession))
                        .build(k),
                )
                .child(
                    Button::new("Back to Study Desk")
                        .variant(ButtonVariant::Outline)
                        .control_size(ControlSize::Regular)
                        .on_press(|s: &mut UiAppState| s.return_to_launcher())
                        .build(k)
                        .key("btn-pause-study-desk"),
                ),
        )
}

/// Keyboard shortcut cheat-sheet overlay toggled by `Cmd+/`.
pub fn shortcut_help_overlay(k: &Kit) -> El {
    let entries = [
        (
            "Cmd + Enter",
            "Submit active surface (or confirm placement / return)",
        ),
        (
            "Cmd + Shift + Enter",
            "Run sandbox tests without final submission",
        ),
        ("Cmd + M", "Toggle Skill Map / Return to Study"),
        ("Cmd + ] / Cmd + [", "Adjust difficulty Harder / Easier"),
        (
            "Cmd + Shift + T",
            "Just Tell Me (when unlocked outside Diagnostic)",
        ),
        ("Cmd + Shift + P", "Pause / Resume session"),
        ("Cmd + /", "Toggle this shortcut reference"),
        ("Cmd + L", "Back to the Study Desk"),
        ("Enter / Cmd + Enter", "Study Desk: open the focused row"),
    ];

    let mut list = col().w_full().gap(8.0);
    for (chord, desc) in entries {
        list = list.child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text(chord)
                        .w(170.0)
                        .font(theme::mono_style(k))
                        .color(theme::accent_color()),
                )
                .child(
                    text(desc)
                        .grow(1.0)
                        .min_w(0.0)
                        .wrap()
                        .font(theme::body_style(k))
                        .color(theme::text_secondary()),
                ),
        );
    }

    col()
        .key("shortcut-help-overlay")
        .role("dialog")
        .label("Keyboard Shortcuts")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(rune::oklcha(0.10, 0.01, 255.0, 0.80))
        .child(
            col()
                .key("shortcut-help-card")
                .w(540.0)
                .padding(24.0)
                .gap(16.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::panel_bg())
                .border(1.0, theme::border_subtle())
                .child(
                    text("Keyboard Shortcuts")
                        .font(theme::title_style(k))
                        .color(theme::text_primary()),
                )
                .child(list)
                .child(
                    row().w_full().child(rune::spacer()).child(
                        Button::new("Close")
                            .variant(ButtonVariant::Neutral)
                            .shortcut("cmd+/")
                            .show_shortcut()
                            .on_press(|s: &mut UiAppState| s.show_shortcut_help = false)
                            .build(k),
                    ),
                ),
        )
}

/// Blocking banner naming the two protocol versions when the daemon and client disagree.
pub fn protocol_mismatch_banner(k: &Kit, mismatch: ProtocolMismatchInfo) -> El {
    row()
        .key("protocol-mismatch-banner")
        .role("alert")
        .w_full()
        .px(20.0)
        .py(10.0)
        .gap(12.0)
        .center_y()
        .fill(theme::elevated_bg())
        .border(1.0, theme::danger_color())
        .child(
            text("Protocol mismatch")
                .font(theme::heading_style(k))
                .color(theme::danger_color()),
        )
        .child(
            text(format!(
                "This app speaks protocol v{}; the daemon speaks v{}. Update Intersect to continue.",
                mismatch.client_version, mismatch.server_version
            ))
            .grow(1.0)
            .min_w(0.0)
            .wrap()
            .font(theme::body_style(k))
            .color(theme::text_secondary()),
        )
}

/// Dismissible note that preserves text displaced from a surface by a transition or stale view.
pub fn unsent_answer_note(note: &UnsentAnswer, k: &Kit) -> El {
    row()
        .key("unsent-answer-note")
        .w_full()
        .px(20.0)
        .py(8.0)
        .gap(12.0)
        .center_y()
        .fill(theme::elevated_bg())
        .border(1.0, theme::warning_color())
        .child(
            text("Unsent answer")
                .font(theme::caption_style(k))
                .color(theme::warning_color()),
        )
        .child(
            text(note.text.clone())
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::body_style(k))
                .color(theme::text_secondary()),
        )
        .child(
            Button::new("Dismiss")
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Mini)
                .on_press(|s: &mut UiAppState| s.dismiss_unsent_answer())
                .build(k)
                .key("btn-dismiss-unsent"),
        )
}
