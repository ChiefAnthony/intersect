use std::ops::Range;

use rune::{El, TextStyle, col};
use rune_kit::{Highlight, Kit, Markdown, MarkdownStyle};

use crate::theme::{self, layout};

/// Horizontal room inline code takes between its glyphs and the edge of its chip.
const CODE_CHIP_PAD: f32 = layout::SPACE_1 / 2.0;
/// Inset of the list marker column, and its gap to the text.
const LIST_INDENT: f32 = layout::SPACE_6;
const LIST_GAP: f32 = layout::SPACE_1;

/// The one look for lesson Markdown, from `theme.rs` tokens.
///
/// Dark and neutral: links are `ink_strong` with an underline (no blue), strong is
/// `ink_strong` semibold, emphasis stays in the text colour and goes italic, list markers are
/// `ink_muted`, code fences match `ds::CodeBlock` (`surface_sunken`, `line()` rim, `RADIUS_MD`,
/// 14x16 padding, `code_style`, syntax colours from `theme::syntax_theme`) and inline code is `fill_subtle` chips at `CODE_INLINE_SCALE`.
/// Every block is `SPACE_4` from the next; quotes carry a 1px `line_strong` rule with
/// `ink_secondary` text; tables are hairlines (`line()`) with a subtle header and no other fill.
pub fn markdown_style(k: &Kit) -> MarkdownStyle {
    let gap = layout::SPACE_4;
    let code = theme::code_style(k);
    let heading = theme::heading_style(k);
    MarkdownStyle::from_kit(k)
        .text(theme::ink_body())
        .muted(theme::ink_muted())
        .body_font(theme::lesson_body_style(k))
        .heading_font(1, theme::lesson_title_style(k))
        .heading_font(2, heading)
        .heading_font(3, heading)
        .heading_color(theme::ink_strong())
        .link(theme::ink_strong())
        .link_underline(theme::ink_secondary())
        .link_hover(theme::ink_strong())
        .strong_weight(600.0)
        .strong_color(theme::ink_strong())
        .inline_code_bg(theme::fill_subtle())
        .inline_code_text(theme::ink())
        .inline_code_font(theme::CODE_INLINE_SCALE, 400.0)
        .inline_code_pad(CODE_CHIP_PAD)
        .code_block(theme::surface_sunken(), theme::line())
        .code_block_padding(layout::SPACE_4, 14.0)
        .code_block_radius(layout::RADIUS_MD)
        .code_block_font(code)
        .code_block_text(theme::ink_body())
        .syntax_theme(theme::syntax_theme(k))
        .list(LIST_INDENT, LIST_GAP)
        .list_markers_outside(true)
        .quote(
            theme::line_strong(),
            layout::BORDER_WIDTH,
            layout::SPACE_4,
            theme::ink_secondary(),
        )
        .rule(theme::line())
        .table_outline(None)
        .table_rules(theme::line())
        .table_header_fill(theme::fill_subtle())
        .table_header_text(theme::ink_strong())
        .table_header_weight(500.0)
        .table_font(theme::lesson_hint_style(k))
        .table_cell_padding(layout::SPACE_3, layout::SPACE_2)
        .paragraph_margin(0.0, gap)
        .heading_margin(1, 0.0, gap)
        .heading_margin(2, layout::SPACE_2, gap)
        .heading_margin(3, layout::SPACE_2, gap)
        .list_margin(0.0, gap)
        .quote_margin(0.0, gap)
        .rule_margin(layout::SPACE_2, layout::SPACE_6)
        .code_margin(0.0, gap)
        .table_margin(0.0, gap)
        .image_margin(0.0, gap)
}

/// One line of Markdown (a title, a question, a criterion) in `style` and `color`, wrapping at
/// its width. Inline code, `**bold**`, `*italic*`, links and `$math$` render; the line is one
/// paragraph with no block margins, so it sits where plain text would.
pub fn inline_markdown(source: &str, style: TextStyle, color: rune::Color, k: &Kit) -> El {
    let look = markdown_style(k)
        .body_font(style)
        .text(color)
        .paragraph_margin(0.0, 0.0);
    Markdown::new(source).render(&look)
}

/// The first non-blank line of `md` when it starts with one of `prefixes`: that line's heading
/// text and the byte offset in `md` where the rest begins (past the blank lines after it).
fn leading_heading<'a>(md: &'a str, prefixes: &[&str]) -> Option<(&'a str, usize)> {
    let mut offset = 0;
    for line in md.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let title = prefixes
            .iter()
            .find_map(|prefix| trimmed.strip_prefix(prefix))
            .map(str::trim)
            .filter(|title| !title.is_empty())?;
        let rest = md[offset..].trim_start_matches(['\n', '\r']);
        return Some((title, md.len() - rest.len()));
    }
    None
}

/// Pulls a leading `## ` heading off Markdown: when the first non-blank line is one, returns
/// its text (raw, so a title may still hold backticks; render it with [`inline_markdown`])
/// and the remaining Markdown. Otherwise returns `None` and the input unchanged.
pub fn markdown_title(md: &str) -> (Option<String>, String) {
    match leading_heading(md, &["## "]) {
        Some((title, rest)) => (Some(title.to_owned()), md[rest..].to_owned()),
        None => (None, md.to_owned()),
    }
}

/// Lesson Markdown: headings, paragraphs with bold, italic, links and inline `code`, nested
/// bullet and numbered lists, block quotes, tables, fenced code (monochrome, like the rest of the
/// design) and `$math$`
/// (inline, `$$` display, and `math` fences), in [`markdown_style`]. The text is selectable, so
/// code can be copied.
///
/// A `#`/`##` heading that opens the document is the lesson title; any other heading is a
/// section heading. Screens that show the title elsewhere take it off first with
/// [`markdown_title`].
pub fn markdown_view(markdown: &str, k: &Kit) -> El {
    markdown_view_highlighting(markdown, None, k)
}

/// [`markdown_view`] with `mark` (a byte range of `markdown`) painted as a quiet highlight:
/// `fill_subtle` behind `ink_strong` text.
pub fn markdown_view_highlighting(markdown: &str, mark: Option<Range<usize>>, k: &Kit) -> El {
    let (title, start) = match leading_heading(markdown, &["## ", "# "]) {
        Some((title, start)) => (Some(title), start),
        None => (None, 0),
    };
    let marks = mark
        .filter(|mark| mark.start >= start)
        .map(|mark| {
            let look = Highlight::new()
                .bg(theme::fill_subtle())
                .fg(theme::ink_strong())
                .pad(CODE_CHIP_PAD)
                .radius(layout::RADIUS_XS);
            (mark.start - start..mark.end - start, look)
        })
        .into_iter()
        .collect::<Vec<_>>();
    let body = &markdown[start..];
    let body = (!body.is_empty()).then(|| {
        Markdown::new(body)
            .highlights(marks)
            .selectable(true)
            .render(&markdown_style(k))
    });
    match (title, body) {
        (Some(title), body) => {
            let heading =
                inline_markdown(title, theme::lesson_title_style(k), theme::ink_strong(), k);
            let root = col().w_full().gap(layout::SPACE_4).child(heading);
            match body {
                Some(body) => root.child(body),
                None => root,
            }
        }
        (None, Some(body)) => body,
        (None, None) => col().w_full(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_style_builds_from_the_theme_kit() {
        let k = theme::kit();
        let _ = markdown_style(&k);
        let _ = markdown_view(
            "# T\n\nBody **bold** $x^2$\n\n```rust\nfn f() {}\n```\n",
            &k,
        );
        let _ = inline_markdown(
            "a `b` *c* **d** $e$",
            theme::lesson_body_style(&k),
            theme::ink_body(),
            &k,
        );
    }

    #[test]
    fn the_view_takes_a_leading_heading_of_either_level_as_its_title() {
        assert_eq!(
            leading_heading("# One\nBody", &["## ", "# "]),
            Some(("One", 5 + 1))
        );
        assert_eq!(leading_heading("Intro\n## Later", &["## ", "# "]), None);
        assert_eq!(leading_heading("### Three", &["## ", "# "]), None);
    }

    #[test]
    fn the_leading_heading_becomes_the_title() {
        let (title, rest) = markdown_title("## Frontier climb\n\nWhat does `Drop` do?\n");
        assert_eq!(title.as_deref(), Some("Frontier climb"));
        assert_eq!(rest, "What does `Drop` do?\n");
    }

    #[test]
    fn blank_lines_before_the_heading_are_skipped() {
        let (title, rest) = markdown_title("\n\n## Title\nBody");
        assert_eq!(title.as_deref(), Some("Title"));
        assert_eq!(rest, "Body");
    }

    #[test]
    fn a_heading_that_is_not_first_is_left_alone() {
        let md = "Intro\n\n## Later\nBody";
        assert_eq!(markdown_title(md), (None, md.to_owned()));
    }

    #[test]
    fn other_heading_levels_are_not_titles() {
        for md in [
            "# One\nBody",
            "### Three\nBody",
            "##Tight\nBody",
            "## \nBody",
        ] {
            assert_eq!(markdown_title(md), (None, md.to_owned()), "{md:?}");
        }
    }

    #[test]
    fn empty_input_has_no_title() {
        assert_eq!(markdown_title(""), (None, String::new()));
        assert_eq!(markdown_title("\n  \n"), (None, "\n  \n".to_owned()));
    }

    #[test]
    fn a_title_only_document_leaves_nothing() {
        assert_eq!(
            markdown_title("## Just a title"),
            (Some("Just a title".to_owned()), String::new())
        );
    }
}
