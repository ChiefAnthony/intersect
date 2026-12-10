use std::rc::Rc;

use rune::{Align, El, Span, col, rich, row, text};
use rune_kit::Kit;

use super::focusable;
use crate::theme::{self, layout};

const PAD_X: f32 = layout::SPACE_4;
/// The design's 14px vertical padding sits between two spacing steps.
const PAD_Y: f32 = 14.0;
/// Mono advance at the code size, per digit of the line-number gutter.
const DIGIT_WIDTH: f32 = 8.0;
/// Highlight inset: rows bleed this far into the block's padding so the text stays aligned.
const ROW_BLEED: f32 = layout::SPACE_2;

/// Source on `surface_sunken()` with a `line()` rim, `RADIUS_MD` corners, 14×16 padding and
/// `ink_decor` right-aligned line numbers.
///
/// Read-only by default (`build`). `build_selectable` makes each line a checkbox row: the
/// lines in `selected` show `fill_selected()` with `ink_strong` text, and pressing a line
/// calls back with its 1-based number and whether Shift was held (range extend). Selecting a
/// line is not an error, so it takes no signal colour.
pub struct CodeBlock {
    code: String,
    key_prefix: Option<String>,
    first_line: u32,
    selected: Vec<u32>,
    disabled: bool,
    language: Option<String>,
}

impl CodeBlock {
    pub fn new(code: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            key_prefix: None,
            first_line: 1,
            selected: Vec::new(),
            disabled: false,
            language: None,
        }
    }

    /// Keys each row `"{prefix}-{line}"`; without it rows are unkeyed.
    pub fn key_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.key_prefix = Some(prefix.into());
        self
    }

    /// The number shown for the first line (default 1).
    pub fn first_line(mut self, first_line: u32) -> Self {
        self.first_line = first_line;
        self
    }

    /// Line numbers (as shown, not indices) drawn selected.
    pub fn selected(mut self, lines: &[u32]) -> Self {
        self.selected = lines.to_vec();
        self
    }

    /// Colours the code as `language` (a fence-style name such as `rust`; unknown names draw
    /// plain), with `theme::syntax_theme`.
    pub fn language(mut self, language: impl Into<String>) -> Self {
        self.language = Some(language.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn build(self, k: &Kit) -> El {
        self.assemble(k, None::<fn(&mut (), u32, bool)>)
    }

    pub fn build_selectable<S: 'static>(
        self,
        k: &Kit,
        on_select: impl Fn(&mut S, u32, bool) + 'static,
    ) -> El {
        self.assemble(k, Some(on_select))
    }

    fn assemble<S: 'static>(
        self,
        k: &Kit,
        on_select: Option<impl Fn(&mut S, u32, bool) + 'static>,
    ) -> El {
        let on_select = on_select.map(Rc::new);
        let lines: Vec<&str> = self.code.lines().collect();
        let last_number = self.first_line + lines.len().saturating_sub(1) as u32;
        let gutter = last_number.to_string().len() as f32 * DIGIT_WIDTH;
        let font = theme::code_style(k);
        let line_spans = line_highlights(&self.code, self.language.as_deref(), k);

        let mut block = col()
            .w_full()
            .px(PAD_X)
            .py(PAD_Y)
            .radius(layout::RADIUS_MD)
            .fill(theme::surface_sunken())
            .border(layout::BORDER_WIDTH, theme::line());

        for (index, line) in lines.iter().enumerate() {
            let number = self.first_line + index as u32;
            let selected = self.selected.contains(&number);
            let mut line_row = row()
                .w_full()
                .mx(-ROW_BLEED)
                .px(ROW_BLEED)
                .gap(layout::SPACE_4)
                .radius(layout::RADIUS_XS)
                .child(
                    text(number.to_string())
                        .w(gutter)
                        .align(Align::End)
                        .font(font)
                        .color(theme::ink_decor())
                        .a11y_hidden(),
                )
                .child(
                    // An empty line still takes its row height. Selected lines draw in
                    // `ink_strong` without token colours so the selection reads first.
                    if line.is_empty() || selected {
                        text(if line.is_empty() { " " } else { line })
                    } else {
                        rich(*line, line_spans[index].clone())
                    }
                    .grow(1.0)
                    .min_w(0.0)
                    .wrap()
                    .font(font)
                    .color(if selected {
                        theme::ink_strong()
                    } else {
                        theme::ink_body()
                    })
                    .a11y_hidden(),
                );
            if let Some(prefix) = &self.key_prefix {
                line_row = line_row.key(format!("{prefix}-{number}"));
            }
            if selected {
                line_row = line_row.fill(theme::fill_selected());
            }
            if let Some(on_select) = &on_select {
                line_row = line_row
                    .role("checkbox")
                    .label(format!("Line {number}: {line}"))
                    .checked(selected);
                line_row = focusable(line_row, !self.disabled);
                if !self.disabled {
                    let on_select = Rc::clone(on_select);
                    line_row = line_row
                        .hover_fill(if selected {
                            theme::fill_selected()
                        } else {
                            theme::fill_subtle()
                        })
                        .on_press_tx(move |state: &mut S, tx| {
                            on_select(state, number, tx.mods().shift);
                        });
                }
            }
            block = block.child(line_row);
        }
        block
    }
}

/// Syntax-coloured spans for each line of `code` (byte ranges relative to the line), empty
/// when there is no language or the highlighter doesn't know it.
fn line_highlights(code: &str, language: Option<&str>, k: &Kit) -> Vec<Vec<Span>> {
    let lines: Vec<&str> = code.lines().collect();
    let mut out = vec![Vec::new(); lines.len()];
    let Some(language) = language.filter(|l| rune_kit::syntax::known(l)) else {
        return out;
    };
    let palette = theme::syntax_theme(k);
    let highlights = rune_kit::syntax::highlight(Some(language), code);
    // Byte offset of each line's start in `code`.
    let mut starts = Vec::with_capacity(lines.len());
    let mut offset = 0;
    for line in &lines {
        starts.push(offset);
        offset += line.len();
        if code[offset..].starts_with("\r\n") {
            offset += 2;
        } else if code[offset..].starts_with('\n') {
            offset += 1;
        }
    }
    for (range, paint) in highlights.iter() {
        let color = match paint {
            rune_kit::syntax::Paint::Kind(kind) => palette.color(*kind),
            rune_kit::syntax::Paint::Color(c) => *c,
        };
        for (index, line) in lines.iter().enumerate() {
            let (start, end) = (starts[index], starts[index] + line.len());
            let (a, b) = (range.start.max(start), range.end.min(end));
            if a < b {
                out[index].push(Span::new(a - start, b - start).color(color));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::line_highlights;

    #[test]
    fn highlights_split_per_line_and_stay_inside_each_line() {
        let code = "fn main() {\n    let x = \"hi\";\n}";
        let k = crate::theme::kit();
        let spans = line_highlights(code, Some("rust"), &k);
        assert_eq!(spans.len(), 3);
        assert!(!spans[0].is_empty(), "`fn main` is coloured");
        assert!(!spans[1].is_empty(), "`let` and the string are coloured");
        for (line, line_spans) in code.lines().zip(&spans) {
            for span in line_spans {
                assert!(span.end as usize <= line.len(), "{span:?} past {line:?}");
            }
        }
    }

    #[test]
    fn unknown_or_missing_language_draws_plain() {
        let k = crate::theme::kit();
        assert!(line_highlights("a\nb", None, &k).iter().all(Vec::is_empty));
        assert!(
            line_highlights("a\nb", Some("not-a-language"), &k)
                .iter()
                .all(Vec::is_empty)
        );
    }
}
