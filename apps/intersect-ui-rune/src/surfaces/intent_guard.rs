use rune::{Align, Cx, El, ScrollSpec, col, row, text};
use rune_kit::Kit;

use crate::app::UiAppState;
use crate::components::markdown_view::markdown_view;
use crate::components::shell::SurfaceLayout;
use crate::theme;

fn action_card(
    k: &Kit,
    key: &'static str,
    title: &'static str,
    description: &'static str,
    primary: bool,
    disabled: bool,
    on_press: impl Fn(&mut UiAppState) + 'static,
) -> El {
    let accent = if primary {
        theme::accent_color()
    } else {
        theme::border_subtle()
    };
    let chord = if primary {
        "Cmd + Enter"
    } else {
        "Cmd + Shift + Enter"
    };
    col()
        .key(key)
        .role("button")
        .label(title)
        .focusable(!disabled)
        .grow(1.0)
        .min_w(0.0)
        .padding(18.0)
        .gap(6.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(if primary {
            theme::elevated_bg()
        } else {
            theme::panel_bg()
        })
        .border(if primary { 2.0 } else { 1.0 }, accent)
        .child(
            text(title)
                .font(theme::heading_style(k))
                .color(theme::text_primary()),
        )
        .child(
            text(description)
                .w_full()
                .wrap()
                .font(theme::body_style(k))
                .color(theme::text_secondary()),
        )
        .child(text(chord).font(theme::caption_style(k)).color(if primary {
            theme::accent_color()
        } else {
            theme::text_muted()
        }))
        .on_press(on_press)
}

/// The ambiguous-intent question. Two explicit outcomes replace the generic answer form.
pub fn view_intent_guard(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    prompt_markdown: &str,
) -> SurfaceLayout {
    let disabled = s.input_disabled();

    let mut content = col()
        .key("intent-guard-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(theme::layout::SECTION_GAP);

    content = content.child(
        col()
            .key("intent-guard-heading")
            .w_full()
            .gap(2.0)
            .child(
                text("One quick question")
                    .key("intent-guard-title")
                    .font(theme::title_style(k))
                    .color(theme::text_primary()),
            )
            .child(
                text("Pick the depth that fits what you want from this topic.")
                    .font(theme::body_style(k))
                    .color(theme::text_secondary()),
            ),
    );

    content = content.child(
        col()
            .key("intent-question-card")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(8.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(1.0, theme::border_subtle())
            .child(markdown_view(prompt_markdown, k)),
    );

    content = content.child(
        row()
            .key("intent-actions")
            .w_full()
            .gap(14.0)
            .items_start()
            .child(action_card(
                k,
                "intent-full-track",
                "Full mastery track",
                "Build a curriculum, place you with a short diagnostic, then study to independence.",
                true,
                disabled,
                |state: &mut UiAppState| state.confirm_intent(true),
            ))
            .child(action_card(
                k,
                "intent-quick-answer",
                "Skip the mastery track",
                "End this session without building a curriculum.",
                false,
                disabled,
                |state: &mut UiAppState| state.confirm_intent(false),
            )),
    );

    content = content.child(
        text("Nothing is decided for you: both outcomes are one key away.")
            .font(theme::caption_style(k))
            .color(theme::text_muted()),
    );

    SurfaceLayout::legacy(
        s,
        col()
            .key("intent-guard-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
}
