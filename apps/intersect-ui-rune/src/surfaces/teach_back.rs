use rune::{Cx, El, col, el, row, spacer, text};
use rune_kit::{Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::confidence::confidence_slider;
use crate::components::ds::{self, PrimaryButton, Severity};
use crate::components::markdown_view::inline_markdown;
use crate::components::shell::{SurfaceLayout, stage_label};
use crate::theme::{self, layout};

/// Room kept at the end of the card's action row for the Submit button and its glyph.
const SUBMIT_RESERVE: f32 = 7.0 * layout::SPACE_4;
/// The confidence slider fills the answer card's action row up to the Submit button.
pub(super) const CONFIDENCE_FILL: f32 =
    layout::CARD_WIDTH - 2.0 * layout::SPACE_5 - SUBMIT_RESERVE - layout::SPACE_4;

/// Status-line items for an M5 surface: the stage, the visible focus verbatim, then `extra`.
pub(super) fn status_items(s: &UiAppState, extra: Option<String>) -> Vec<String> {
    let mut items = Vec::new();
    if let Some(view) = &s.active_view {
        items.push(stage_label(view.header.stage).to_owned());
        if let Some(focus) = &view.header.visible_focus {
            items.push(focus.as_str().to_owned());
        }
    }
    items.extend(extra);
    items
}

/// The body shown until the surface's draft exists.
pub(super) fn loading(s: &UiAppState, key: &str) -> SurfaceLayout {
    SurfaceLayout {
        title: None,
        status: status_items(s, None),
        status_right: None,
        body: col().key(key).w_full(),
        card: None,
        wide: false,
    }
}

/// A section label: `label` in `ink_muted`, sentence case.
pub(super) fn section_label(label: &str, k: &Kit) -> El {
    text(label)
        .font(theme::label_style(k))
        .color(theme::ink_muted())
}

/// A quiet bullet: an `ink_muted` dot, then `content`, which wraps inside the column.
pub(super) fn bullet(content: El, k: &Kit) -> El {
    row()
        .w_full()
        .gap(layout::SPACE_2)
        .child(
            text("•")
                .font(theme::lesson_body_style(k))
                .color(theme::ink_muted()),
        )
        .child(content.grow(1.0).min_w(0.0))
}

/// The pieces of an answer card; see [`answer_card`].
pub(super) struct CardParts<'a> {
    /// Key prefix for the card's confidence slider, error line and action row.
    pub prefix: &'a str,
    pub submit_key: &'a str,
    /// The head label ("Your answer").
    pub label: &'a str,
    /// An element at the right end of the head row (a quiet action).
    pub head_right: Option<El>,
    pub fields: El,
    pub confidence_pct: u8,
    pub disabled: bool,
}

/// The floating card's content: the label, the fields, a validation error, then under a hairline
/// the confidence slider (filling the row) and the one primary Submit button.
pub(super) fn answer_card(parts: CardParts, s: &UiAppState, k: &Kit) -> El {
    let CardParts {
        prefix,
        submit_key,
        label,
        head_right,
        fields,
        confidence_pct,
        disabled,
    } = parts;

    let mut head = row()
        .w_full()
        .center_y()
        .child(section_label(label, k))
        .child(spacer());
    if let Some(right) = head_right {
        head = head.child(right);
    }

    let mut card = col()
        .w_full()
        .gap(layout::SPACE_3)
        .child(head)
        .child(fields);

    if let Some(err) = &s.validation_error {
        card = card.child(
            ds::notice(Severity::Danger, err, "", k).key(format!("{prefix}-validation-error")),
        );
    }

    card.child(
        el().w_full()
            .h(layout::BORDER_WIDTH)
            .fill(theme::line())
            .a11y_hidden(),
    )
    .child(
        row()
            .key(format!("{prefix}-actions"))
            .w_full()
            .gap(layout::SPACE_4)
            .center_y()
            .child(confidence_slider(
                &format!("{prefix}-confidence"),
                confidence_pct,
                disabled,
                CONFIDENCE_FILL,
                k,
            ))
            .child(
                PrimaryButton::new("Submit")
                    .shortcut("cmd+enter")
                    .disabled(disabled)
                    .on_press(|st: &mut UiAppState| st.submit_active_surface())
                    .build(k)
                    .key(submit_key),
            ),
    )
}

pub fn view_teach_back(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    target_concept: &str,
    evaluation_criteria: &[String],
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let SurfaceDraft::TeachBack {
        structured_explanation,
        confidence_pct,
    } = &s.draft
    else {
        return loading(s, "teach-back-loading");
    };

    let invalid = s.validation_error.is_some() && structured_explanation.text.trim().is_empty();

    let mut criteria = col()
        .key("teach-back-criteria")
        .w_full()
        .gap(layout::SPACE_2);
    for criterion in evaluation_criteria {
        criteria = criteria.child(bullet(
            inline_markdown(criterion, theme::lesson_body_style(k), theme::ink_body(), k),
            k,
        ));
    }
    let body = col()
        .key("teach-back-content")
        .w_full()
        .gap(layout::SPACE_3)
        .child(section_label("Your explanation should cover", k))
        .child(criteria);

    let explanation = TextArea::new(structured_explanation)
        .label("Structured explanation")
        .placeholder(
            "Explain this concept from first principles as if teaching a peer, covering each point above…",
        )
        .plain()
        .width(None)
        .rows(5)
        .auto_grow(4, 7)
        .scroll_bar(true)
        .invalid(invalid)
        .disabled(disabled)
        .on_edit(|st: &mut UiAppState| match &mut st.draft {
            SurfaceDraft::TeachBack {
                structured_explanation,
                ..
            } => structured_explanation,
            _ => unreachable!("structured_explanation edited outside TeachBack"),
        })
        .on_change(|st: &mut UiAppState, _| {
            st.validation_error = None;
        })
        .build(k)
        .key("teach-back-explanation");

    SurfaceLayout {
        title: Some(target_concept.to_owned()),
        status: status_items(s, None),
        status_right: None,
        body,
        card: Some(answer_card(
            CardParts {
                prefix: "teach-back",
                submit_key: "btn-submit-teach-back",
                label: "Your explanation",
                head_right: None,
                fields: explanation,
                confidence_pct: *confidence_pct,
                disabled,
            },
            s,
            k,
        )),
        wide: false,
    }
}
