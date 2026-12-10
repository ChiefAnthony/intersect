//! Intersect design tokens: the Rune side of the Intersect Design System.
//!
//! Dark only, neutral near-black (no hue tint), white accent. Colour is reserved for mastery
//! levels and for warnings and errors. Token names follow the design system's `tokens.json`;
//! the older role names (`desk_bg`, `panel_bg`, …) stay as aliases until the surfaces move
//! onto the new layout.

use intersect_domain::MasteryLevel;
use rune::{Color, Shadow, TextStyle};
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
    /// The sidebar's chrome row (traffic lights and toggle), and the space above it.
    pub const CHROME_ROW_HEIGHT: f32 = 28.0;
    pub const CHROME_ROW_TOP: f32 = 18.0;
    /// Where macOS draws the close button (points from the window's top-left): inset like the
    /// sidebar's rows and centred on the chrome row (the buttons are 14pt tall).
    pub const TRAFFIC_LIGHTS: (f32, f32) =
        (SPACE_5, CHROME_ROW_TOP + (CHROME_ROW_HEIGHT - 14.0) / 2.0);
    /// Status dots (connection, notices).
    pub const STATUS_DOT: f32 = 6.0;
    /// Room the lesson column keeps at its end for the floating answer card to sit over.
    pub const CARD_HEIGHT_ESTIMATE: f32 = 320.0;
    pub const CONTENT_WIDTH: f32 = 720.0;
    pub const CARD_WIDTH: f32 = 760.0;
    /// Width of the pause and shortcut-sheet cards.
    pub const OVERLAY_WIDTH: f32 = 440.0;
    /// The confidence slider's width where it shares a row with other controls; in the
    /// answer card it takes the card's inner width instead.
    pub const CONFIDENCE_WIDTH: f32 = 320.0;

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

/// UI and code font families, as `AppSpec::families` takes them (CSS lists). Inter is Rune's
/// built-in sans; JetBrains Mono is bundled (`assets/fonts`, SIL OFL) and registered by
/// [`register_fonts`], with the system mono as the fallback.
pub const FONT_FAMILIES: (&str, &str) = ("Inter", "JetBrains Mono, ui-monospace");

const JETBRAINS_MONO: [&[u8]; 2] = [
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
    include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
];

/// Adds the bundled code font to Rune's process-wide collection, beside the built-in Inter
/// (`AppSpec::fonts` would replace Inter instead). Call once before the app starts. Returns the
/// family names registered.
pub fn register_fonts() -> Vec<String> {
    JETBRAINS_MONO
        .iter()
        .flat_map(|bytes| rune_text::add_font(*bytes))
        .collect()
}

/// Token colours for code: Rune-Kit's muted hues at one lightness a step from the text. Code is
/// the one place colour carries meaning beyond mastery and warnings, so lesson fences and
/// `ds::CodeBlock` share this theme.
pub fn syntax_theme(k: &Kit) -> rune_kit::syntax::SyntaxTheme {
    rune_kit::syntax::SyntaxTheme::from_kit(k)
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

/// `lesson-title` 25/30 semibold: one per screen.
pub fn lesson_title_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 25.0,
        weight: 600.0,
        line_height: 30.0,
        ..k.ty.ui
    }
}

/// `lesson-body` 15/25.
pub fn lesson_body_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 15.0,
        line_height: 25.0,
        ..k.ty.ui
    }
}

/// `lesson-question` 15/25 medium, in `ink_strong`.
pub fn lesson_question_style(k: &Kit) -> TextStyle {
    TextStyle {
        weight: 500.0,
        ..lesson_body_style(k)
    }
}

/// `lesson-hint` 14/23, in `ink_secondary`.
pub fn lesson_hint_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 14.0,
        line_height: 23.0,
        ..k.ty.ui
    }
}

/// `status-line` 13, in `ink_muted`.
pub fn status_line_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 13.0,
        line_height: 18.0,
        ..k.ty.ui
    }
}

/// `ui` 13.5: buttons, rows, switch labels.
pub fn ui_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 13.5,
        line_height: 20.0,
        ..k.ty.ui
    }
}

/// `ui` at medium weight: primary and quiet button labels.
pub fn ui_medium_style(k: &Kit) -> TextStyle {
    TextStyle {
        weight: 500.0,
        ..ui_style(k)
    }
}

/// `ui-small` 13: sidebar rows, notices.
pub fn ui_small_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 13.0,
        line_height: 18.0,
        ..k.ty.ui
    }
}

/// `label` 12: field labels and section labels, sentence case.
pub fn label_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 12.0,
        weight: 500.0,
        line_height: 16.0,
        ..k.ty.ui
    }
}

/// `caption` 11: the confidence words and fine print.
pub fn micro_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 11.0,
        line_height: 16.0,
        ..k.ty.ui
    }
}

/// `code` 12.5/21 mono: code blocks.
pub fn code_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 12.5,
        line_height: 21.0,
        ..k.ty.mono
    }
}

/// `code-inline`: mono at 0.86em of the surrounding text.
pub const CODE_INLINE_SCALE: f32 = 0.86;

/// `shadow-glass`: a 0 20 50 black 45% drop and an inset top highlight (white 8%), for glass
/// cards. Rune boxes take one shadow per layer, so this is the pair.
pub fn shadow_glass() -> [Shadow; 2] {
    [
        Shadow {
            y: 20.0,
            blur: 50.0,
            color: hex("#000000").alpha(0.45),
            ..Shadow::default()
        },
        Shadow {
            y: 1.0,
            color: hex("#ffffff").alpha(0.08),
            inset: true,
            ..Shadow::default()
        },
    ]
}

#[cfg(test)]
mod tests {
    #[test]
    fn bundled_code_font_registers_as_jetbrains_mono() {
        let families = super::register_fonts();
        assert!(
            families.iter().any(|f| f == "JetBrains Mono"),
            "registered families: {families:?}"
        );
    }
}
