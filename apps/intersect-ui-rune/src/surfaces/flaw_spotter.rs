use intersect_domain::{CodeSpan, Command};
use rune::{Cx, col, row, spacer, text};
use rune_kit::{Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState, coalesce_line_spans};
use crate::components::confidence::confidence_slider;
use crate::components::ds::{CodeBlock, PrimaryButton, QuietButton};
use crate::components::markdown_view::{inline_markdown, markdown_title, markdown_view};
use crate::components::shell::SurfaceLayout;
use crate::theme::{self, layout};

pub fn strip_line_number_prefix(line: &str, line_no: u32) -> &str {
    let prefix = format!("{line_no}:");
    match line.strip_prefix(&prefix) {
        Some("") => "",
        Some(rest) => rest.strip_prefix(' ').unwrap_or(line),
        None => line,
    }
}

/// "Line 2 selected", "Lines 2–3, 5 selected", or a nudge when nothing is selected yet.
fn selection_summary(spans: &[CodeSpan]) -> String {
    if spans.is_empty() {
        return "Select the lines that hold the flaw".to_owned();
    }
    let parts: Vec<String> = spans
        .iter()
        .map(|span| {
            if span.start_line == span.end_line {
                span.start_line.to_string()
            } else {
                format!("{}\u{2013}{}", span.start_line, span.end_line)
            }
        })
        .collect();
    let single = spans.len() == 1 && spans[0].start_line == spans[0].end_line;
    let noun = if single { "Line" } else { "Lines" };
    format!("{noun} {} selected", parts.join(", "))
}

/// The artifact's lines as displayed: the `N:` prefix the domain adds is dropped.
fn display_code(numbered_artifact: &str) -> String {
    numbered_artifact
        .lines()
        .enumerate()
        .map(|(idx, line)| strip_line_number_prefix(line, (idx + 1) as u32))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Width the answer card's content gets: the card's width in the main area, less its padding.
fn card_inner_width(s: &UiAppState, cx: &Cx<UiAppState>) -> f32 {
    let (window_width, _) = cx.window_size();
    let sidebar = if s.sidebar_open {
        layout::SIDEBAR_WIDTH
    } else {
        0.0
    };
    let card = (window_width - sidebar - 2.0 * layout::SPACE_6).min(layout::CARD_WIDTH);
    card - 2.0 * layout::SPACE_5
}

pub fn view_flaw_spotter(
    s: &UiAppState,
    k: &Kit,
    cx: &mut Cx<UiAppState>,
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
        return SurfaceLayout {
            title: None,
            status: Vec::new(),
            status_right: None,
            body: col().key("flaw-spotter-loading").w_full().min_h(0.0),
            card: None,
            wide: false,
        };
    };

    let spans = coalesce_line_spans(selected_lines);
    let explanation_invalid = s.validation_error.is_some() && explanation.text.trim().is_empty();
    let line_count = numbered_artifact.lines().count();

    // The prompt's own `##` heading is the title; without one the question reads as the
    // lesson's question above the code.
    let (title, instructions) = markdown_title(prompt_question);
    let mut body = col()
        .key("flaw-spotter-content")
        .w_full()
        .gap(layout::SPACE_4);
    if !instructions.trim().is_empty() {
        body = body.child(if title.is_some() {
            markdown_view(&instructions, k)
        } else {
            inline_markdown(
                instructions.trim(),
                theme::lesson_question_style(k),
                theme::ink_strong(),
                k,
            )
        });
    }
    body = body.child(
        CodeBlock::new(display_code(numbered_artifact))
            .key_prefix("flaw-line")
            .language(language_or_domain)
            .selected(&selected_lines.iter().copied().collect::<Vec<_>>())
            .disabled(disabled)
            .build_selectable(k, |st: &mut UiAppState, line, shift| {
                st.toggle_line_selection(line, shift);
            })
            .key("flaw-artifact-lines"),
    );

    let status = vec![
        language_or_domain.to_owned(),
        match line_count {
            1 => "1 line".to_owned(),
            n => format!("{n} lines"),
        },
    ];

    let width = card_inner_width(s, cx);
    let mut card = col().w_full().gap(layout::SPACE_3);
    card = card.child(
        row()
            .w_full()
            .gap(layout::SPACE_2)
            .center_y()
            .child(
                text("Your answer")
                    .font(theme::label_style(k))
                    .color(theme::ink_muted()),
            )
            .child(spacer())
            .child(
                text(selection_summary(&spans))
                    .key("flaw-selected-spans")
                    .font(theme::label_style(k))
                    .color(theme::ink_muted()),
            ),
    );
    card = card.child(
        TextArea::new(explanation)
            .label("Flaw explanation")
            .placeholder("Explain why the selected lines are flawed and how to fix them…")
            .plain()
            .width(None)
            .rows(3)
            .auto_grow(3, 6)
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
    );
    if let Some(err) = &s.validation_error {
        card = card.child(
            text(err)
                .key("flaw-validation-error")
                .w_full()
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::danger_color()),
        );
    }
    card = card.child(confidence_slider(
        "flaw-confidence",
        *confidence_pct,
        disabled,
        width,
        k,
    ));

    let mut actions = row()
        .key("flaw-actions")
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .child(spacer());
    if s.can_just_tell_me() {
        actions = actions.child(
            QuietButton::new("Just tell me")
                .shortcut("cmd+shift+t")
                .disabled(disabled)
                .on_press(|st: &mut UiAppState| st.dispatch_command(Command::JustTellMe))
                .build(k)
                .key("btn-just-tell-me"),
        );
    }
    actions = actions.child(
        PrimaryButton::new("Submit")
            .shortcut("cmd+enter")
            .disabled(disabled)
            .on_press(|st: &mut UiAppState| st.submit_active_surface())
            .build(k)
            .key("btn-submit-flaw"),
    );
    card = card.child(actions);

    SurfaceLayout {
        title,
        status,
        status_right: None,
        body,
        card: Some(card),
        wide: false,
    }
}
