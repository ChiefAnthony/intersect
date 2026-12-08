use rune::{El, row, text};
use rune_kit::{ControlSize, Kit, Slider};

use crate::app::UiAppState;
use crate::theme;

/// Shared `0..=100%` confidence calibration slider mapped directly to `UiAppState::set_confidence_pct`.
pub fn confidence_slider(key: &str, value_pct: u8, disabled: bool, k: &Kit) -> El {
    let clamped = value_pct.min(100);
    let band = match clamped {
        0..=25 => "Guessing",
        26..=55 => "Uncertain",
        56..=80 => "Fairly sure",
        _ => "High confidence",
    };

    row()
        .key(format!("{key}-wrap"))
        .gap(12.0)
        .center_y()
        .child(
            Slider::new(key, f32::from(clamped))
                .range(0.0..=100.0)
                .step(1.0)
                .label("Confidence")
                .value_text(format!("{clamped}%"))
                .width(220.0)
                .control_size(ControlSize::Regular)
                .disabled(disabled)
                .on_change(|s: &mut UiAppState, v: f32, _done: bool| {
                    let pct = v.round().clamp(0.0, 100.0) as u8;
                    s.set_confidence_pct(pct);
                })
                .build(k),
        )
        .child(
            text(format!("{clamped}% · {band}"))
                .key(format!("{key}-readout"))
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        )
}
