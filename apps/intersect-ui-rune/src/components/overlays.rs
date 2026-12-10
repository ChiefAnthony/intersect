//! The pause curtain and the keyboard shortcut sheet. Both cover the whole window with the
//! scrim and put one glass card in the middle.

use intersect_domain::Command;
use rune::{El, col, row, spacer, text};
use rune_kit::Kit;

use super::ds::{self, PrimaryButton, QuietButton};
use crate::app::UiAppState;
use crate::shortcuts;
use crate::theme::{self, layout};

/// A full-window scrim; the overlay's card goes inside it.
fn scrim(key: &str, label: &str) -> El {
    col()
        .key(key.to_owned())
        .role("dialog")
        .label(label.to_owned())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(theme::scrim())
}

/// The glass card at the overlay width.
fn overlay_card(key: &str, content: El) -> El {
    ds::glass_card()
        .key(key.to_owned())
        .w(layout::OVERLAY_WIDTH)
        .max_w(layout::CARD_WIDTH)
        .padding(layout::SPACE_6)
        .gap(layout::SPACE_4)
        .child(content)
}

/// Full-viewport pause curtain blocking submission until the learner resumes.
pub fn pause_overlay(k: &Kit) -> El {
    let content = col()
        .w_full()
        .gap(layout::SPACE_4)
        .child(
            col()
                .w_full()
                .gap(layout::SPACE_2)
                .child(
                    text("Paused")
                        .font(theme::lesson_title_style(k))
                        .color(theme::ink_strong()),
                )
                .child(
                    text("Your draft is kept. Resume when you are ready.")
                        .w_full()
                        .wrap()
                        .font(theme::lesson_hint_style(k))
                        .color(theme::ink_secondary()),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(layout::SPACE_2)
                .center_y()
                .child(spacer())
                .child(
                    QuietButton::new("Back to study desk")
                        .on_press(|s: &mut UiAppState| s.return_to_launcher())
                        .build(k)
                        .key("btn-pause-study-desk"),
                )
                .child(
                    PrimaryButton::new("Resume")
                        .shortcut("cmd+shift+p")
                        .on_press(|s: &mut UiAppState| s.dispatch_command(Command::ResumeSession))
                        .build(k),
                ),
        );
    scrim("pause-overlay", "Paused").child(overlay_card("pause-card", content))
}

/// A chord as the table writes it ("Cmd + Shift + T", "Cmd + ] / Cmd + [") in glyphs
/// ("⇧⌘T", "⌘] ⌘["). Alternatives separated by " / " stay separate, one space apart.
fn chord_glyphs(chord: &str) -> String {
    chord
        .split(" / ")
        .map(|alternative| {
            let accelerator: String = alternative
                .split('+')
                .map(|part| part.trim().to_lowercase())
                .collect::<Vec<_>>()
                .join("+");
            ds::shortcut_glyphs(&accelerator)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One shortcut: the action's name and, right-aligned, its glyphs.
fn shortcut_row(name: &str, chord: &str, k: &Kit) -> El {
    row()
        .w_full()
        .gap(layout::SPACE_4)
        .center_y()
        .child(
            text(name)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::ink()),
        )
        .child(
            text(chord_glyphs(chord))
                .font(theme::ui_small_style(k))
                .color(theme::ink_muted()),
        )
}

/// A quiet heading over a group of rows.
fn group(label: &str, rows: Vec<El>, k: &Kit) -> El {
    let mut group = col().w_full().gap(layout::SPACE_2).child(
        text(label)
            .font(theme::label_style(k))
            .color(theme::ink_muted()),
    );
    for shortcut in rows {
        group = group.child(shortcut);
    }
    group
}

/// Keyboard shortcut cheat-sheet overlay toggled by `Cmd+/`. "On this screen" is the current
/// context's row of `shortcuts::PRIMARY_ACTIONS` and "Everywhere" is
/// `shortcuts::OTHER_SHORTCUTS`, so the chords cannot drift from the router.
pub fn shortcut_help_overlay(state: &UiAppState, k: &Kit) -> El {
    let mut list = col()
        .key("shortcut-help-list")
        .w_full()
        .gap(layout::SPACE_4);

    if let Some(action) = shortcuts::primary_action_row(state) {
        let mut rows = Vec::new();
        if let Some(entry) = shortcuts::cheat_sheet_rows().find(|row| row.label == action.label) {
            rows.push(shortcut_row(entry.primary.1, entry.primary.0, k));
            if let Some((chord, description)) = entry.secondary {
                rows.push(shortcut_row(description, chord, k));
            }
        }
        list = list.child(group("On this screen", rows, k).key("shortcut-help-here"));
    }

    let everywhere = shortcuts::OTHER_SHORTCUTS
        .iter()
        .map(|(chord, description)| shortcut_row(description, chord, k))
        .collect();
    list = list.child(group("Everywhere", everywhere, k).key("shortcut-help-primary"));

    let content = col()
        .w_full()
        .gap(layout::SPACE_4)
        .child(
            text("Shortcuts")
                .font(theme::lesson_title_style(k))
                .color(theme::ink_strong()),
        )
        .child(list)
        .child(
            text("Esc to close")
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        );
    scrim("shortcut-help-overlay", "Shortcuts")
        .on_escape(|s: &mut UiAppState, _| s.show_shortcut_help = false)
        .child(overlay_card("shortcut-help-card", content))
}

#[cfg(test)]
mod tests {
    use super::chord_glyphs;

    #[test]
    fn table_chords_become_glyphs() {
        assert_eq!(chord_glyphs("Cmd + Shift + T"), "⇧⌘T");
        assert_eq!(chord_glyphs("Cmd + M"), "⌘M");
        assert_eq!(chord_glyphs("Cmd + /"), "⌘/");
        assert_eq!(chord_glyphs("Cmd + ] / Cmd + ["), "⌘] ⌘[");
        assert_eq!(chord_glyphs("Cmd + \\"), "⌘\\");
        assert_eq!(chord_glyphs("Cmd + Enter"), "⌘↵");
        assert_eq!(chord_glyphs("Cmd + Shift + Enter"), "⇧⌘↵");
    }
}
