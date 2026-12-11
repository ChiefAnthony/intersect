//! The Study Desk's library controls: quick capture, adding sources, the plan-book step and
//! the source list. Every line is a projection of `UiAppState::library` and the last
//! `list_sources` answer; the daemon decides everything else.

use intersect_domain::SourceKind;
use intersect_protocol::TopicSummary;
use rune::{El, col, row, spacer, text};
use rune_kit::{Kit, TextInput};

use crate::app::{DeskSection, UiAppState};
use crate::components::ds::{self, Chip, QuietButton, Severity};
use crate::components::row_menu::with_row_menu;
use crate::library::{AddedSource, IngestOutcome, PlanState, StudyLanguageChoice, can_plan_book};
use crate::removal::RemovalItem;
use crate::surfaces::launcher::{section_heading, section_open};
use crate::theme::{self, layout};

const SOURCE_ROW_HEIGHT: f32 = 44.0;
/// Skipped folder entries and planned chapters show this many lines before "and N more".
const LIST_PREVIEW: usize = 6;

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn kind_name(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Pdf => "PDF",
        SourceKind::Markdown => "Markdown",
        SourceKind::Codebase => "Folder",
        SourceKind::File => "File",
    }
}

fn label(text_: &str, k: &Kit) -> El {
    text(text_.to_owned())
        .font(theme::label_style(k))
        .color(theme::ink_muted())
}

fn small(text_: impl Into<String>, k: &Kit) -> El {
    text(text_)
        .w_full()
        .wrap()
        .font(theme::ui_small_style(k))
        .color(theme::ink_secondary())
}

/// A flat panel for the add-source and plan-book steps: they sit in the column, not over it.
fn panel(key: &str) -> El {
    col()
        .key(key.to_owned())
        .w_full()
        .gap(layout::SPACE_3)
        .padding(layout::SPACE_4)
        .radius(layout::RADIUS_MD)
        .fill(theme::fill_subtle())
}

// ---- Quick capture --------------------------------------------------------------------------

/// A one-line field that calls `create_capture`; the sidebar's captured list refreshes.
pub(crate) fn capture_row(s: &UiAppState, k: &Kit) -> El {
    let library = &s.library;
    let mut block = col()
        .key("desk-capture")
        .w_full()
        .gap(layout::SPACE_2)
        .child(
            row()
                .w_full()
                .gap(layout::SPACE_3)
                .center_y()
                .child(
                    col().grow(1.0).min_w(0.0).child(
                        TextInput::new(&library.capture)
                            .placeholder("Capture a concept to study later")
                            .label("Capture a concept")
                            .width(None)
                            .on_edit(|state: &mut UiAppState| &mut state.library.capture)
                            .on_submit(|state: &mut UiAppState, _tx| state.submit_capture())
                            .build(k)
                            .key("desk-capture-input"),
                    ),
                )
                .child(
                    QuietButton::new(if library.capturing {
                        "Capturing…"
                    } else {
                        "Capture"
                    })
                    .disabled(!s.can_capture())
                    .on_press(|state: &mut UiAppState| state.submit_capture())
                    .build(k)
                    .key("btn-desk-capture"),
                ),
        );
    if let Some(error) = &library.capture_error {
        block = block.child(ds::notice(Severity::Danger, error, "", k).key("desk-capture-error"));
    } else if let Some(concept) = &library.captured {
        block = block.child(
            small(format!("Captured “{concept}”."), k)
                .px(layout::SPACE_1)
                .key("desk-captured"),
        );
    }
    block
}

// ---- Add a source ---------------------------------------------------------------------------

/// The Add buttons and the drop hint.
pub(crate) fn add_source_row(s: &UiAppState, k: &Kit) -> El {
    let busy = s.library.ingest.busy();
    let enabled = !busy && s.transport_ready();
    let hint = if s.library.drop_hover {
        "Drop to add"
    } else {
        "or drop PDFs, Markdown files and folders here"
    };
    row()
        .key("desk-add-source")
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .child(
            QuietButton::new("Add file…")
                .disabled(!enabled)
                .build(k)
                .on_press_tx(|state: &mut UiAppState, tx| state.choose_source(false, tx))
                .key("btn-add-file"),
        )
        .child(
            QuietButton::new("Add folder…")
                .disabled(!enabled)
                .build(k)
                .on_press_tx(|state: &mut UiAppState, tx| state.choose_source(true, tx))
                .key("btn-add-folder"),
        )
        .child(
            text(hint)
                .font(theme::ui_small_style(k))
                .color(if s.library.drop_hover {
                    theme::ink()
                } else {
                    theme::ink_muted()
                })
                .truncate()
                .key("desk-drop-hint"),
        )
}

fn added_lines(added: &AddedSource, k: &Kit) -> El {
    let source = &added.source;
    let mut summary = format!(
        "{} · {} · {}",
        source.title,
        kind_name(source.kind),
        plural(added.chunk_count, "chunk", "chunks")
    );
    if added.reused_existing {
        summary.push_str(" · already added");
    }
    let mut block = col().w_full().gap(layout::SPACE_1).child(
        text(format!("Added {summary}"))
            .w_full()
            .wrap()
            .font(theme::ui_small_style(k))
            .color(theme::ink()),
    );
    if !added.skipped.is_empty() {
        block = block.child(label(
            &format!("Skipped {}", plural(added.skipped.len(), "file", "files")),
            k,
        ));
        for line in added.skipped.iter().take(LIST_PREVIEW) {
            block = block.child(
                text(line.clone())
                    .w_full()
                    .truncate()
                    .font(theme::ui_small_style(k))
                    .color(theme::ink_muted()),
            );
        }
        if added.skipped.len() > LIST_PREVIEW {
            block = block.child(
                text(format!("and {} more", added.skipped.len() - LIST_PREVIEW))
                    .font(theme::ui_small_style(k))
                    .color(theme::ink_muted()),
            );
        }
    }
    block
}

/// Progress while the daemon ingests, then each source's chunk count and skipped list.
pub(crate) fn ingest_panel(s: &UiAppState, k: &Kit) -> Option<El> {
    let ingest = &s.library.ingest;
    if !ingest.busy() && !ingest.has_results() {
        return None;
    }
    let mut lines = col().grow(1.0).min_w(0.0).gap(layout::SPACE_3);
    if let Some(progress) = ingest.progress_label() {
        lines = lines.child(ds::notice_busy(&progress, k).key("desk-ingest-progress"));
    }
    for outcome in &ingest.outcomes {
        lines = lines.child(match outcome {
            IngestOutcome::Added(added) => added_lines(added, k),
            IngestOutcome::Failed { name, message } => ds::notice(
                Severity::Danger,
                &format!("Could not add {name}."),
                message,
                k,
            ),
        });
    }
    let mut block = row()
        .key("desk-ingest")
        .w_full()
        .gap(layout::SPACE_3)
        .items_start()
        .padding(layout::SPACE_4)
        .radius(layout::RADIUS_MD)
        .fill(theme::fill_subtle())
        .child(lines);
    if !ingest.busy() {
        block = block.child(
            QuietButton::new("Dismiss")
                .on_press(|state: &mut UiAppState| state.dismiss_ingest_results())
                .build(k)
                .key("btn-ingest-dismiss"),
        );
    }
    Some(block)
}

// ---- Plan a book ----------------------------------------------------------------------------

fn language_chips(plan: &PlanState, k: &Kit) -> El {
    let mut chips = row()
        .key("plan-languages")
        .gap(layout::SPACE_2)
        .center_y()
        .child(label("Study language", k));
    for choice in StudyLanguageChoice::ALL {
        chips = chips.child(
            Chip::new(choice.label())
                .pressed(plan.language == choice)
                .disabled(plan.planning)
                .on_press(move |state: &mut UiAppState| state.set_plan_language(choice))
                .build(k)
                .key(format!("plan-language-{}", choice.label())),
        );
    }
    chips
}

fn chapter_list(chapters: &[TopicSummary], k: &Kit) -> El {
    let mut list = col().key("plan-chapters").w_full().gap(layout::SPACE_1);
    for chapter in chapters.iter().take(LIST_PREVIEW) {
        list = list.child(
            text(chapter.title.clone())
                .w_full()
                .truncate()
                .font(theme::ui_small_style(k))
                .color(theme::ink()),
        );
    }
    if chapters.len() > LIST_PREVIEW {
        list = list.child(
            text(format!(
                "and {} more in the topic list",
                chapters.len() - LIST_PREVIEW
            ))
            .font(theme::ui_small_style(k))
            .color(theme::ink_muted()),
        );
    }
    list
}

/// The plan-book step: title, study language, then the chapters the daemon made.
pub(crate) fn plan_panel(s: &UiAppState, k: &Kit) -> Option<El> {
    let plan = s.library.plan.as_ref()?;
    let mut block =
        panel("desk-plan").child(label(&format!("Plan a book from {}", plan.source.title), k));

    if let Some(result) = &plan.result {
        block = block
            .child(
                small(
                    format!(
                        "Planned {} with {}.",
                        result.parent_topic.title,
                        plural(result.chapter_topics.len(), "chapter", "chapters")
                    ),
                    k,
                )
                .key("plan-done"),
            )
            .child(chapter_list(&result.chapter_topics, k))
            .child(
                row().w_full().child(spacer()).child(
                    QuietButton::new("Done")
                        .on_press(|state: &mut UiAppState| state.close_plan())
                        .build(k)
                        .key("btn-plan-done"),
                ),
            );
        return Some(block);
    }

    block = block
        .child(
            TextInput::new(&s.library.plan_title)
                .placeholder("Book title")
                .label("Book title")
                .width(None)
                .on_edit(|state: &mut UiAppState| &mut state.library.plan_title)
                .on_submit(|state: &mut UiAppState, _tx| state.submit_plan())
                .build(k)
                .key("plan-title"),
        )
        .child(language_chips(plan, k));
    if plan.planning {
        block = block.child(ds::notice_busy("Planning chapters…", k).key("plan-busy"));
    }
    if let Some(error) = &plan.error {
        block = block.child(ds::notice(Severity::Danger, error, "", k).key("plan-error"));
    }
    block = block.child(
        row()
            .w_full()
            .gap(layout::SPACE_2)
            .center_y()
            .child(spacer())
            .child(
                QuietButton::new("Cancel")
                    .disabled(plan.planning)
                    .on_press(|state: &mut UiAppState| state.close_plan())
                    .build(k)
                    .key("btn-plan-cancel"),
            )
            .child(
                QuietButton::new(if plan.planning {
                    "Planning…"
                } else {
                    "Plan book"
                })
                .disabled(!s.can_submit_plan())
                .on_press(|state: &mut UiAppState| state.submit_plan())
                .build(k)
                .key("btn-plan-submit"),
            ),
    );
    Some(block)
}

// ---- Source list ----------------------------------------------------------------------------

fn source_meta(s: &UiAppState, index: usize) -> String {
    let source = &s.launcher.sources[index];
    let mut items = vec![
        kind_name(source.kind).to_owned(),
        plural(source.chunk_count, "chunk", "chunks"),
    ];
    let books = source
        .topics
        .iter()
        .filter(|id| {
            s.launcher
                .topics
                .iter()
                .any(|topic| &topic.topic_id == *id && topic.is_book_container)
        })
        .count();
    if books > 0 {
        items.push("Planned as a book".to_owned());
    }
    items.join(" · ")
}

/// Every ingested source, with a Plan book button for the ones that have chapters.
pub(crate) fn sources_list(s: &UiAppState, k: &Kit) -> Option<El> {
    if s.launcher.sources.is_empty() {
        return None;
    }
    let mut list = col().key("desk-sources").w_full().child(section_heading(
        s,
        DeskSection::Sources,
        "Sources",
        s.launcher.sources.len(),
        k,
    ));
    let open = section_open(s, DeskSection::Sources);
    for (index, source) in s.launcher.sources.iter().enumerate().filter(|_| open) {
        let mut line = row()
            .key(format!("desk-source-{index}"))
            .h(SOURCE_ROW_HEIGHT)
            .px(layout::SPACE_3)
            .gap(layout::SPACE_3)
            .center_y()
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .child(
                        text(source.title.clone())
                            .font(theme::ui_style(k))
                            .color(theme::ink())
                            .truncate(),
                    )
                    .child(
                        text(source_meta(s, index))
                            .font(theme::ui_small_style(k))
                            .color(theme::ink_muted())
                            .truncate(),
                    ),
            );
        if can_plan_book(source.kind) {
            let id = source.source_id.clone();
            line = line.child(
                QuietButton::new("Plan book")
                    .disabled(!s.transport_ready())
                    .on_press(move |state: &mut UiAppState| state.plan_book_for_source(&id))
                    .build(k)
                    .key(format!("btn-plan-source-{index}")),
            );
        }
        let item = RemovalItem::Source {
            source_id: source.source_id.clone(),
            title: source.title.clone(),
        };
        list = list.child(with_row_menu(line, item, s, k));
    }
    Some(list)
}
