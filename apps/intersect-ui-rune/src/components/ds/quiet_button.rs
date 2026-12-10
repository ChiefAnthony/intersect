use rune::{El, row, text};
use rune_kit::Kit;

use super::{Press, focusable, shortcut_glyphs};
use crate::theme::{self, layout};

const HEIGHT: f32 = 28.0;
const DISABLED_OPACITY: f32 = 0.5;

/// Everything that is not the view's one primary action: `ink_secondary` text, no fill until
/// hovered, an optional glyph shortcut in `ink_muted`.
pub struct QuietButton {
    label: String,
    shortcut: Option<String>,
    disabled: bool,
    press: Press,
}

impl QuietButton {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            disabled: false,
            press: Press::default(),
        }
    }

    /// An accelerator (`"cmd+shift+t"`) or glyph text (`"⇧⌘T"`) shown after the label.
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_press<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.press.set(f);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let font = theme::ui_medium_style(k);
        let mut e = row()
            .role("button")
            .label(self.label.clone())
            .h(HEIGHT)
            .px(layout::SPACE_3)
            .gap(layout::SPACE_2)
            .center()
            .radius(layout::RADIUS_SM)
            .hover_fill(theme::fill_subtle())
            .press_fill(theme::fill_selected())
            .child(
                text(self.label)
                    .font(font)
                    .color(theme::ink_secondary())
                    .a11y_hidden(),
            );
        if let Some(shortcut) = &self.shortcut {
            e = e.shortcut_hint(shortcut_glyphs(shortcut)).child(
                text(shortcut_glyphs(shortcut))
                    .font(font)
                    .color(theme::ink_muted())
                    .a11y_hidden(),
            );
        }
        e = focusable(e, !self.disabled);
        if self.disabled {
            e.disabled(true).layer_opacity(DISABLED_OPACITY)
        } else {
            self.press.apply(e)
        }
    }
}
