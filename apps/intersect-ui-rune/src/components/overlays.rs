//! The pause curtain and the keyboard shortcut sheet. Both cover the whole window with the
//! scrim and put one glass card in the middle.

use intersect_domain::Command;
use rune::{El, col, el, row, spacer, text};
use rune_kit::Kit;

use super::ds::{self, Chip, DangerButton, PrimaryButton, QuietButton, Severity};
use super::model_picker;
use crate::app::UiAppState;
use crate::settings::Job;
use crate::shortcuts;
use crate::theme::{self, layout};
use crate::update::UpdatePhase;

/// A full-window scrim; the overlay's card goes inside it.
fn scrim(key: &str, label: &str) -> El {
    col()
        .key(key.to_owned())
        .role("dialog")
        .label(label.to_owned())
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(theme::scrim())
}

/// The glass card at the overlay width.
fn overlay_card(key: &str, content: El) -> El {
    overlay_card_width(key, layout::OVERLAY_WIDTH, content)
}

fn overlay_card_width(key: &str, width: f32, content: El) -> El {
    ds::glass_card()
        .key(key.to_owned())
        .w(width)
        .max_w(layout::CARD_WIDTH)
        .padding(layout::SPACE_6)
        .gap(layout::SPACE_4)
        .child(content)
}

/// Full-viewport pause curtain blocking submission until the learner resumes.
pub fn pause_overlay(k: &Kit) -> El {
    let content = col()
        .w_full()
        .gap(layout::SPACE_4)
        .child(
            col()
                .w_full()
                .gap(layout::SPACE_2)
                .child(
                    text("Paused")
                        .font(theme::lesson_title_style(k))
                        .color(theme::ink_strong()),
                )
                .child(
                    text("Your draft is kept. Resume when you are ready.")
                        .w_full()
                        .wrap()
                        .font(theme::lesson_hint_style(k))
                        .color(theme::ink_secondary()),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(layout::SPACE_2)
                .center_y()
                .child(spacer())
                .child(
                    QuietButton::new("Back to study desk")
                        .on_press(|s: &mut UiAppState| s.return_to_launcher())
                        .build(k)
                        .key("btn-pause-study-desk"),
                )
                .child(
                    PrimaryButton::new("Resume")
                        .shortcut("cmd+shift+p")
                        .on_press(|s: &mut UiAppState| s.dispatch_command(Command::ResumeSession))
                        .build(k),
                ),
        );
    scrim("pause-overlay", "Paused").child(overlay_card("pause-card", content))
}

/// A chord as the table writes it ("Cmd + Shift + T", "Cmd + ] / Cmd + [") in glyphs
/// ("⇧⌘T", "⌘] ⌘["). Alternatives separated by " / " stay separate, one space apart.
fn chord_glyphs(chord: &str) -> String {
    chord
        .split(" / ")
        .map(|alternative| {
            let accelerator: String = alternative
                .split('+')
                .map(|part| part.trim().to_lowercase())
                .collect::<Vec<_>>()
                .join("+");
            ds::shortcut_glyphs(&accelerator)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One shortcut: the action's name and, right-aligned, its glyphs.
fn shortcut_row(name: &str, chord: &str, k: &Kit) -> El {
    row()
        .w_full()
        .gap(layout::SPACE_4)
        .center_y()
        .child(
            text(name)
                .grow(1.0)
                .min_w(0.0)
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::ink()),
        )
        .child(
            text(chord_glyphs(chord))
                .font(theme::ui_small_style(k))
                .color(theme::ink_muted()),
        )
}

/// A quiet heading over a group of rows.
fn group(label: &str, rows: Vec<El>, k: &Kit) -> El {
    let mut group = col().w_full().gap(layout::SPACE_2).child(
        text(label)
            .font(theme::label_style(k))
            .color(theme::ink_muted()),
    );
    for shortcut in rows {
        group = group.child(shortcut);
    }
    group
}

/// Keyboard shortcut cheat-sheet overlay toggled by `Cmd+/`. "On this screen" is the current
/// context's row of `shortcuts::PRIMARY_ACTIONS` and "Everywhere" is
/// `shortcuts::OTHER_SHORTCUTS`, so the chords cannot drift from the router.
pub fn shortcut_help_overlay(state: &UiAppState, k: &Kit) -> El {
    let mut list = col()
        .key("shortcut-help-list")
        .w_full()
        .gap(layout::SPACE_4);

    if let Some(action) = shortcuts::primary_action_row(state) {
        let mut rows = Vec::new();
        if let Some(entry) = shortcuts::cheat_sheet_rows().find(|row| row.label == action.label) {
            rows.push(shortcut_row(entry.primary.1, entry.primary.0, k));
            if let Some((chord, description)) = entry.secondary {
                rows.push(shortcut_row(description, chord, k));
            }
        }
        list = list.child(group("On this screen", rows, k).key("shortcut-help-here"));
    }

    let everywhere = shortcuts::OTHER_SHORTCUTS
        .iter()
        .map(|(chord, description)| shortcut_row(description, chord, k))
        .collect();
    list = list.child(group("Everywhere", everywhere, k).key("shortcut-help-primary"));

    let content = col()
        .w_full()
        .gap(layout::SPACE_4)
        .child(
            text("Shortcuts")
                .font(theme::lesson_title_style(k))
                .color(theme::ink_strong()),
        )
        .child(list)
        .child(
            text("Esc to close")
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        );
    scrim("shortcut-help-overlay", "Shortcuts")
        .on_escape(|s: &mut UiAppState, _| s.show_shortcut_help = false)
        .child(overlay_card("shortcut-help-card", content))
}

/// The settings card is a little wider than the pause and shortcut cards: provider rows carry
/// the reason a provider is unavailable.
/// Changes named before the rest are only counted.
const UPDATE_CHANGES_SHOWN: usize = 5;
const SETTINGS_CARD_WIDTH: f32 = 560.0;

/// "Rebuild index" and "Backfill embeddings": the vault upkeep `intersect vault rebuild` does.
fn maintenance_section(state: &UiAppState, k: &Kit) -> El {
    let maintenance = &state.settings.maintenance;
    let idle = state.maintenance_idle();
    let running = maintenance.running;
    let mut block = col()
        .key("settings-maintenance")
        .w_full()
        .gap(layout::SPACE_2)
        .child(
            text("Vault upkeep")
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        )
        .child(
            row()
                .w_full()
                .gap(layout::SPACE_2)
                .center_y()
                .child(
                    QuietButton::new(
                        if running == Some(crate::transport::MaintenanceAction::RebuildIndex) {
                            "Rebuilding…"
                        } else {
                            "Rebuild index"
                        },
                    )
                    .disabled(!idle)
                    .on_press(|s: &mut UiAppState| s.rebuild_index())
                    .build(k)
                    .key("btn-rebuild-index"),
                )
                .child(
                    QuietButton::new(
                        if running == Some(crate::transport::MaintenanceAction::BackfillEmbeddings)
                        {
                            "Backfilling…"
                        } else {
                            "Backfill embeddings"
                        },
                    )
                    .disabled(!idle)
                    .on_press(|s: &mut UiAppState| s.backfill_embeddings())
                    .build(k)
                    .key("btn-backfill-embeddings"),
                ),
        );
    if let Some(error) = &maintenance.error {
        block = block.child(ds::notice(Severity::Danger, error, "", k).key("maintenance-error"));
    } else if let Some(message) = &maintenance.message {
        block = block.child(
            text(message.clone())
                .w_full()
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::ink_secondary())
                .key("maintenance-message"),
        );
    }
    block
}

/// Getting a newer version of the installed app.
fn update_section(state: &UiAppState, k: &Kit) -> Option<El> {
    let update = &state.update;
    if !update.supported {
        return None;
    }
    let line = |words: String| {
        text(words)
            .w_full()
            .wrap()
            .font(theme::ui_small_style(k))
            .color(theme::ink_secondary())
    };
    let button = match &update.phase {
        UpdatePhase::Available(_) => QuietButton::new("Update and restart")
            .on_press(|s: &mut UiAppState| s.update.install())
            .build(k),
        UpdatePhase::Ready => QuietButton::new("Restart")
            .build(k)
            .on_press_tx(|_: &mut UiAppState, tx: &mut rune::Tx| tx.relaunch()),
        _ => QuietButton::new("Check for updates")
            .disabled(update.busy())
            .on_press(|s: &mut UiAppState| s.update.check())
            .build(k),
    };
    let mut block = col()
        .key("settings-update")
        .w_full()
        .gap(layout::SPACE_2)
        .px(layout::SPACE_3)
        .child(
            row()
                .w_full()
                .center_y()
                .child(
                    text("App updates")
                        .font(theme::label_style(k))
                        .color(theme::ink_muted()),
                )
                .child(spacer())
                .child(button.key("btn-settings-update")),
        );
    match &update.phase {
        UpdatePhase::Idle => {}
        UpdatePhase::Checking => block = block.child(ds::notice_busy("Checking…", k)),
        UpdatePhase::UpToDate => {
            block = block.child(line("You have the latest version.".to_owned()));
        }
        UpdatePhase::Available(changes) if changes.is_empty() => {
            block = block.child(line(
                "This copy has changes that are not published. Updating replaces it with the \
                 published version."
                    .to_owned(),
            ));
        }
        UpdatePhase::Available(changes) => {
            block = block.child(line("A newer version is available:".to_owned()));
            for change in changes.iter().take(UPDATE_CHANGES_SHOWN) {
                block = block.child(line(format!("• {change}")));
            }
            if let Some(more) = changes
                .len()
                .checked_sub(UPDATE_CHANGES_SHOWN)
                .filter(|more| *more > 0)
            {
                block = block.child(line(format!("and {more} more")));
            }
        }
        UpdatePhase::Installing => {
            block = block.child(ds::notice_busy(
                "Updating. Keep studying; Intersect restarts when it is done…",
                k,
            ));
        }
        UpdatePhase::Ready => {
            block = block.child(line(
                "The new version is ready. Restart to use it.".to_owned(),
            ));
        }
        UpdatePhase::Failed(reason) => {
            block = block.child(ds::notice(Severity::Danger, reason, "", k));
        }
    }
    Some(block)
}

/// One job: its title, what it does, its model (picked from what the provider offers) and, when the provider takes one, its reasoning effort. The tutor is drawn as
/// the strong model: a raised card with a badge. The other three are quiet helpers.
fn job_card(state: &UiAppState, job: Job, k: &Kit) -> El {
    let settings = &state.settings;
    let strong = job == Job::Tutor;
    let slug = job.slug();

    let mut title = row().w_full().gap(layout::SPACE_2).center_y().child(
        text(job.title())
            .font(if strong {
                theme::ui_medium_style(k)
            } else {
                theme::ui_style(k)
            })
            .color(if strong {
                theme::ink_strong()
            } else {
                theme::ink()
            })
            .a11y_hidden(),
    );
    if strong {
        title = title.child(
            text("Strong model")
                .font(theme::micro_style(k))
                .color(theme::on_accent())
                .px(layout::SPACE_2)
                .py(layout::MICRO_BADGE_PAD_Y)
                .fill(theme::accent_color())
                .radius(layout::RADIUS_FULL)
                .key("settings-tutor-badge"),
        );
    } else {
        title = title.child(
            text("Helper")
                .font(theme::micro_style(k))
                .color(theme::ink_muted())
                .key(format!("settings-helper-badge-{slug}")),
        );
    }

    let mut card = col()
        .key(format!("settings-job-{slug}"))
        .w_full()
        .gap(layout::SPACE_2)
        .px(layout::SPACE_3)
        .py(layout::SPACE_3)
        .radius(layout::RADIUS_SM)
        .child(title)
        .child(
            text(job.blurb())
                .w_full()
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::ink_secondary()),
        )
        .child(model_picker::picker(state, job, k));
    card = if strong {
        card.fill(theme::fill_selected())
            .border(layout::BORDER_WIDTH, theme::line_strong())
    } else {
        card.border(layout::BORDER_WIDTH, theme::line())
    };

    let effort = settings.draft_effort(job).to_owned();
    let mut levels = settings.job_effort_levels(job);
    // A level set elsewhere that this model does not list still shows as what is set.
    if !effort.is_empty() && !levels.contains(&effort) {
        levels.push(effort.clone());
    }
    if !levels.is_empty() {
        let mut chips = row()
            .key(format!("settings-efforts-{slug}"))
            .w_full()
            .gap(layout::SPACE_2)
            .center_y()
            .flex_wrap()
            .child(
                text("Effort")
                    .font(theme::label_style(k))
                    .color(theme::ink_muted()),
            )
            .child(
                Chip::new("Default")
                    .pressed(effort.is_empty())
                    .on_press(move |s: &mut UiAppState| s.pick_settings_effort(job, ""))
                    .build(k),
            );
        for level in levels {
            let value = level.clone();
            chips = chips.child(
                Chip::new(model_picker::effort_label(&level))
                    .pressed(effort == level)
                    .on_press(move |s: &mut UiAppState| s.pick_settings_effort(job, &value))
                    .build(k),
            );
        }
        card = card.child(chips);
    }
    card
}

/// The four jobs: the strong tutor first, then the helpers it can hand work to.
fn jobs_section(state: &UiAppState, k: &Kit) -> El {
    let mut header = row()
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .px(layout::SPACE_3)
        .child(
            text("Models and effort, per job")
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        )
        .child(spacer());
    if state.settings.can_use_recommended() {
        header = header.child(
            QuietButton::new("Use recommended")
                .on_press(|s: &mut UiAppState| s.use_recommended_settings())
                .build(k)
                .key("btn-settings-recommended"),
        );
    }
    let mut section = col()
        .key("settings-jobs")
        .w_full()
        .gap(layout::SPACE_2)
        .child(header)
        .child(
            text("The tutor is the strong model. The other jobs are helpers and can run on cheaper ones.")
                .w_full()
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::ink_secondary())
                .px(layout::SPACE_3),
        );
    for job in Job::ALL {
        section = section.child(job_card(state, job, k));
    }
    section
}

/// The provider and model panel, opened from the Study Desk's status line or by `Cmd+,`.
/// Everything shown is the daemon's last answer plus the unapplied draft. The body scrolls;
/// the title, the notices and the Apply and Close buttons stay in view.
pub fn settings_overlay(state: &UiAppState, k: &Kit) -> El {
    let settings = &state.settings;
    let header = col()
        .w_full()
        .gap(layout::SPACE_2)
        .child(
            text("Provider and models")
                .font(theme::lesson_title_style(k))
                .color(theme::ink_strong()),
        )
        .child(
            text("Changes apply without a restart.")
                .w_full()
                .wrap()
                .font(theme::lesson_hint_style(k))
                .color(theme::ink_secondary()),
        );

    let mut body = col()
        .key("settings-body")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(layout::SPACE_4)
        .scroll(rune::ScrollSpec::default());

    body = body.children(update_section(state, k));
    if settings.current.is_none() {
        body = body.child(
            ds::notice_busy("Waiting for the daemon to report its settings…", k)
                .key("settings-loading"),
        );
    } else {
        let mut list = col().key("settings-providers").w_full().child(
            text("Provider")
                .font(theme::label_style(k))
                .color(theme::ink_muted())
                .px(layout::SPACE_3)
                .pb(layout::SPACE_1),
        );
        for provider in settings.providers() {
            list = list.child(model_picker::provider_row(state, provider, k));
        }
        body = body.child(list).child(jobs_section(state, k));
    }
    body = body
        .child(maintenance_section(state, k))
        .child(el().key("settings-body-end").w_full().h(layout::SPACE_2));

    let mut content = col()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(layout::SPACE_4)
        .child(header)
        .child(body);

    if let Some(error) = &settings.error {
        content = content.child(ds::notice(Severity::Danger, error, "", k).key("settings-error"));
    } else if settings.applied && !settings.can_apply() {
        content = content.child(
            text("Applied.")
                .font(theme::ui_small_style(k))
                .color(theme::ink_secondary())
                .key("settings-applied"),
        );
    }

    if settings.missing_model() {
        content = content.child(
            text("This provider has no default model. Choose one for every job.")
                .w_full()
                .wrap()
                .font(theme::ui_small_style(k))
                .color(theme::ink_secondary())
                .key("settings-missing-model"),
        );
    }

    content = content.child(
        row()
            .w_full()
            .gap(layout::SPACE_2)
            .center_y()
            .child(
                text("Esc to close")
                    .font(theme::label_style(k))
                    .color(theme::ink_muted()),
            )
            .child(spacer())
            .child(
                QuietButton::new("Close")
                    .on_press(|s: &mut UiAppState| s.close_settings())
                    .build(k)
                    .key("btn-settings-close"),
            )
            .child(
                PrimaryButton::new(if settings.applying {
                    "Applying…"
                } else {
                    "Apply"
                })
                .shortcut("cmd+enter")
                .disabled(!settings.can_apply() || !state.transport_ready())
                .on_press(|s: &mut UiAppState| s.apply_settings())
                .build(k)
                .key("btn-settings-apply"),
            ),
    );

    scrim("settings-overlay", "Provider and models")
        .pt(layout::SPACE_6)
        .pb(layout::SPACE_6)
        .on_escape(|s: &mut UiAppState, _| s.escape_settings())
        .child(overlay_card_width("settings-card", SETTINGS_CARD_WIDTH, content).h_full())
}

// ---- Delete and start over (additive, grouped) ----

/// "This chapter" or "Whole book", when a start-over could mean either.
fn scope_chips(confirm: &crate::removal::RemovalConfirm, k: &Kit) -> Option<El> {
    if confirm.scopes.len() < 2 {
        return None;
    }
    let chips = confirm.scopes.iter().enumerate().map(|(index, scope)| {
        let label = match scope {
            crate::removal::RemovalItem::Topic {
                kind: crate::removal::TopicKind::Book,
                ..
            } => "Whole book",
            _ => "This chapter",
        };
        ds::Chip::new(label)
            .pressed(scope == &confirm.item)
            .on_press(move |s: &mut UiAppState| s.choose_removal_scope(index))
            .build(k)
            .key(format!("removal-scope-{index}"))
    });
    Some(
        row()
            .key("removal-scopes")
            .gap(layout::SPACE_2)
            .children(chips),
    )
}

/// The confirm card for a delete or start-over: what it names, what the daemon says it
/// changes, and one danger button named for the action. Cancel has the focus.
pub fn removal_overlay(state: &UiAppState, k: &Kit) -> Option<El> {
    let confirm = state.removal.confirm.as_ref()?;
    let item = &confirm.item;
    let start_over = confirm.action == crate::removal::RemovalAction::StartOver;

    let mut words = col().w_full().gap(layout::SPACE_2);
    if confirm.preview.is_none() && confirm.error.is_none() {
        words =
            words.child(ds::notice_busy("Counting what this changes…", k).key("removal-counting"));
    }
    for line in confirm.lines() {
        words = words.child(
            text(line)
                .w_full()
                .wrap()
                .font(theme::lesson_hint_style(k))
                .color(theme::ink_secondary()),
        );
    }
    if confirm.preview.is_some() {
        let kept = if matches!(item, crate::removal::RemovalItem::Topic { .. })
            || matches!(item, crate::removal::RemovalItem::Source { .. })
        {
            "Your original files are not touched. "
        } else {
            ""
        };
        let recover = if start_over {
            "Anything cleared is copied to the vault's trash folder first, so it can be restored."
        } else {
            "Removed files are moved to the vault's trash folder, so they can be restored."
        };
        words = words.child(
            text(format!("{kept}{recover}"))
                .w_full()
                .wrap()
                .font(theme::lesson_hint_style(k))
                .color(theme::ink_muted())
                .key("removal-recovery"),
        );
    }

    let mut content = col()
        .w_full()
        .gap(layout::SPACE_4)
        .child(
            text(item.card_title(confirm.action))
                .w_full()
                .wrap()
                .font(theme::lesson_title_style(k))
                .color(theme::ink_strong())
                .key("removal-title"),
        )
        .children(scope_chips(confirm, k))
        .child(words);

    if confirm.offers_sources() {
        let removable = confirm
            .preview
            .as_ref()
            .map_or(0, |preview| preview.removable_sources);
        content = content.child(
            rune_kit::Checkbox::new(confirm.also_sources)
                .label("Also remove the source material")
                .description(if removable == 1 {
                    "1 source is only used here. Your original file stays where it is.".to_owned()
                } else {
                    format!(
                        "{removable} sources are only used here. Your original files stay where they are."
                    )
                })
                .on_toggle(|s: &mut UiAppState| s.toggle_removal_sources())
                .build(k)
                .key("removal-sources-checkbox"),
        );
    }

    if let Some(error) = &confirm.error {
        content = content.child(ds::notice(Severity::Danger, error, "", k).key("removal-error"));
    }

    let action_label = match (confirm.running, confirm.preview.is_some(), start_over) {
        (true, true, true) => "Starting over…".to_owned(),
        (true, true, false) => "Deleting…".to_owned(),
        _ => item.button_label(confirm.action),
    };
    content = content.child(
        row()
            .w_full()
            .gap(layout::SPACE_2)
            .center_y()
            .child(
                text("Esc to cancel")
                    .font(theme::label_style(k))
                    .color(theme::ink_muted()),
            )
            .child(spacer())
            .child(
                QuietButton::new("Cancel")
                    .on_press(|s: &mut UiAppState| s.cancel_removal())
                    .build(k)
                    .autofocus()
                    .key("btn-removal-cancel"),
            )
            .child(
                DangerButton::new(action_label)
                    .disabled(!confirm.can_confirm())
                    .on_press(|s: &mut UiAppState| s.confirm_removal())
                    .build(k)
                    .key("btn-removal-confirm"),
            ),
    );

    Some(
        scrim("removal-overlay", &item.card_title(confirm.action))
            .modal(false, |s: &mut UiAppState| s.cancel_removal())
            .child(overlay_card("removal-card", content)),
    )
}

#[cfg(test)]
mod tests {
    use super::chord_glyphs;

    #[test]
    fn table_chords_become_glyphs() {
        assert_eq!(chord_glyphs("Cmd + Shift + T"), "⇧⌘T");
        assert_eq!(chord_glyphs("Cmd + M"), "⌘M");
        assert_eq!(chord_glyphs("Cmd + /"), "⌘/");
        assert_eq!(chord_glyphs("Cmd + ] / Cmd + ["), "⌘] ⌘[");
        assert_eq!(chord_glyphs("Cmd + \\"), "⌘\\");
        assert_eq!(chord_glyphs("Cmd + Enter"), "⌘↵");
        assert_eq!(chord_glyphs("Cmd + Shift + Enter"), "⇧⌘↵");
    }
}
