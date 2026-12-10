use intersect_domain::TestSpec;
use rune::{Align, Cx, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::confidence::confidence_slider;
use crate::components::markdown_view::markdown_view;
use crate::components::shell::SurfaceLayout;
use crate::theme;

#[allow(clippy::too_many_arguments)]
pub fn view_sandbox_exercise(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    _starter_artifact: &str,
    language: &str,
    exercise_prompt: &str,
    test_specs: &[TestSpec],
    last_runner_output: Option<&str>,
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let SurfaceDraft::SandboxExercise {
        artifact_draft,
        confidence_pct,
    } = &s.draft
    else {
        return SurfaceLayout::legacy(
            s,
            col().key("sandbox-loading").w_full().grow(1.0).min_h(0.0),
        );
    };

    let invalid = s.validation_error.is_some() && artifact_draft.text.trim().is_empty();

    let mut content = col()
        .key("sandbox-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(theme::layout::SECTION_GAP);

    // Header + Prompt
    content = content.child(
        col()
            .key("sandbox-prompt-card")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(10.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(1.0, theme::border_subtle())
            .child(
                row()
                    .w_full()
                    .gap(10.0)
                    .center_y()
                    .child(
                        text("Sandbox Exercise")
                            .font(theme::title_style(k))
                            .color(theme::text_primary()),
                    )
                    .child(
                        row()
                            .key("sandbox-language-badge")
                            .px(8.0)
                            .py(3.0)
                            .radius(6.0)
                            .fill(theme::elevated_bg())
                            .child(
                                text(language)
                                    .font(theme::mono_style(k))
                                    .color(theme::accent_color()),
                            ),
                    ),
            )
            .child(markdown_view(exercise_prompt, k)),
    );

    // Test specifications checklist
    if !test_specs.is_empty() {
        let mut specs_card = col()
            .key("sandbox-test-specs")
            .w_full()
            .padding(14.0)
            .gap(8.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::code_bg())
            .border(1.0, theme::border_subtle())
            .child(
                text("TEST SPECIFICATIONS")
                    .font(theme::caption_style(k))
                    .color(theme::text_secondary()),
            );
        for spec in test_specs {
            specs_card = specs_card.child(
                row()
                    .w_full()
                    .gap(10.0)
                    .child(
                        text(&spec.name)
                            .font(theme::mono_style(k))
                            .color(theme::accent_color()),
                    )
                    .child(
                        text(&spec.description)
                            .grow(1.0)
                            .font(theme::body_style(k))
                            .color(theme::text_secondary()),
                    ),
            );
        }
        content = content.child(specs_card);
    }

    // Artifact editor
    content = content.child(
        col()
            .key("sandbox-editor-section")
            .w_full()
            .gap(6.0)
            .child(
                text("Artifact Implementation")
                    .font(theme::caption_style(k))
                    .color(theme::text_primary()),
            )
            .child(
                TextArea::new(artifact_draft)
                    .label("Sandbox artifact editor")
                    .placeholder("Write your implementation here…")
                    .width(None)
                    .rows(10)
                    .auto_grow(8, 22)
                    .max_height(400.0)
                    .scroll_bar(true)
                    .line_home_end(true)
                    .invalid(invalid)
                    .disabled(disabled)
                    .on_edit(|st: &mut UiAppState| match &mut st.draft {
                        SurfaceDraft::SandboxExercise { artifact_draft, .. } => artifact_draft,
                        _ => unreachable!("artifact_draft edited outside SandboxExercise"),
                    })
                    .on_change(|st: &mut UiAppState, _| {
                        st.validation_error = None;
                    })
                    .build(k)
                    .key("sandbox-artifact-editor"),
            ),
    );

    // Runner output console
    if let Some(output) = last_runner_output {
        content = content.child(
            col()
                .key("sandbox-runner-output")
                .w_full()
                .padding(14.0)
                .gap(6.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::code_bg())
                .border(1.0, theme::border_subtle())
                .child(
                    text("RUNNER OUTPUT")
                        .font(theme::caption_style(k))
                        .color(theme::success_color()),
                )
                .child(
                    text(output)
                        .w_full()
                        .font(theme::mono_style(k))
                        .color(theme::text_primary()),
                ),
        );
    }

    if let Some(err) = &s.validation_error {
        content = content.child(
            text(err)
                .key("sandbox-validation-error")
                .font(theme::caption_style(k))
                .color(theme::danger_color()),
        );
    }

    // Confidence + Run Tests / Submit Final actions
    content = content.child(
        row()
            .key("sandbox-actions")
            .w_full()
            .gap(12.0)
            .center_y()
            .child(confidence_slider(
                "sandbox-confidence",
                *confidence_pct,
                disabled,
                theme::layout::CONFIDENCE_WIDTH,
                k,
            ))
            .child(spacer())
            .child(
                Button::new("Run Tests")
                    .variant(ButtonVariant::Outline)
                    .control_size(ControlSize::Regular)
                    .shortcut("cmd+shift+enter")
                    .show_shortcut()
                    .disabled(disabled)
                    .on_press(|st: &mut UiAppState| st.run_sandbox_tests())
                    .build(k)
                    .key("btn-run-tests"),
            )
            .child(
                Button::new("Submit Final")
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Large)
                    .shortcut("cmd+enter")
                    .show_shortcut()
                    .disabled(disabled)
                    .on_press(|st: &mut UiAppState| st.submit_active_surface())
                    .build(k)
                    .key("btn-submit-sandbox"),
            ),
    );

    SurfaceLayout::legacy(
        s,
        col()
            .key("sandbox-exercise-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
}
