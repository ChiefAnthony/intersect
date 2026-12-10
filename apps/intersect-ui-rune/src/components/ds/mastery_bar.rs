use intersect_domain::MasteryLevel;
use rune::{El, el, row};

use crate::theme;

const STEPS: u8 = 5;
const STEP_WIDTH: f32 = 8.0;
const STEP_HEIGHT: f32 = 4.0;
const STEP_RADIUS: f32 = 1.0;
const STEP_GAP: f32 = 2.0;

/// The learner-facing name of a mastery level (the domain label is `CanTeach`).
pub fn level_name(level: MasteryLevel) -> &'static str {
    match level.as_u8() {
        0 => "Unseen",
        1 => "Novice",
        2 => "Guided",
        3 => "Developing",
        4 => "Independent",
        5 => "Can teach",
        _ => "Unknown",
    }
}

/// Five 8×4 steps, 2px apart, the first `level` of them filled in the level's mastery colour
/// and the rest `mastery_empty()`. Levels are told apart by the number of filled steps as
/// well as by colour; the accessible label is the level name.
pub fn mastery_bar(level: MasteryLevel) -> El {
    let filled = level.as_u8().min(STEPS);
    let color = theme::mastery_color(level);
    let mut bar = row()
        .role("img")
        .label(level_name(level))
        .gap(STEP_GAP)
        .center_y();
    for step in 1..=STEPS {
        bar = bar.child(
            el().size(STEP_WIDTH, STEP_HEIGHT)
                .radius(STEP_RADIUS)
                .fill(if step <= filled {
                    color
                } else {
                    theme::mastery_empty()
                })
                .a11y_hidden(),
        );
    }
    bar
}
