use std::marker::PhantomData;

use rune::{El, row, text};
use rune_kit::Kit;

use super::{Press, focusable, shortcut_glyphs};
use crate::theme::{self, layout};

const PRIMARY_HEIGHT: f32 = 32.0;
const QUIET_HEIGHT: f32 = 28.0;
const PRIMARY_DISABLED_OPACITY: f32 = 0.4;
const QUIET_DISABLED_OPACITY: f32 = 0.5;
const SHORTCUT_ALPHA: f32 = 0.6;

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Quiet,
    Danger,
}

#[doc(hidden)]
pub struct Primary;
#[doc(hidden)]
pub struct Quiet;
#[doc(hidden)]
pub struct Danger;

/// Parameterized design-system button; use [`PrimaryButton`], [`QuietButton`], or [`DangerButton`].
pub struct Button<K> {
    kind: ButtonKind,
    label: String,
    shortcut: Option<String>,
    disabled: bool,
    press: Press,
    _kind: PhantomData<K>,
}

/// The one white button in a view: `accent_color()` fill, `on_accent()` label, glyph shortcut.
pub type PrimaryButton = Button<Primary>;
/// Everything that is not the view's one primary action: `ink_secondary` text, no fill until
/// hovered, an optional glyph shortcut in `ink_muted`.
pub type QuietButton = Button<Quiet>;
/// The button of a destructive confirm card, named for its action ("Delete track").
pub type DangerButton = Button<Danger>;

impl PrimaryButton {
    pub fn new(label: impl Into<String>) -> Self {
        Self::with_kind(ButtonKind::Primary, label)
    }

    /// An accelerator (`"cmd+enter"`) or glyph text (`"⌘↵"`) shown after the label.
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }
}

impl QuietButton {
    pub fn new(label: impl Into<String>) -> Self {
        Self::with_kind(ButtonKind::Quiet, label)
    }

    /// An accelerator (`"cmd+shift+t"`) or glyph text (`"⇧⌘T"`) shown after the label.
    pub fn shortcut(mut self, shortcut: impl Into<String>) -> Self {
        self.shortcut = Some(shortcut.into());
        self
    }
}

impl DangerButton {
    pub fn new(label: impl Into<String>) -> Self {
        Self::with_kind(ButtonKind::Danger, label)
    }
}

impl<K> Button<K> {
    fn with_kind(kind: ButtonKind, label: impl Into<String>) -> Self {
        Self {
            kind,
            label: label.into(),
            shortcut: None,
            disabled: false,
            press: Press::default(),
            _kind: PhantomData,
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
        let font = theme::ui_medium_style(k);
        let (height, px, radius, disabled_opacity) = match self.kind {
            ButtonKind::Quiet => (
                QUIET_HEIGHT,
                layout::SPACE_3,
                layout::RADIUS_SM,
                QUIET_DISABLED_OPACITY,
            ),
            ButtonKind::Primary | ButtonKind::Danger => (
                PRIMARY_HEIGHT,
                layout::SPACE_4,
                layout::RADIUS_MD,
                PRIMARY_DISABLED_OPACITY,
            ),
        };
        let (fill, hover, press, ink, shortcut_ink) = match self.kind {
            ButtonKind::Primary => {
                let ink = theme::on_accent();
                (
                    Some(theme::accent_color()),
                    theme::ink(),
                    theme::ink_body(),
                    ink,
                    ink.alpha(ink.a * SHORTCUT_ALPHA),
                )
            }
            ButtonKind::Quiet => (
                None,
                theme::fill_subtle(),
                theme::fill_selected(),
                theme::ink_secondary(),
                theme::ink_muted(),
            ),
            ButtonKind::Danger => {
                let danger = theme::danger_color();
                let ink = theme::on_accent();
                (
                    Some(danger),
                    danger.alpha(danger.a * 0.85),
                    danger.alpha(danger.a * 0.7),
                    ink,
                    ink,
                )
            }
        };
        let mut e = row()
            .role("button")
            .label(self.label.clone())
            .h(height)
            .px(px)
            .gap(layout::SPACE_2)
            .center()
            .radius(radius)
            .hover_fill(hover)
            .press_fill(press)
            .child(text(self.label).font(font).color(ink).a11y_hidden());
        if let Some(fill) = fill {
            e = e.fill(fill);
        }
        if let Some(shortcut) = &self.shortcut {
            let glyphs = shortcut_glyphs(shortcut);
            e = e
                .shortcut_hint(glyphs.clone())
                .child(text(glyphs).font(font).color(shortcut_ink).a11y_hidden());
        }
        e = focusable(e, !self.disabled);
        if self.disabled {
            e.disabled(true).layer_opacity(disabled_opacity)
        } else {
            self.press.apply(e)
        }
    }
}
