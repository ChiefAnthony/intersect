use rune::{El, col, el, row, text};
use rune_kit::{ControlSize, Kit, Slider};

use crate::app::UiAppState;
use crate::theme;

/// The words under the slider, with the value each one sits under.
const BANDS: [(u8, &str); 4] = [
    (25, "Guessing"),
    (50, "Unsure"),
    (75, "Fairly sure"),
    (100, "Certain"),
];
/// Upper bounds (exclusive) of the first three bands; everything from 88 up is "Certain".
const BAND_LIMITS: [u8; 3] = [38, 63, 88];
/// Values the slider snaps to, and how close counts as "on" one.
const SNAP_POINTS: [u8; 5] = [0, 25, 50, 75, 100];
const SNAP_RADIUS: u8 = 3;
/// `ControlSize::Regular` knob diameter in rune-kit's slider; the thumb centre travels
/// from half of it to `width` minus half of it.
const THUMB: f32 = 18.0;
/// Room for one word, as a share of the thumb travel; words are centred in it.
const WORD_SLOT_SHARE: f32 = 0.25;

/// The band a confidence value falls in: Guessing below 38, Unsure below 63, Fairly sure
/// below 88, otherwise Certain.
pub fn confidence_band(value: u8) -> &'static str {
    let index = BAND_LIMITS
        .iter()
        .take_while(|limit| value >= **limit)
        .count();
    BANDS[index].1
}

/// Within 3 of 0, 25, 50, 75 or 100 the value lands on that point; between them it moves in
/// 1% steps. Values past 100 clamp to 100.
pub fn snap_confidence(value: u8) -> u8 {
    let value = value.min(100);
    SNAP_POINTS
        .iter()
        .copied()
        .find(|point| point.abs_diff(value) <= SNAP_RADIUS)
        .unwrap_or(value)
}

/// Shared `0..=100%` confidence calibration slider, mapped to `UiAppState::set_confidence_pct`.
///
/// The slider is `width` points wide (callers pass the width of the row or card it fills).
/// Four words sit under it, each centred on the thumb's position at 25 / 50 / 75 / 100; the
/// current band's word is `ink_strong`, the rest `ink_muted`. No number is shown, and the
/// accessible value is the band word.
pub fn confidence_slider(key: &str, value_pct: u8, disabled: bool, width: f32, k: &Kit) -> El {
    let value = value_pct.min(100);
    let current = confidence_band(value);
    let travel = (width - THUMB).max(0.0);
    let slot = travel * WORD_SLOT_SHARE;

    let mut words = el().w(width).h(theme::micro_style(k).line_height);
    for (point, word) in BANDS {
        let centre = THUMB / 2.0 + travel * f32::from(point) / 100.0;
        words = words.child(
            row()
                .w(slot)
                .justify_center()
                .absolute(centre - slot / 2.0, 0.0)
                .child(
                    text(word)
                        .font(theme::micro_style(k))
                        .color(if word == current {
                            theme::ink_strong()
                        } else {
                            theme::ink_muted()
                        })
                        .nowrap(),
                ),
        );
    }

    col()
        .key(format!("{key}-wrap"))
        .w(width)
        .gap(theme::layout::SPACE_1)
        .child(
            Slider::new(key, f32::from(value))
                .range(0.0..=100.0)
                .step(1.0)
                .label("Confidence")
                .hide_label()
                .value_text(current)
                .width(width)
                .control_size(ControlSize::Regular)
                .disabled(disabled)
                .on_change(|s: &mut UiAppState, v: f32, _done: bool| {
                    let pct = v.round().clamp(0.0, 100.0) as u8;
                    s.set_confidence_pct(snap_confidence(pct));
                })
                .build(k),
        )
        .child(words.key(format!("{key}-words")).a11y_hidden())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_follow_the_thresholds() {
        let cases = [
            (0, "Guessing"),
            (37, "Guessing"),
            (38, "Unsure"),
            (62, "Unsure"),
            (63, "Fairly sure"),
            (87, "Fairly sure"),
            (88, "Certain"),
            (100, "Certain"),
        ];
        for (value, word) in cases {
            assert_eq!(confidence_band(value), word, "value {value}");
        }
    }

    #[test]
    fn values_near_a_stop_snap_to_it() {
        for stop in [0u8, 25, 50, 75, 100] {
            for offset in 0..=3u8 {
                assert_eq!(snap_confidence(stop.saturating_add(offset).min(100)), stop);
                assert_eq!(snap_confidence(stop.saturating_sub(offset)), stop);
            }
        }
    }

    #[test]
    fn values_between_stops_keep_one_percent_steps() {
        for value in [4u8, 21, 29, 46, 54, 71, 79, 96] {
            assert_eq!(snap_confidence(value), value, "value {value}");
        }
    }

    #[test]
    fn values_past_the_end_clamp() {
        assert_eq!(snap_confidence(101), 100);
        assert_eq!(snap_confidence(255), 100);
    }

    #[test]
    fn every_stop_lands_in_its_own_band() {
        let words: Vec<_> = [25u8, 50, 75, 100].map(confidence_band).to_vec();
        assert_eq!(words, ["Guessing", "Unsure", "Fairly sure", "Certain"]);
    }
}
