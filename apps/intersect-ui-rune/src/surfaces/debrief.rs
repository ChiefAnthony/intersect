use intersect_domain::{Command, DebriefSummary, MasteryLevel};
use rune::{Cx, El, col, row, spacer, text};
use rune_kit::Kit;

use crate::app::{DebriefMode, UiAppState, debrief_mode};
use crate::components::ds::{self, PrimaryButton, QuietButton, Severity};
use crate::components::markdown_view::markdown_view;
use crate::components::shell::SurfaceLayout;
use crate::surfaces::skill_map::slug_name;
use crate::theme::{self, layout};

const TITLE: &str = "Session debrief";

/// One skill's result line: its name and, when the line reads "Before -> After", the level it
/// reached; otherwise the outcome in words ("Passed", "Target reached").
struct SkillResult {
    name: String,
    change: String,
    reached: Option<MasteryLevel>,
}

/// A mastery level named anywhere in `text`, by its label ("Developing", "CanTeach",
/// "Level 4 (Independent)").
fn level_in(text: &str) -> Option<MasteryLevel> {
    let lower = text.to_lowercase();
    [
        ("can teach", MasteryLevel::CAN_TEACH),
        ("canteach", MasteryLevel::CAN_TEACH),
        ("independent", MasteryLevel::INDEPENDENT),
        ("developing", MasteryLevel::DEVELOPING),
        ("guided", MasteryLevel::GUIDED),
        ("novice", MasteryLevel::NOVICE),
        ("unseen", MasteryLevel::UNSEEN),
    ]
    .into_iter()
    .find(|(name, _)| lower.contains(name))
    .map(|(_, level)| level)
}

/// Sentence case for an outcome word the engine writes in lower case ("passed").
fn sentence(text: &str) -> String {
    let mut chars = text.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// A frontier-gain line, `id: Developing -> Independent` (or `id: passed`), as a result row.
fn parse_gain(gain: &str) -> SkillResult {
    let Some((id, rest)) = gain.split_once(": ") else {
        return SkillResult {
            name: gain.trim().to_owned(),
            change: String::new(),
            reached: None,
        };
    };
    let name = slug_name(id.trim());
    if let Some((from, to)) = rest.split_once("->")
        && let (Some(from), Some(to)) = (level_in(from), level_in(to))
    {
        return SkillResult {
            name,
            change: format!("{} → {}", ds::level_name(from), ds::level_name(to)),
            reached: Some(to),
        };
    }
    SkillResult {
        name,
        change: sentence(rest),
        reached: None,
    }
}

fn result_row(result: &SkillResult, k: &Kit) -> El {
    let mut line = row()
        .w_full()
        .px(layout::SPACE_3)
        .py(layout::SPACE_2)
        .gap(layout::SPACE_3)
        .center_y()
        .child(
            text(&result.name)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::ui_style(k))
                .color(theme::ink_strong()),
        );
    if !result.change.is_empty() {
        line = line.child(
            text(&result.change)
                .font(theme::ui_small_style(k))
                .color(theme::ink_secondary()),
        );
    }
    if let Some(level) = result.reached {
        line = line.child(ds::mastery_bar(level));
    }
    line
}

/// The summary Markdown without a leading heading that only repeats the screen's title.
fn without_title_heading(markdown: &str) -> &str {
    let trimmed = markdown.trim_start();
    let Some(first) = trimmed.lines().next() else {
        return markdown;
    };
    let heading = first.trim_start_matches('#').trim();
    if first.starts_with('#') && heading.eq_ignore_ascii_case(TITLE) {
        trimmed[first.len()..].trim_start()
    } else {
        markdown
    }
}

fn section_label(label: &str, k: &Kit) -> El {
    text(label)
        .px(layout::SPACE_3)
        .font(theme::label_style(k))
        .color(theme::ink_muted())
}

pub fn view_debrief(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    debrief: &DebriefSummary,
    track_completed: bool,
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let mode = s
        .active_view
        .as_ref()
        .map(|v| debrief_mode(v.header.phase, v.header.stage, track_completed))
        .unwrap_or(if track_completed {
            DebriefMode::TrackCompleted
        } else {
            DebriefMode::ReviewCompleted
        });

    let status = match mode {
        DebriefMode::TrackCompleted => "Track complete",
        DebriefMode::ReviewCompleted => "Review complete",
        DebriefMode::BlockDebrief => "Block complete",
    };

    let mut body = col()
        .key("debrief-content")
        .w_full()
        .gap(layout::SPACE_6)
        .child(col().key("debrief-summary").w_full().child(markdown_view(
            without_title_heading(&debrief.summary_markdown),
            k,
        )));

    // Results per skill: the level reached as a bar, the change in words.
    if !debrief.frontier_gains.is_empty() {
        let mut results = col()
            .key("debrief-frontier-gains")
            .w_full()
            .gap(layout::SPACE_1)
            .child(section_label("Skills this block", k));
        for gain in &debrief.frontier_gains {
            results = results.child(result_row(&parse_gain(gain), k));
        }
        body = body.child(results);
    }

    // Skills refreshed through related practice: plain secondary text.
    if !debrief.implicit_fire_refreshes.is_empty() {
        let names = debrief
            .implicit_fire_refreshes
            .iter()
            .map(|id| slug_name(id.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        body = body.child(
            col()
                .key("debrief-fire-refreshes")
                .w_full()
                .gap(layout::SPACE_1)
                .child(section_label("Also refreshed", k))
                .child(
                    text(names)
                        .w_full()
                        .wrap()
                        .px(layout::SPACE_3)
                        .font(theme::ui_small_style(k))
                        .color(theme::ink_secondary()),
                ),
        );
    }

    // Newly recorded misconceptions: warning-dot lines.
    if !debrief.newly_recorded_misconceptions.is_empty() {
        let mut lines = col()
            .key("debrief-misconceptions")
            .w_full()
            .px(layout::SPACE_3)
            .gap(layout::SPACE_2);
        for mis in &debrief.newly_recorded_misconceptions {
            lines = lines.child(ds::notice(
                Severity::Warning,
                "Misconception noted.",
                mis,
                k,
            ));
        }
        body = body.child(lines);
    }

    // One primary action; ending the block is quiet.
    match mode {
        DebriefMode::TrackCompleted => {
            body = body.child(
                row()
                    .key("debrief-actions")
                    .w_full()
                    .gap(layout::SPACE_2)
                    .child(spacer())
                    .child(
                        PrimaryButton::new("Back to Study Desk")
                            .shortcut("cmd+enter")
                            .disabled(disabled)
                            .on_press(|st: &mut UiAppState| st.return_to_launcher())
                            .build(k)
                            .key("btn-debrief-study-desk"),
                    ),
            );
        }
        DebriefMode::BlockDebrief => {
            body = body.child(
                row()
                    .key("debrief-actions")
                    .w_full()
                    .gap(layout::SPACE_2)
                    .center_y()
                    .child(spacer())
                    .child(
                        QuietButton::new("End block")
                            .disabled(disabled)
                            .on_press(|st: &mut UiAppState| st.dispatch_command(Command::EndBlock))
                            .build(k)
                            .key("btn-debrief-end-block"),
                    )
                    .child(
                        PrimaryButton::new("Start next block")
                            .shortcut("cmd+enter")
                            .disabled(disabled)
                            .on_press(|st: &mut UiAppState| {
                                st.dispatch_command(Command::StartNextBlock)
                            })
                            .build(k)
                            .key("btn-debrief-next-block"),
                    ),
            );
        }
        DebriefMode::ReviewCompleted => {}
    }

    SurfaceLayout {
        title: Some(TITLE.to_owned()),
        status: vec![status.to_owned()],
        status_right: None,
        body,
        card: None,
        wide: false,
    }
}
