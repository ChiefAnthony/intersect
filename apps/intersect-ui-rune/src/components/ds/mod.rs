//! Intersect design-system components, built only from `theme.rs` tokens.
//!
//! One file per component. Builder types (`PrimaryButton`, `Chip`, ...) take their press
//! callback generically, so they work with any app state, `UiAppState` in this crate.
//! Plain functions cover the components with no callbacks.

mod chip;
mod code_block;
mod danger_button;
mod gallery;
mod glass_card;
mod icon_button;
mod mastery_bar;
mod notice;
mod primary_button;
mod progress_ring;
mod quiet_button;
mod skill_row;
mod status_line;
mod switch_row;

pub use chip::Chip;
pub use code_block::CodeBlock;
pub use danger_button::DangerButton;
pub use gallery::{gallery, markdown_gallery};
pub use glass_card::glass_card;
pub use icon_button::IconButton;
pub use mastery_bar::{level_name, mastery_bar};
pub use notice::{Severity, notice, notice_busy};
pub use primary_button::PrimaryButton;
pub use progress_ring::{progress_ring, progress_ring_label};
pub use quiet_button::QuietButton;
pub use skill_row::SkillRow;
pub use status_line::status_line;
pub use switch_row::SwitchRow;

use rune::El;

/// Focus ring on every interactive component: 2px `ink_strong`, kept clear of the control.
pub(crate) const FOCUS_RING_WIDTH: f32 = 2.0;
pub(crate) const FOCUS_RING_OFFSET: f32 = 2.0;

/// A press handler of any app-state type, stored without naming the state in the builder.
#[derive(Default)]
pub(crate) struct Press(Option<Box<dyn FnOnce(El) -> El>>);

impl Press {
    pub(crate) fn set<S: 'static>(&mut self, f: impl Fn(&mut S) + 'static) {
        self.0 = Some(Box::new(move |e| e.on_press(f)));
    }

    pub(crate) fn apply(self, e: El) -> El {
        match self.0 {
            Some(attach) => attach(e),
            None => e,
        }
    }
}

/// Rune labels Return `↩`; the design writes it `↵`.
const RETURN_KEYCAP: char = '\u{21A9}';
const RETURN_GLYPH: &str = "\u{21B5}";

/// An accelerator as glyphs, the same key on every layout: `"cmd+enter"` is `⌘↵`,
/// `"cmd+shift+t"` is `⇧⌘T`. Text that is not an accelerator is returned as given.
pub fn shortcut_glyphs(shortcut: &str) -> String {
    let shortcut = shortcut.trim();
    match shortcut.parse::<rune::Shortcut>() {
        Ok(parsed) => parsed
            .menu_keycaps()
            .concat()
            .replace(RETURN_KEYCAP, RETURN_GLYPH),
        Err(_) => shortcut.to_owned(),
    }
}

/// Mark a pressable element keyboard-focusable with the design system's focus ring.
pub(crate) fn focusable(e: El, enabled: bool) -> El {
    e.focusable(enabled).focus_ring(
        FOCUS_RING_WIDTH,
        FOCUS_RING_OFFSET,
        crate::theme::ink_strong(),
    )
}

#[cfg(test)]
mod tests {
    use super::shortcut_glyphs;

    #[test]
    fn accelerators_become_glyphs() {
        assert_eq!(shortcut_glyphs("cmd+enter"), "⌘↵");
        assert_eq!(shortcut_glyphs("cmd+shift+t"), "⇧⌘T");
        assert_eq!(shortcut_glyphs("⌘/"), "⌘/");
    }
}
