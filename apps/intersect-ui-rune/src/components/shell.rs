//! The window shell: the glass sidebar beside a scrolling lesson column, with the answer card
//! floating over the column's end. Every surface hands the shell a [`SurfaceLayout`].

use intersect_domain::{Command, DifficultyBias, DifficultyDirection, SessionStage, TrackPhase};
use rune::{Align, El, ScrollSpec, col, row, spacer, text};
use rune_kit::Kit;

use super::ds::{self, QuietButton, Severity};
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
    /// A surface's existing content as the body: no title, no card, the status line from the
    /// workspace header (phase, stage, focus).
    pub fn legacy(state: &UiAppState, body: El) -> Self {
        Self {
            title: None,
            status: header_status(state),
            status_right: None,
            // These bodies scroll themselves; give them a definite height so they do not
            // collapse inside the shell's scrolling column. Screens drop this as they move
            // onto the shell (no own scroll or padding) and build `SurfaceLayout` directly.
            body: col()
                .key("legacy-body")
                .w_full()
                .h(layout::LEGACY_BODY_HEIGHT)
                .child(body),
            card: None,
            wide: false,
        }
    }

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
        TrackPhase::PlacementReview => "Placement Review",
        TrackPhase::DeepStudySession => "Deep Study",
        TrackPhase::FinalAssessment => "Final Assessment",
        TrackPhase::Completed => "Completed",
        TrackPhase::Review => "Review",
    }
}

pub(crate) fn stage_label(stage: SessionStage) -> &'static str {
    match stage {
        SessionStage::ColdRecall => "Cold Recall",
        SessionStage::FrontierClimb => "Frontier Climb",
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

/// Phase, stage and the stealth-safe `visible_focus` verbatim (never a substituted hidden
/// subskill), as status-line items. Empty with no session open.
pub fn header_status(state: &UiAppState) -> Vec<String> {
    let Some(view) = &state.active_view else {
        return Vec::new();
    };
    let h = &view.header;
    let mut items = vec![
        phase_label(h.phase).to_owned(),
        stage_label(h.stage).to_owned(),
    ];
    if let Some(focus) = &h.visible_focus {
        items.push(format!("Focus: {}", focus.as_str()));
    }
    items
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
/// reachable, unsent answer, error, evaluating, tutor thinking.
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
    if state.session_busy {
        if let Some(view) = &state.active_view
            && let Some(label) = evaluating_label(view.header.phase)
        {
            return Some(
                ds::notice_busy(&format!("{label} Your draft is kept."), k).key("evaluating-strip"),
            );
        }
        return Some(ds::notice_busy("Tutor is thinking…", k).key("status-awaiting"));
    }
    None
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
    column = column.child(body);

    let bottom = if card.is_some() {
        layout::CARD_HEIGHT_ESTIMATE + layout::SPACE_6
    } else {
        layout::SPACE_12
    };
    let scroller = col()
        .key("surface-viewport")
        .w_full()
        .h_full()
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .align(Align::Center)
        .pt(layout::SPACE_12)
        .pb(bottom)
        .px(layout::SPACE_6)
        .child(column);

    let mut area = col()
        .key("main-area")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(theme::surface())
        .child(scroller);

    if let Some(card) = card {
        area = area.child(
            col()
                .key("answer-card-dock")
                .pin(Some(0.0), None, Some(0.0), Some(layout::SPACE_6))
                .px(layout::SPACE_6)
                .items_center()
                .child(
                    ds::glass_card()
                        .key("answer-card")
                        .w_full()
                        .max_w(layout::CARD_WIDTH)
                        .px(layout::SPACE_5)
                        .py(layout::SPACE_4)
                        .child(card),
                ),
        );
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
    if state.show_shortcut_help {
        shell = shell.child(overlays::shortcut_help_overlay(state, k));
    }
    shell
}
