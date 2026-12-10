use rune::{El, row, text};
use rune_kit::Kit;

use super::{Press, focusable};
use crate::theme::{self, layout};

const HEIGHT: f32 = 28.0;
const DISABLED_OPACITY: f32 = 0.5;

#[derive(Clone, Copy)]
enum Kind {
    Pressed,
    Expanded,
}

/// A toggle shown as a pill with a `line_strong` outline, `ink` when on and `ink_secondary`
/// when off. The label states what pressing it does now ("Show hint" while hidden, "Hide
/// hint" while shown), or names a mode ("Scratchpad") that stays put.
///
/// `.pressed(on)` reads as `aria-pressed` (a mode); `.expanded(on)` reads as `aria-expanded`
/// (it opens something).
pub struct Chip {
    label: String,
    on: bool,
    kind: Kind,
    disabled: bool,
    max_width: Option<f32>,
    press: Press,
}

impl Chip {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            on: false,
            kind: Kind::Pressed,
            disabled: false,
            max_width: None,
            press: Press::default(),
        }
    }

    pub fn pressed(mut self, on: bool) -> Self {
        self.on = on;
        self.kind = Kind::Pressed;
        self
    }

    pub fn expanded(mut self, on: bool) -> Self {
        self.on = on;
        self.kind = Kind::Expanded;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Bound the pill's width; a longer label truncates with an ellipsis.
    pub fn max_width(mut self, width: f32) -> Self {
        self.max_width = Some(width);
        self
    }

    pub fn on_press<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.press.set(f);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let (ink, fill) = if self.on {
            (theme::ink(), theme::fill_subtle())
        } else {
            (theme::ink_secondary(), rune::Color::TRANSPARENT)
        };
        let mut e = row()
            .role("button")
            .label(self.label.clone())
            .h(HEIGHT)
            .px(layout::SPACE_3)
            .center()
            .radius(layout::RADIUS_FULL)
            .fill(fill)
            .border(layout::BORDER_WIDTH, theme::line_strong())
            .hover_fill(theme::fill_subtle())
            .press_fill(theme::fill_selected());
        if let Some(width) = self.max_width {
            e = e.max_w(width);
        }
        let mut label = text(self.label)
            .font(theme::ui_small_style(k))
            .color(ink)
            .a11y_hidden();
        if self.max_width.is_some() {
            label = label.truncate();
        }
        e = e.child(label);
        e = match self.kind {
            Kind::Pressed => e.checked(self.on),
            Kind::Expanded => e.expanded(self.on),
        };
        e = focusable(e, !self.disabled);
        if self.disabled {
            e.disabled(true).layer_opacity(DISABLED_OPACITY)
        } else {
            self.press.apply(e)
        }
    }
}
