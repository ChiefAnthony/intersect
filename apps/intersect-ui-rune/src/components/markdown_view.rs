use std::ops::Range;

use rune::{Color, El, Span, col, rich, row, text};
use rune_kit::Kit;

use super::ds::CodeBlock;
use crate::theme::{self, layout};

/// Horizontal room the inline-code background takes beyond the glyphs.
const CODE_BG_PAD: f32 = layout::SPACE_1 / 2.0;

/// Plain text with the byte ranges (into `text`) that were written in backticks. The
/// backticks themselves are gone.
#[derive(Debug, PartialEq, Eq)]
struct Inline {
    text: String,
    code: Vec<Range<usize>>,
}

/// Splits `line` at single-backtick code spans. A backtick with no closing partner (or an
/// empty pair, ``) stays in the text as written.
fn parse_inline(line: &str) -> Inline {
    let mut text = String::with_capacity(line.len());
    let mut code = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        text.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('`') {
            Some(close) if close > 0 => {
                let start = text.len();
                text.push_str(&after[..close]);
                code.push(start..text.len());
                rest = &after[close + 1..];
            }
            _ => {
                text.push('`');
                rest = after;
            }
        }
    }
    text.push_str(rest);
    Inline { text, code }
}

/// Text in `style` and `color`, wrapping at its width, with `` `code` `` shown as `code-inline`:
/// mono at 0.86em on `fill_subtle()` with `RADIUS_XS` corners, and no literal backticks.
pub fn inline_markdown(source: &str, style: rune::TextStyle, color: Color) -> El {
    let Inline { text: plain, code } = parse_inline(source);
    if code.is_empty() {
        return text(plain).w_full().wrap().font(style).color(color);
    }
    let spans = code
        .into_iter()
        .map(|range| {
            let mut span = Span::new(range.start, range.end)
                .mono()
                .size(style.size * theme::CODE_INLINE_SCALE)
                .color(theme::ink());
            span.bg = Some(theme::fill_subtle());
            span.bg_pad = CODE_BG_PAD;
            span
        })
        .collect();
    rich(plain, spans)
        .w_full()
        .font(style)
        .color(color)
        .span_radius(layout::RADIUS_XS)
}

/// Pulls a leading `## ` heading off Markdown: when the first non-blank line is one, returns
/// its text (raw, so a title may still hold backticks; render it with [`inline_markdown`])
/// and the remaining Markdown. Otherwise returns `None` and the input unchanged.
pub fn markdown_title(md: &str) -> (Option<String>, String) {
    let mut offset = 0;
    for line in md.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        return match trimmed.strip_prefix("## ").map(str::trim) {
            Some(title) if !title.is_empty() => (
                Some(title.to_owned()),
                md[offset..].trim_start_matches(['\n', '\r']).to_owned(),
            ),
            _ => (None, md.to_owned()),
        };
    }
    (None, md.to_owned())
}

/// Lightweight block Markdown renderer supporting headings (`#`, `##`, `###`),
/// bullet lists (`- `, `* `), fenced code blocks (```` ``` ````), and paragraphs, with
/// inline `code` in paragraphs, bullets and headings.
///
/// A `#`/`##` heading that opens the document is the lesson title; any other heading is a
/// section heading. Screens that show the title elsewhere take it off first with
/// [`markdown_title`].
pub fn markdown_view(markdown: &str, k: &Kit) -> El {
    let mut blocks = Blocks::new(k);
    let mut in_code = false;
    let mut code_lines: Vec<&str> = Vec::new();
    let mut para_lines: Vec<&str> = Vec::new();
    let mut bullets: Vec<&str> = Vec::new();

    for raw_line in markdown.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            if in_code {
                blocks.code(&mut code_lines);
                in_code = false;
            } else {
                blocks.flush(&mut para_lines, &mut bullets);
                in_code = true;
            }
            continue;
        }
        if in_code {
            code_lines.push(raw_line);
            continue;
        }
        if trimmed.is_empty() {
            blocks.flush(&mut para_lines, &mut bullets);
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix("### ") {
            blocks.flush(&mut para_lines, &mut bullets);
            blocks.heading(heading, false);
        } else if let Some(heading) = trimmed
            .strip_prefix("## ")
            .or_else(|| trimmed.strip_prefix("# "))
        {
            blocks.flush(&mut para_lines, &mut bullets);
            blocks.heading(heading, true);
        } else if let Some(item) = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
        {
            if !para_lines.is_empty() {
                blocks.flush(&mut para_lines, &mut bullets);
            }
            bullets.push(item);
        } else {
            if !bullets.is_empty() {
                blocks.flush(&mut para_lines, &mut bullets);
            }
            para_lines.push(trimmed);
        }
    }
    if in_code {
        blocks.code(&mut code_lines);
    }
    blocks.flush(&mut para_lines, &mut bullets);
    blocks.finish()
}

/// Accumulates rendered blocks, `SPACE_4` apart.
struct Blocks<'a> {
    root: El,
    count: usize,
    k: &'a Kit,
}

impl<'a> Blocks<'a> {
    fn new(k: &'a Kit) -> Self {
        Self {
            root: col().w_full().gap(layout::SPACE_4),
            count: 0,
            k,
        }
    }

    fn push(&mut self, block: El) {
        let root = std::mem::replace(&mut self.root, col());
        self.root = root.child(block);
        self.count += 1;
    }

    fn heading(&mut self, heading: &str, may_be_title: bool) {
        let block = if may_be_title && self.count == 0 {
            inline_markdown(
                heading,
                theme::lesson_title_style(self.k),
                theme::ink_strong(),
            )
        } else {
            inline_markdown(heading, theme::heading_style(self.k), theme::ink_strong())
        };
        self.push(block);
    }

    fn code(&mut self, code_lines: &mut Vec<&str>) {
        if code_lines.is_empty() {
            return;
        }
        let code = code_lines.join("\n");
        code_lines.clear();
        self.push(CodeBlock::new(code).build(self.k));
    }

    fn flush(&mut self, para_lines: &mut Vec<&str>, bullets: &mut Vec<&str>) {
        if !para_lines.is_empty() {
            let body = para_lines.join(" ");
            para_lines.clear();
            self.push(inline_markdown(
                &body,
                theme::lesson_body_style(self.k),
                theme::ink_body(),
            ));
        }
        if !bullets.is_empty() {
            let mut list = col().w_full().gap(layout::SPACE_1);
            for item in bullets.drain(..) {
                list = list.child(
                    row()
                        .w_full()
                        .gap(layout::SPACE_2)
                        .child(
                            text("•")
                                .font(theme::lesson_body_style(self.k))
                                .color(theme::ink_muted()),
                        )
                        .child(
                            inline_markdown(
                                item,
                                theme::lesson_body_style(self.k),
                                theme::ink_body(),
                            )
                            .grow(1.0)
                            .min_w(0.0),
                        ),
                );
            }
            self.push(list);
        }
    }

    fn finish(self) -> El {
        self.root
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spans(source: &str) -> (String, Vec<String>) {
        let parsed = parse_inline(source);
        let code = parsed
            .code
            .iter()
            .map(|range| parsed.text[range.clone()].to_owned())
            .collect();
        (parsed.text, code)
    }

    #[test]
    fn inline_code_loses_its_backticks() {
        let (plain, code) = spans("Use `&mut` here");
        assert_eq!(plain, "Use &mut here");
        assert_eq!(code, ["&mut"]);
    }

    #[test]
    fn several_spans_on_one_line() {
        let (plain, code) = spans("`a` then `b c` and `d`");
        assert_eq!(plain, "a then b c and d");
        assert_eq!(code, ["a", "b c", "d"]);
    }

    #[test]
    fn spans_at_the_edges_of_the_line() {
        let (plain, code) = spans("`only`");
        assert_eq!(plain, "only");
        assert_eq!(code, ["only"]);
    }

    #[test]
    fn an_unmatched_backtick_stays_text() {
        let (plain, code) = spans("it's a ` lone tick");
        assert_eq!(plain, "it's a ` lone tick");
        assert!(code.is_empty());
    }

    #[test]
    fn a_later_unmatched_backtick_stays_text() {
        let (plain, code) = spans("`ok` then `dangling");
        assert_eq!(plain, "ok then `dangling");
        assert_eq!(code, ["ok"]);
    }

    #[test]
    fn an_empty_pair_stays_text() {
        let (plain, code) = spans("a `` b");
        assert_eq!(plain, "a `` b");
        assert!(code.is_empty());
    }

    #[test]
    fn code_ranges_are_byte_offsets_after_multibyte_text() {
        let parsed = parse_inline("café `x` ✓ `y`");
        assert_eq!(parsed.text, "café x ✓ y");
        assert_eq!(&parsed.text[parsed.code[0].clone()], "x");
        assert_eq!(&parsed.text[parsed.code[1].clone()], "y");
    }

    #[test]
    fn text_without_backticks_has_no_spans() {
        assert_eq!(
            parse_inline("plain"),
            Inline {
                text: "plain".to_owned(),
                code: Vec::new()
            }
        );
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
