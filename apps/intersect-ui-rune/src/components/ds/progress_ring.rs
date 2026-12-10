use std::f32::consts::{FRAC_PI_2, TAU};

use rune::shape::{LineCap, Shape};
use rune::{El, canvas};

use crate::theme;

const SIZE: f32 = 40.0;
const STROKE: f32 = 3.5;
/// Polyline resolution of a full turn; the arc uses the share of it it covers.
const SEGMENTS: usize = 96;

/// The accessible name: "2 of 5 skills at target".
pub fn progress_ring_label(done: usize, total: usize) -> String {
    format!("{done} of {total} skills at target")
}

/// A 40px ring, 3.5 stroke: a faint full track under a white arc that starts at 12 o'clock
/// and runs clockwise for `done / total` of the turn.
pub fn progress_ring(done: usize, total: usize) -> El {
    let fraction = if total == 0 {
        0.0
    } else {
        (done as f32 / total as f32).clamp(0.0, 1.0)
    };
    let radius = (SIZE - STROKE) / 2.0;
    let centre = SIZE / 2.0;
    let point = |turn: f32| {
        let angle = turn * TAU - FRAC_PI_2;
        [centre + radius * angle.cos(), centre + radius * angle.sin()]
    };
    let ring = |from: f32, to: f32| -> Vec<[f32; 2]> {
        let count = (((to - from) * SEGMENTS as f32).ceil() as usize).max(1);
        (0..=count)
            .map(|i| point(from + (to - from) * i as f32 / count as f32))
            .collect()
    };

    let mut shape = Shape::new().stroke_with(
        ring(0.0, 1.0),
        true,
        STROKE,
        LineCap::Round,
        theme::line_strong(),
    );
    if fraction > 0.0 {
        shape = shape.stroke_with(
            ring(0.0, fraction),
            fraction >= 1.0,
            STROKE,
            LineCap::Round,
            theme::accent_color(),
        );
    }
    canvas(shape)
        .size(SIZE, SIZE)
        .role("progressbar")
        .range_value(done as f64, 0.0, total as f64)
        .label(progress_ring_label(done, total))
}
