//! The glass sidebar: the window's chrome row, the session (or the Study Desk's own list),
//! and the switches and connection state pinned to its foot. ⌘\ collapses it.

use intersect_domain::{Command, DifficultyBias, DifficultyDirection, SemanticSurface, TrackPhase};
use rune::{El, col, el, icon, row, spacer, text};
use rune_kit::{Kit, glyphs, shell};

use super::ds::{self, IconButton, QuietButton, SkillRow, focusable, shortcut_glyphs};
use super::shell::{leading_inset, phase_label, stage_label};
use crate::app::UiAppState;
use crate::removal::RemovalAction;
use crate::surfaces;
use crate::theme::{self, layout};
use crate::transport::ConnectionStatus;
use crate::update::UpdatePhase;

const ROW_HEIGHT: f32 = 28.0;
const ICON_SIZE: f32 = 16.0;
/// Fits the longest difficulty word, so the buttons stay put as it changes.
const DIFFICULTY_WORD_WIDTH: f32 = 64.0;

/// Sidebar and floating toggle: one button, whichever place it sits in.
fn toggle_button(open: bool) -> El {
    IconButton::new(
        &shell::SIDEBAR,
        if open { "Hide sidebar" } else { "Show sidebar" },
    )
    .on_press(|s: &mut UiAppState| s.toggle_sidebar())
    .build()
    .key("btn-toggle-sidebar")
}

/// The chrome row: clear of the traffic lights the window draws over its leading end, the
/// toggle at its trailing end. The band above and around it drags the window.
fn chrome_row(titlebar_inset: f32) -> El {
    col()
        .key("sidebar-chrome")
        .w_full()
        .pt(layout::CHROME_ROW_TOP)
        .window_drag()
        .child(
            row()
                .w_full()
                .h(layout::CHROME_ROW_HEIGHT)
                .pl(leading_inset(titlebar_inset))
                .pr(layout::SPACE_3)
                .center_y()
                .child(spacer())
                .child(toggle_button(true)),
        )
}

/// With the sidebar collapsed, the lights' clearance and the toggle float at the main area's
/// top-left, in the same row the sidebar's chrome row occupied.
pub fn floating_toggle(_k: &Kit, titlebar_inset: f32) -> El {
    row()
        .key("floating-chrome")
        .pin(Some(0.0), Some(0.0), None, None)
        .pt(layout::CHROME_ROW_TOP)
        .pl(leading_inset(titlebar_inset))
        .pr(layout::SPACE_3)
        .h(layout::CHROME_ROW_TOP + layout::CHROME_ROW_HEIGHT)
        .center_y()
        .window_drag()
        .child(toggle_button(false))
}

/// A full-width sidebar row: optional leading icon, label, and a trailing hint.
fn link_row(
    label: &str,
    hint: Option<String>,
    leading: Option<&'static rune::Icon>,
    k: &Kit,
) -> El {
    let mut r = row()
        .role("button")
        .label(label)
        .w_full()
        .h(ROW_HEIGHT)
        .px(layout::SPACE_2)
        .gap(layout::SPACE_2)
        .center_y()
        .radius(layout::RADIUS_SM)
        .hover_fill(theme::fill_subtle())
        .press_fill(theme::fill_selected());
    if let Some(glyph) = leading {
        r = r.child(
            icon(glyph, ICON_SIZE)
                .color(theme::ink_secondary())
                .a11y_hidden(),
        );
    }
    r = r.child(
        text(label)
            .font(theme::ui_small_style(k))
            .color(theme::ink_secondary())
            .a11y_hidden(),
    );
    if let Some(hint) = hint {
        r = r.child(spacer()).child(
            text(hint)
                .font(theme::ui_small_style(k))
                .color(theme::ink_muted())
                .a11y_hidden(),
        );
    }
    r
}

/// "Study Desk" with a back chevron: leaves the session without pausing it.
fn study_desk_link(state: &UiAppState, k: &Kit) -> El {
    let disabled = state.launcher.binding;
    let e = link_row(
        "Study desk",
        Some(shortcut_glyphs("cmd+l")),
        Some(&glyphs::CHEVRON_LEFT),
        k,
    )
    .key("btn-study-desk");
    let e = focusable(e, !disabled);
    if disabled {
        e.disabled(true).layer_opacity(0.5)
    } else {
        e.on_press(|s: &mut UiAppState| s.return_to_launcher())
    }
}

/// Title-case a topic slug (`rust-ownership` -> `Rust Ownership`).
fn title_case_slug(slug: &str) -> String {
    slug.split(['-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect::<String>())
                .unwrap_or_default()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The topic's display name: its title from the Study Desk's topic list when the client has
/// it, otherwise the slug in title case.
fn topic_name(state: &UiAppState) -> String {
    let Some(view) = &state.active_view else {
        return "Intersect".to_owned();
    };
    let Some(topic) = &view.header.topic_id else {
        return if view.header.phase == TrackPhase::Review {
            "Review".to_owned()
        } else {
            "Intersect".to_owned()
        };
    };
    state
        .launcher
        .topics
        .iter()
        .find(|t| &t.topic_id == topic)
        .map(|t| t.title.clone())
        .unwrap_or_else(|| title_case_slug(topic.as_str()))
}

/// Skills at target out of all skills, and the rows for the sidebar list. The open Skill Map
/// supplies them; elsewhere the last Skill Map seen for the same topic does, with only the
/// stealth-safe `visible_focus` selected. `None` before any Skill Map has arrived.
fn skill_data(state: &UiAppState, k: &Kit) -> Option<(usize, usize, Vec<El>)> {
    let view = state.active_view.as_ref()?;
    let (nodes, focus) = match &view.surface {
        SemanticSurface::SkillMapSurface {
            nodes,
            proposed_focus,
            ..
        } => (
            nodes,
            view.header
                .visible_focus
                .as_ref()
                .or(proposed_focus.as_ref()),
        ),
        _ => {
            let snapshot = state.skill_snapshot.as_ref()?;
            if snapshot.topic_id != view.header.topic_id {
                return None;
            }
            (&snapshot.nodes, view.header.visible_focus.as_ref())
        }
    };
    let done = nodes
        .iter()
        .filter(|n| n.mastery_level.as_u8() >= n.target_level.as_u8())
        .count();
    let rows = nodes
        .iter()
        .map(|n| {
            SkillRow::new(n.title.clone(), n.mastery_level)
                .selected(focus == Some(&n.id))
                .build(k)
                .key(format!("sidebar-skill-{}", n.id.as_str()))
        })
        .collect();
    Some((done, nodes.len(), rows))
}

/// The session block: ring, display name, and progress, or phase and stage when the client
/// has no skill data for the session.
fn session_block(state: &UiAppState, k: &Kit, skills: Option<(usize, usize)>) -> El {
    let Some(view) = &state.active_view else {
        return col();
    };
    let h = &view.header;
    let sub = match skills {
        Some((done, total)) => ds::progress_ring_label(done, total),
        None => format!("{} · {}", phase_label(h.phase), stage_label(h.stage)),
    };
    let mut r = row()
        .key("sidebar-session")
        .w_full()
        .px(layout::SPACE_2)
        .gap(layout::SPACE_3)
        .center_y();
    if let Some((done, total)) = skills {
        r = r.child(ds::progress_ring(done, total));
    }
    r.child(
        col()
            .grow(1.0)
            .min_w(0.0)
            .gap(layout::SPACE_1)
            .child(
                text(topic_name(state))
                    .key("session-name")
                    .font(theme::heading_style(k))
                    .color(theme::ink_strong())
                    .truncate(),
            )
            .child(
                text(sub)
                    .key("session-progress")
                    .font(theme::label_style(k))
                    .color(theme::ink_muted())
                    .truncate(),
            ),
    )
}

/// The dot and short text for the connection.
fn connection_row(state: &UiAppState, k: &Kit) -> El {
    let (dot, label, ink) = match &state.connection {
        ConnectionStatus::Connected => (theme::success_color(), "Connected", theme::ink_muted()),
        ConnectionStatus::Fixture => (theme::ink_muted(), "Offline fixture", theme::ink_muted()),
        ConnectionStatus::Connecting => (
            theme::warning_color(),
            "Connecting…",
            theme::warning_color(),
        ),
        ConnectionStatus::Reconnecting { .. } => (
            theme::warning_color(),
            "Reconnecting…",
            theme::warning_color(),
        ),
        ConnectionStatus::Disconnected { .. } => {
            (theme::danger_color(), "Disconnected", theme::danger_color())
        }
    };
    row()
        .key("status-connection")
        .role("status")
        .label(label)
        .w_full()
        .h(ROW_HEIGHT)
        .px(layout::SPACE_2)
        .gap(layout::SPACE_2)
        .center_y()
        .child(
            el().size(layout::STATUS_DOT, layout::STATUS_DOT)
                .radius(layout::RADIUS_FULL)
                .fill(dot)
                .a11y_hidden(),
        )
        .child(
            text(label)
                .font(theme::ui_small_style(k))
                .color(ink)
                .a11y_hidden(),
        )
}

fn difficulty_label(diff: DifficultyBias) -> &'static str {
    match diff {
        DifficultyBias::Easier => "Easier",
        DifficultyBias::Standard => "Standard",
        DifficultyBias::Harder => "Harder",
    }
}

/// Start the open track or chapter over, from inside the lesson.
fn start_over_link(state: &UiAppState, k: &Kit) -> Option<El> {
    let item = state.open_lesson_item()?;
    let e = link_row("Start over…", None, None, k).key("btn-lesson-start-over");
    let ready = state.transport_ready() && state.removal.confirm.is_none();
    let e = focusable(e, ready);
    Some(if ready {
        e.on_press(move |s: &mut UiAppState| s.ask_removal(item.clone(), RemovalAction::StartOver))
    } else {
        e.disabled(true).layer_opacity(0.5)
    })
}

/// How hard the tutor's next questions are, with a button each way. Only while the session
/// asks questions it applies to.
fn difficulty_row(state: &UiAppState, k: &Kit) -> Option<El> {
    if !state.can_adjust_difficulty() {
        return None;
    }
    let difficulty = state.active_view.as_ref()?.header.difficulty;
    let step = |sign: &str, name: &str, help: &str, at_end: bool, direction| {
        QuietButton::new(sign)
            .disabled(at_end || !state.difficulty_ready())
            .on_press(move |s: &mut UiAppState| {
                s.dispatch_command(Command::SetDifficulty { direction });
            })
            .build(k)
            .label(name)
            .help(help)
    };
    Some(
        row()
            .key("difficulty-row")
            .w_full()
            .h(ROW_HEIGHT)
            .pl(layout::SPACE_2)
            .center_y()
            .child(
                text("Difficulty")
                    .font(theme::ui_small_style(k))
                    .color(theme::ink_secondary()),
            )
            .child(spacer())
            .child(
                step(
                    "−",
                    "Easier",
                    "Easier from the next question (⌘[)",
                    difficulty == difficulty.easier(),
                    DifficultyDirection::Easier,
                )
                .key("btn-difficulty-easier"),
            )
            .child(
                row().w(DIFFICULTY_WORD_WIDTH).center().child(
                    text(difficulty_label(difficulty))
                        .key("difficulty-word")
                        .font(theme::ui_small_style(k))
                        .color(theme::ink()),
                ),
            )
            .child(
                step(
                    "+",
                    "Harder",
                    "Harder from the next question (⌘])",
                    difficulty == difficulty.harder(),
                    DifficultyDirection::Harder,
                )
                .key("btn-difficulty-harder"),
            ),
    )
}

/// A newer version of the app, and the one press that gets it. Nothing to show otherwise.
fn update_row(state: &UiAppState, k: &Kit) -> Option<El> {
    if !state.update.supported {
        return None;
    }
    let link = |label: &str, hint: &str| {
        focusable(
            link_row(label, Some(hint.to_owned()), None, k).key("btn-update"),
            true,
        )
    };
    Some(match &state.update.phase {
        // A build made from unpublished work is never nudged back to the published one.
        UpdatePhase::Available(changes) if !changes.is_empty() => {
            link("Update available", "Update").on_press(|s: &mut UiAppState| s.update.install())
        }
        UpdatePhase::Ready => link("Update ready", "Restart")
            .on_press_tx(|_: &mut UiAppState, tx: &mut rune::Tx| tx.relaunch()),
        UpdatePhase::Failed(_) => {
            link("Update failed", "Retry").on_press(|s: &mut UiAppState| s.update.install())
        }
        UpdatePhase::Installing => row()
            .key("update-installing")
            .w_full()
            .h(ROW_HEIGHT)
            .px(layout::SPACE_2)
            .center_y()
            .child(ds::notice_busy("Updating…", k)),
        _ => return None,
    })
}

/// Pinned to the bottom: updates, difficulty, Shortcuts, and the connection.
fn footer(state: &UiAppState, k: &Kit) -> El {
    let shortcuts = focusable(
        link_row("Shortcuts", Some(shortcut_glyphs("cmd+/")), None, k).key("btn-shortcuts"),
        true,
    )
    .on_press(|s: &mut UiAppState| s.show_shortcut_help = !s.show_shortcut_help);
    col()
        .key("sidebar-footer")
        .w_full()
        .px(layout::SPACE_2)
        .pb(layout::SPACE_3)
        .gap(layout::SPACE_1)
        .children(update_row(state, k))
        .children(difficulty_row(state, k))
        .children(start_over_link(state, k))
        .child(shortcuts)
        .child(connection_row(state, k))
}

/// The 264px glass sidebar, one hairline on its right edge.
pub fn sidebar(state: &UiAppState, k: &Kit, titlebar_inset: f32) -> El {
    let mut middle = col().w_full().gap(layout::SPACE_4).px(layout::SPACE_2);
    if state.active_view.is_some() {
        let skills = skill_data(state, k);
        middle = middle.child(study_desk_link(state, k)).child(session_block(
            state,
            k,
            skills.as_ref().map(|(done, total, _)| (*done, *total)),
        ));
        if let Some((_, _, rows)) = skills
            && !rows.is_empty()
        {
            middle = middle.child(col().key("sidebar-skills").w_full().children(rows));
        }
    } else if let Some(section) = surfaces::launcher::sidebar_section(state, k) {
        middle = middle.child(section);
    }

    col()
        .key("sidebar")
        .w(layout::SIDEBAR_WIDTH)
        .h_full()
        .fill(theme::glass_sidebar())
        .backdrop_blur(layout::BLUR_SIDEBAR)
        .child(chrome_row(titlebar_inset))
        .child(
            col()
                .key("sidebar-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .pt(layout::SPACE_3)
                .scroll(rune::ScrollSpec::default())
                .child(middle),
        )
        .child(footer(state, k))
        .child(
            el().key("sidebar-edge")
                .pin(None, Some(0.0), Some(0.0), Some(0.0))
                .w(layout::BORDER_WIDTH)
                .fill(theme::line()),
        )
}
