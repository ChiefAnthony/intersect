use intersect_domain::{Command, DebriefSummary};
use rune::{Align, Cx, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};

use crate::app::{DebriefMode, UiAppState, debrief_mode};
use crate::components::markdown_view::markdown_view;
use crate::components::shell::SurfaceLayout;
use crate::theme;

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

    let mut content = col()
        .key("debrief-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(theme::layout::SECTION_GAP);

    // Header + optional track completed badge
    let mut header_row = row().w_full().gap(12.0).center_y().child(
        text("Session Debrief")
            .key("debrief-title")
            .font(theme::title_style(k))
            .color(theme::text_primary()),
    );

    match mode {
        DebriefMode::TrackCompleted => {
            header_row = header_row.child(
                row()
                    .key("debrief-track-completed")
                    .px(10.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(theme::elevated_bg())
                    .border(1.0, theme::success_color())
                    .child(
                        text("TRACK COMPLETED")
                            .font(theme::caption_style(k))
                            .color(theme::success_color()),
                    ),
            );
        }
        DebriefMode::ReviewCompleted => {
            header_row = header_row.child(
                row()
                    .key("debrief-review-completed")
                    .px(10.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(theme::elevated_bg())
                    .border(1.0, theme::success_color())
                    .child(
                        text("REVIEW COMPLETED")
                            .font(theme::caption_style(k))
                            .color(theme::success_color()),
                    ),
            );
        }
        DebriefMode::BlockDebrief => {}
    }
    content = content.child(header_row);

    // Summary markdown card
    content = content.child(
        col()
            .key("debrief-summary-card")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(10.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(1.0, theme::border_subtle())
            .child(markdown_view(&debrief.summary_markdown, k)),
    );

    // Frontier gains
    if !debrief.frontier_gains.is_empty() {
        let mut gains_card = col()
            .key("debrief-frontier-gains")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(8.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(1.0, theme::success_color())
            .child(
                text("FRONTIER GAINS")
                    .font(theme::caption_style(k))
                    .color(theme::success_color()),
            );
        for gain in &debrief.frontier_gains {
            gains_card = gains_card.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(
                        text("+")
                            .font(theme::mono_style(k))
                            .color(theme::success_color()),
                    )
                    .child(
                        text(gain)
                            .grow(1.0)
                            .font(theme::body_style(k))
                            .color(theme::text_primary()),
                    ),
            );
        }
        content = content.child(gains_card);
    }

    // Implicit FIRe refreshes chips
    if !debrief.implicit_fire_refreshes.is_empty() {
        let mut chips = row().w_full().gap(8.0);
        for id in &debrief.implicit_fire_refreshes {
            chips = chips.child(
                row()
                    .px(8.0)
                    .py(4.0)
                    .radius(6.0)
                    .fill(theme::elevated_bg())
                    .border(1.0, theme::accent_color())
                    .child(
                        text(id.as_str())
                            .font(theme::mono_style(k))
                            .color(theme::accent_color()),
                    ),
            );
        }
        content = content.child(
            col()
                .key("debrief-fire-refreshes")
                .w_full()
                .padding(14.0)
                .gap(8.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::code_bg())
                .border(1.0, theme::border_subtle())
                .child(
                    text("IMPLICIT FIRe REFRESHES")
                        .font(theme::caption_style(k))
                        .color(theme::text_secondary()),
                )
                .child(chips),
        );
    }

    // Newly recorded misconceptions callout
    if !debrief.newly_recorded_misconceptions.is_empty() {
        let mut mis_card = col()
            .key("debrief-misconceptions")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(8.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::elevated_bg())
            .border(1.0, theme::warning_color())
            .child(
                text("RECORDED MISCONCEPTIONS")
                    .font(theme::caption_style(k))
                    .color(theme::warning_color()),
            );
        for mis in &debrief.newly_recorded_misconceptions {
            mis_card = mis_card.child(
                text(format!("• {mis}"))
                    .w_full()
                    .font(theme::body_style(k))
                    .color(theme::text_primary()),
            );
        }
        content = content.child(mis_card);
    }

    // Action row
    match mode {
        DebriefMode::TrackCompleted => {
            content = content.child(
                row()
                    .key("debrief-actions")
                    .w_full()
                    .gap(8.0)
                    .child(spacer())
                    .child(
                        Button::new("Back to Study Desk")
                            .variant(ButtonVariant::Submit)
                            .control_size(ControlSize::Large)
                            .shortcut("cmd+enter")
                            .show_shortcut()
                            .disabled(disabled)
                            .on_press(|st: &mut UiAppState| st.return_to_launcher())
                            .build(k)
                            .key("btn-debrief-study-desk"),
                    ),
            );
        }
        DebriefMode::BlockDebrief => {
            content = content.child(
                row()
                    .key("debrief-actions")
                    .w_full()
                    .gap(8.0)
                    .child(spacer())
                    .child(
                        Button::new("End Block")
                            .variant(ButtonVariant::Outline)
                            .control_size(ControlSize::Large)
                            .disabled(disabled)
                            .on_press(|st: &mut UiAppState| st.dispatch_command(Command::EndBlock))
                            .build(k)
                            .key("btn-debrief-end-block"),
                    )
                    .child(
                        Button::new("Start Next Block")
                            .variant(ButtonVariant::Submit)
                            .control_size(ControlSize::Large)
                            .shortcut("cmd+enter")
                            .show_shortcut()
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

    SurfaceLayout::legacy(
        s,
        col()
            .key("debrief-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
}
