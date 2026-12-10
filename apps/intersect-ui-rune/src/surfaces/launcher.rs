use intersect_domain::MasteryLevel;
use intersect_protocol::SessionKind;
use rune::{Align, Cx, El, ScrollSpec, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Switch, TextInput};

use crate::app::UiAppState;
use crate::components::shell::SurfaceLayout;
use crate::components::shell::{phase_label, stage_label};
use crate::theme;
use crate::transport::ConnectionStatus;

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

fn badge(label: impl Into<String>, border: rune::Color, k: &Kit) -> El {
    row()
        .px(7.0)
        .py(2.0)
        .radius(5.0)
        .fill(theme::code_bg())
        .border(1.0, border)
        .child(
            text(label)
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        )
}

/// Calm connection state shown on the desk while the daemon is not ready.
fn connection_card(connection: &ConnectionStatus, k: &Kit) -> El {
    let detail = match connection {
        ConnectionStatus::Connecting => "Your desk fills in as soon as the study daemon answers.",
        ConnectionStatus::Disconnected { .. } => {
            "Your place is kept while the app retries in the background."
        }
        _ => "Your place is kept. The desk fills in when the daemon answers.",
    };
    col()
        .key("launcher-connection")
        .w_full()
        .padding(10.0)
        .gap(2.0)
        .radius(theme::layout::CARD_RADIUS)
        .fill(theme::elevated_bg())
        .border(1.0, theme::warning_color())
        .child(
            text(connection.label())
                .font(theme::body_style(k))
                .color(theme::warning_color()),
        )
        .child(
            text(detail)
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        )
}

fn session_card(s: &UiAppState, k: &Kit, index: usize, ready: bool) -> El {
    let summary = &s.launcher.sessions[index];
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

    let mut badges =
        row()
            .gap(6.0)
            .center_y()
            .child(badge(kind_label(summary.kind), theme::border_subtle(), k));
    if summary.paused {
        badges = badges.child(badge("Paused", theme::warning_color(), k));
    }

    col()
        .key(format!("launcher-session-{index}"))
        .role("button")
        .label(format!("Open session {topic}"))
        .focusable(ready)
        .w_full()
        .padding(10.0)
        .gap(4.0)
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
                .gap(8.0)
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
                .gap(10.0)
                .center_y()
                .child(
                    text(format!("Focus: {focus}"))
                        .font(theme::caption_style(k))
                        .color(theme::text_secondary()),
                )
                .child(spacer())
                .child(
                    text(format!(
                        "Last activity {}",
                        summary.last_activity_at.format("%Y-%m-%d")
                    ))
                    .font(theme::caption_style(k))
                    .color(theme::text_muted()),
                ),
        )
        .on_press(move |state: &mut UiAppState| {
            state.launcher.focus = index;
            state.activate_launcher_row();
        })
}

fn review_card(
    s: &UiAppState,
    k: &Kit,
    row_index: usize,
    label: &'static str,
    subtitle: &'static str,
    ready: bool,
) -> El {
    let focused = s.launcher.focus == row_index;
    let (border_width, border_color) = focused_border(focused);
    col()
        .key(format!("launcher-review-{label}"))
        .role("button")
        .label(format!("{label} review"))
        .focusable(ready)
        .grow(1.0)
        .min_w(0.0)
        .padding(10.0)
        .gap(2.0)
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
                .w_full()
                .wrap()
                .font(theme::caption_style(k))
                .color(theme::text_secondary()),
        )
        .on_press(move |state: &mut UiAppState| {
            state.launcher.focus = row_index;
            state.activate_launcher_row();
        })
}

fn capture_card(s: &UiAppState, k: &Kit, index: usize, ready: bool) -> El {
    let capture = &s.launcher.captures[index];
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
    col()
        .key(format!("launcher-capture-{index}"))
        .role("button")
        .label(format!("Start a track from capture {}", capture.concept))
        .focusable(ready)
        .w_full()
        .padding(10.0)
        .gap(3.0)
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
                .gap(10.0)
                .center_y()
                .child(
                    text(source)
                        .font(theme::caption_style(k))
                        .color(theme::text_secondary()),
                )
                .child(spacer())
                .child(
                    text(format!(
                        "Captured {}",
                        capture.captured_at.format("%Y-%m-%d")
                    ))
                    .font(theme::caption_style(k))
                    .color(theme::text_muted()),
                ),
        )
        .on_press(move |state: &mut UiAppState| {
            state.launcher.focus = row_index;
            state.activate_launcher_row();
        })
}

fn new_track_form(s: &UiAppState, k: &Kit, ready: bool) -> El {
    let form_row = s.launcher.sessions.len();
    let form_focused = s.launcher.focus == form_row;
    let (form_border, form_color) = focused_border(form_focused);

    let mut level_buttons = col().key("launcher-levels").w_full().gap(6.0);
    let mut level_row = row().w_full().gap(6.0).center_y();
    level_row = level_row.child(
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
        level_row = level_row.child(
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
        if level == 2 {
            level_buttons = level_buttons.child(level_row);
            level_row = row().w_full().gap(6.0).center_y();
        }
    }
    level_buttons = level_buttons.child(level_row);

    let mut topic_chips = row().w_full().gap(6.0).center_y();
    if !s.launcher.topics.is_empty() {
        topic_chips = topic_chips.child(
            text("Vault topics")
                .font(theme::caption_style(k))
                .color(theme::text_muted()),
        );
        for topic in s.launcher.topics.iter().take(4) {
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

    col()
        .key("launcher-new-track")
        .w_full()
        .padding(12.0)
        .gap(8.0)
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
        .child(
            col()
                .w_full()
                .gap(4.0)
                .child(
                    text("Target level")
                        .font(theme::caption_style(k))
                        .color(theme::text_secondary()),
                )
                .child(level_buttons),
        )
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(
                    Switch::new(s.launcher.ambiguous)
                        .label("Ambiguous intent")
                        .on_toggle(|state: &mut UiAppState| state.toggle_launcher_ambiguous())
                        .build(k)
                        .key("launcher-ambiguous"),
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
        )
        .child(
            text("Ask one disambiguation question before mapping.")
                .w_full()
                .wrap()
                .font(theme::caption_style(k))
                .color(theme::text_muted()),
        )
}

/// The Study Desk's own list for the sidebar's middle while no session is open. `None` until
/// the Study Desk screen fills it in.
pub fn sidebar_section(_state: &UiAppState, _k: &Kit) -> Option<El> {
    None
}

/// The keyboard-first study desk shown whenever no session is bound.
pub fn view_launcher(s: &UiAppState, k: &Kit, _cx: &mut Cx<UiAppState>) -> SurfaceLayout {
    let ready = s.transport_ready() && !s.launcher.binding && !s.session_busy;

    let mut content = col()
        .key("launcher-content")
        .w_full()
        .max_w(theme::layout::MAX_SURFACE_WIDTH)
        .self_center()
        .gap(14.0)
        .child(
            col()
                .key("launcher-heading")
                .w_full()
                .gap(2.0)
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

    if !s.transport_ready() {
        content = content.child(connection_card(&s.connection, k));
    }

    if let Some(notice) = &s.launcher.notice {
        content = content.child(
            col()
                .key("launcher-notice")
                .w_full()
                .padding(8.0)
                .gap(2.0)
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
                .padding(10.0)
                .gap(2.0)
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

    // Left column: continue an open session, or start a new mastery track.
    let mut left = col().key("launcher-left").grow(1.0).min_w(0.0).gap(12.0);
    left = left.child(section_title("CONTINUE", k));
    if s.launcher.sessions.is_empty() {
        left = left.child(
            text("No open sessions yet. Start a new mastery track here.")
                .font(theme::body_style(k))
                .color(theme::text_muted()),
        );
    } else {
        let mut list = col().key("launcher-sessions").w_full().gap(8.0);
        for index in 0..s.launcher.sessions.len() {
            list = list.child(session_card(s, k, index, ready));
        }
        left = left.child(list);
    }
    left = left.child(new_track_form(s, k, ready));

    // Right column: due reviews and captured concepts.
    let mut right = col().key("launcher-right").grow(1.0).min_w(0.0).gap(12.0);
    right = right.child(section_title("REVIEW", k));
    right = right.child(
        row()
            .key("launcher-reviews")
            .w_full()
            .gap(10.0)
            .items_start()
            .child(review_card(
                s,
                k,
                s.launcher.sessions.len() + 1,
                "Quick",
                "Clear a short due queue.",
                ready,
            ))
            .child(review_card(
                s,
                k,
                s.launcher.sessions.len() + 2,
                "Full",
                "Work everything that is due.",
                ready,
            )),
    );

    right = right.child(section_title("CAPTURED CONCEPTS", k));
    if s.launcher.captures.is_empty() {
        right = right.child(
            text("No captured concepts are waiting.")
                .font(theme::body_style(k))
                .color(theme::text_muted()),
        );
    } else {
        let mut capture_list = col().key("launcher-captures").w_full().gap(8.0);
        for index in 0..s.launcher.captures.len() {
            capture_list = capture_list.child(capture_card(s, k, index, ready));
        }
        right = right.child(capture_list);
    }

    content = content.child(
        row()
            .key("launcher-columns")
            .w_full()
            .gap(24.0)
            .items_start()
            .child(left)
            .child(right),
    );

    SurfaceLayout::legacy(
        s,
        col()
            .key("launcher-surface")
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
