//! Intersect design tokens: the Rune side of the Intersect Design System.
//!
//! Dark only, neutral near-black (no hue tint), white accent. Colour is reserved for mastery
//! levels and for warnings and errors. Token names follow the design system's `tokens.json`;
//! the older role names (`desk_bg`, `panel_bg`, …) stay as aliases until the surfaces move
//! onto the new layout.

use intersect_domain::MasteryLevel;
use rune::{Color, TextStyle};
use rune_kit::{Kit, PaletteFocus, PaletteSeed};

/// A token colour from its sRGB hex, as written in the design system's `tokens.json`.
fn hex(code: &str) -> Color {
    rune::color::hex(code).expect("theme tokens are valid hex")
}

/// Layout constants: spacing on a 4px grid, radii by role, and the shell's fixed sizes.
pub mod layout {
    pub const HEADER_HEIGHT: f32 = 52.0;
    pub const STATUS_BAR_HEIGHT: f32 = 34.0;
    pub const MAX_SURFACE_WIDTH: f32 = 1040.0;
    pub const SECTION_GAP: f32 = SPACE_4;
    pub const CARD_PADDING: f32 = SPACE_4;
    pub const CARD_RADIUS: f32 = RADIUS_MD;
    pub const BORDER_WIDTH: f32 = 1.0;

    /// Gap the window's own titlebar controls need past `cx.titlebar_inset()`.
    pub const TITLEBAR_CLEARANCE: f32 = SPACE_3;
    pub const SIDEBAR_WIDTH: f32 = 264.0;
    pub const CONTENT_WIDTH: f32 = 720.0;
    pub const CARD_WIDTH: f32 = 760.0;

    pub const SPACE_1: f32 = 4.0;
    pub const SPACE_2: f32 = 8.0;
    pub const SPACE_3: f32 = 12.0;
    pub const SPACE_4: f32 = 16.0;
    pub const SPACE_5: f32 = 20.0;
    pub const SPACE_6: f32 = 24.0;
    pub const SPACE_8: f32 = 32.0;
    pub const SPACE_12: f32 = 48.0;

    /// Inline code; mastery bar steps use 1px.
    pub const RADIUS_XS: f32 = 4.0;
    /// Sidebar rows, quiet and icon buttons.
    pub const RADIUS_SM: f32 = 8.0;
    /// Primary button, code block, fields outside a card.
    pub const RADIUS_MD: f32 = 10.0;
    /// Glass answer card and overlay cards.
    pub const RADIUS_LG: f32 = 20.0;
    /// Chips, switches, slider thumb.
    pub const RADIUS_FULL: f32 = 999.0;

    pub const BLUR_SIDEBAR: f32 = 30.0;
    pub const BLUR_CARD: f32 = 28.0;
}

/// Rune-Kit tokens seeded from the Intersect palette, so kit controls (buttons, fields,
/// sliders) share the app's neutral ground and white accent instead of the kit's defaults.
pub fn kit() -> Kit {
    Kit::from_palette_focus(
        PaletteSeed {
            bg: surface(),
            fg: ink(),
            accent: accent_color(),
        },
        PaletteFocus::Ink,
    )
}

// Grounds, back to front.

/// The desktop behind the window chrome; what glass blurs. Never a reading surface.
pub fn window_bg() -> Color {
    hex("#0a0a0b")
}

/// The main reading canvas.
pub fn surface() -> Color {
    hex("#111112")
}

/// Code blocks and other read-only source.
pub fn surface_sunken() -> Color {
    hex("#0c0c0d")
}

/// Sidebar fill; pair with `layout::BLUR_SIDEBAR`.
pub fn glass_sidebar() -> Color {
    hex("#161618").alpha(0.55)
}

/// Floating answer card and overlays; pair with `layout::BLUR_CARD`.
pub fn glass_card() -> Color {
    hex("#262629").alpha(0.55)
}

/// The 1px rim on a glass card.
pub fn glass_edge() -> Color {
    hex("#ffffff").alpha(0.09)
}

/// Hairline dividers.
pub fn line() -> Color {
    hex("#ffffff").alpha(0.07)
}

/// Chip outlines and control borders that must be seen.
pub fn line_strong() -> Color {
    hex("#ffffff").alpha(0.12)
}

/// The current row; the only "selected" treatment.
pub fn fill_selected() -> Color {
    hex("#ffffff").alpha(0.07)
}

/// Inline code background, quiet-button hover.
pub fn fill_subtle() -> Color {
    hex("#ffffff").alpha(0.06)
}

/// Pause and shortcut-sheet scrims.
pub fn scrim() -> Color {
    hex("#000000").alpha(0.6)
}

// Ink ladder, strongest first. Every word is `ink_muted` or stronger.

pub fn ink_strong() -> Color {
    hex("#f5f5f5")
}

pub fn ink() -> Color {
    hex("#ededed")
}

/// Lesson prose and code text.
pub fn ink_body() -> Color {
    hex("#d6d6d9")
}

pub fn ink_secondary() -> Color {
    hex("#a1a1a3")
}

/// The floor for any text, on glass too.
pub fn ink_muted() -> Color {
    hex("#8a8a8d")
}

/// Placeholders only.
pub fn ink_placeholder() -> Color {
    hex("#7d7d80")
}

/// Code line numbers only; never words.
pub fn ink_decor() -> Color {
    hex("#5f5f63")
}

/// The accent is white: one primary per view, slider thumb, progress ring, switch "on".
pub fn accent_color() -> Color {
    ink_strong()
}

/// Text and knobs on an accent fill.
pub fn on_accent() -> Color {
    surface()
}

// Signals: text or a 6px dot, never a border or fill.

/// Only the live connection dot; not a general "good" colour.
pub fn success_color() -> Color {
    mastery_color_at(4)
}

pub fn warning_color() -> Color {
    hex("#e0a24a")
}

pub fn danger_color() -> Color {
    hex("#ef6b5a")
}

// Role aliases kept for the current surfaces.

pub fn desk_bg() -> Color {
    surface()
}

pub fn panel_bg() -> Color {
    surface()
}

pub fn elevated_bg() -> Color {
    hex("#1f1f22")
}

pub fn code_bg() -> Color {
    surface_sunken()
}

pub fn border_subtle() -> Color {
    line()
}

pub fn text_primary() -> Color {
    ink()
}

pub fn text_secondary() -> Color {
    ink_secondary()
}

pub fn text_muted() -> Color {
    ink_muted()
}

/// Unfilled step of a mastery bar.
pub fn mastery_empty() -> Color {
    hex("#2c2c30")
}

fn mastery_color_at(level: u8) -> Color {
    match level {
        0 => hex("#6a6a6e"), // Unseen: hollow outline
        1 => hex("#d9705a"), // Novice
        2 => hex("#d4a03f"), // Guided
        3 => hex("#56aed6"), // Developing
        4 => hex("#45b97c"), // Independent
        _ => hex("#b6d65c"), // Can teach
    }
}

/// Mastery 0..=5 ladder (Unseen -> CanTeach). Levels are also told apart by filled steps.
pub fn mastery_color(level: MasteryLevel) -> Color {
    mastery_color_at(level.as_u8())
}

/// FSRS retrievability band (`0.0..=1.0`): quiet when fresh, a warning or danger signal when not.
pub fn freshness_color(retrievability: f64) -> Color {
    if retrievability >= 0.85 {
        ink_secondary()
    } else if retrievability >= 0.60 {
        warning_color()
    } else {
        danger_color()
    }
}

// Type: one sans family, mono for code only, sentence case everywhere.

/// `lesson-title`: one per screen.
pub fn title_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 25.0,
        ..k.ty.ui_medium
    }
}

/// `session-name` / section headings.
pub fn heading_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 16.0,
        ..k.ty.ui_medium
    }
}

/// `lesson-body`.
pub fn body_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 15.0,
        ..k.ty.ui
    }
}

/// `label`: field labels, meta, status line.
pub fn caption_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 12.0,
        ..k.ty.small
    }
}

/// `code-block`.
pub fn mono_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 12.5,
        ..k.ty.mono
    }
}
