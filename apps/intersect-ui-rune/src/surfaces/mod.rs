pub mod debrief;
pub mod desk_library;
pub mod excerpt_interrogation;
pub mod flaw_spotter;
pub mod intent_guard;
pub mod launcher;
pub mod prompt_reason;
pub mod sandbox_exercise;
pub mod skill_map;
pub mod teach_back;
pub mod transition;

use intersect_domain::{SemanticSurface, TrackPhase};
use rune::Cx;
use rune_kit::Kit;

use crate::app::UiAppState;
use crate::components::shell::SurfaceLayout;
use crate::theme::layout;

/// The answer card's inner width: `CARD_WIDTH` at most, and narrower where the window leaves
/// less room beside the sidebar.
pub(super) fn card_inner_width(s: &UiAppState, cx: &Cx<UiAppState>) -> f32 {
    let (window, _) = cx.window_size();
    let sidebar = if s.sidebar_open {
        layout::SIDEBAR_WIDTH
    } else {
        0.0
    };
    let dock = (window - sidebar - 2.0 * layout::SPACE_6).max(0.0);
    dock.min(layout::CARD_WIDTH) - 2.0 * layout::SPACE_5
}

/// Exhaustive single-surface projection (never a scrolling chat log).
pub fn view_surface(s: &UiAppState, k: &Kit, cx: &mut Cx<UiAppState>) -> SurfaceLayout {
    let Some(view) = &s.active_view else {
        return launcher::view_launcher(s, k, cx);
    };

    if view.header.phase == TrackPhase::IntentGuard
        && let SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } = &view.surface
    {
        return intent_guard::view_intent_guard(s, k, cx, prompt_markdown);
    }

    if view.header.phase == TrackPhase::CurriculumMapping
        && let SemanticSurface::PromptAndReasonSurface {
            prompt_markdown, ..
        } = &view.surface
    {
        return transition::view_mapping(s, k, cx, prompt_markdown);
    }

    match &view.surface {
        SemanticSurface::PromptAndReasonSurface {
            prompt_markdown,
            scaffold_card,
            explanation_card,
            timer_seconds,
            hint_locked,
        } => prompt_reason::view_prompt_reason(
            s,
            k,
            cx,
            prompt_markdown,
            scaffold_card.as_deref(),
            explanation_card.as_deref(),
            *timer_seconds,
            *hint_locked,
        ),
        SemanticSurface::FlawSpotterSurface {
            numbered_artifact,
            language_or_domain,
            prompt_question,
        } => flaw_spotter::view_flaw_spotter(
            s,
            k,
            cx,
            numbered_artifact,
            language_or_domain,
            prompt_question,
        ),
        SemanticSurface::TeachBackSurface {
            target_concept,
            evaluation_criteria,
        } => teach_back::view_teach_back(s, k, cx, target_concept, evaluation_criteria),
        SemanticSurface::SkillMapSurface {
            nodes,
            edges,
            proposed_focus,
            placement_review,
        } => skill_map::view_skill_map(
            s,
            k,
            cx,
            nodes,
            edges,
            proposed_focus.as_ref(),
            *placement_review,
        ),
        SemanticSurface::SessionDebriefSurface {
            debrief,
            track_completed,
        } => debrief::view_debrief(s, k, cx, debrief, *track_completed),
        SemanticSurface::SandboxExerciseSurface {
            starter_artifact,
            language,
            exercise_prompt,
            test_specs,
            last_runner_output,
        } => sandbox_exercise::view_sandbox_exercise(
            s,
            k,
            cx,
            starter_artifact,
            language,
            exercise_prompt,
            test_specs,
            last_runner_output.as_deref(),
        ),
        SemanticSurface::ExcerptInterrogationSurface {
            source_id,
            citation,
            excerpt_markdown,
            highlighted_anchor,
            question,
        } => excerpt_interrogation::view_excerpt_interrogation(
            s,
            k,
            cx,
            source_id,
            citation,
            excerpt_markdown,
            highlighted_anchor,
            question,
        ),
    }
}
