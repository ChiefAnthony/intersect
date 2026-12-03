use intersect_domain::MasteryLevel;
use rune::{Color, TextStyle, oklch};
use rune_kit::Kit;

/// Layout constants for the study desk shell.
pub mod layout {
    pub const HEADER_HEIGHT: f32 = 52.0;
    pub const STATUS_BAR_HEIGHT: f32 = 34.0;
    pub const MAX_SURFACE_WIDTH: f32 = 1040.0;
    pub const SECTION_GAP: f32 = 16.0;
    pub const CARD_PADDING: f32 = 16.0;
    pub const CARD_RADIUS: f32 = 10.0;
    pub const BORDER_WIDTH: f32 = 1.0;
}

/// Dark-first study desk Rune-Kit token set.
pub fn kit() -> Kit {
    Kit::neutral(true)
}

pub fn desk_bg() -> Color {
    oklch(0.16, 0.012, 255.0)
}

pub fn panel_bg() -> Color {
    oklch(0.20, 0.014, 255.0)
}

pub fn elevated_bg() -> Color {
    oklch(0.24, 0.016, 255.0)
}

pub fn code_bg() -> Color {
    oklch(0.14, 0.010, 255.0)
}

pub fn border_subtle() -> Color {
    oklch(0.30, 0.015, 255.0)
}

pub fn accent_color() -> Color {
    oklch(0.70, 0.14, 245.0)
}

pub fn success_color() -> Color {
    oklch(0.72, 0.15, 150.0)
}

pub fn warning_color() -> Color {
    oklch(0.78, 0.14, 80.0)
}

pub fn danger_color() -> Color {
    oklch(0.66, 0.18, 25.0)
}

pub fn text_primary() -> Color {
    oklch(0.94, 0.008, 255.0)
}

pub fn text_secondary() -> Color {
    oklch(0.74, 0.012, 255.0)
}

pub fn text_muted() -> Color {
    oklch(0.58, 0.012, 255.0)
}

/// Mastery 0..=5 color ladder (Unseen -> CanTeach).
pub fn mastery_color(level: MasteryLevel) -> Color {
    match level.as_u8() {
        0 => oklch(0.52, 0.015, 255.0), // Unseen: muted slate
        1 => oklch(0.64, 0.14, 30.0),   // Novice: warm coral
        2 => oklch(0.74, 0.14, 70.0),   // Guided: amber
        3 => oklch(0.74, 0.13, 215.0),  // Developing: sky blue
        4 => oklch(0.73, 0.15, 155.0),  // Independent: emerald
        _ => oklch(0.80, 0.16, 130.0),  // CanTeach: bright jade-gold
    }
}

/// FSRS retrievability freshness color band (`0.0..=1.0`).
pub fn freshness_color(retrievability: f64) -> Color {
    if retrievability >= 0.85 {
        success_color()
    } else if retrievability >= 0.60 {
        warning_color()
    } else {
        danger_color()
    }
}

pub fn title_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 18.0,
        ..k.ty.ui_medium
    }
}

pub fn heading_style(k: &Kit) -> TextStyle {
    TextStyle {
        size: 15.0,
        ..k.ty.ui_medium
    }
}

pub fn body_style(k: &Kit) -> TextStyle {
    k.ty.ui
}

pub fn caption_style(k: &Kit) -> TextStyle {
    k.ty.small
}

pub fn mono_style(k: &Kit) -> TextStyle {
    k.ty.mono
}
