//! The window shell: the glass sidebar beside a scrolling lesson column, with the answer card
//! floating over the column's end. Every surface hands the shell a [`SurfaceLayout`].

use intersect_domain::{
    Command, DifficultyBias, DifficultyDirection, SessionStage, TrackPhase, TurnFeedback,
    VerdictKind,
};
use rune::{Align, Color, El, ScrollSpec, col, el, row, spacer, text};
use rune_kit::{Kit, Spinner};

use super::ds::{self, QuietButton, Severity};
use super::markdown_view::inline_markdown;
use super::{overlays, sidebar};
use crate::app::UiAppState;
use crate::theme::{self, layout};

/// What a surface contributes to the shell. The shell draws the title, the status line, the
/// active notice and the body in the lesson column, and the card floating over it.
pub struct SurfaceLayout {
    /// The lesson title; `None` when the surface draws its own heading.
    pub title: Option<String>,
    /// Status-line items, joined by " · ".
    pub status: Vec<String>,
    /// An element at the right end of the status line, such as the timer.
    pub status_right: Option<El>,
    pub body: El,
    /// Content for the floating glass answer card.
    pub card: Option<El>,
    /// Skill Map and Study Desk may use the wider column.
    pub wide: bool,
}

impl SurfaceLayout {
    pub fn wide(mut self) -> Self {
        self.wide = true;
        self
    }
}

pub(crate) fn phase_label(phase: TrackPhase) -> &'static str {
    match phase {
        TrackPhase::IntentGuard => "Intent",
        TrackPhase::CurriculumMapping => "Mapping",
        TrackPhase::Diagnostic => "Diagnostic",
        TrackPhase::PlacementReview => "Placement review",
        TrackPhase::DeepStudySession => "Deep study",
        TrackPhase::FinalAssessment => "Final assessment",
        TrackPhase::Completed => "Completed",
        TrackPhase::Review => "Review",
    }
}

pub(crate) fn stage_label(stage: SessionStage) -> &'static str {
    match stage {
        SessionStage::ColdRecall => "Cold recall",
        SessionStage::FrontierClimb => "Frontier climb",
        SessionStage::CompressedSynthesis => "Synthesis",
        SessionStage::Debrief => "Debrief",
    }
}

fn difficulty_label(diff: DifficultyBias) -> &'static str {
    match diff {
        DifficultyBias::Easier => "Easier",
        DifficultyBias::Standard => "Standard",
        DifficultyBias::Harder => "Harder",
    }
}

/// Specific calm feedback for phases where the daemon is evaluating an answer.
pub fn evaluating_label(phase: TrackPhase) -> Option<&'static str> {
    match phase {
        TrackPhase::Diagnostic => Some("Evaluating your diagnostic answer…"),
        TrackPhase::FinalAssessment => Some("Scoring your final assessment…"),
        _ => None,
    }
}

/// The one notice under the status line, most severe first: protocol mismatch, daemon not
/// reachable, failed step, unsent answer, error. Thinking has its own pill (`thinking_pill`).
fn active_notice(state: &UiAppState, k: &Kit) -> Option<El> {
    if let Some(mismatch) = state.protocol_mismatch {
        return Some(
            ds::notice(
                Severity::Danger,
                "Protocol mismatch.",
                &format!(
                    "This app speaks protocol v{}; the daemon speaks v{}. Update Intersect to continue.",
                    mismatch.client_version, mismatch.server_version
                ),
                k,
            )
            .key("protocol-mismatch-banner"),
        );
    }
    if state.active_view.is_some() && !state.transport_ready() {
        return Some(
            ds::notice(
                Severity::Warning,
                &state.connection.label(),
                "Your draft is kept.",
                k,
            )
            .key("connection-strip"),
        );
    }
    if let Some(error) = &state.session_error {
        let retry = QuietButton::new("Retry")
            .disabled(state.launcher.binding)
            .on_press(|s: &mut UiAppState| s.retry_session())
            .build(k)
            .key("btn-retry-session");
        let detail = match &state.last_error {
            Some(refused) => format!("{error} {refused}"),
            None => error.clone(),
        };
        return Some(
            row()
                .key("session-error")
                .w_full()
                .gap(layout::SPACE_3)
                .center_y()
                .child(col().grow(1.0).min_w(0.0).child(ds::notice(
                    Severity::Danger,
                    "The tutor could not continue.",
                    &detail,
                    k,
                )))
                .child(retry),
        );
    }
    if let Some(note) = &state.unsent_answer {
        let dismiss = QuietButton::new("Dismiss")
            .on_press(|s: &mut UiAppState| s.dismiss_unsent_answer())
            .build(k)
            .key("btn-dismiss-unsent");
        return Some(
            row()
                .key("unsent-answer-note")
                .w_full()
                .gap(layout::SPACE_3)
                .items_start()
                .child(col().grow(1.0).min_w(0.0).child(ds::notice(
                    Severity::Warning,
                    "Unsent answer.",
                    &note.text,
                    k,
                )))
                .child(dismiss),
        );
    }
    if let Some(err) = &state.last_error {
        return Some(ds::notice(Severity::Danger, err, "", k).key("status-error"));
    }
    None
}

/// What the tutor is doing, while a model is working on this session.
pub fn thinking_label(state: &UiAppState) -> Option<&'static str> {
    let view = state.active_view.as_ref()?;
    if !state.session_busy || !state.transport_ready() || state.session_error.is_some() {
        return None;
    }
    Some(match view.header.phase {
        TrackPhase::CurriculumMapping => "Mapping your topic…",
        phase => evaluating_label(phase).unwrap_or("Tutor is thinking…"),
    })
}

/// The time shown beside the thinking label, once the wait is long enough to wonder about.
pub fn thinking_time(secs: u64) -> Option<String> {
    (secs >= 3).then(|| format!("{}:{:02}", secs / 60, secs % 60))
}

/// The floating pill that says a model is working: it stays in view however far the lesson
/// is scrolled.
fn thinking_pill(state: &UiAppState, k: &Kit) -> Option<El> {
    let label = thinking_label(state)?;
    let font = theme::ui_medium_style(k);
    let mut line = row()
        .h(layout::SPACE_8 + layout::SPACE_1)
        .px(layout::SPACE_4)
        .gap(layout::SPACE_2)
        .center_y()
        .child(
            Spinner::new()
                .size(layout::SPACE_4)
                .color(theme::ink_strong())
                .build(k)
                .a11y_hidden(),
        )
        .child(
            text(label)
                .font(font)
                .color(theme::ink_strong())
                .a11y_hidden(),
        );
    if let Some(time) = thinking_time(state.busy_secs) {
        line = line.child(
            text(time)
                .font(font)
                .color(theme::ink_muted())
                .a11y_hidden(),
        );
    }
    Some(
        ds::glass_card()
            .key("thinking-pill")
            .role("status")
            .label(label)
            .radius(layout::RADIUS_FULL)
            .child(line),
    )
}

/// The status line. With the sidebar's Difficulty controls on during a study block, the
/// difficulty word and its quiet − and + buttons follow the items.
fn status_row(state: &UiAppState, items: &[String], right: Option<El>, k: &Kit) -> El {
    let Some(view) = state
        .active_view
        .as_ref()
        .filter(|_| state.difficulty_controls && state.can_adjust_difficulty())
    else {
        return ds::status_line(items, right, k);
    };
    let disabled = view.header.paused;
    let font = theme::status_line_style(k);
    let mut line = row()
        .w_full()
        .gap(layout::SPACE_1)
        .center_y()
        .child(
            text(format!("{} ·", items.join(" · ")))
                .font(font)
                .color(theme::ink_muted()),
        )
        .child(
            QuietButton::new("−")
                .disabled(disabled)
                .on_press(|s: &mut UiAppState| {
                    s.dispatch_command(Command::SetDifficulty {
                        direction: DifficultyDirection::Easier,
                    });
                })
                .build(k)
                .help("Easier (⌘[)")
                .key("btn-difficulty-easier"),
        )
        .child(
            text(difficulty_label(view.header.difficulty))
                .key("header-difficulty")
                .font(font)
                .color(theme::ink_secondary()),
        )
        .child(
            QuietButton::new("+")
                .disabled(disabled)
                .on_press(|s: &mut UiAppState| {
                    s.dispatch_command(Command::SetDifficulty {
                        direction: DifficultyDirection::Harder,
                    });
                })
                .build(k)
                .help("Harder (⌘])")
                .key("btn-difficulty-harder"),
        )
        .child(spacer());
    if let Some(right) = right {
        line = line.child(right);
    }
    line
}

/// The verdict line under the status line: a calm dot plus the verdict word and the tutor's
/// gap line. Correct stays muted; partial and vague warn; incorrect uses the danger token.
fn feedback_line(feedback: &TurnFeedback, k: &Kit) -> El {
    const DOT: f32 = 6.0;
    let (verdict, color): (&str, Color) = match feedback.verdict {
        VerdictKind::Correct => ("Correct", theme::ink_muted()),
        VerdictKind::Partial => ("Partial", theme::warning_color()),
        VerdictKind::Vague => ("Vague", theme::warning_color()),
        VerdictKind::Incorrect => ("Incorrect", theme::danger_color()),
    };
    let font = theme::ui_small_style(k);
    let content = format!("{verdict}. {}", feedback.summary);
    let words = row()
        .grow(1.0)
        .min_w(0.0)
        .gap(layout::SPACE_2)
        .items_start()
        .child(
            text(format!("{verdict}."))
                .font(font)
                .color(color)
                .a11y_hidden(),
        )
        .child(col().grow(1.0).min_w(0.0).child(inline_markdown(
            &feedback.summary,
            font,
            theme::ink_body(),
            k,
        )));
    let dot = el()
        .size(DOT, DOT)
        .radius(layout::RADIUS_FULL)
        .fill(color)
        .mt((font.line_height - DOT) / 2.0)
        .a11y_hidden();
    row()
        .key("turn-feedback")
        .role("status")
        .label(content)
        .w_full()
        .gap(layout::SPACE_2)
        .items_start()
        .child(dot)
        .child(words)
}

/// Leading space that keeps content clear of the macOS traffic lights, which the window draws
/// over the content (`titlebar_inset` is 0 where nothing is drawn there).
pub(crate) fn leading_inset(titlebar_inset: f32) -> f32 {
    if titlebar_inset > 0.0 {
        titlebar_inset + layout::TITLEBAR_CLEARANCE
    } else {
        layout::SPACE_4
    }
}

/// The lesson column: title, status line, notice and body in a vertically scrolling column
/// no wider than the content width, with the answer card floating over its end.
fn main_area(state: &UiAppState, surface: SurfaceLayout, k: &Kit, titlebar_inset: f32) -> El {
    let SurfaceLayout {
        title,
        status,
        status_right,
        body,
        card,
        wide,
    } = surface;
    let width = if wide {
        layout::MAX_SURFACE_WIDTH
    } else {
        layout::CONTENT_WIDTH
    };

    let mut heading = col().key("lesson-heading").w_full().gap(layout::SPACE_2);
    if let Some(title) = title {
        heading = heading.child(
            text(title)
                .key("lesson-title")
                .w_full()
                .wrap()
                .font(theme::lesson_title_style(k))
                .color(theme::ink_strong()),
        );
    }
    if !status.is_empty() || status_right.is_some() {
        heading = heading.child(status_row(state, &status, status_right, k));
    }

    let mut column = col()
        .key("lesson-column")
        .w_full()
        .max_w(width)
        .self_center()
        .gap(layout::SPACE_4)
        .child(heading);
    if let Some(notice) = active_notice(state, k) {
        column = column.child(notice);
    }
    if let Some(feedback) = state
        .active_view
        .as_ref()
        .and_then(|view| view.last_feedback.as_ref())
    {
        column = column.child(feedback_line(feedback, k));
    }
    column = column.child(body);

    let bottom = if card.is_some() {
        layout::CARD_HEIGHT_ESTIMATE + layout::SPACE_6
    } else {
        layout::SPACE_12
    } + if thinking_label(state).is_some() {
        layout::SPACE_12
    } else {
        0.0
    };
    // The room under the column is a real child, not padding: a scroll container's bottom
    // padding does not extend how far it scrolls, so the card would cover the last rows.
    let scroller = col()
        .key("surface-viewport")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .align(Align::Center)
        .pt(layout::SPACE_12)
        .px(layout::SPACE_6)
        .child(column)
        .child(el().key("surface-end-room").w_full().h(bottom));

    let mut area = col()
        .key("main-area")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme::surface())
        .child(scroller);

    let pill = thinking_pill(state, k);
    if card.is_some() || pill.is_some() {
        let mut dock = col()
            .key("answer-card-dock")
            .pin(Some(0.0), None, Some(0.0), Some(layout::SPACE_6))
            .px(layout::SPACE_6)
            .gap(layout::SPACE_3)
            .items_center();
        if let Some(pill) = pill {
            dock = dock.child(pill);
        }
        if let Some(card) = card {
            dock = dock.child(
                ds::glass_card()
                    .key("answer-card")
                    .w_full()
                    .max_w(layout::CARD_WIDTH)
                    .px(layout::SPACE_5)
                    .py(layout::SPACE_4)
                    .child(card),
            );
        }
        area = area.child(dock);
    }

    if state.shows_launcher() {
        // Files dropped anywhere on the Study Desk become sources.
        area = area
            .on_drop_files(|s: &mut UiAppState, files, _| s.files_dropped(files))
            .on_drop_hover(|s: &mut UiAppState, over, _| s.set_drop_hover(over));
    }
    if !state.sidebar_open {
        area = area.child(sidebar::floating_toggle(k, titlebar_inset));
    }
    area
}

/// The whole window: the sidebar (unless collapsed), the main area, and the pause and
/// shortcut overlays over both.
pub fn workspace(state: &UiAppState, surface: SurfaceLayout, k: &Kit, titlebar_inset: f32) -> El {
    let mut shell = row()
        .key("workspace-shell")
        .w_full()
        .h_full()
        .min_h(0.0)
        .fill(theme::window_bg());
    if state.sidebar_open {
        shell = shell.child(sidebar::sidebar(state, k, titlebar_inset));
    }
    shell = shell.child(main_area(state, surface, k, titlebar_inset));

    if state.is_paused() {
        shell = shell.child(overlays::pause_overlay(k));
    }
    if state.settings.open {
        shell = shell.child(overlays::settings_overlay(state, k));
    }
    if let Some(removal) = overlays::removal_overlay(state, k) {
        shell = shell.child(removal);
    }
    if state.show_shortcut_help {
        shell = shell.child(overlays::shortcut_help_overlay(state, k));
    }
    shell
}
