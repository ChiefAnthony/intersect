use intersect_domain::{Command, SkillMapEdge, SkillMapNode, SubskillId};
use rune::{Align, Cx, El, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use crate::app::{SurfaceDraft, UiAppState};
use crate::components::shell::SurfaceLayout;
use crate::theme;

fn badge(label: impl Into<String>, border: rune::Color, ink: rune::Color, k: &Kit) -> El {
    row()
        .px(7.0)
        .py(2.0)
        .radius(5.0)
        .fill(theme::code_bg())
        .border(1.0, border)
        .child(text(label).font(theme::caption_style(k)).color(ink))
}

fn node_card(
    s: &UiAppState,
    k: &Kit,
    node: &SkillMapNode,
    proposed_focus: Option<&SubskillId>,
    disabled: bool,
    in_grid: bool,
) -> El {
    let is_selected = match &s.draft {
        SurfaceDraft::SkillMap { selected_subskill } => {
            selected_subskill.as_ref() == Some(&node.id)
        }
        _ => false,
    };
    let is_proposed = proposed_focus == Some(&node.id);
    let mastery_col = theme::mastery_color(node.mastery_level);
    let freshness_col = theme::freshness_color(node.retrievability);
    let freshness_pct = (node.retrievability * 100.0).round().clamp(0.0, 100.0) as u8;

    let header_row = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(&node.title)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::heading_style(k))
                .color(theme::text_primary()),
        )
        .child(spacer())
        .child(
            text(format!("Freshness {freshness_pct}%"))
                .font(theme::caption_style(k))
                .color(freshness_col),
        );

    let mut badges = row().w_full().gap(6.0).center_y().child(badge(
        format!(
            "L{}/L{} {}",
            node.mastery_level.as_u8(),
            node.target_level.as_u8(),
            node.mastery_level.label()
        ),
        mastery_col,
        mastery_col,
        k,
    ));
    if node.on_frontier {
        badges = badges.child(badge(
            "FRONTIER",
            theme::accent_color(),
            theme::accent_color(),
            k,
        ));
    }
    if is_proposed {
        badges = badges.child(badge(
            "PROPOSED FOCUS",
            theme::success_color(),
            theme::success_color(),
            k,
        ));
    }

    let mut card = col()
        .key(format!("skill-node-{}", node.id.as_str()))
        .role("button")
        .label(format!("Select subskill {}", node.title))
        .focusable(!disabled)
        .padding(10.0)
        .gap(4.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(if is_selected {
            theme::elevated_bg()
        } else {
            theme::panel_bg()
        })
        .border(
            if is_selected { 2.0 } else { 1.0 },
            if is_selected {
                theme::accent_color()
            } else {
                theme::border_subtle()
            },
        )
        .child(header_row)
        .child(badges);

    if !node.active_misconceptions.is_empty() {
        let mut mis_col = col().w_full().gap(3.0);
        for mis in &node.active_misconceptions {
            mis_col = mis_col.child(
                text(format!("Misconception: {mis}"))
                    .w_full()
                    .wrap()
                    .font(theme::caption_style(k))
                    .color(theme::warning_color()),
            );
        }
        card = card.child(mis_col);
    }

    if !disabled {
        let id_clone = node.id.clone();
        card = card.on_press(move |st: &mut UiAppState| {
            st.draft = SurfaceDraft::SkillMap {
                selected_subskill: Some(id_clone.clone()),
            };
        });
    }

    if in_grid {
        card.grow(1.0).min_w(0.0)
    } else {
        card.w_full()
    }
}

fn node_grid(
    s: &UiAppState,
    k: &Kit,
    nodes: &[SkillMapNode],
    proposed_focus: Option<&SubskillId>,
    disabled: bool,
) -> El {
    let in_grid = nodes.len() > 5;
    let cards: Vec<El> = nodes
        .iter()
        .map(|node| node_card(s, k, node, proposed_focus, disabled, in_grid))
        .collect();

    let mut list = col().key("skill-map-nodes").w_full().gap(10.0);
    if !in_grid {
        for card in cards {
            list = list.child(card);
        }
        return list;
    }

    let mut cards = cards.into_iter();
    while let Some(first) = cards.next() {
        let mut grid_row = row().w_full().gap(10.0).items_start().child(first);
        grid_row = match cards.next() {
            Some(second) => grid_row.child(second),
            None => grid_row.child(col().grow(1.0)),
        };
        list = list.child(grid_row);
    }
    list
}

fn edge_summary(edges: &[SkillMapEdge], k: &Kit) -> El {
    let two_columns = edges.len() > 4;
    let edge_line = |edge: &SkillMapEdge| {
        text(format!(
            "{} -> {} ({:.2})",
            edge.from.as_str(),
            edge.to.as_str(),
            edge.weight
        ))
        .font(theme::caption_style(k))
        .color(theme::text_secondary())
    };

    let mut body = col().w_full().gap(8.0);
    if two_columns {
        let mut edges = edges.iter();
        while let Some(first) = edges.next() {
            let mut edge_row = row()
                .w_full()
                .gap(16.0)
                .items_start()
                .child(edge_line(first).grow(1.0).min_w(0.0));
            if let Some(second) = edges.next() {
                edge_row = edge_row.child(edge_line(second).grow(1.0).min_w(0.0));
            } else {
                edge_row = edge_row.child(col().grow(1.0));
            }
            body = body.child(edge_row);
        }
    } else {
        for edge in edges {
            body = body.child(edge_line(edge));
        }
    }

    col()
        .key("skill-map-edges")
        .w_full()
        .padding(10.0)
        .gap(4.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(theme::code_bg())
        .border(1.0, theme::border_subtle())
        .child(
            text("PREREQUISITE DEPENDENCIES")
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        )
        .child(body)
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

    let heading = if placement_review {
        "Placement Review"
    } else {
        "Knowledge Frontier & Skill Map"
    };
    let subtitle = if placement_review {
        "Review your diagnostic placement. Confirm the proposed starting focus or select another subskill to override."
    } else {
        "Select any subskill node to override your active study focus, or return to your current session."
    };

    let mut content = col()
        .key("skill-map-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(theme::layout::SECTION_GAP);

    content = content.child(
        col()
            .w_full()
            .gap(4.0)
            .child(
                text(heading)
                    .key("skill-map-title")
                    .font(theme::title_style(k))
                    .color(theme::text_primary()),
            )
            .child(
                text(subtitle)
                    .font(theme::body_style(k))
                    .color(theme::text_secondary()),
            ),
    );

    content = content.child(node_grid(s, k, nodes, proposed_focus, disabled));

    if !edges.is_empty() {
        content = content.child(edge_summary(edges, k));
    }

    // Action bar
    let mut actions = row()
        .key("skill-map-actions")
        .w_full()
        .gap(12.0)
        .center_y()
        .child(spacer());

    if placement_review {
        let override_focus = selected_subskill
            .filter(|sel| Some(*sel) != proposed_focus)
            .cloned();
        let label = if override_focus.is_some() {
            "Confirm Placement (Override)"
        } else {
            "Confirm Placement"
        };
        actions = actions.child(
            Button::new(label)
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Large)
                .shortcut("cmd+enter")
                .show_shortcut()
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
            Button::new("Return to Study")
                .variant(ButtonVariant::Outline)
                .control_size(ControlSize::Regular)
                .shortcut("cmd+m")
                .show_shortcut()
                .disabled(disabled)
                .on_press(|st: &mut UiAppState| st.dispatch_command(Command::ReturnToStudy))
                .build(k)
                .key("btn-return-to-study"),
        );
        if let Some(subskill_id) = selected_subskill.cloned() {
            actions = actions.child(
                Button::new(format!("Focus: {}", subskill_id.as_str()))
                    .variant(ButtonVariant::Submit)
                    .control_size(ControlSize::Large)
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

    content = content.child(actions);

    SurfaceLayout::legacy(
        s,
        col()
            .key("skill-map-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
    .wide()
}
