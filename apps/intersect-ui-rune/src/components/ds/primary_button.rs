use rune::{El, row, text};
use rune_kit::Kit;

use super::{Press, focusable, shortcut_glyphs};
use crate::theme::{self, layout};

const HEIGHT: f32 = 32.0;
const DISABLED_OPACITY: f32 = 0.4;
/// The shortcut glyph is the label's ink at this share of its alpha.
const SHORTCUT_ALPHA: f32 = 0.6;

/// The one white button in a view: `accent_color()` fill, `on_accent()` label, glyph shortcut.
///
/// ```ignore
/// PrimaryButton::new("Submit").shortcut("cmd+enter").on_press(|s: &mut UiAppState| ...).build(&k)
/// ```
pub struct PrimaryButton {
    label: String,
    shortcut: Option<String>,
    disabled: bool,
    press: Press,
}

impl PrimaryButton {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            shortcut: None,
            disabled: false,
            press: Press::default(),
        }
    }

    /// An accelerator (`"cmd+enter"`) or glyph text (`"⌘↵"`) shown after the label.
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
        let ink = theme::on_accent();
        let mut e = row()
            .role("button")
            .label(self.label.clone())
            .h(HEIGHT)
            .px(layout::SPACE_4)
            .gap(layout::SPACE_2)
            .center()
            .radius(layout::RADIUS_MD)
            .fill(theme::accent_color())
            .hover_fill(theme::ink())
            .press_fill(theme::ink_body())
            .child(text(self.label).font(font).color(ink).a11y_hidden());
        if let Some(shortcut) = &self.shortcut {
            e = e.shortcut_hint(shortcut_glyphs(shortcut)).child(
                text(shortcut_glyphs(shortcut))
                    .font(font)
                    .color(ink.alpha(ink.a * SHORTCUT_ALPHA))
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
