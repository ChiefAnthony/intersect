use rune::{El, Icon, icon, row};

use super::{Press, focusable};
use crate::theme::{self, layout};

const SIZE: f32 = 28.0;
const ICON_SIZE: f32 = 16.0;
const DISABLED_OPACITY: f32 = 0.5;

/// A 28px square icon-only button. It has no visible text, so the accessible label is
/// required up front.
pub struct IconButton {
    icon: &'static Icon,
    label: String,
    disabled: bool,
    press: Press,
}

impl IconButton {
    pub fn new(icon: &'static Icon, label: impl Into<String>) -> Self {
        Self {
            icon,
            label: label.into(),
            disabled: false,
            press: Press::default(),
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_press<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.press.set(f);
        self
    }

    pub fn build(self) -> El {
        let e = row()
            .role("button")
            .label(self.label.clone())
            .help(self.label)
            .size(SIZE, SIZE)
            .center()
            .radius(layout::RADIUS_SM)
            .hover_fill(theme::fill_subtle())
            .press_fill(theme::fill_selected())
            .child(
                icon(self.icon, ICON_SIZE)
                    .color(theme::ink_secondary())
                    .a11y_hidden(),
            );
        let e = focusable(e, !self.disabled);
        if self.disabled {
            e.disabled(true).layer_opacity(DISABLED_OPACITY)
        } else {
            self.press.apply(e)
        }
    }
}
