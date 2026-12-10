use intersect_domain::{Command, SkillMapEdge, SkillMapNode, SubskillId};
use rune::{Color, Cx, El, col, row, spacer, text};
use rune_kit::Kit;

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::ds::{self, Chip, PrimaryButton, QuietButton, Severity};
use crate::components::shell::SurfaceLayout;
use crate::theme::{self, layout};

/// A skill id as a name when the data carries no title: `aliasing-and-borrowing` becomes
/// `Aliasing and borrowing`.
pub(crate) fn slug_name(slug: &str) -> String {
    let words = slug.replace(['-', '_'], " ");
    let mut chars = words.trim().chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The skill's title from the map, falling back to its id as a name.
fn display_name(nodes: &[SkillMapNode], id: &SubskillId) -> String {
    nodes
        .iter()
        .find(|n| &n.id == id)
        .map(|n| n.title.clone())
        .unwrap_or_else(|| slug_name(id.as_str()))
}

/// Skills at or past their target level.
fn skills_at_target(nodes: &[SkillMapNode]) -> usize {
    nodes
        .iter()
        .filter(|n| n.mastery_level.as_u8() >= n.target_level.as_u8())
        .count()
}

/// Freshness is plain `ink_muted` text; only a stale skill takes the warning or danger colour.
fn freshness_ink(retrievability: f64) -> Color {
    let band = theme::freshness_color(retrievability);
    if band == theme::ink_secondary() {
        theme::ink_muted()
    } else {
        band
    }
}

/// The meta line under a skill's name: "Frontier", "Proposed focus" and freshness as quiet
/// words joined by dots. An unseen skill has no freshness to show.
fn meta_line(node: &SkillMapNode, is_proposed: bool, k: &Kit) -> Option<El> {
    let font = theme::ui_small_style(k);
    let word = |label: String, ink: Color| text(label).font(font).color(ink);
    let mut items: Vec<El> = Vec::new();
    if node.on_frontier {
        items.push(word("Frontier".to_owned(), theme::ink_muted()));
    }
    if is_proposed {
        items.push(word("Proposed focus".to_owned(), theme::ink_muted()));
    }
    if node.mastery_level.as_u8() > 0 {
        let pct = (node.retrievability * 100.0).round().clamp(0.0, 100.0) as u8;
        items.push(word(
            format!("Freshness {pct}%"),
            freshness_ink(node.retrievability),
        ));
    }
    if items.is_empty() {
        return None;
    }
    let mut line = row().w_full().gap(layout::SPACE_2).center_y();
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            line = line.child(word("·".to_owned(), theme::ink_muted()).a11y_hidden());
        }
        line = line.child(item);
    }
    Some(line)
}

fn node_row(
    s: &UiAppState,
    k: &Kit,
    node: &SkillMapNode,
    proposed_focus: Option<&SubskillId>,
    disabled: bool,
) -> El {
    let is_selected = match &s.draft {
        SurfaceDraft::SkillMap { selected_subskill } => {
            selected_subskill.as_ref() == Some(&node.id)
        }
        _ => false,
    };
    let is_proposed = proposed_focus == Some(&node.id);
    let name_ink = if is_selected || is_proposed {
        theme::ink_strong()
    } else {
        theme::ink_body()
    };

    let name_line = row()
        .w_full()
        .gap(layout::SPACE_3)
        .center_y()
        .child(
            text(&node.title)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::ui_style(k))
                .color(name_ink),
        )
        .child(
            text(ds::level_name(node.mastery_level))
                .font(theme::ui_small_style(k))
                .color(theme::ink_muted()),
        )
        .child(ds::mastery_bar(node.mastery_level));

    let mut item = col()
        .key(format!("skill-node-{}", node.id.as_str()))
        .role("button")
        .label(format!("Select subskill {}", node.title))
        .w_full()
        .px(layout::SPACE_3)
        .py(layout::SPACE_2)
        .gap(layout::SPACE_1)
        .radius(layout::RADIUS_SM)
        .fill(if is_selected {
            theme::fill_selected()
        } else {
            Color::TRANSPARENT
        })
        .hover_fill(if is_selected {
            theme::fill_selected()
        } else {
            theme::fill_subtle()
        })
        .child(name_line);
    if let Some(meta) = meta_line(node, is_proposed, k) {
        item = item.child(meta);
    }
    for mis in &node.active_misconceptions {
        item = item.child(ds::notice(Severity::Warning, "Misconception.", mis, k));
    }
    if is_selected {
        item = item.checked(true);
    }
    item = ds::focusable(item, !disabled);

    if !disabled {
        let id_clone = node.id.clone();
        item = item.on_press(move |st: &mut UiAppState| {
            st.draft = SurfaceDraft::SkillMap {
                selected_subskill: Some(id_clone.clone()),
            };
        });
    }
    item
}

fn node_list(
    s: &UiAppState,
    k: &Kit,
    nodes: &[SkillMapNode],
    proposed_focus: Option<&SubskillId>,
    disabled: bool,
) -> El {
    let mut list = col().key("skill-map-nodes").w_full().gap(layout::SPACE_1);
    for node in nodes {
        list = list.child(node_row(s, k, node, proposed_focus, disabled));
    }
    list
}

/// Prerequisites behind a "Show prerequisites" chip; when open, a quiet list by skill name.
fn prerequisites(s: &UiAppState, nodes: &[SkillMapNode], edges: &[SkillMapEdge], k: &Kit) -> El {
    let open = s.prerequisites_open;
    let chip = row().child(
        Chip::new(if open {
            "Hide prerequisites"
        } else {
            "Show prerequisites"
        })
        .expanded(open)
        .on_press(|s: &mut UiAppState| s.toggle_prerequisites())
        .build(k)
        .key("btn-prerequisites-toggle"),
    );
    let mut list = col()
        .key("skill-map-edges")
        .w_full()
        .px(layout::SPACE_3)
        .gap(layout::SPACE_2)
        .child(chip);
    if !open {
        return list;
    }
    for edge in edges {
        list = list.child(
            text(format!(
                "{} → {}",
                display_name(nodes, &edge.from),
                display_name(nodes, &edge.to)
            ))
            .w_full()
            .wrap()
            .font(theme::ui_small_style(k))
            .color(theme::ink_secondary()),
        );
    }
    list
}

#[allow(clippy::too_many_arguments)]
pub fn view_skill_map(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    nodes: &[SkillMapNode],
    edges: &[SkillMapEdge],
    proposed_focus: Option<&SubskillId>,
    placement_review: bool,
) -> SurfaceLayout {
    let disabled = s.input_disabled();
    let selected_subskill = match &s.draft {
        SurfaceDraft::SkillMap { selected_subskill } => selected_subskill.as_ref(),
        _ => None,
    };

    let (title, hint) = if placement_review {
        (
            "Placement review",
            "Confirm the proposed starting focus, or choose another skill to start with.",
        )
    } else {
        (
            "Skill map",
            "Choose a skill to focus on, or go back to your session.",
        )
    };
    let status = vec![format!(
        "{} of {} skills at target",
        skills_at_target(nodes),
        nodes.len()
    )];

    let mut body = col()
        .key("skill-map-content")
        .w_full()
        .gap(layout::SPACE_6)
        .child(
            text(hint)
                .w_full()
                .wrap()
                .font(theme::lesson_hint_style(k))
                .color(theme::ink_secondary()),
        )
        .child(node_list(s, k, nodes, proposed_focus, disabled));

    if !edges.is_empty() {
        body = body.child(prerequisites(s, nodes, edges, k));
    }

    // One primary action; "Back to session" is quiet.
    let mut actions = row()
        .key("skill-map-actions")
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .child(spacer());

    if placement_review {
        let override_focus = selected_subskill
            .filter(|sel| Some(*sel) != proposed_focus)
            .cloned();
        let label = if override_focus.is_some() {
            "Confirm placement (override)"
        } else {
            "Confirm placement"
        };
        actions = actions.child(
            PrimaryButton::new(label)
                .shortcut("cmd+enter")
                .disabled(disabled)
                .on_press(move |st: &mut UiAppState| {
                    st.dispatch_command(Command::ConfirmPlacement {
                        override_focus: override_focus.clone(),
                    });
                })
                .build(k)
                .key("btn-confirm-placement"),
        );
    } else {
        actions = actions.child(
            QuietButton::new("Back to session")
                .shortcut("cmd+m")
                .disabled(disabled)
                .on_press(|st: &mut UiAppState| st.dispatch_command(Command::ReturnToStudy))
                .build(k)
                .key("btn-return-to-study"),
        );
        if let Some(subskill_id) = selected_subskill.cloned() {
            actions = actions.child(
                PrimaryButton::new(format!("Focus on {}", display_name(nodes, &subskill_id)))
                    .disabled(disabled)
                    .on_press(move |st: &mut UiAppState| {
                        st.dispatch_command(Command::OverrideFocus {
                            subskill_id: subskill_id.clone(),
                        });
                    })
                    .build(k)
                    .key("btn-override-focus"),
            );
        }
    }
    body = body.child(actions);

    SurfaceLayout {
        title: Some(title.to_owned()),
        status,
        status_right: None,
        body,
        card: None,
        wide: false,
    }
}
