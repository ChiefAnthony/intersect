use intersect_domain::SourceId;
use rune::{Cx, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::confidence::confidence_slider;
use crate::components::markdown_view::markdown_view;
use crate::components::shell::SurfaceLayout;
use crate::theme;

#[allow(clippy::too_many_arguments)]
pub fn view_excerpt_interrogation(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    source_id: &SourceId,
    citation: &str,
    excerpt_markdown: &str,
    highlighted_anchor: &str,
    question: &str,
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let SurfaceDraft::ExcerptInterrogation {
        scratchpad,
        final_answer,
        confidence_pct,
    } = &s.draft
    else {
        return SurfaceLayout::legacy(
            s,
            col().key("excerpt-loading").w_full().grow(1.0).min_h(0.0),
        );
    };

    let answer_invalid = s.validation_error.is_some() && final_answer.text.trim().is_empty();

    // Left pane: source citation + highlighted anchor + excerpt markdown
    let left_pane = col()
        .key("excerpt-source-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .scroll(ScrollSpec::default())
        .padding(theme::layout::CARD_PADDING)
        .gap(14.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(theme::panel_bg())
        .border(1.0, theme::border_subtle())
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text(format!("SOURCE · {}", source_id.as_str()))
                        .font(theme::mono_style(k))
                        .color(theme::accent_color()),
                )
                .child(
                    text(citation)
                        .key("excerpt-citation")
                        .font(theme::heading_style(k))
                        .color(theme::text_primary()),
                ),
        )
        .child(
            col()
                .key("excerpt-anchor-callout")
                .w_full()
                .padding(12.0)
                .gap(4.0)
                .radius(6.0)
                .fill(theme::elevated_bg())
                .border(1.0, theme::accent_color())
                .child(
                    text("HIGHLIGHTED ANCHOR")
                        .font(theme::caption_style(k))
                        .color(theme::accent_color()),
                )
                .child(
                    text(highlighted_anchor)
                        .w_full()
                        .wrap()
                        .font(theme::body_style(k))
                        .color(theme::text_primary()),
                ),
        )
        .child(markdown_view(excerpt_markdown, k));

    // Right pane: interrogation question + scratchpad + final answer + confidence + submit
    let mut right_pane = col()
        .key("excerpt-response-pane")
        .grow(1.0)
        .min_w(0.0)
        .min_h(0.0)
        .h_full()
        .scroll(ScrollSpec::default())
        .padding(theme::layout::CARD_PADDING)
        .gap(14.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(theme::panel_bg())
        .border(1.0, theme::border_subtle())
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("INTERROGATION QUESTION")
                        .font(theme::caption_style(k))
                        .color(theme::warning_color()),
                )
                .child(markdown_view(question, k)),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("Reasoning Scratchpad (optional)")
                        .font(theme::caption_style(k))
                        .color(theme::text_secondary()),
                )
                .child(
                    TextArea::new(scratchpad)
                        .label("Excerpt reasoning scratchpad")
                        .placeholder("Trace claims from the excerpt…")
                        .width(None)
                        .rows(4)
                        .auto_grow(3, 8)
                        .max_height(180.0)
                        .scroll_bar(true)
                        .disabled(disabled)
                        .on_edit(|st: &mut UiAppState| match &mut st.draft {
                            SurfaceDraft::ExcerptInterrogation { scratchpad, .. } => scratchpad,
                            _ => unreachable!("scratchpad edited outside ExcerptInterrogation"),
                        })
                        .build(k)
                        .key("excerpt-scratchpad"),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(6.0)
                .child(
                    text("Final Answer")
                        .font(theme::caption_style(k))
                        .color(theme::text_primary()),
                )
                .child(
                    TextArea::new(final_answer)
                        .label("Excerpt final answer")
                        .placeholder("Synthesize your answer grounded in the anchor…")
                        .width(None)
                        .rows(4)
                        .auto_grow(3, 8)
                        .max_height(180.0)
                        .scroll_bar(true)
                        .invalid(answer_invalid)
                        .disabled(disabled)
                        .on_edit(|st: &mut UiAppState| match &mut st.draft {
                            SurfaceDraft::ExcerptInterrogation { final_answer, .. } => final_answer,
                            _ => unreachable!("final_answer edited outside ExcerptInterrogation"),
                        })
                        .on_change(|st: &mut UiAppState, _| {
                            st.validation_error = None;
                        })
                        .build(k)
                        .key("excerpt-final-answer"),
                ),
        );

    if let Some(err) = &s.validation_error {
        right_pane = right_pane.child(
            text(err)
                .key("excerpt-validation-error")
                .font(theme::caption_style(k))
                .color(theme::danger_color()),
        );
    }

    right_pane = right_pane.child(
        row()
            .key("excerpt-actions")
            .w_full()
            .gap(12.0)
            .center_y()
            .child(confidence_slider(
                "excerpt-confidence",
                *confidence_pct,
                disabled,
                theme::layout::CONFIDENCE_WIDTH,
                k,
            ))
            .child(spacer())
            .child(
                Button::new("Submit Answer")
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Large)
                    .shortcut("cmd+enter")
                    .show_shortcut()
                    .disabled(disabled)
                    .on_press(|st: &mut UiAppState| st.submit_active_surface())
                    .build(k)
                    .key("btn-submit-excerpt"),
            ),
    );

    SurfaceLayout::legacy(
        s,
        row()
            .key("excerpt-interrogation-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .padding(20.0)
            .gap(16.0)
            .child(left_pane)
            .child(right_pane),
    )
}
