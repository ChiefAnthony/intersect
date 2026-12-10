use std::ops::Range;

use intersect_domain::SourceId;
use rune::{Cx, El, col, el, row, text};
use rune_kit::{Kit, TextArea};

use super::teach_back::{CardParts, answer_card, loading, section_label, status_items};
use crate::app::{SurfaceDraft, UiAppState};
use crate::components::markdown_view::{
    inline_markdown, markdown_title, markdown_view_highlighting,
};
use crate::components::shell::SurfaceLayout;
use crate::theme::{self, layout};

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
            k,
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
/// `ink_strong`). When the anchor is not found in the excerpt it is shown highlighted on its
/// own line ahead of the excerpt so it is never lost.
fn excerpt_with_anchor(excerpt: &str, anchor: &str, k: &Kit) -> El {
    let anchor = anchor.trim();
    let found = find_anchor(excerpt, anchor);
    let missing = found.is_none();
    let mut root = col().w_full().gap(layout::SPACE_4);
    if missing && !anchor.is_empty() {
        root = root.child(markdown_view_highlighting(anchor, Some(0..anchor.len()), k));
    }
    root.child(markdown_view_highlighting(excerpt, found, k))
}

/// Where `anchor` sits in the Markdown `source`, as written. Runs of whitespace in the anchor
/// match any run in the source, so a line wrapped in the excerpt still matches.
fn find_anchor(source: &str, anchor: &str) -> Option<Range<usize>> {
    let mut words = anchor.split_whitespace();
    let first = words.next()?;
    let rest: Vec<&str> = words.collect();
    source.match_indices(first).find_map(|(start, _)| {
        let mut end = start + first.len();
        for word in &rest {
            let tail = &source[end..];
            let gap = tail.len() - tail.trim_start().len();
            if gap == 0 || !tail[gap..].starts_with(word) {
                return None;
            }
            end += gap + word.len();
        }
        Some(start..end)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_anchor_is_found_as_written_with_its_markup() {
        let source = "Intro.\n\nKnowing that a `&mut` reference cannot alias lets it reorder.";
        let range = find_anchor(source, "a `&mut` reference cannot alias").unwrap();
        assert_eq!(&source[range], "a `&mut` reference cannot alias");
    }

    #[test]
    fn a_wrapped_line_matches_an_anchor_on_one_line() {
        let source = "one two\nthree  four";
        let range = find_anchor(source, "two three four").unwrap();
        assert_eq!(&source[range], "two\nthree  four");
    }

    #[test]
    fn a_missing_or_empty_anchor_is_not_found() {
        assert_eq!(find_anchor("alpha beta", "gamma"), None);
        assert_eq!(find_anchor("alpha beta", "alpha  gamma"), None);
        assert_eq!(find_anchor("alpha beta", "  "), None);
    }

    #[test]
    fn a_later_occurrence_matches_when_the_first_is_a_prefix_only() {
        let source = "ab cd ab ce";
        assert_eq!(find_anchor(source, "ab ce"), Some(6..11));
    }
}
