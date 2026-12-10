use rune::{Cx, El, col, row, spacer, text};
use rune_kit::Kit;

use crate::app::UiAppState;
use crate::components::ds::{PrimaryButton, QuietButton};
use crate::components::markdown_view::inline_markdown;
use crate::components::shell::SurfaceLayout;
use crate::surfaces::prompt_reason::status_items;
use crate::theme::{self, layout};

/// One outcome, told as lesson text: its name, then what it does in `lesson-hint`.
fn outcome(k: &Kit, key: &'static str, name: &'static str, description: &'static str) -> El {
    col()
        .key(key)
        .w_full()
        .gap(layout::SPACE_1)
        .child(
            text(name)
                .w_full()
                .wrap()
                .font(theme::lesson_question_style(k))
                .color(theme::ink_body()),
        )
        .child(
            text(description)
                .w_full()
                .wrap()
                .font(theme::lesson_hint_style(k))
                .color(theme::ink_secondary()),
        )
}

/// The ambiguous-intent question. Two explicit outcomes replace the generic answer form.
pub fn view_intent_guard(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    prompt_markdown: &str,
) -> SurfaceLayout {
    let disabled = s.input_disabled();

    let body = col()
        .key("intent-guard-content")
        .w_full()
        .gap(layout::SPACE_4)
        .child(
            text("Pick the depth that fits what you want from this topic.")
                .w_full()
                .wrap()
                .font(theme::lesson_hint_style(k))
                .color(theme::ink_secondary()),
        )
        .child(
            col()
                .key("intent-question-card")
                .w_full()
                .child(inline_markdown(
                    prompt_markdown,
                    theme::lesson_question_style(k),
                    theme::ink_strong(),
                    k,
                )),
        )
        .child(
            col()
                .key("intent-outcomes")
                .w_full()
                .gap(layout::SPACE_3)
                .child(outcome(
                    k,
                    "intent-full-description",
                    "Full mastery track",
                    "Build a curriculum, place you with a short diagnostic, then study to independence.",
                ))
                .child(outcome(
                    k,
                    "intent-quick-description",
                    "Skip the mastery track",
                    "End this session without building a curriculum.",
                )),
        )
        .child(
            text("Nothing is decided for you: both outcomes are one key away.")
                .w_full()
                .wrap()
                .font(theme::lesson_hint_style(k))
                .color(theme::ink_muted()),
        );

    let card = row()
        .key("intent-actions")
        .w_full()
        .gap(layout::SPACE_5)
        .center_y()
        .child(spacer())
        .child(
            QuietButton::new("Skip the mastery track")
                .shortcut("cmd+shift+enter")
                .disabled(disabled)
                .on_press(|state: &mut UiAppState| state.confirm_intent(false))
                .build(k)
                .key("intent-quick-answer"),
        )
        .child(
            PrimaryButton::new("Start mastery track")
                .shortcut("cmd+enter")
                .disabled(disabled)
                .on_press(|state: &mut UiAppState| state.confirm_intent(true))
                .build(k)
                .key("intent-full-track"),
        );

    SurfaceLayout {
        title: Some("One quick question".to_owned()),
        status: status_items(s),
        status_right: None,
        body,
        card: Some(card),
        wide: false,
    }
}
