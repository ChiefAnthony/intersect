use intersect_domain::MasteryLevel;
use intersect_protocol::SessionKind;
use rune::{Align, Cx, El, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, TextInput};

use crate::app::UiAppState;
use crate::components::header::{phase_label, stage_label};
use crate::theme;

fn focused_border(focused: bool) -> (f32, rune::Color) {
    if focused {
        (2.0, theme::accent_color())
    } else {
        (1.0, theme::border_subtle())
    }
}

fn section_title(label: &str, k: &Kit) -> El {
    text(label)
        .font(theme::caption_style(k))
        .color(theme::text_secondary())
}

fn kind_label(kind: SessionKind) -> &'static str {
    match kind {
        SessionKind::Study => "Study",
        SessionKind::Review => "Review",
    }
}

/// The keyboard-first study desk shown whenever no session is bound.
pub fn view_launcher(s: &UiAppState, k: &Kit, _cx: &mut Cx<UiAppState>) -> El {
    let ready = s.transport_ready() && !s.launcher.binding && !s.session_busy;
    let mut content = col()
        .key("launcher-content")
        .w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(20.0)
        .child(
            col()
                .key("launcher-heading")
                .w_full()
                .gap(4.0)
                .child(
                    text("Study Desk")
                        .key("launcher-title")
                        .font(theme::title_style(k))
                        .color(theme::text_primary()),
                )
                .child(
                    text(
                        "Pick up an open session, start a new mastery track, or clear what is due.",
                    )
                    .font(theme::body_style(k))
                    .color(theme::text_secondary()),
                ),
        );

    if let Some(notice) = &s.launcher.notice {
        content = content.child(
            col()
                .key("launcher-notice")
                .w_full()
                .padding(12.0)
                .gap(4.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::elevated_bg())
                .border(1.0, theme::warning_color())
                .child(
                    text(notice.clone())
                        .font(theme::body_style(k))
                        .color(theme::warning_color()),
                ),
        );
    }

    if s.launcher.binding || s.session_busy {
        content = content.child(
            col()
                .key("launcher-working")
                .w_full()
                .padding(12.0)
                .gap(4.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(theme::elevated_bg())
                .border(1.0, theme::accent_color())
                .child(
                    text("Starting your session…")
                        .font(theme::body_style(k))
                        .color(theme::accent_color()),
                )
                .child(
                    text("The tutor is preparing your session.")
                        .font(theme::caption_style(k))
                        .color(theme::text_secondary()),
                ),
        );
    }

    // Continue: open and recent sessions.
    content = content.child(section_title("CONTINUE", k));
    if s.launcher.sessions.is_empty() {
        content = content.child(
            text("No open sessions yet. Start a new mastery track below.")
                .font(theme::body_style(k))
                .color(theme::text_muted()),
        );
    } else {
        let mut list = col().key("launcher-sessions").w_full().gap(10.0);
        for (index, summary) in s.launcher.sessions.iter().enumerate() {
            let focused = s.launcher.focus == index;
            let (border_width, border_color) = focused_border(focused);
            let topic = summary
                .topic
                .as_ref()
                .and_then(|id| {
                    s.launcher
                        .topics
                        .iter()
                        .find(|topic| &topic.topic_id == id)
                        .map(|topic| topic.title.clone())
                })
                .unwrap_or_else(|| "Untitled session".to_owned());
            let focus = summary
                .visible_focus
                .as_ref()
                .map(|focus| focus.as_str().to_owned())
                .unwrap_or_else(|| "—".to_owned());
            let mut badges = row().gap(6.0).center_y().child(
                row()
                    .px(7.0)
                    .py(2.0)
                    .radius(5.0)
                    .fill(theme::code_bg())
                    .child(
                        text(kind_label(summary.kind))
                            .font(theme::caption_style(k))
                            .color(theme::text_secondary()),
                    ),
            );
            if summary.paused {
                badges = badges.child(
                    row()
                        .px(7.0)
                        .py(2.0)
                        .radius(5.0)
                        .fill(theme::elevated_bg())
                        .border(1.0, theme::warning_color())
                        .child(
                            text("Paused")
                                .font(theme::caption_style(k))
                                .color(theme::warning_color()),
                        ),
                );
            }

            list = list.child(
                col()
                    .key(format!("launcher-session-{index}"))
                    .role("button")
                    .label(format!("Open session {topic}"))
                    .focusable(ready)
                    .w_full()
                    .padding(14.0)
                    .gap(8.0)
                    .radius(theme::layout::CARD_RADIUS)
                    .fill(if focused {
                        theme::elevated_bg()
                    } else {
                        theme::panel_bg()
                    })
                    .border(border_width, border_color)
                    .child(
                        row()
                            .w_full()
                            .gap(10.0)
                            .center_y()
                            .child(
                                text(topic)
                                    .font(theme::heading_style(k))
                                    .color(theme::text_primary()),
                            )
                            .child(badges)
                            .child(spacer())
                            .child(
                                text(format!(
                                    "{} · {}",
                                    phase_label(summary.phase),
                                    stage_label(summary.stage)
                                ))
                                .font(theme::caption_style(k))
                                .color(theme::text_muted()),
                            ),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(14.0)
                            .center_y()
                            .child(
                                text(format!("Focus: {focus}"))
                                    .font(theme::mono_style(k))
                                    .color(theme::text_secondary()),
                            )
                            .child(
                                text(format!(
                                    "Last activity {}",
                                    summary.last_activity_at.format("%Y-%m-%d %H:%M UTC")
                                ))
                                .font(theme::caption_style(k))
                                .color(theme::text_muted()),
                            ),
                    )
                    .on_press(move |state: &mut UiAppState| {
                        state.launcher.focus = index;
                        state.activate_launcher_row();
                    }),
            );
        }
        content = content.child(list);
    }

    // New mastery track form.
    let form_row = s.launcher.sessions.len();
    let form_focused = s.launcher.focus == form_row;
    let (form_border, form_color) = focused_border(form_focused);
    let mut levels = row().w_full().gap(6.0).center_y().child(
        text("Target level")
            .font(theme::caption_style(k))
            .color(theme::text_secondary()),
    );
    levels = levels.child(
        Button::new("Default")
            .variant(if s.launcher.target_level.is_none() {
                ButtonVariant::Submit
            } else {
                ButtonVariant::GhostMuted
            })
            .control_size(ControlSize::Mini)
            .on_press(|state: &mut UiAppState| state.set_launcher_target_level(None))
            .build(k),
    );
    for level in 1..=5u8 {
        let Some(mastery) = MasteryLevel::new(level).ok() else {
            continue;
        };
        levels = levels.child(
            Button::new(mastery.label())
                .variant(if s.launcher.target_level == Some(mastery) {
                    ButtonVariant::Submit
                } else {
                    ButtonVariant::GhostMuted
                })
                .control_size(ControlSize::Mini)
                .on_press(move |state: &mut UiAppState| {
                    state.set_launcher_target_level(Some(mastery))
                })
                .build(k),
        );
    }

    let mut topic_chips = row().w_full().gap(6.0).center_y();
    if !s.launcher.topics.is_empty() {
        topic_chips = topic_chips.child(
            text("Vault topics")
                .font(theme::caption_style(k))
                .color(theme::text_muted()),
        );
        for topic in s.launcher.topics.iter().take(6) {
            let title = topic.title.clone();
            topic_chips = topic_chips.child(
                Button::new(title.clone())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Mini)
                    .on_press(move |state: &mut UiAppState| {
                        state.launcher.topic_input = rune::TextEdit::new(title.clone());
                    })
                    .build(k),
            );
        }
    }

    content = content.child(
        col()
            .key("launcher-new-track")
            .w_full()
            .padding(theme::layout::CARD_PADDING)
            .gap(10.0)
            .radius(theme::layout::CARD_RADIUS)
            .fill(theme::panel_bg())
            .border(form_border, form_color)
            .child(section_title("NEW MASTERY TRACK", k))
            .child(
                TextInput::new(&s.launcher.topic_input)
                    .placeholder("What do you want to master?")
                    .label("Topic")
                    .width(None)
                    .on_edit(|state: &mut UiAppState| &mut state.launcher.topic_input)
                    .on_submit(|state: &mut UiAppState, _tx| state.start_track_from_form())
                    .build(k)
                    .key("launcher-topic"),
            )
            .child(topic_chips)
            .child(levels)
            .child(
                row()
                    .w_full()
                    .gap(10.0)
                    .center_y()
                    .child(
                        Button::new(if s.launcher.ambiguous {
                            "Ambiguous intent: on"
                        } else {
                            "Ambiguous intent: off"
                        })
                        .variant(if s.launcher.ambiguous {
                            ButtonVariant::Outline
                        } else {
                            ButtonVariant::GhostMuted
                        })
                        .control_size(ControlSize::Mini)
                        .on_press(|state: &mut UiAppState| state.toggle_launcher_ambiguous())
                        .build(k),
                    )
                    .child(
                        text("Ask one disambiguation question before mapping.")
                            .font(theme::caption_style(k))
                            .color(theme::text_muted()),
                    )
                    .child(spacer())
                    .child(
                        Button::new("Start Track")
                            .variant(ButtonVariant::Submit)
                            .control_size(ControlSize::Regular)
                            .disabled(!ready)
                            .on_press(|state: &mut UiAppState| state.start_track_from_form())
                            .build(k)
                            .key("btn-launcher-start-track"),
                    ),
            ),
    );

    // Review.
    content = content.child(section_title("REVIEW", k));
    let review_rows = [
        (
            s.launcher.sessions.len() + 1,
            "Quick",
            "Clear a short due queue.",
        ),
        (
            s.launcher.sessions.len() + 2,
            "Full",
            "Work everything that is due.",
        ),
    ];
    let mut review_list = col().key("launcher-reviews").w_full().gap(10.0);
    for (row_index, label, subtitle) in review_rows {
        let focused = s.launcher.focus == row_index;
        let (border_width, border_color) = focused_border(focused);
        review_list = review_list.child(
            col()
                .key(format!("launcher-review-{label}"))
                .role("button")
                .label(format!("{label} review"))
                .focusable(ready)
                .w_full()
                .padding(14.0)
                .gap(4.0)
                .radius(theme::layout::CARD_RADIUS)
                .fill(if focused {
                    theme::elevated_bg()
                } else {
                    theme::panel_bg()
                })
                .border(border_width, border_color)
                .child(
                    text(label)
                        .font(theme::heading_style(k))
                        .color(theme::text_primary()),
                )
                .child(
                    text(subtitle)
                        .font(theme::body_style(k))
                        .color(theme::text_secondary()),
                )
                .on_press(move |state: &mut UiAppState| {
                    state.launcher.focus = row_index;
                    state.activate_launcher_row();
                }),
        );
    }
    content = content.child(review_list);

    // Captures.
    content = content.child(section_title("CAPTURED CONCEPTS", k));
    if s.launcher.captures.is_empty() {
        content = content.child(
            text("No captured concepts are waiting.")
                .font(theme::body_style(k))
                .color(theme::text_muted()),
        );
    } else {
        let mut capture_list = col().key("launcher-captures").w_full().gap(10.0);
        for (index, capture) in s.launcher.captures.iter().enumerate() {
            let row_index = s.launcher.sessions.len() + 3 + index;
            let focused = s.launcher.focus == row_index;
            let (border_width, border_color) = focused_border(focused);
            let source = capture
                .source
                .as_ref()
                .map(|source| match source.line {
                    Some(line) => format!("{}:{line}", source.path),
                    None => source.path.clone(),
                })
                .unwrap_or_else(|| "unsourced".to_owned());
            capture_list = capture_list.child(
                col()
                    .key(format!("launcher-capture-{index}"))
                    .role("button")
                    .label(format!("Start a track from capture {}", capture.concept))
                    .focusable(ready)
                    .w_full()
                    .padding(14.0)
                    .gap(6.0)
                    .radius(theme::layout::CARD_RADIUS)
                    .fill(if focused {
                        theme::elevated_bg()
                    } else {
                        theme::panel_bg()
                    })
                    .border(border_width, border_color)
                    .child(
                        text(capture.concept.clone())
                            .font(theme::heading_style(k))
                            .color(theme::text_primary()),
                    )
                    .child(
                        row()
                            .w_full()
                            .gap(14.0)
                            .center_y()
                            .child(
                                text(source)
                                    .font(theme::mono_style(k))
                                    .color(theme::text_secondary()),
                            )
                            .child(
                                text(format!(
                                    "Captured {}",
                                    capture.captured_at.format("%Y-%m-%d %H:%M UTC")
                                ))
                                .font(theme::caption_style(k))
                                .color(theme::text_muted()),
                            ),
                    )
                    .on_press(move |state: &mut UiAppState| {
                        state.launcher.focus = row_index;
                        state.activate_launcher_row();
                    }),
            );
        }
        content = content.child(capture_list);
    }

    content = content.child(
        text("Up / Down or Tab moves. Enter or Cmd+Enter opens the focused row.")
            .font(theme::caption_style(k))
            .color(theme::text_muted()),
    );

    col()
        .key("launcher-surface")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .padding(28.0)
        .align(Align::Center)
        .child(content)
}
