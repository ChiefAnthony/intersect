use rune::{Align, Cx, ScrollSpec, col, oklch, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState, coalesce_line_spans};
use crate::components::confidence::confidence_slider;
use crate::components::markdown_view::markdown_view;
use crate::components::shell::SurfaceLayout;
use crate::theme;

pub fn strip_line_number_prefix(line: &str, line_no: u32) -> &str {
    let prefix = format!("{line_no}:");
    match line.strip_prefix(&prefix) {
        Some("") => "",
        Some(rest) => rest.strip_prefix(' ').unwrap_or(line),
        None => line,
    }
}

pub fn view_flaw_spotter(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    numbered_artifact: &str,
    language_or_domain: &str,
    prompt_question: &str,
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let SurfaceDraft::FlawSpotter {
        selected_lines,
        explanation,
        confidence_pct,
        ..
    } = &s.draft
    else {
        return SurfaceLayout::legacy(
            s,
            col()
                .key("flaw-spotter-loading")
                .w_full()
                .grow(1.0)
                .min_h(0.0),
        );
    };

    let spans = coalesce_line_spans(selected_lines);
    let explanation_invalid = s.validation_error.is_some() && explanation.text.trim().is_empty();

    let mut content = col()
        .key("flaw-spotter-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(theme::layout::SECTION_GAP);

    // Header + Question card
    content = content.child(
        col()
            .key("flaw-question-card")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(10.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(1.0, theme::border_subtle())
            .child(
                row()
                    .w_full()
                    .gap(10.0)
                    .center_y()
                    .child(
                        text("Flaw Spotter")
                            .font(theme::title_style(k))
                            .color(theme::text_primary()),
                    )
                    .child(
                        row()
                            .key("flaw-domain-badge")
                            .px(8.0)
                            .py(3.0)
                            .radius(6.0)
                            .fill(theme::elevated_bg())
                            .child(
                                text(language_or_domain)
                                    .font(theme::mono_style(k))
                                    .color(theme::accent_color()),
                            ),
                    ),
            )
            .child(markdown_view(prompt_question, k)),
    );

    // Clickable numbered code/proof lines
    let mut code_box = col()
        .key("flaw-artifact-lines")
        .w_full()
        .padding(12.0)
        .gap(2.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(theme::code_bg())
        .border(1.0, theme::border_subtle());

    let selected_bg = oklch(0.28, 0.08, 25.0);
    for (idx, line_text) in numbered_artifact.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let display_text = strip_line_number_prefix(line_text, line_no);
        let is_selected = selected_lines.contains(&line_no);
        let mut line_row = row()
            .key(format!("flaw-line-{line_no}"))
            .role("checkbox")
            .label(format!("Line {line_no}: {display_text}"))
            .checked(is_selected)
            .focusable(!disabled)
            .w_full()
            .px(8.0)
            .py(4.0)
            .gap(12.0)
            .radius(4.0)
            .fill(if is_selected {
                selected_bg
            } else {
                rune::Color::TRANSPARENT
            })
            .child(
                text(format!("{line_no:>3}"))
                    .w(28.0)
                    .font(theme::mono_style(k))
                    .color(if is_selected {
                        theme::danger_color()
                    } else {
                        theme::text_muted()
                    }),
            )
            .child(
                text(display_text)
                    .grow(1.0)
                    .font(theme::mono_style(k))
                    .color(theme::text_primary()),
            );

        if !disabled {
            line_row = line_row.on_press_tx(move |st: &mut UiAppState, tx| {
                st.toggle_line_selection(line_no, tx.mods().shift);
            });
        }
        code_box = code_box.child(line_row);
    }

    content = content.child(code_box);

    // Coalesced span preview chips
    let mut span_row = row()
        .key("flaw-selected-spans")
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text("Selected spans:")
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        );

    if spans.is_empty() {
        span_row = span_row.child(
            text("None (click lines above to mark the flaw)")
                .font(theme::caption_style(k))
                .color(theme::text_muted()),
        );
    } else {
        for span in &spans {
            let label = if span.start_line == span.end_line {
                format!("L{}", span.start_line)
            } else {
                format!("L{}-L{}", span.start_line, span.end_line)
            };
            span_row = span_row.child(
                row()
                    .px(8.0)
                    .py(3.0)
                    .radius(6.0)
                    .fill(selected_bg)
                    .border(1.0, theme::danger_color())
                    .child(
                        text(label)
                            .font(theme::mono_style(k))
                            .color(theme::text_primary()),
                    ),
            );
        }
    }
    content = content.child(span_row);

    // Explanation editor
    content = content.child(
        col()
            .key("flaw-explanation-section")
            .w_full()
            .gap(6.0)
            .child(
                text("Explain the Flaw")
                    .font(theme::caption_style(k))
                    .color(theme::text_primary()),
            )
            .child(
                TextArea::new(explanation)
                    .label("Flaw explanation")
                    .placeholder("Explain why the selected lines are flawed and how to fix them…")
                    .width(None)
                    .rows(4)
                    .auto_grow(3, 10)
                    .max_height(220.0)
                    .scroll_bar(true)
                    .invalid(explanation_invalid)
                    .disabled(disabled)
                    .on_edit(|st: &mut UiAppState| match &mut st.draft {
                        SurfaceDraft::FlawSpotter { explanation, .. } => explanation,
                        _ => unreachable!("explanation edited outside FlawSpotter"),
                    })
                    .on_change(|st: &mut UiAppState, _| {
                        st.validation_error = None;
                    })
                    .build(k)
                    .key("flaw-explanation"),
            ),
    );

    if let Some(err) = &s.validation_error {
        content = content.child(
            text(err)
                .key("flaw-validation-error")
                .font(theme::caption_style(k))
                .color(theme::danger_color()),
        );
    }

    // Confidence + Submit row
    content = content.child(
        row()
            .key("flaw-actions")
            .w_full()
            .gap(12.0)
            .center_y()
            .child(confidence_slider(
                "flaw-confidence",
                *confidence_pct,
                disabled,
                theme::layout::CONFIDENCE_WIDTH,
                k,
            ))
            .child(spacer())
            .child(
                Button::new("Submit Flaw Diagnosis")
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Large)
                    .shortcut("cmd+enter")
                    .show_shortcut()
                    .disabled(disabled)
                    .on_press(|st: &mut UiAppState| st.submit_active_surface())
                    .build(k)
                    .key("btn-submit-flaw"),
            ),
    );

    SurfaceLayout::legacy(
        s,
        col()
            .key("flaw-spotter-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
}
