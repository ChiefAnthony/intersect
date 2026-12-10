use intersect_domain::Command;
use rune::{Align, Cx, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::confidence::confidence_slider;
use crate::components::markdown_view::markdown_view;
use crate::components::shell::SurfaceLayout;
use crate::theme;

#[allow(clippy::too_many_arguments)]
pub fn view_prompt_reason(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    prompt_markdown: &str,
    scaffold_card: Option<&str>,
    explanation_card: Option<&str>,
    _timer_seconds: Option<u32>,
    hint_locked: bool,
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let SurfaceDraft::PromptAndReason {
        scratchpad,
        final_answer,
        confidence_pct,
        timer_remaining_secs,
        ..
    } = &s.draft
    else {
        return SurfaceLayout::legacy(
            s,
            col()
                .key("prompt-reason-loading")
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        );
    };

    let answer_invalid = s.validation_error.is_some() && final_answer.text.trim().is_empty();

    let mut content = col()
        .key("prompt-reason-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(theme::layout::SECTION_GAP);

    // Optional countdown badge row
    if let Some(secs) = timer_remaining_secs {
        let mins = secs / 60;
        let rem = secs % 60;
        let timer_color = if *secs <= 15 {
            theme::danger_color()
        } else if *secs <= 45 {
            theme::warning_color()
        } else {
            theme::accent_color()
        };
        content = content.child(
            row().w_full().child(spacer()).child(
                row()
                    .key("prompt-timer-badge")
                    .px(10.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(theme::elevated_bg())
                    .border(1.0, timer_color)
                    .child(
                        text(format!("Timer {mins:02}:{rem:02}"))
                            .font(theme::mono_style(k))
                            .color(timer_color),
                    ),
            ),
        );
    }

    // Optional explanation card (accent banner)
    if let Some(explanation) = explanation_card {
        content = content.child(
            col()
                .key("explanation-card")
                .w_full()
                .padding(theme::layout::CARD_PADDING)
                .gap(8.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::elevated_bg())
                .border(1.0, theme::accent_color())
                .child(
                    text("EXPLANATION")
                        .font(theme::caption_style(k))
                        .color(theme::accent_color()),
                )
                .child(markdown_view(explanation, k)),
        );
    }

    // Main prompt card
    content = content.child(
        col()
            .key("prompt-card")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(10.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(1.0, theme::border_subtle())
            .child(markdown_view(prompt_markdown, k)),
    );

    // Optional scaffold card (subtle hint card)
    if let Some(scaffold) = scaffold_card {
        content = content.child(
            col()
                .key("scaffold-card")
                .w_full()
                .padding(14.0)
                .gap(6.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::code_bg())
                .border(1.0, theme::border_subtle())
                .child(
                    text("SCAFFOLD")
                        .font(theme::caption_style(k))
                        .color(theme::warning_color()),
                )
                .child(markdown_view(scaffold, k)),
        );
    }

    // Separate reasoning scratchpad
    content = content.child(
        col()
            .key("scratchpad-section")
            .w_full()
            .gap(6.0)
            .child(
                text("Reasoning Scratchpad (optional — think out loud)")
                    .font(theme::caption_style(k))
                    .color(theme::text_secondary()),
            )
            .child(
                TextArea::new(scratchpad)
                    .label("Reasoning scratchpad")
                    .placeholder("Work through edge cases, invariants, or intermediate steps…")
                    .width(None)
                    .rows(4)
                    .auto_grow(3, 10)
                    .max_height(220.0)
                    .scroll_bar(true)
                    .disabled(disabled)
                    .on_edit(|st: &mut UiAppState| match &mut st.draft {
                        SurfaceDraft::PromptAndReason { scratchpad, .. } => scratchpad,
                        _ => unreachable!("scratchpad edited outside PromptAndReason"),
                    })
                    .build(k)
                    .key("prompt-scratchpad"),
            ),
    );

    // Separate final answer
    content = content.child(
        col()
            .key("final-answer-section")
            .w_full()
            .gap(6.0)
            .child(
                text("Final Answer")
                    .font(theme::caption_style(k))
                    .color(theme::text_primary()),
            )
            .child(
                TextArea::new(final_answer)
                    .label("Final answer")
                    .placeholder("State your clear, concise conclusion…")
                    .width(None)
                    .rows(4)
                    .auto_grow(3, 10)
                    .max_height(220.0)
                    .scroll_bar(true)
                    .invalid(answer_invalid)
                    .disabled(disabled)
                    .on_edit(|st: &mut UiAppState| match &mut st.draft {
                        SurfaceDraft::PromptAndReason { final_answer, .. } => final_answer,
                        _ => unreachable!("final_answer edited outside PromptAndReason"),
                    })
                    .on_change(|st: &mut UiAppState, _| {
                        st.validation_error = None;
                    })
                    .build(k)
                    .key("prompt-final-answer"),
            ),
    );

    if let Some(err) = &s.validation_error {
        content = content.child(
            text(err)
                .key("prompt-validation-error")
                .font(theme::caption_style(k))
                .color(theme::danger_color()),
        );
    }

    // Confidence + Actions row
    let mut actions = row()
        .key("prompt-actions")
        .w_full()
        .gap(12.0)
        .center_y()
        .child(confidence_slider(
            "prompt-confidence",
            *confidence_pct,
            disabled,
            theme::layout::CONFIDENCE_WIDTH,
            k,
        ))
        .child(spacer());

    if s.can_just_tell_me() && !hint_locked {
        actions = actions.child(
            Button::new("Just Tell Me")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .shortcut("cmd+shift+t")
                .show_shortcut()
                .disabled(disabled)
                .on_press(|st: &mut UiAppState| st.dispatch_command(Command::JustTellMe))
                .build(k)
                .key("btn-just-tell-me"),
        );
    }

    actions = actions.child(
        Button::new("Submit Answer")
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Large)
            .shortcut("cmd+enter")
            .show_shortcut()
            .disabled(disabled)
            .on_press(|st: &mut UiAppState| st.submit_active_surface())
            .build(k)
            .key("btn-submit-prompt"),
    );

    content = content.child(actions);

    SurfaceLayout::legacy(
        s,
        col()
            .key("prompt-reason-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
}
