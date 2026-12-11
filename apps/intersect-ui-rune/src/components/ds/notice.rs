use rune::{Color, El, Span, el, rich, row, text};
use rune_kit::{Kit, Loader};

use crate::theme::{self, layout};

/// The dot is 6px: colour as a dot or as text, never as a border or fill.
const DOT: f32 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Warning,
    Danger,
}

impl Severity {
    fn color(self) -> Color {
        match self {
            Severity::Warning => theme::warning_color(),
            Severity::Danger => theme::danger_color(),
        }
    }
}

/// A one-line notice: a 6px dot in the severity colour, the `key` words in that colour, and
/// the `rest` in `ink_secondary`. The text wraps; the dot stays level with the first line.
pub fn notice(severity: Severity, key: &str, rest: &str, k: &Kit) -> El {
    let font = theme::ui_small_style(k);
    let content = if rest.is_empty() {
        key.to_owned()
    } else {
        format!("{key} {rest}")
    };
    let words = rich(
        content.clone(),
        vec![Span::new(0, key.len()).color(severity.color())],
    )
    .font(font)
    .color(theme::ink_secondary())
    .grow(1.0)
    .min_w(0.0)
    .a11y_hidden();
    let dot = el()
        .size(DOT, DOT)
        .radius(layout::RADIUS_FULL)
        .fill(severity.color())
        .mt((font.line_height - DOT) / 2.0)
        .a11y_hidden();
    row()
        .role("status")
        .label(content)
        .w_full()
        .gap(layout::SPACE_2)
        .items_start()
        .child(dot)
        .child(words)
}

/// The busy variant: a turning loader and `ink_muted` text.
pub fn notice_busy(label: &str, k: &Kit) -> El {
    row()
        .role("status")
        .label(label)
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .child(
            Loader::new()
                .size(12.0)
                .color(theme::ink_muted())
                .build(k)
                .a11y_hidden(),
        )
        .child(
            text(label)
                .font(theme::ui_small_style(k))
                .color(theme::ink_muted())
                .a11y_hidden(),
        )
}
