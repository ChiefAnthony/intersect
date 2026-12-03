//! Pure FSRS-5 scheduling math (open-spaced-repetition reference formulas).

use chrono::{DateTime, Duration, Utc};
use intersect_domain::{FsrsRating, FsrsState, SchedulerConfig};

pub const DECAY: f64 = -0.5;
/// `19/81`, chosen so that `R(S, S) = 0.9`.
pub const FACTOR: f64 = 19.0 / 81.0;
pub const MIN_STABILITY: f64 = 0.01;
pub const MAX_STABILITY: f64 = 36_500.0;
pub const MIN_DIFFICULTY: f64 = 1.0;
pub const MAX_DIFFICULTY: f64 = 10.0;
pub const MIN_RETENTION: f64 = 0.5;
pub const MAX_RETENTION: f64 = 0.99;
pub const MAX_INTERVAL_DAYS: u32 = 36_500;

const DEFAULT_RETENTION: f64 = 0.9;
const DEFAULT_DIFFICULTY: f64 = 5.0;
const MILLIS_PER_DAY: f64 = 86_400_000.0;

fn is_unreviewed(state: &FsrsState) -> bool {
    !state.stability.is_finite() || state.stability <= 0.0 || state.last_reviewed.is_none()
}

/// Probability of recall at `now`. Unreviewed state is 0.0.
pub fn retrievability(state: &FsrsState, now: DateTime<Utc>) -> f64 {
    let Some(last) = state.last_reviewed else {
        return 0.0;
    };
    if !state.stability.is_finite() || state.stability <= 0.0 {
        return 0.0;
    }
    let elapsed_days = ((now - last).num_milliseconds() as f64 / MILLIS_PER_DAY).max(0.0);
    (1.0 + FACTOR * elapsed_days / state.stability).powf(DECAY)
}

fn clamp_retention(r: f64) -> f64 {
    if r.is_finite() {
        r.clamp(MIN_RETENTION, MAX_RETENTION)
    } else {
        DEFAULT_RETENTION
    }
}

/// Days until retrievability decays to `desired_retention`, rounded, in `1..=MAX_INTERVAL_DAYS`.
pub fn interval_days(stability: f64, desired_retention: f64) -> u32 {
    let s = if stability.is_finite() {
        stability.max(0.0)
    } else {
        MIN_STABILITY
    };
    let ret = clamp_retention(desired_retention);
    let days = s / FACTOR * (ret.powf(1.0 / DECAY) - 1.0);
    if !days.is_finite() {
        return MAX_INTERVAL_DAYS;
    }
    (days.round() as u32).clamp(1, MAX_INTERVAL_DAYS)
}

fn initial_difficulty(w: &[f64; 19], grade: f64) -> f64 {
    w[4] - (w[5] * (grade - 1.0)).exp() + 1.0
}

fn clamp_difficulty(d: f64) -> f64 {
    if d.is_finite() {
        d.clamp(MIN_DIFFICULTY, MAX_DIFFICULTY)
    } else {
        DEFAULT_DIFFICULTY
    }
}

fn clamp_stability(s: f64) -> f64 {
    if s.is_finite() {
        s.clamp(MIN_STABILITY, MAX_STABILITY)
    } else {
        MIN_STABILITY
    }
}

/// Stamp `last_reviewed`/`due` onto a stability and difficulty pair.
pub fn with_schedule(
    stability: f64,
    difficulty: f64,
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
) -> FsrsState {
    let stability = clamp_stability(stability);
    let difficulty = clamp_difficulty(difficulty);
    let days = interval_days(stability, cfg.desired_retention);
    FsrsState {
        stability,
        difficulty,
        last_reviewed: Some(now),
        due: Some(now + Duration::days(i64::from(days))),
    }
}

/// Apply one explicit review.
pub fn next_state(
    state: &FsrsState,
    rating: FsrsRating,
    now: DateTime<Utc>,
    cfg: &SchedulerConfig,
) -> FsrsState {
    let w = &cfg.fsrs_weights;
    let grade = f64::from(rating as u8);

    if is_unreviewed(state) {
        let stability = clamp_stability(w[rating as usize - 1]);
        let difficulty = clamp_difficulty(initial_difficulty(w, grade));
        return with_schedule(stability, difficulty, now, cfg);
    }

    let s = clamp_stability(state.stability);
    let d = clamp_difficulty(state.difficulty);
    let r = retrievability(state, now);

    let damped = d + (-w[6] * (grade - 3.0)) * (10.0 - d) / 9.0;
    let difficulty = clamp_difficulty(w[7] * initial_difficulty(w, 4.0) + (1.0 - w[7]) * damped);

    let stability = match rating {
        FsrsRating::Again => {
            let lapse =
                w[11] * d.powf(-w[12]) * ((s + 1.0).powf(w[13]) - 1.0) * (w[14] * (1.0 - r)).exp();
            lapse.min(s)
        }
        FsrsRating::Hard | FsrsRating::Good | FsrsRating::Easy => {
            let hard_penalty = if rating == FsrsRating::Hard {
                w[15]
            } else {
                1.0
            };
            let easy_bonus = if rating == FsrsRating::Easy {
                w[16]
            } else {
                1.0
            };
            s * (1.0
                + w[8].exp()
                    * (11.0 - d)
                    * s.powf(-w[9])
                    * ((w[10] * (1.0 - r)).exp() - 1.0)
                    * hard_penalty
                    * easy_bonus)
        }
    };

    with_schedule(clamp_stability(stability), difficulty, now, cfg)
}
