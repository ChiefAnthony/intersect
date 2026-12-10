use std::ops::Range;

use intersect_domain::SourceId;
use rune::{Cx, El, Span, col, el, rich, row, text};
use rune_kit::{Kit, TextArea};

use super::teach_back::{CardParts, answer_card, loading, section_label, status_items};
use crate::app::{SurfaceDraft, UiAppState};
use crate::components::markdown_view::{inline_markdown, markdown_title, markdown_view};
use crate::components::shell::SurfaceLayout;
use crate::theme::{self, layout};

/// Horizontal room a highlight or inline-code background takes beyond the glyphs.
const BG_PAD: f32 = layout::SPACE_1 / 2.0;

#[allow(clippy::too_many_arguments)]
pub fn view_excerpt_interrogation(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    _source_id: &SourceId,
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
        return loading(s, "excerpt-loading");
    };

    let answer_invalid = s.validation_error.is_some() && final_answer.text.trim().is_empty();

    // The excerpt's own heading is the title; without one the citation is.
    let (heading, excerpt) = markdown_title(excerpt_markdown);
    let title = heading.clone().unwrap_or_else(|| citation.to_owned());

    let mut excerpt_col = col()
        .key("excerpt-source-pane")
        .w_full()
        .gap(layout::SPACE_3)
        .child(excerpt_with_anchor(&excerpt, highlighted_anchor, k));
    if heading.is_some() {
        excerpt_col = excerpt_col.child(
            text(citation)
                .key("excerpt-citation")
                .w_full()
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::ink_muted()),
        );
    }

    let mut body = col()
        .key("excerpt-interrogation-surface")
        .w_full()
        .gap(layout::SPACE_6)
        .child(
            row()
                .key("excerpt-anchor-callout")
                .w_full()
                .gap(layout::SPACE_4)
                .child(
                    el().w(layout::BORDER_WIDTH)
                        .fill(theme::line_strong())
                        .a11y_hidden(),
                )
                .child(excerpt_col.grow(1.0).min_w(0.0)),
        );

    let mut question_col = col().key("excerpt-question").w_full().gap(layout::SPACE_3);
    for paragraph in question
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        let joined = paragraph
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" ");
        question_col = question_col.child(inline_markdown(
            &joined,
            theme::lesson_question_style(k),
            theme::ink_strong(),
        ));
    }
    body = body.child(question_col);

    let scratchpad_field = TextArea::new(scratchpad)
        .label("Excerpt reasoning scratchpad")
        .placeholder("Trace claims from the excerpt…")
        .plain()
        .width(None)
        .rows(4)
        .auto_grow(3, 6)
        .scroll_bar(true)
        .disabled(disabled)
        .on_edit(|st: &mut UiAppState| match &mut st.draft {
            SurfaceDraft::ExcerptInterrogation { scratchpad, .. } => scratchpad,
            _ => unreachable!("scratchpad edited outside ExcerptInterrogation"),
        })
        .build(k)
        .key("excerpt-scratchpad");

    let answer_field = TextArea::new(final_answer)
        .label("Excerpt final answer")
        .placeholder("Synthesize your answer grounded in the anchor…")
        .plain()
        .width(None)
        .rows(4)
        .auto_grow(3, 6)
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
        .key("excerpt-final-answer");

    // Scratchpad and final answer side by side, split by a hairline.
    let fields = row()
        .w_full()
        .gap(layout::SPACE_3)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(layout::SPACE_1)
                .child(section_label("Scratchpad, optional", k))
                .child(scratchpad_field),
        )
        .child(
            el().w(layout::BORDER_WIDTH)
                .fill(theme::line())
                .a11y_hidden(),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(layout::SPACE_1)
                .child(section_label("Final answer", k))
                .child(answer_field),
        );

    SurfaceLayout {
        title: Some(title),
        status: status_items(s, None),
        status_right: None,
        body,
        card: Some(answer_card(
            CardParts {
                prefix: "excerpt",
                submit_key: "btn-submit-excerpt",
                label: "Your answer",
                head_right: None,
                fields,
                confidence_pct: *confidence_pct,
                disabled,
            },
            s,
            k,
        )),
        wide: false,
    }
}

/// The excerpt as lesson text with the anchor highlighted in place (`fill_subtle` behind
/// `ink_strong`). The anchor is looked for in each plain paragraph; when it is not found in
/// one, it is shown highlighted on its own line ahead of the excerpt so it is never lost.
fn excerpt_with_anchor(excerpt: &str, anchor: &str, k: &Kit) -> El {
    let mut root = col().w_full().gap(layout::SPACE_4);
    let mut placed = false;
    let mut blocks = Vec::new();
    for block in split_blocks(excerpt) {
        let plain_paragraph = !block.starts_with(['#', '-', '*', '`']);
        let highlighted = (!placed && plain_paragraph)
            .then(|| {
                let joined = block.lines().map(str::trim).collect::<Vec<_>>().join(" ");
                highlight_paragraph(&joined, anchor, k)
            })
            .flatten();
        match highlighted {
            Some(el) => {
                placed = true;
                blocks.push(el);
            }
            None => blocks.push(markdown_view(&block, k)),
        }
    }
    if !placed && !anchor.trim().is_empty() {
        let anchor_line = highlight_paragraph(anchor.trim(), anchor, k).unwrap_or_else(|| {
            inline_markdown(anchor, theme::lesson_body_style(k), theme::ink_body())
        });
        root = root.child(anchor_line);
    }
    for block in blocks {
        root = root.child(block);
    }
    root
}

/// Markdown split at blank lines outside code fences.
fn split_blocks(md: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    let mut in_fence = false;
    for line in md.lines() {
        if line.trim().starts_with("```") {
            in_fence = !in_fence;
        }
        if line.trim().is_empty() && !in_fence {
            if !current.is_empty() {
                blocks.push(current.join("\n"));
                current.clear();
            }
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        blocks.push(current.join("\n"));
    }
    blocks
}

/// Single-backtick code spans: the text without its backticks and the byte ranges that were code.
fn parse_code(line: &str) -> (String, Vec<Range<usize>>) {
    let mut plain = String::with_capacity(line.len());
    let mut code = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        plain.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('`') {
            Some(close) if close > 0 => {
                let start = plain.len();
                plain.push_str(&after[..close]);
                code.push(start..plain.len());
                rest = &after[close + 1..];
            }
            _ => {
                plain.push('`');
                rest = after;
            }
        }
    }
    plain.push_str(rest);
    (plain, code)
}

/// `paragraph` as body text with `anchor` highlighted and inline code in code style; `None`
/// when the anchor is not in the paragraph.
fn highlight_paragraph(paragraph: &str, anchor: &str, k: &Kit) -> Option<El> {
    let (plain, code) = parse_code(paragraph);
    let anchor_plain = parse_code(anchor.trim()).0;
    if anchor_plain.is_empty() {
        return None;
    }
    let start = plain.find(&anchor_plain)?;
    let highlight = start..start + anchor_plain.len();

    let mut cuts = vec![0, plain.len(), highlight.start, highlight.end];
    for range in &code {
        cuts.push(range.start);
        cuts.push(range.end);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let style = theme::lesson_body_style(k);
    let mut spans = Vec::new();
    for window in cuts.windows(2) {
        let (from, to) = (window[0], window[1]);
        let in_code = code.iter().any(|r| r.start <= from && to <= r.end);
        let in_highlight = highlight.start <= from && to <= highlight.end;
        if !in_code && !in_highlight {
            continue;
        }
        let mut span = Span::new(from, to);
        if in_code {
            span = span.mono().size(style.size * theme::CODE_INLINE_SCALE);
        }
        span = span.color(if in_highlight {
            theme::ink_strong()
        } else {
            theme::ink()
        });
        span.bg = Some(theme::fill_subtle());
        span.bg_pad = BG_PAD;
        spans.push(span);
    }
    Some(
        rich(plain, spans)
            .w_full()
            .font(style)
            .color(theme::ink_body())
            .span_radius(layout::RADIUS_XS),
    )
}
