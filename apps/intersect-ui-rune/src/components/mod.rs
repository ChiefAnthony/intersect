pub mod confidence;
pub mod ds;
pub mod header;
pub mod markdown_view;
pub mod status_bar;

use intersect_domain::{Command, TrackPhase};
use rune::{El, col, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Spinner};

use crate::app::{ProtocolMismatchInfo, UiAppState, UnsentAnswer};
use crate::shortcuts;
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

/// Keyboard shortcut cheat-sheet overlay toggled by `Cmd+/`. Its primary-action section is
/// generated from `shortcuts::PRIMARY_ACTIONS`, so the chords cannot drift from the router.
pub fn shortcut_help_overlay(state: &UiAppState, k: &Kit) -> El {
    fn section(label: &str, k: &Kit) -> El {
        text(label)
            .font(theme::caption_style(k))
            .color(theme::text_secondary())
    }

    fn chord_line(chord: &str, width: f32, description: &str, k: &Kit) -> El {
        row()
            .w_full()
            .gap(10.0)
            .center_y()
            .child(
                text(chord)
                    .w(width)
                    .font(theme::mono_style(k))
                    .color(theme::accent_color()),
            )
            .child(
                text(description)
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap()
                    .font(theme::caption_style(k))
                    .color(theme::text_secondary()),
            )
    }

    fn action_block(row: &shortcuts::CheatSheetRow, k: &Kit) -> El {
        let mut block = col()
            .w_full()
            .grow(1.0)
            .min_w(0.0)
            .gap(1.0)
            .child(
                text(row.label)
                    .font(theme::caption_style(k))
                    .color(theme::text_secondary()),
            )
            .child(chord_line(row.primary.0, 108.0, row.primary.1, k));
        if let Some((chord, description)) = row.secondary {
            block = block.child(chord_line(chord, 156.0, description, k));
        }
        block
    }

    let mut list = col().w_full().gap(8.0);

    if let Some(row) = shortcuts::primary_action_row(state) {
        let mut here = col()
            .key("shortcut-help-here")
            .w_full()
            .gap(2.0)
            .child(
                text("HERE")
                    .font(theme::caption_style(k))
                    .color(theme::accent_color()),
            )
            .child(
                text(format!("{} · {}", row.label, row.primary_description))
                    .w_full()
                    .wrap()
                    .font(theme::body_style(k))
                    .color(theme::text_primary()),
            );
        if let Some((_, description)) = row.secondary {
            here = here.child(
                text(description)
                    .w_full()
                    .wrap()
                    .font(theme::body_style(k))
                    .color(theme::text_secondary()),
            );
        }
        list = list.child(here);
    }

    list = list.child(section("PRIMARY ACTIONS", k));
    let rows: Vec<_> = shortcuts::cheat_sheet_rows().collect();
    let mut grid = col().key("shortcut-help-primary").w_full().gap(8.0);
    for (index, pair) in rows.chunks(2).enumerate() {
        let mut grid_row = row()
            .key(format!("shortcut-help-row-{index}"))
            .w_full()
            .gap(18.0)
            .items_start();
        grid_row = grid_row.child(action_block(&pair[0], k));
        if let Some(second) = pair.get(1) {
            grid_row = grid_row.child(action_block(second, k));
        } else {
            grid_row = grid_row.child(col().grow(1.0));
        }
        grid = grid.child(grid_row);
    }
    list = list.child(grid);

    list = list.child(section("OTHER SHORTCUTS", k));
    for (chord, description) in shortcuts::OTHER_SHORTCUTS {
        list = list.child(chord_line(chord, 170.0, description, k));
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
                .w(780.0)
                .padding(20.0)
                .gap(12.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::panel_bg())
                .border(1.0, theme::border_subtle())
                .child(
                    text("Keyboard Shortcuts")
                        .font(theme::title_style(k))
                        .color(theme::text_primary()),
                )
                .child(
                    col()
                        .key("shortcut-help-list")
                        .w_full()
                        .max_h(620.0)
                        .scroll(rune::ScrollSpec::default())
                        .child(list),
                )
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

/// Specific calm feedback for phases where the daemon is evaluating an answer.
pub fn evaluating_label(phase: TrackPhase) -> Option<&'static str> {
    match phase {
        TrackPhase::Diagnostic => Some("Evaluating your diagnostic answer…"),
        TrackPhase::FinalAssessment => Some("Scoring your final assessment…"),
        _ => None,
    }
}

/// Busy strip shown above a surface while the daemon evaluates an answer.
pub fn evaluating_strip(label: &str, k: &Kit) -> El {
    row()
        .key("evaluating-strip")
        .role("status")
        .label(label)
        .w_full()
        .px(20.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(theme::elevated_bg())
        .border(1.0, theme::accent_color())
        .child(
            Spinner::new()
                .size(14.0)
                .color(theme::accent_color())
                .build(k),
        )
        .child(
            text(label)
                .font(theme::body_style(k))
                .color(theme::accent_color()),
        )
        .child(rune::spacer())
        .child(
            text("Your draft is kept.")
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        )
}

/// Calm connection strip shown above an open session while the daemon is not ready.
pub fn connection_strip(status: &crate::transport::ConnectionStatus, k: &Kit) -> El {
    let label = status.label();
    row()
        .key("connection-strip")
        .role("status")
        .label(label.clone())
        .w_full()
        .px(20.0)
        .py(8.0)
        .gap(10.0)
        .center_y()
        .fill(theme::elevated_bg())
        .border(1.0, theme::warning_color())
        .child(
            text(label)
                .font(theme::body_style(k))
                .color(theme::warning_color()),
        )
        .child(rune::spacer())
        .child(
            text("Your draft is kept.")
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        )
}
