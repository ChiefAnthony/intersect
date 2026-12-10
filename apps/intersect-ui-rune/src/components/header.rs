use intersect_domain::{
    Command, DifficultyBias, DifficultyDirection, SemanticSurface, SessionStage, TrackPhase,
};
use rune::{El, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use crate::app::UiAppState;
use crate::theme;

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

fn pill(label: impl Into<String>, bg: rune::Color, fg: rune::Color, k: &Kit) -> El {
    row()
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .fill(bg)
        .child(text(label).font(theme::caption_style(k)).color(fg))
}

/// Leading padding that keeps header content clear of the macOS traffic lights, which the
/// window draws over the content (`titlebar_inset` is 0 where nothing is drawn there).
fn leading_inset(titlebar_inset: f32) -> f32 {
    if titlebar_inset > 0.0 {
        titlebar_inset + theme::layout::TITLEBAR_CLEARANCE
    } else {
        HEADER_PADDING_X
    }
}

const HEADER_PADDING_X: f32 = 20.0;

/// Persistent top workspace header rendering topic, phase, stage, stealth-safe
/// `visible_focus` verbatim, difficulty controls, Skill Map toggle, and Pause control.
/// It doubles as the window's titlebar: it drags the window and starts past the traffic lights.
pub fn workspace_header(state: &UiAppState, k: &Kit, titlebar_inset: f32) -> El {
    let leading = leading_inset(titlebar_inset);
    let Some(view) = &state.active_view else {
        return row()
            .key("workspace-header")
            .w_full()
            .h(theme::layout::HEADER_HEIGHT)
            .pl(leading)
            .pr(HEADER_PADDING_X)
            .center_y()
            .window_drag()
            .fill(theme::panel_bg())
            .child(
                text("Intersect")
                    .font(theme::heading_style(k))
                    .color(theme::text_primary()),
            );
    };

    let h = &view.header;
    let topic_text = h
        .topic_id
        .as_ref()
        .map(|t| t.as_str().to_owned())
        .unwrap_or_else(|| "Intersect".to_owned());

    let mut left = row()
        .gap(10.0)
        .center_y()
        .child(
            text(topic_text)
                .key("header-topic")
                .font(theme::heading_style(k))
                .color(theme::text_primary()),
        )
        .child(pill(
            phase_label(h.phase),
            theme::elevated_bg(),
            theme::text_secondary(),
            k,
        ))
        .child(pill(
            stage_label(h.stage),
            theme::elevated_bg(),
            theme::accent_color(),
            k,
        ));

    // Render stealth-safe `visible_focus` verbatim (never substitute hidden subskill).
    if let Some(focus) = &h.visible_focus {
        left = left.child(
            pill(
                format!("Focus: {}", focus.as_str()),
                theme::elevated_bg(),
                theme::text_primary(),
                k,
            )
            .key("header-focus"),
        );
    }

    let on_skill_map = matches!(view.surface, SemanticSurface::SkillMapSurface { .. });
    let can_toggle_map = state.can_toggle_skill_map();
    let difficulty_disabled = h.paused;

    let diff_color = match h.difficulty {
        DifficultyBias::Easier => theme::success_color(),
        DifficultyBias::Standard => theme::text_secondary(),
        DifficultyBias::Harder => theme::warning_color(),
    };

    let mut right = row().gap(6.0).center_y();

    // Difficulty only exists during a study block; the engine rejects it elsewhere.
    if state.can_adjust_difficulty() {
        right = right
            .child(
                Button::new("-")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .help("Easier (Cmd+[)")
                    .disabled(difficulty_disabled)
                    .on_press(|s: &mut UiAppState| {
                        s.dispatch_command(Command::SetDifficulty {
                            direction: DifficultyDirection::Easier,
                        });
                    })
                    .build(k)
                    .key("btn-difficulty-easier"),
            )
            .child(
                pill(
                    difficulty_label(h.difficulty),
                    theme::elevated_bg(),
                    diff_color,
                    k,
                )
                .key("header-difficulty"),
            )
            .child(
                Button::new("+")
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .help("Harder (Cmd+])")
                    .disabled(difficulty_disabled)
                    .on_press(|s: &mut UiAppState| {
                        s.dispatch_command(Command::SetDifficulty {
                            direction: DifficultyDirection::Harder,
                        });
                    })
                    .build(k)
                    .key("btn-difficulty-harder"),
            );
    }

    if can_toggle_map {
        right = right.child(
            Button::new(if on_skill_map { "Study" } else { "Skill Map" })
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Small)
                .shortcut("cmd+m")
                .disabled(h.paused)
                .on_press(move |s: &mut UiAppState| {
                    if on_skill_map {
                        s.dispatch_command(Command::ReturnToStudy);
                    } else {
                        s.dispatch_command(Command::ShowProgress);
                    }
                })
                .build(k)
                .key("btn-toggle-skill-map"),
        );
    }

    right = right.child(
        Button::new("Study Desk")
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .shortcut("cmd+l")
            .disabled(state.launcher.binding)
            .on_press(|s: &mut UiAppState| s.return_to_launcher())
            .build(k)
            .key("btn-study-desk"),
    );

    if state.can_pause() {
        right = right.child(
            Button::new(if h.paused { "Resume" } else { "Pause" })
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .shortcut("cmd+shift+p")
                .on_press(|s: &mut UiAppState| {
                    if s.is_paused() {
                        s.dispatch_command(Command::ResumeSession);
                    } else {
                        s.dispatch_command(Command::PauseSession);
                    }
                })
                .build(k)
                .key("btn-toggle-pause"),
        );
    }

    row()
        .key("workspace-header")
        .w_full()
        .h(theme::layout::HEADER_HEIGHT)
        .pl(leading)
        .pr(HEADER_PADDING_X)
        .gap(12.0)
        .center_y()
        .window_drag()
        .fill(theme::panel_bg())
        .child(left)
        .child(spacer())
        .child(right)
}
