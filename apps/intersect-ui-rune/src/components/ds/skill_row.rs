use intersect_domain::MasteryLevel;
use rune::{El, row, spacer, text};
use rune_kit::Kit;

use super::{Press, focusable, level_name, mastery_bar};
use crate::theme::{self, layout};

const HEIGHT: f32 = 32.0;

/// A skill's name with its mastery bar. The current skill takes `fill_selected()` and
/// `ink_strong`; an unseen skill is `ink_muted`; the rest are `ink_secondary`.
pub struct SkillRow {
    name: String,
    level: MasteryLevel,
    selected: bool,
    press: Press,
}

impl SkillRow {
    pub fn new(name: impl Into<String>, level: MasteryLevel) -> Self {
        Self {
            name: name.into(),
            level,
            selected: false,
            press: Press::default(),
        }
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Makes the row pressable (and focusable); without it the row is read-only.
    pub fn on_press<S: 'static>(mut self, f: impl Fn(&mut S) + 'static) -> Self {
        self.press.set(f);
        self
    }

    pub fn build(self, k: &Kit) -> El {
        let ink = if self.selected {
            theme::ink_strong()
        } else if self.level == MasteryLevel::UNSEEN {
            theme::ink_muted()
        } else {
            theme::ink_secondary()
        };
        let e = row()
            .role("button")
            .label(format!("{}, {}", self.name, level_name(self.level)))
            .w_full()
            .h(HEIGHT)
            .px(layout::SPACE_2)
            .gap(layout::SPACE_3)
            .center_y()
            .radius(layout::RADIUS_SM)
            .fill(if self.selected {
                theme::fill_selected()
            } else {
                rune::Color::TRANSPARENT
            })
            .hover_fill(if self.selected {
                theme::fill_selected()
            } else {
                theme::fill_subtle()
            })
            .child(
                text(self.name)
                    .font(theme::ui_small_style(k))
                    .color(ink)
                    .truncate()
                    .a11y_hidden(),
            )
            .child(spacer())
            .child(mastery_bar(self.level));
        let e = if self.selected { e.checked(true) } else { e };
        self.press.apply(focusable(e, true))
    }
}
