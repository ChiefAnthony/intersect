use intersect_domain::TestSpec;
use rune::{Cx, Span, col, rich};
use rune_kit::{Kit, TextArea};

use super::teach_back::{CardParts, answer_card, bullet, loading, section_label, status_items};
use crate::app::{SurfaceDraft, UiAppState};
use crate::components::ds::{CodeBlock, QuietButton};
use crate::components::markdown_view::{markdown_title, markdown_view};
use crate::components::shell::SurfaceLayout;
use crate::theme::{self, layout};

/// Used when the exercise prompt carries no heading of its own.
const DEFAULT_TITLE: &str = "Sandbox exercise";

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
        return loading(s, "sandbox-loading");
    };

    let invalid = s.validation_error.is_some() && artifact_draft.text.trim().is_empty();

    let (heading, prompt) = markdown_title(exercise_prompt);

    let mut body = col()
        .key("sandbox-content")
        .w_full()
        .gap(layout::SPACE_6)
        .child(markdown_view(&prompt, k).key("sandbox-prompt"));

    if !test_specs.is_empty() {
        let mut specs = col()
            .key("sandbox-test-specs")
            .w_full()
            .gap(layout::SPACE_2);
        for spec in test_specs {
            specs = specs.child(bullet(spec_line(spec, k), k));
        }
        body = body.child(
            col()
                .w_full()
                .gap(layout::SPACE_3)
                .child(section_label("Your code should pass", k))
                .child(specs),
        );
    }

    if let Some(output) = last_runner_output {
        body = body.child(
            col()
                .key("sandbox-runner-output")
                .w_full()
                .gap(layout::SPACE_3)
                .child(section_label("Test output", k))
                .child(
                    CodeBlock::new(output)
                        .key_prefix("sandbox-runner-line")
                        .build(k),
                ),
        );
    }

    let editor = TextArea::new(artifact_draft)
        .label("Sandbox artifact editor")
        .placeholder("Write your implementation here…")
        .plain()
        .width(None)
        .rows(7)
        .auto_grow(6, 8)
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
        .key("sandbox-artifact-editor");

    let run_tests = QuietButton::new("Run tests")
        .shortcut("cmd+shift+enter")
        .disabled(disabled)
        .on_press(|st: &mut UiAppState| st.run_sandbox_tests())
        .build(k)
        .key("btn-run-tests");

    SurfaceLayout {
        title: Some(heading.unwrap_or_else(|| DEFAULT_TITLE.to_owned())),
        status: status_items(s, Some(display_language(language))),
        status_right: None,
        body,
        card: Some(answer_card(
            CardParts {
                prefix: "sandbox",
                submit_key: "btn-submit-sandbox",
                label: "Your implementation",
                head_right: Some(run_tests),
                fields: editor,
                confidence_pct: *confidence_pct,
                disabled,
            },
            s,
            k,
        )),
        wide: false,
    }
}

/// A test spec as one wrapping line: the name in code style, then its description.
fn spec_line(spec: &TestSpec, k: &Kit) -> rune::El {
    let style = theme::lesson_body_style(k);
    let name_len = spec.name.len();
    rich(
        format!("{} — {}", spec.name, spec.description),
        vec![
            Span::new(0, name_len)
                .mono()
                .size(style.size * theme::CODE_INLINE_SCALE)
                .color(theme::ink_body()),
        ],
    )
    .w_full()
    .font(style)
    .color(theme::ink_secondary())
}

/// The language as a status-line word: "rust" reads "Rust".
fn display_language(language: &str) -> String {
    let mut chars = language.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}
