use rune::{Align, Cx, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::confidence::confidence_slider;
use crate::components::shell::SurfaceLayout;
use crate::theme;

pub fn view_teach_back(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    target_concept: &str,
    evaluation_criteria: &[String],
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let SurfaceDraft::TeachBack {
        structured_explanation,
        confidence_pct,
    } = &s.draft
    else {
        return SurfaceLayout::legacy(
            s,
            col()
                .key("teach-back-loading")
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        );
    };

    let invalid = s.validation_error.is_some() && structured_explanation.text.trim().is_empty();

    let mut content = col()
        .key("teach-back-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(theme::layout::SECTION_GAP);

    // Concept header
    content = content.child(
        col()
            .key("teach-back-header")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(6.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(1.0, theme::border_subtle())
            .child(
                text("TEACH-BACK SYNTHESIS")
                    .font(theme::caption_style(k))
                    .color(theme::accent_color()),
            )
            .child(
                text(target_concept)
                    .key("teach-back-concept")
                    .font(theme::title_style(k))
                    .color(theme::text_primary()),
            ),
    );

    // Evaluation criteria checklist card
    let mut criteria_card = col()
        .key("teach-back-criteria")
        .w_full()
        .padding(theme::layout::CARD_PADDING)
        .gap(8.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(theme::code_bg())
        .border(1.0, theme::border_subtle())
        .child(
            text("EVALUATION CRITERIA")
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        );

    for (idx, criterion) in evaluation_criteria.iter().enumerate() {
        criteria_card = criteria_card.child(
            row()
                .w_full()
                .gap(10.0)
                .child(
                    text(format!("{}.", idx + 1))
                        .w(20.0)
                        .font(theme::mono_style(k))
                        .color(theme::accent_color()),
                )
                .child(
                    text(criterion)
                        .grow(1.0)
                        .font(theme::body_style(k))
                        .color(theme::text_primary()),
                ),
        );
    }
    content = content.child(criteria_card);

    // Generous multiline explanation TextArea
    content = content.child(
        col()
            .key("teach-back-editor-section")
            .w_full()
            .gap(6.0)
            .child(
                text("Your Structured Explanation")
                    .font(theme::caption_style(k))
                    .color(theme::text_primary()),
            )
            .child(
                TextArea::new(structured_explanation)
                    .label("Structured explanation")
                    .placeholder(
                        "Explain this concept from first principles as if teaching a peer, covering each criterion above…",
                    )
                    .width(None)
                    .rows(8)
                    .auto_grow(6, 18)
                    .max_height(360.0)
                    .scroll_bar(true)
                    .invalid(invalid)
                    .disabled(disabled)
                    .on_edit(|st: &mut UiAppState| match &mut st.draft {
                        SurfaceDraft::TeachBack {
                            structured_explanation,
                            ..
                        } => structured_explanation,
                        _ => unreachable!("structured_explanation edited outside TeachBack"),
                    })
                    .on_change(|st: &mut UiAppState, _| {
                        st.validation_error = None;
                    })
                    .build(k)
                    .key("teach-back-explanation"),
            ),
    );

    if let Some(err) = &s.validation_error {
        content = content.child(
            text(err)
                .key("teach-back-validation-error")
                .font(theme::caption_style(k))
                .color(theme::danger_color()),
        );
    }

    // Confidence + Submit row
    content = content.child(
        row()
            .key("teach-back-actions")
            .w_full()
            .gap(12.0)
            .center_y()
            .child(confidence_slider(
                "teach-back-confidence",
                *confidence_pct,
                disabled,
                theme::layout::CONFIDENCE_WIDTH,
                k,
            ))
            .child(spacer())
            .child(
                Button::new("Submit Teach-Back")
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Large)
                    .shortcut("cmd+enter")
                    .show_shortcut()
                    .disabled(disabled)
                    .on_press(|st: &mut UiAppState| st.submit_active_surface())
                    .build(k)
                    .key("btn-submit-teach-back"),
            ),
    );

    SurfaceLayout::legacy(
        s,
        col()
            .key("teach-back-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
}
