//! The Study Desk: the home page while no session is open. The column holds the topics, the
//! one next action and the notices; the glass card holds the new-track form; the sidebar's
//! middle lists what is open (Continue, Review, Captured concepts).

use intersect_domain::{MasteryLevel, SessionStage, SourceKind};
use intersect_protocol::{SessionKind, SessionSummary, TopicSummary};
use rune::{El, ScrollSpec, col, el, icon, row, spacer, text};
use rune_kit::{Kit, TextInput, glyphs};

use crate::app::{DeskSection, LauncherRow, UiAppState};
use crate::components::ds::{
    self, Chip, PrimaryButton, QuietButton, Severity, focusable, level_name,
};
use crate::components::row_menu::with_row_menu;
use crate::components::shell::SurfaceLayout;
use crate::removal::{RemovalItem, TopicKind};
use crate::surfaces::desk_library;
use crate::theme::{self, layout};
use crate::transport::ConnectionStatus;

/// One line: the title, then what there is to know about it.
const TOPIC_ROW_HEIGHT: f32 = 36.0;
const TOPIC_META_WIDTH: f32 = 280.0;
const SIDEBAR_ROW_HEIGHT: f32 = 28.0;
/// Three full chapter-chip rows (28px) plus two 8px gaps: 100px, on the 4px grid.
const CHAPTERS_MAX_HEIGHT: f32 = layout::SPACE_8 * 3.0 + layout::SPACE_1;
/// Two chapter chips fit side by side in the 760px card at this bound.
const CHAPTER_CHIP_WIDTH: f32 = layout::SPACE_8 * 10.0;
/// The chooser grows the floating card from about 207px to about 347px, past the shell's
/// 320px estimate. Keep the Study Desk body clear of the taller card when it is scrolled to
/// the end.
const CHAPTER_CHOOSER_CLEARANCE: f32 = layout::SPACE_8;

/// Rows and buttons act only while the daemon answers and no request is in flight.
fn launcher_ready(s: &UiAppState) -> bool {
    s.transport_ready() && !s.launcher.binding && !s.session_busy
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The stage in sentence case ("Frontier climb").
fn stage_words(stage: SessionStage) -> &'static str {
    match stage {
        SessionStage::ColdRecall => "Cold recall",
        SessionStage::FrontierClimb => "Frontier climb",
        SessionStage::CompressedSynthesis => "Synthesis",
        SessionStage::Debrief => "Debrief",
    }
}

/// The topic's display name from the vault's topic list; sessions with no topic are named by
/// their kind.
fn session_name(s: &UiAppState, summary: &SessionSummary) -> String {
    summary
        .topic
        .as_ref()
        .and_then(|id| {
            s.launcher
                .topics
                .iter()
                .find(|topic| &topic.topic_id == id)
                .map(|topic| topic.title.clone())
        })
        .unwrap_or_else(|| match summary.kind {
            SessionKind::Review => "Mixed review".to_owned(),
            SessionKind::Study => "Untitled session".to_owned(),
        })
}

/// What `⌘↵` does on the focused row, as the primary button's label.
fn primary_label(s: &UiAppState) -> String {
    match s.launcher.row(s.launcher.focus) {
        Some(LauncherRow::Session(index)) => {
            let summary = &s.launcher.sessions[index];
            let verb = if summary.paused { "Resume" } else { "Continue" };
            format!("{verb} {}", session_name(s, summary))
        }
        Some(LauncherRow::QuickReview) => "Start quick review".to_owned(),
        Some(LauncherRow::FullReview) => "Start full review".to_owned(),
        Some(LauncherRow::Capture(_)) => "Start track from capture".to_owned(),
        Some(LauncherRow::StartTrack) | None => "Start track".to_owned(),
    }
}

fn hint(text_: impl Into<String>, k: &Kit) -> El {
    text(text_)
        .w_full()
        .wrap()
        .font(theme::lesson_hint_style(k))
        .color(theme::ink_secondary())
}

/// The daemon is not ready: a quiet line, a notice when it is lost.
fn connection_notice(connection: &ConnectionStatus, k: &Kit) -> El {
    match connection {
        ConnectionStatus::Connecting => {
            ds::notice_busy("Connecting to the study daemon…", k).key("launcher-connection")
        }
        ConnectionStatus::Disconnected { .. } => ds::notice(
            Severity::Warning,
            &connection.label(),
            "Your place is kept while the app retries in the background.",
            k,
        )
        .key("launcher-connection"),
        _ => ds::notice(
            Severity::Warning,
            &connection.label(),
            "Your place is kept. The desk fills in when the daemon answers.",
            k,
        )
        .key("launcher-connection"),
    }
}

/// The meta line under a topic: size, the open session's state, and when it was last studied.
pub(crate) fn topic_meta(s: &UiAppState, topic: &TopicSummary) -> String {
    if topic.is_book_container {
        let chapters = s
            .launcher
            .topics
            .iter()
            .filter(|child| child.parent_topic.as_ref() == Some(&topic.topic_id))
            .count();
        return format!("Book · {}", plural(chapters, "chapter", "chapters"));
    }
    let mut items = if topic.subskill_count == 0 {
        vec!["Not started".to_owned()]
    } else {
        vec![plural(topic.subskill_count, "skill", "skills")]
    };
    let latest = s
        .launcher
        .sessions
        .iter()
        .filter(|summary| summary.topic.as_ref() == Some(&topic.topic_id))
        .max_by_key(|summary| summary.last_activity_at);
    if let Some(summary) = latest {
        items.push(match summary.kind {
            SessionKind::Review => "Review".to_owned(),
            SessionKind::Study => stage_words(summary.stage).to_owned(),
        });
        if summary.paused {
            items.push("Paused".to_owned());
        }
        items.push(format!(
            "Last studied {}",
            summary.last_activity_at.format("%b %-d")
        ));
    } else if topic.subskill_count > 0 {
        items.push(format!("Target {}", level_name(topic.target_level)));
    }
    items.join(" · ")
}

/// One root topic and the child chapters grouped under it, in list order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TopicGroup {
    pub root: usize,
    pub children: Vec<usize>,
}

/// Group book children beneath their parent while leaving unrelated roots in place.
pub(crate) fn topic_groups(topics: &[TopicSummary]) -> Vec<TopicGroup> {
    let mut groups = Vec::new();
    for (root, topic) in topics.iter().enumerate() {
        let has_known_parent = topic
            .parent_topic
            .as_ref()
            .is_some_and(|parent| topics.iter().any(|candidate| &candidate.topic_id == parent));
        if has_known_parent {
            continue;
        }
        let children = topics
            .iter()
            .enumerate()
            .filter(|(_, child)| child.parent_topic.as_ref() == Some(&topic.topic_id))
            .map(|(index, _)| index)
            .collect();
        groups.push(TopicGroup { root, children });
    }
    groups
}

/// A topic's title with its meta at the right, on one line.
fn topic_line(s: &UiAppState, topic: &TopicSummary, k: &Kit) -> El {
    row()
        .grow(1.0)
        .min_w(0.0)
        .gap(layout::SPACE_3)
        .center_y()
        .child(
            text(topic.title.clone())
                .font(theme::ui_style(k))
                .color(theme::ink())
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .a11y_hidden(),
        )
        .child(
            text(topic_meta(s, topic))
                .font(theme::ui_small_style(k))
                .color(theme::ink_muted())
                .max_w(TOPIC_META_WIDTH)
                .truncate()
                .a11y_hidden(),
        )
}

/// The little arrow that says whether what is under it is showing.
fn chevron(open: bool) -> El {
    icon(
        if open {
            &glyphs::CHEVRON_DOWN
        } else {
            &glyphs::CHEVRON_RIGHT
        },
        16.0,
    )
    .color(theme::ink_muted())
    .a11y_hidden()
}

/// A list heading that folds the list away.
pub(crate) fn section_heading(
    s: &UiAppState,
    section: DeskSection,
    label: &str,
    count: usize,
    k: &Kit,
) -> El {
    let open = !s.launcher.collapsed.contains(&section);
    let text_ = if open {
        label.to_owned()
    } else {
        format!("{label} · {count}")
    };
    let e = row()
        .key(format!("desk-section-{section:?}"))
        .role("button")
        .label(label.to_owned())
        .expanded(open)
        .w_full()
        .h(SIDEBAR_ROW_HEIGHT)
        .px(layout::SPACE_1)
        .gap(layout::SPACE_1)
        .center_y()
        .radius(layout::RADIUS_SM)
        .hover_fill(theme::fill_subtle())
        .press_fill(theme::fill_selected())
        .child(chevron(open))
        .child(
            text(text_)
                .font(theme::label_style(k))
                .color(theme::ink_muted())
                .a11y_hidden(),
        );
    focusable(e, true)
        .on_press(move |state: &mut UiAppState| state.launcher.toggle_section(section))
}

pub(crate) fn section_open(s: &UiAppState, section: DeskSection) -> bool {
    !s.launcher.collapsed.contains(&section)
}

/// A topic as a quiet row. Pressing it starts that exact topic; child chapters indent one
/// step under their book.
fn topic_row(s: &UiAppState, index: usize, indented: bool, k: &Kit) -> El {
    let topic = &s.launcher.topics[index];
    let selected = s.launcher.selected_topic.as_ref() == Some(&topic.topic_id);
    let e = row()
        .key(format!("launcher-topic-{index}"))
        .role("button")
        .label(format!("Start {}", topic.title))
        .h(TOPIC_ROW_HEIGHT)
        .px(layout::SPACE_3)
        .pl(if indented {
            // Under the book's title: past its arrow and the gap after it.
            layout::SPACE_3 + 16.0 + layout::SPACE_2
        } else {
            layout::SPACE_3
        })
        .center_y()
        .radius(layout::RADIUS_SM)
        .fill(if selected {
            theme::fill_selected()
        } else {
            rune::Color::TRANSPARENT
        })
        .hover_fill(if selected {
            theme::fill_selected()
        } else {
            theme::fill_subtle()
        })
        .press_fill(theme::fill_selected())
        .child(topic_line(s, topic, k));
    let e = focusable(e, true).on_press(move |state: &mut UiAppState| {
        state.start_track_from_topic(index);
    });
    with_row_menu(e, topic_item(topic), s, k)
}

/// The "…" menu's item for a topic row: a track, a chapter of a book, or the book itself.
pub(crate) fn topic_item(topic: &TopicSummary) -> RemovalItem {
    RemovalItem::Topic {
        topic_id: topic.topic_id.clone(),
        title: topic.title.clone(),
        kind: if topic.is_book_container {
            TopicKind::Book
        } else if topic.parent_topic.is_some() {
            TopicKind::Chapter
        } else {
            TopicKind::Track
        },
    }
}

/// A book: pressing it shows or hides its chapters.
fn book_header(s: &UiAppState, index: usize, k: &Kit) -> El {
    let topic = &s.launcher.topics[index];
    let open = s.launcher.open_books.contains(&topic.topic_id);
    let id = topic.topic_id.clone();
    let header = row()
        .key(format!("launcher-book-{index}"))
        .role("button")
        .label(format!("{}, {}", topic.title, topic_meta(s, topic)))
        .expanded(open)
        .h(TOPIC_ROW_HEIGHT)
        .px(layout::SPACE_3)
        .gap(layout::SPACE_2)
        .center_y()
        .radius(layout::RADIUS_SM)
        .hover_fill(theme::fill_subtle())
        .press_fill(theme::fill_selected())
        .child(chevron(open))
        .child(topic_line(s, topic, k));
    let header = focusable(header, true)
        .on_press(move |state: &mut UiAppState| state.launcher.toggle_book(&id));
    with_row_menu(header, topic_item(topic), s, k)
}

fn source_chips(s: &UiAppState, k: &Kit) -> El {
    let mut chips = row()
        .key("launcher-sources")
        .grow(1.0)
        .min_w(0.0)
        .gap(layout::SPACE_2)
        .flex_wrap();
    for source in &s.launcher.sources {
        let id = source.source_id.clone();
        let selected = s.launcher.selected_sources.contains(&id);
        chips = chips.child(
            Chip::new(source.title.clone())
                .pressed(selected)
                .on_press(move |state: &mut UiAppState| state.toggle_launcher_source(id.clone()))
                .build(k),
        );
    }
    chips
}

/// The bounded chapter chooser: only a single multi-section source offers it.
fn chapter_chooser_visible(s: &UiAppState) -> bool {
    s.launcher
        .selected_outline()
        .is_some_and(|outline| outline.sections.len() > 1)
}

fn chapter_chooser(s: &UiAppState, k: &Kit) -> Option<El> {
    let outline = s.launcher.selected_outline()?;
    if outline.sections.len() <= 1 {
        return None;
    }
    let label = if matches!(outline.source.kind, SourceKind::Pdf) {
        "Chapters"
    } else {
        "Sections"
    };
    let mut chips = row()
        .key("launcher-chapters")
        .w_full()
        .gap(layout::SPACE_2)
        .flex_wrap();
    for section in &outline.sections {
        let index = section.section_index;
        let selected = s.launcher.selected_chapters.contains(&index);
        let label = match section.page_start.filter(|page| *page > 0) {
            Some(page) => format!("{} · p. {page}", section.title),
            None => section.title.clone(),
        };
        chips = chips.child(
            Chip::new(label)
                .pressed(selected)
                .max_width(CHAPTER_CHIP_WIDTH)
                .on_press(move |state: &mut UiAppState| {
                    state.toggle_launcher_chapter(index);
                })
                .build(k),
        );
    }
    Some(
        col()
            .key("launcher-chapter-chooser")
            .w_full()
            .gap(layout::SPACE_2)
            .child(
                text(label)
                    .font(theme::label_style(k))
                    .color(theme::ink_muted()),
            )
            .child(
                col()
                    .key("launcher-chapter-scroll")
                    .w_full()
                    .min_h(0.0)
                    .h(CHAPTERS_MAX_HEIGHT)
                    .scroll(ScrollSpec::default())
                    .child(chips),
            ),
    )
}

fn level_chips(s: &UiAppState, k: &Kit) -> El {
    let mut chips = row()
        .key("launcher-levels")
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .child(
            Chip::new("Default")
                .pressed(s.launcher.target_level.is_none())
                .on_press(|state: &mut UiAppState| state.set_launcher_target_level(None))
                .build(k),
        );
    for level in 1..=5u8 {
        let Ok(mastery) = MasteryLevel::new(level) else {
            continue;
        };
        chips = chips.child(
            Chip::new(level_name(mastery))
                .pressed(s.launcher.target_level == Some(mastery))
                .on_press(move |state: &mut UiAppState| {
                    state.set_launcher_target_level(Some(mastery))
                })
                .build(k),
        );
    }
    chips
}

/// The new-track form for the glass card. "Start track" is the view's primary button while the
/// form row is the focused one, a quiet button otherwise.
fn new_track_card(s: &UiAppState, k: &Kit, ready: bool, primary_here: bool) -> El {
    let start = if primary_here {
        PrimaryButton::new("Start track")
            .shortcut("cmd+enter")
            .disabled(!ready)
            .on_press(|state: &mut UiAppState| state.start_track_from_form())
            .build(k)
    } else {
        QuietButton::new("Start track")
            .disabled(!ready)
            .on_press(|state: &mut UiAppState| state.start_track_from_form())
            .build(k)
    }
    .key("btn-launcher-start-track");

    let mut card = col()
        .key("launcher-new-track")
        .w_full()
        .gap(layout::SPACE_3)
        .child(
            text("New mastery track")
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        )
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
        .child(
            row()
                .w_full()
                .gap(layout::SPACE_3)
                .center_y()
                .child(
                    text("Target level")
                        .font(theme::label_style(k))
                        .color(theme::ink_muted()),
                )
                .child(level_chips(s, k)),
        );
    if !s.launcher.sources.is_empty() {
        card = card.child(
            row()
                .w_full()
                .gap(layout::SPACE_3)
                .center_y()
                .child(
                    text("Sources")
                        .font(theme::label_style(k))
                        .color(theme::ink_muted()),
                )
                .child(source_chips(s, k)),
        );
    }
    if let Some(chooser) = chapter_chooser(s, k) {
        card = card.child(chooser);
    }
    card.child(
        row()
            .w_full()
            .gap(layout::SPACE_3)
            .center_y()
            .child(spacer())
            .child(start),
    )
}

// ---- Sidebar ------------------------------------------------------------------------------

/// A short, clickable sidebar row; the focused row takes `fill_selected()`. `menu` adds the
/// row's "…" control.
#[allow(clippy::too_many_arguments)]
fn sidebar_row(
    key: String,
    a11y: String,
    name: String,
    trailing: Option<El>,
    row_index: usize,
    menu: Option<RemovalItem>,
    s: &UiAppState,
    k: &Kit,
) -> El {
    let ready = launcher_ready(s);
    let focused = s.launcher.focus == row_index;
    let mut e = row()
        .key(key)
        .role("button")
        .label(a11y)
        .h(SIDEBAR_ROW_HEIGHT)
        .px(layout::SPACE_2)
        .gap(layout::SPACE_2)
        .center_y()
        .radius(layout::RADIUS_SM)
        .fill(if focused {
            theme::fill_selected()
        } else {
            rune::Color::TRANSPARENT
        })
        .hover_fill(if focused {
            theme::fill_selected()
        } else {
            theme::fill_subtle()
        })
        .press_fill(theme::fill_selected())
        .child(
            text(name)
                .font(theme::ui_small_style(k))
                .color(if focused {
                    theme::ink_strong()
                } else {
                    theme::ink_secondary()
                })
                .truncate()
                .a11y_hidden(),
        );
    if let Some(trailing) = trailing {
        e = e.child(spacer()).child(trailing);
    }
    let e = focusable(e, ready).on_press(move |state: &mut UiAppState| {
        state.launcher.focus = row_index;
        state.activate_launcher_row();
    });
    match menu {
        Some(item) => with_row_menu(e, item, s, k),
        None => e.w_full(),
    }
}

fn muted_label(label: impl Into<String>, k: &Kit) -> El {
    text(label)
        .font(theme::ui_small_style(k))
        .color(theme::ink_muted())
        .a11y_hidden()
}

/// A paused session: the warning dot, then the word.
fn paused_marker(k: &Kit) -> El {
    row()
        .gap(layout::SPACE_2)
        .center_y()
        .child(
            el().size(layout::STATUS_DOT, layout::STATUS_DOT)
                .radius(layout::RADIUS_FULL)
                .fill(theme::warning_color())
                .a11y_hidden(),
        )
        .child(muted_label("Paused", k))
}

/// The Study Desk's own list for the sidebar's middle while no session is open: the open
/// sessions, the reviews and the captured concepts. Row order follows `LauncherState::row`.
pub fn sidebar_section(state: &UiAppState, k: &Kit) -> Option<El> {
    let sessions = state.launcher.sessions.len();
    let mut section = col().key("launcher-sidebar").w_full().gap(layout::SPACE_4);

    if sessions > 0 {
        let mut list = col()
            .key("launcher-sessions")
            .w_full()
            .child(section_heading(
                state,
                DeskSection::Continue,
                "Continue",
                sessions,
                k,
            ));
        let open = section_open(state, DeskSection::Continue);
        for (index, summary) in state.launcher.sessions.iter().enumerate().filter(|_| open) {
            let name = session_name(state, summary);
            let trailing = if summary.paused {
                Some(paused_marker(k))
            } else {
                Some(muted_label(
                    match summary.kind {
                        SessionKind::Study => "Study",
                        SessionKind::Review => "Review",
                    },
                    k,
                ))
            };
            list = list.child(sidebar_row(
                format!("launcher-session-{index}"),
                format!("Open session {name}"),
                name,
                trailing,
                index,
                Some(RemovalItem::Session {
                    session_id: summary.session_id.clone(),
                    title: session_name(state, summary),
                }),
                state,
                k,
            ));
        }
        section = section.child(list);
    }

    let mut reviews = col()
        .key("launcher-reviews")
        .w_full()
        .child(section_heading(state, DeskSection::Review, "Review", 2, k));
    if section_open(state, DeskSection::Review) {
        reviews = reviews
            .child(sidebar_row(
                "launcher-review-Quick".to_owned(),
                "Quick review".to_owned(),
                "Quick".to_owned(),
                Some(muted_label("Short queue", k)),
                sessions + 1,
                None,
                state,
                k,
            ))
            .child(sidebar_row(
                "launcher-review-Full".to_owned(),
                "Full review".to_owned(),
                "Full".to_owned(),
                Some(muted_label("Everything due", k)),
                sessions + 2,
                None,
                state,
                k,
            ));
    }
    section = section.child(reviews);

    if !state.launcher.captures.is_empty() {
        let mut list = col()
            .key("launcher-captures")
            .w_full()
            .child(section_heading(
                state,
                DeskSection::Captures,
                "Captured concepts",
                state.launcher.captures.len(),
                k,
            ));
        let open = section_open(state, DeskSection::Captures);
        for (index, capture) in state.launcher.captures.iter().enumerate().filter(|_| open) {
            list = list.child(sidebar_row(
                format!("launcher-capture-{index}"),
                format!("Start a track from capture {}", capture.concept),
                capture.concept.clone(),
                None,
                sessions + 3 + index,
                Some(RemovalItem::Capture {
                    capture_id: capture.id.clone(),
                    concept: capture.concept.clone(),
                }),
                state,
                k,
            ));
        }
        section = section.child(list);
    }
    Some(section)
}

// ---- Surface ------------------------------------------------------------------------------

fn status_items(s: &UiAppState) -> Vec<String> {
    let mut items = Vec::new();
    if !s.launcher.topics.is_empty() {
        items.push(plural(s.launcher.topics.len(), "topic", "topics"));
    }
    if !s.launcher.sessions.is_empty() {
        items.push(plural(
            s.launcher.sessions.len(),
            "open session",
            "open sessions",
        ));
    }
    if !s.launcher.captures.is_empty() {
        items.push(format!("{} captured", s.launcher.captures.len()));
    }
    if !s.launcher.sources.is_empty() {
        items.push(plural(s.launcher.sources.len(), "source", "sources"));
    }
    items
}

/// The quiet "claude-code · sonnet" line at the right of the status line. It opens the
/// provider and model panel; it is absent until the daemon has reported its settings.
fn settings_line(s: &UiAppState, k: &Kit) -> Option<El> {
    let summary = s.settings.summary()?;
    Some(
        QuietButton::new(summary)
            .on_press(|state: &mut UiAppState| state.open_settings())
            .build(k)
            .key("btn-settings-line"),
    )
}

/// The keyboard-first study desk shown whenever no session is bound.
pub fn view_launcher(s: &UiAppState, k: &Kit, _cx: &mut rune::Cx<UiAppState>) -> SurfaceLayout {
    let ready = launcher_ready(s);
    let form_focused = matches!(
        s.launcher.row(s.launcher.focus),
        Some(LauncherRow::StartTrack) | None
    );

    let mut body = col().key("launcher-content").w_full().gap(layout::SPACE_4);

    if !s.transport_ready() {
        body = body.child(connection_notice(&s.connection, k));
    }
    if s.launcher.binding || s.session_busy {
        body = body.child(ds::notice_busy("Starting your session…", k).key("launcher-working"));
    }
    if let Some(notice) = &s.launcher.notice {
        body = body.child(hint(notice.clone(), k).key("launcher-notice"));
    }

    // The one primary button: whatever the focused row does. While the form row is focused,
    // the form's own "Start track" in the card is the primary instead.
    if !form_focused {
        body = body.child(
            row().w_full().gap(layout::SPACE_3).center_y().child(
                PrimaryButton::new(primary_label(s))
                    .shortcut("cmd+enter")
                    .disabled(!ready)
                    .on_press(|state: &mut UiAppState| state.activate_launcher_row())
                    .build(k)
                    .key("btn-launcher-primary"),
            ),
        );
    }

    body = body.child(desk_library::capture_row(s, k));
    body = body.child(desk_library::add_source_row(s, k));
    if let Some(ingest) = desk_library::ingest_panel(s, k) {
        body = body.child(ingest);
    }
    if let Some(plan) = desk_library::plan_panel(s, k) {
        body = body.child(plan);
    }

    if s.launcher.topics.is_empty() {
        if s.transport_ready() && s.launcher.sessions.is_empty() && s.launcher.captures.is_empty() {
            body = body.child(hint(
                "Nothing here yet. Name something you want to master below.",
                k,
            ));
        }
    } else {
        let groups = topic_groups(&s.launcher.topics);
        let mut list = col().key("launcher-topics").w_full().child(section_heading(
            s,
            DeskSection::Topics,
            "Topics",
            groups.len(),
            k,
        ));
        let open = section_open(s, DeskSection::Topics);
        for group in groups.into_iter().filter(|_| open) {
            let root = &s.launcher.topics[group.root];
            let show_children =
                !root.is_book_container || s.launcher.open_books.contains(&root.topic_id);
            list = list.child(if root.is_book_container {
                book_header(s, group.root, k)
            } else {
                topic_row(s, group.root, false, k)
            });
            for child in group.children.into_iter().filter(|_| show_children) {
                list = list.child(topic_row(s, child, true, k));
            }
        }
        body = body.child(list);
    }
    if let Some(sources) = desk_library::sources_list(s, k) {
        body = body.child(sources);
    }

    if chapter_chooser_visible(s) {
        body = body.pb(CHAPTER_CHOOSER_CLEARANCE);
    }

    SurfaceLayout {
        title: Some("Study desk".to_owned()),
        status: status_items(s),
        status_right: settings_line(s, k),
        body,
        card: Some(new_track_card(s, k, ready, form_focused)),
        wide: false,
    }
}
