use rune::{El, el, row, spacer, text};
use rune_kit::Kit;

use super::{Press, focusable};
use crate::theme::{self, layout};

const TRACK_WIDTH: f32 = 28.0;
const TRACK_HEIGHT: f32 = 16.0;
const KNOB: f32 = 12.0;
/// Gap between the track edge and the knob: (16 - 12) / 2.
const KNOB_INSET: f32 = 2.0;
const ROW_HEIGHT: f32 = 28.0;

/// A full-width row: label on the left, a 28×16 track on the right. Off is a faint track
/// with a white knob; on is the accent track with an `on_accent` knob. Pressing anywhere on
/// the row toggles it.
pub struct SwitchRow {
    label: String,
    on: bool,
    press: Press,
}

impl SwitchRow {
    pub fn new(label: impl Into<String>, on: bool) -> Self {
        Self {
            label: label.into(),
            on,
            press: Press::default(),
        }
    }

    pub fn on_toggle<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.press.set(f);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let (track_fill, knob_fill, knob_x) = if self.on {
            (
                theme::accent_color(),
                theme::on_accent(),
                TRACK_WIDTH - KNOB_INSET - KNOB,
            )
        } else {
            (theme::line_strong(), theme::ink_strong(), KNOB_INSET)
        };
        let track = el()
            .size(TRACK_WIDTH, TRACK_HEIGHT)
            .radius(layout::RADIUS_FULL)
            .fill(track_fill)
            .a11y_hidden()
            .child(
                el().size(KNOB, KNOB)
                    .absolute(knob_x, KNOB_INSET)
                    .radius(layout::RADIUS_FULL)
                    .fill(knob_fill)
                    .motion(k.motion.control),
            )
            .motion(k.motion.control);
        let e = row()
            .role("switch")
            .label(self.label.clone())
            .checked(self.on)
            .w_full()
            .h(ROW_HEIGHT)
            .px(layout::SPACE_2)
            .center_y()
            .radius(layout::RADIUS_SM)
            .hover_fill(theme::fill_subtle())
            .child(
                text(self.label)
                    .font(theme::ui_small_style(k))
                    .color(theme::ink_secondary())
                    .a11y_hidden(),
            )
            .child(spacer())
            .child(track);
        self.press.apply(focusable(e, true))
    }
}
