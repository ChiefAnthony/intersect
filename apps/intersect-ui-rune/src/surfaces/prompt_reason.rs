use intersect_domain::{Command, SessionStage, TrackPhase};
use rune::{Cx, El, col, el, row, spacer, text};
use rune_kit::{Kit, TextArea};

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::confidence::confidence_slider;
use crate::components::ds::{self, Chip, PrimaryButton, QuietButton, Severity};
use crate::components::markdown_view::{inline_markdown, markdown_title, markdown_view};
use crate::components::shell::SurfaceLayout;
use crate::theme::{self, layout};

/// Width of the "Confidence" label, the "Just tell me ⇧⌘T" button and the "Submit ⌘↵" button
/// (Inter at their type styles). The slider takes what is left of the card's inner width.
const CONFIDENCE_LABEL_WIDTH: f32 = 72.0;
const QUIET_ACTION_WIDTH: f32 = 148.0;
const PRIMARY_ACTION_WIDTH: f32 = 112.0;
/// Below this the slider's four words would collide, so the confidence control gets a row of
/// its own above the buttons.
const MIN_SLIDER_WIDTH: f32 = 260.0;
/// Narrowest a field may be before the scratchpad stacks above the answer instead of beside it.
const MIN_SPLIT_COLUMN: f32 = layout::SPACE_12 * 5.0;

/// Sentence-case a skill or topic id: `aliasing-and-borrowing` -> `Aliasing and borrowing`.
pub(crate) fn humanise_id(id: &str) -> String {
    let spaced = id.replace(['-', '_'], " ");
    let mut chars = spaced.trim().chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The stage words for the status line, in sentence case: what kind of turn this is, then the
/// visible focus (or, with none, the topic), using the Study Desk's display name where the
/// client has one and the humanised id otherwise.
pub(crate) fn status_items(s: &UiAppState) -> Vec<String> {
    let Some(view) = &s.active_view else {
        return Vec::new();
    };
    let h = &view.header;
    let stage = match h.phase {
        TrackPhase::IntentGuard => "Intent",
        TrackPhase::CurriculumMapping => "Mapping",
        TrackPhase::Diagnostic => "Diagnostic",
        TrackPhase::PlacementReview => "Placement review",
        TrackPhase::FinalAssessment => "Final assessment",
        TrackPhase::Completed => "Completed",
        TrackPhase::Review => "Review",
        TrackPhase::DeepStudySession => match h.stage {
            SessionStage::ColdRecall => "Cold recall",
            SessionStage::FrontierClimb => "Frontier climb",
            SessionStage::CompressedSynthesis => "Synthesis",
            SessionStage::Debrief => "Debrief",
        },
    };
    let mut items = vec![stage.to_owned()];
    if let Some(focus) = &h.visible_focus {
        items.push(humanise_id(focus.as_str()));
    } else if let Some(topic) = &h.topic_id {
        items.push(
            s.launcher
                .topics
                .iter()
                .find(|t| &t.topic_id == topic)
                .map(|t| t.title.clone())
                .unwrap_or_else(|| humanise_id(topic.as_str())),
        );
    }
    items
}

/// The lesson heading and the rest of the prompt. Takes a leading `##` (as the shared helper
/// does) and also a leading `#` or `###`; backticks are dropped because the title is plain text.
fn lesson_title(md: &str) -> (Option<String>, String) {
    let (title, rest) = markdown_title(md);
    if title.is_some() {
        return (title.map(|t| t.replace('`', "")), rest);
    }
    let mut offset = 0;
    for line in md.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let heading = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("# "))
            .map(str::trim)
            .filter(|t| !t.is_empty());
        return match heading {
            Some(t) => (
                Some(t.replace('`', "")),
                md[offset..].trim_start_matches(['\n', '\r']).to_owned(),
            ),
            None => (None, md.to_owned()),
        };
    }
    (None, md.to_owned())
}

/// Splits the closing question off the prompt: the last paragraph, when it is plain prose
/// (no fence, list or heading) ending in `?`. Returns the Markdown before it and the question.
fn split_question(md: &str) -> (&str, Option<&str>) {
    let trimmed = md.trim();
    let (head, last) = match trimmed.rfind("\n\n") {
        Some(at) => (&trimmed[..at], trimmed[at..].trim()),
        None => ("", trimmed),
    };
    let prose = last.lines().all(|line| {
        let line = line.trim_start();
        !(line.starts_with("```")
            || line.starts_with("- ")
            || line.starts_with("* ")
            || line.starts_with('#'))
    });
    let fences = head
        .lines()
        .filter(|line| line.trim_start().starts_with("```"))
        .count();
    if last.ends_with('?') && prose && fences % 2 == 0 {
        (head, Some(last))
    } else {
        (trimmed, None)
    }
}

/// The prompt as lesson prose, with the closing question in `lesson-question` weight.
fn prompt_prose(markdown: &str, k: &Kit) -> El {
    let (head, question) = split_question(markdown);
    let mut prose = col().key("prompt-card").w_full().gap(layout::SPACE_4);
    if !head.trim().is_empty() {
        prose = prose.child(markdown_view(head, k));
    }
    if let Some(question) = question {
        prose = prose.child(inline_markdown(
            question,
            theme::lesson_question_style(k),
            theme::ink_strong(),
            k,
        ));
    }
    prose
}

/// The answer card's inner width: the card is `CARD_WIDTH` at most and narrower where the
/// window leaves less room beside the sidebar.
fn card_inner_width(s: &UiAppState, cx: &Cx<UiAppState>) -> f32 {
    let (window, _) = cx.window_size();
    let sidebar = if s.sidebar_open {
        layout::SIDEBAR_WIDTH
    } else {
        0.0
    };
    let dock = (window - sidebar - 2.0 * layout::SPACE_6).max(0.0);
    dock.min(layout::CARD_WIDTH) - 2.0 * layout::SPACE_5
}

/// The countdown at the status line's right end: plain `ink_muted` text, `warning` at 15s.
fn timer_text(secs: u32, k: &Kit) -> El {
    text(format!("{}:{:02}", secs / 60, secs % 60))
        .key("prompt-timer-badge")
        .font(theme::status_line_style(k))
        .color(if secs <= 15 {
            theme::warning_color()
        } else {
            theme::ink_muted()
        })
}

/// A labelled borderless field for the answer card.
fn field(
    caption: Option<&'static str>,
    area: TextArea,
    key: &'static str,
    section: &'static str,
    k: &Kit,
) -> El {
    let mut column = col().key(section).w_full().min_w(0.0).gap(layout::SPACE_1);
    if let Some(caption) = caption {
        column = column.child(
            text(caption)
                .font(theme::micro_style(k))
                .color(theme::ink_muted()),
        );
    }
    column.child(area.build(k).key(key))
}

#[allow(clippy::too_many_arguments)]
pub fn view_prompt_reason(
    s: &UiAppState,
    k: &Kit,
    cx: &mut Cx<UiAppState>,
    prompt_markdown: &str,
    scaffold_card: Option<&str>,
    explanation_card: Option<&str>,
    _timer_seconds: Option<u32>,
    hint_locked: bool,
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let (title, prompt) = lesson_title(prompt_markdown);
    let status = status_items(s);

    let SurfaceDraft::PromptAndReason {
        scratchpad,
        final_answer,
        confidence_pct,
        timer_remaining_secs,
        ..
    } = &s.draft
    else {
        return SurfaceLayout {
            title,
            status,
            status_right: None,
            body: col()
                .key("prompt-reason-loading")
                .w_full()
                .grow(1.0)
                .min_h(0.0),
            card: None,
            wide: false,
        };
    };

    let answer_invalid = s.validation_error.is_some() && final_answer.text.trim().is_empty();
    let scratchpad_open = s.scratchpad_open;

    // The lesson: explanation, the prompt, then the hint chip and its text.
    let mut body = col()
        .key("prompt-reason-content")
        .w_full()
        .gap(layout::SPACE_4);

    if let Some(explanation) = explanation_card {
        body = body.child(
            col()
                .key("explanation-card")
                .w_full()
                .gap(layout::SPACE_2)
                .child(
                    text("Explanation")
                        .font(theme::label_style(k))
                        .color(theme::ink_muted()),
                )
                .child(markdown_view(explanation, k)),
        );
    }

    body = body.child(prompt_prose(&prompt, k));

    if let Some(scaffold) = scaffold_card {
        let open = s.hint_open;
        let mut hint = col()
            .key("hint-section")
            .w_full()
            .gap(layout::SPACE_2)
            .child(
                row().child(
                    Chip::new(if open { "Hide hint" } else { "Show hint" })
                        .expanded(open)
                        .on_press(|st: &mut UiAppState| st.toggle_hint())
                        .build(k)
                        .key("btn-hint-toggle"),
                ),
            );
        if open {
            hint = hint.child(col().key("scaffold-card").w_full().child(inline_markdown(
                scaffold,
                theme::lesson_hint_style(k),
                theme::ink_secondary(),
                k,
            )));
        }
        body = body.child(hint);
    }

    // The answer card: label row, fields, any error, then confidence and actions.
    let inner = card_inner_width(s, cx);
    let split = inner >= 2.0 * MIN_SPLIT_COLUMN + layout::SPACE_4;

    let answer_area = TextArea::new(final_answer)
        .label("Final answer")
        .placeholder("State your conclusion…")
        .width(None)
        .plain()
        .rows(3)
        .auto_grow(3, 6)
        .max_height(layout::SPACE_12 * 3.0)
        .scroll_bar(true)
        .invalid(answer_invalid)
        .disabled(disabled)
        .on_edit(|st: &mut UiAppState| match &mut st.draft {
            SurfaceDraft::PromptAndReason { final_answer, .. } => final_answer,
            _ => unreachable!("final_answer edited outside PromptAndReason"),
        })
        .on_change(|st: &mut UiAppState, _| {
            st.validation_error = None;
        });
    let scratch_area = TextArea::new(scratchpad)
        .label("Reasoning scratchpad")
        .placeholder("Think out loud: edge cases, invariants…")
        .width(None)
        .plain()
        .rows(3)
        .auto_grow(3, 6)
        .max_height(layout::SPACE_12 * 3.0)
        .scroll_bar(true)
        .disabled(disabled)
        .on_edit(|st: &mut UiAppState| match &mut st.draft {
            SurfaceDraft::PromptAndReason { scratchpad, .. } => scratchpad,
            _ => unreachable!("scratchpad edited outside PromptAndReason"),
        });

    let head = row()
        .key("answer-card-head")
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .child(
            text("Your answer")
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        )
        .child(spacer())
        .child(
            Chip::new("Scratchpad")
                .pressed(scratchpad_open)
                .on_press(|st: &mut UiAppState| st.toggle_scratchpad())
                .build(k)
                .key("btn-scratchpad-toggle"),
        );

    let mut card = col()
        .key("prompt-answer-card")
        .w_full()
        .gap(layout::SPACE_3)
        .child(head);

    if scratchpad_open {
        let scratch = field(
            Some("Scratchpad"),
            scratch_area,
            "prompt-scratchpad",
            "scratchpad-section",
            k,
        );
        let answer = field(
            Some("Final answer"),
            answer_area,
            "prompt-final-answer",
            "final-answer-section",
            k,
        );
        card = card.child(if split {
            let column = (inner - layout::SPACE_4) / 2.0;
            row()
                .key("answer-fields")
                .w_full()
                .gap(layout::SPACE_4)
                .child(
                    row()
                        .w(column)
                        .gap(layout::SPACE_4)
                        .child(scratch.grow(1.0).min_w(0.0))
                        .child(el().w(1.0).h_full().fill(theme::line())),
                )
                .child(answer.w(column))
        } else {
            col()
                .key("answer-fields")
                .w_full()
                .gap(layout::SPACE_3)
                .child(scratch)
                .child(answer)
        });
    } else {
        card = card.child(field(
            None,
            answer_area,
            "prompt-final-answer",
            "final-answer-section",
            k,
        ));
    }

    if let Some(err) = &s.validation_error {
        card = card.child(ds::notice(Severity::Danger, err, "", k).key("prompt-validation-error"));
    }

    // Confidence and actions, under a hairline.
    let show_just_tell_me = s.can_just_tell_me() && !hint_locked;
    let actions_width = PRIMARY_ACTION_WIDTH
        + if show_just_tell_me {
            QUIET_ACTION_WIDTH + layout::SPACE_5
        } else {
            0.0
        };
    let inline_slider = inner - actions_width - 2.0 * layout::SPACE_5 - CONFIDENCE_LABEL_WIDTH;
    let stacked = inline_slider < MIN_SLIDER_WIDTH;
    let slider_width = if stacked {
        // The last word is centred on the thumb at 100%, so it reaches past the track's end.
        inner - CONFIDENCE_LABEL_WIDTH - layout::SPACE_4
    } else {
        inline_slider
    };

    let confidence = row()
        .key("prompt-confidence-row")
        .center_y()
        .child(
            text("Confidence")
                .w(CONFIDENCE_LABEL_WIDTH)
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        )
        .child(confidence_slider(
            "prompt-confidence",
            *confidence_pct,
            disabled,
            slider_width,
            k,
        ));

    let mut buttons = row().gap(layout::SPACE_5).center_y();
    if show_just_tell_me {
        buttons = buttons.child(
            QuietButton::new("Just tell me")
                .shortcut("cmd+shift+t")
                .disabled(disabled)
                .on_press(|st: &mut UiAppState| st.dispatch_command(Command::JustTellMe))
                .build(k)
                .key("btn-just-tell-me"),
        );
    }
    buttons = buttons.child(
        PrimaryButton::new("Submit")
            .shortcut("cmd+enter")
            .disabled(disabled)
            .on_press(|st: &mut UiAppState| st.submit_active_surface())
            .build(k)
            .key("btn-submit-prompt"),
    );

    let mut actions = col()
        .key("prompt-actions")
        .w_full()
        .gap(layout::SPACE_3)
        .child(el().w_full().h(1.0).fill(theme::line()));
    actions = if stacked {
        actions
            .child(confidence)
            .child(row().w_full().child(spacer()).child(buttons))
    } else {
        actions.child(
            row()
                .w_full()
                .gap(layout::SPACE_5)
                .center_y()
                .child(confidence)
                .child(spacer())
                .child(buttons),
        )
    };
    card = card.child(actions);

    SurfaceLayout {
        title,
        status,
        status_right: timer_remaining_secs.map(|secs| timer_text(secs, k)),
        body,
        card: Some(card),
        wide: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_become_sentence_case_words() {
        assert_eq!(
            humanise_id("aliasing-and-borrowing"),
            "Aliasing and borrowing"
        );
        assert_eq!(humanise_id("raft_consensus"), "Raft consensus");
        assert_eq!(humanise_id(""), "");
    }

    #[test]
    fn title_takes_any_leading_heading_without_backticks() {
        assert_eq!(
            lesson_title("## About `Drop`\n\nBody"),
            (Some("About Drop".to_owned()), "Body".to_owned())
        );
        assert_eq!(
            lesson_title("### Final assessment\n\nExplain."),
            (Some("Final assessment".to_owned()), "Explain.".to_owned())
        );
        assert_eq!(lesson_title("Plain text"), (None, "Plain text".to_owned()));
    }

    #[test]
    fn the_closing_question_is_split_off() {
        let md = "Intro line.\n\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n\nWhy does it fail?";
        let (head, question) = split_question(md);
        assert_eq!(question, Some("Why does it fail?"));
        assert!(head.ends_with("```"));
    }

    #[test]
    fn a_lone_question_paragraph_is_the_question() {
        assert_eq!(
            split_question("Quick answer, or a full track?"),
            ("", Some("Quick answer, or a full track?"))
        );
    }

    #[test]
    fn a_statement_or_a_list_is_not_a_question() {
        assert_eq!(split_question("Explain it."), ("Explain it.", None));
        assert_eq!(
            split_question("Intro\n\n- one?\n- two?"),
            ("Intro\n\n- one?\n- two?", None)
        );
    }

    #[test]
    fn a_question_inside_an_open_fence_stays_code() {
        let md = "```\nfirst\n\nwhat is this?";
        assert_eq!(split_question(md), (md, None));
    }
}
