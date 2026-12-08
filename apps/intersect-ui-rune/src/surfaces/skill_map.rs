use intersect_domain::{Command, SkillMapEdge, SkillMapNode, SubskillId};
use rune::{Align, Cx, El, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use crate::app::{SurfaceDraft, UiAppState};
use crate::theme;

#[allow(clippy::too_many_arguments)]
pub fn view_skill_map(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    nodes: &[SkillMapNode],
    edges: &[SkillMapEdge],
    proposed_focus: Option<&SubskillId>,
    placement_review: bool,
) -> El {
    let disabled = s.awaiting_response() || s.is_paused();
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
        .w(theme::layout::MAX_SURFACE_WIDTH)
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

    // Skill nodes list
    let mut node_list = col().key("skill-map-nodes").w_full().gap(10.0);
    for node in nodes {
        let is_selected = selected_subskill == Some(&node.id);
        let is_proposed = proposed_focus == Some(&node.id);
        let mastery_col = theme::mastery_color(node.mastery_level);
        let freshness_col = theme::freshness_color(node.retrievability);
        let freshness_pct = (node.retrievability * 100.0).round().clamp(0.0, 100.0) as u8;

        let mut header_row = row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(
                text(&node.title)
                    .font(theme::heading_style(k))
                    .color(theme::text_primary()),
            )
            .child(
                row()
                    .px(8.0)
                    .py(2.0)
                    .radius(5.0)
                    .fill(theme::code_bg())
                    .border(1.0, mastery_col)
                    .child(
                        text(format!(
                            "L{}/L{} {}",
                            node.mastery_level.as_u8(),
                            node.target_level.as_u8(),
                            node.mastery_level.label()
                        ))
                        .font(theme::caption_style(k))
                        .color(mastery_col),
                    ),
            );

        if node.on_frontier {
            header_row = header_row.child(
                row()
                    .px(8.0)
                    .py(2.0)
                    .radius(5.0)
                    .fill(theme::elevated_bg())
                    .border(1.0, theme::accent_color())
                    .child(
                        text("FRONTIER")
                            .font(theme::caption_style(k))
                            .color(theme::accent_color()),
                    ),
            );
        }

        if is_proposed {
            header_row = header_row.child(
                row()
                    .px(8.0)
                    .py(2.0)
                    .radius(5.0)
                    .fill(theme::elevated_bg())
                    .child(
                        text("PROPOSED FOCUS")
                            .font(theme::caption_style(k))
                            .color(theme::success_color()),
                    ),
            );
        }

        header_row = header_row.child(spacer()).child(
            text(format!("Freshness {freshness_pct}%"))
                .font(theme::mono_style(k))
                .color(freshness_col),
        );

        let mut card = col()
            .key(format!("skill-node-{}", node.id.as_str()))
            .role("button")
            .label(format!("Select subskill {}", node.title))
            .focusable(!disabled)
            .w_full()
            .padding(14.0)
            .gap(8.0)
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
            .child(
                text(format!("id: {}", node.id.as_str()))
                    .font(theme::mono_style(k))
                    .color(theme::text_muted()),
            );

        if !node.active_misconceptions.is_empty() {
            let mut mis_col = col().w_full().gap(4.0);
            for mis in &node.active_misconceptions {
                mis_col = mis_col.child(
                    text(format!("Misconception: {mis}"))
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

        node_list = node_list.child(card);
    }
    content = content.child(node_list);

    // Prerequisite edges summary
    if !edges.is_empty() {
        let mut edge_card = col()
            .key("skill-map-edges")
            .w_full()
            .padding(14.0)
            .gap(6.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::code_bg())
            .border(1.0, theme::border_subtle())
            .child(
                text("PREREQUISITE DEPENDENCIES")
                    .font(theme::caption_style(k))
                    .color(theme::text_secondary()),
            );
        for edge in edges {
            edge_card = edge_card.child(
                text(format!(
                    "{} -> {} (weight {:.2})",
                    edge.from.as_str(),
                    edge.to.as_str(),
                    edge.weight
                ))
                .font(theme::mono_style(k))
                .color(theme::text_secondary()),
            );
        }
        content = content.child(edge_card);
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

    col()
        .key("skill-map-surface")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .padding(24.0)
        .align(Align::Center)
        .child(content)
}
