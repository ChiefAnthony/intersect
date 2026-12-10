use rune::{El, row, text};
use rune_kit::Kit;

use super::{Press, focusable};
use crate::theme::{self, layout};

const HEIGHT: f32 = 32.0;
const DISABLED_OPACITY: f32 = 0.4;

/// The button of a destructive confirm card, named for its action ("Delete track"). It is the
/// primary button's size and shape in the danger colour, so the card still has one clear action.
pub struct DangerButton {
    label: String,
    disabled: bool,
    press: Press,
}

impl DangerButton {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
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

    pub fn build(self, k: &Kit) -> El {
        let danger = theme::danger_color();
        let e = row()
            .role("button")
            .label(self.label.clone())
            .h(HEIGHT)
            .px(layout::SPACE_4)
            .center()
            .radius(layout::RADIUS_MD)
            .fill(danger)
            .hover_fill(danger.alpha(danger.a * 0.85))
            .press_fill(danger.alpha(danger.a * 0.7))
            .child(
                text(self.label)
                    .font(theme::ui_medium_style(k))
                    .color(theme::on_accent())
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
