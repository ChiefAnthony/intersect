//! The choosers inside the "Provider and models" panel: a provider with its API key field,
//! and the model list under a job. Both open in place, so the panel stays one column.

use intersect_protocol::{ApiKeyStatus, ProviderInfo};
use rune::{El, ScrollSpec, col, icon, row, spacer, text};
use rune_kit::{Kit, TextInput, glyphs};

use super::ds::{self, QuietButton, Severity, focusable};
use crate::app::UiAppState;
use crate::settings::{Job, KeyChange};
use crate::theme::{self, layout};

const ROW_HEIGHT: f32 = 32.0;
/// Six and a half rows, so a longer list looks like it continues.
const LIST_MAX_ROWS: f32 = 6.5;

/// A level the way a button should read: "xhigh" is a flag's spelling.
pub fn effort_label(level: &str) -> String {
    if level == "xhigh" {
        return "Extra high".to_owned();
    }
    let mut chars = level.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

/// A quiet pressable row; `on` marks the one in effect.
fn choice_row(key: String, label: String, on: bool) -> El {
    let fill = if on {
        theme::fill_selected()
    } else {
        rune::Color::TRANSPARENT
    };
    row()
        .key(key)
        .role("button")
        .label(label)
        .h(ROW_HEIGHT)
        .px(layout::SPACE_3)
        .gap(layout::SPACE_3)
        .center_y()
        .radius(layout::RADIUS_SM)
        .fill(fill)
        .hover_fill(if on { fill } else { theme::fill_subtle() })
        .press_fill(theme::fill_selected())
}

fn muted(label: impl Into<String>, k: &Kit) -> El {
    text(label)
        .font(theme::ui_small_style(k))
        .color(theme::ink_muted())
}

/// One provider: its id, then "In use", what it is missing, or an "API key" button. Pressing
/// it picks it, or asks for the API key it lacks. One that cannot be fixed here is muted.
pub fn provider_row(state: &UiAppState, provider: &ProviderInfo, k: &Kit) -> El {
    let settings = &state.settings;
    let id = provider.id.clone();
    let picked = provider.available && settings.provider.as_ref() == Some(&id);
    let in_use = settings
        .current
        .as_ref()
        .is_some_and(|current| current.default_provider == id);
    let needs_key = !provider.available && provider.api_key == Some(ApiKeyStatus::Missing);
    let entering = settings.key_entry.provider.as_ref() == Some(&id);

    let trailing = if needs_key {
        "Add API key".to_owned()
    } else if !provider.available {
        provider
            .unavailable_reason
            .clone()
            .unwrap_or_else(|| "Not available".to_owned())
    } else if in_use {
        "In use".to_owned()
    } else {
        String::new()
    };
    let label = if provider.available {
        format!("Use {id}")
    } else if needs_key {
        format!("Add an API key for {id}")
    } else {
        format!("{id}, unavailable: {trailing}")
    };
    let usable = provider.available || needs_key;
    let mut main = choice_row(format!("settings-provider-{id}"), label, picked)
        .w_full()
        .child(
            text(id.clone())
                .font(theme::ui_style(k))
                .color(if usable {
                    theme::ink()
                } else {
                    theme::ink_muted()
                })
                .a11y_hidden(),
        )
        .child(spacer())
        .child(muted(trailing, k).truncate().a11y_hidden());
    main = if usable {
        let id = id.clone();
        focusable(main, true).on_press(move |s: &mut UiAppState| {
            if needs_key {
                s.open_key_entry(&id);
            } else {
                s.pick_settings_provider(&id);
            }
        })
    } else {
        focusable(
            main.hover_fill(rune::Color::TRANSPARENT)
                .press_fill(rune::Color::TRANSPARENT),
            false,
        )
    };

    if provider.available && provider.api_key.is_some() {
        let id = id.clone();
        main = row()
            .w_full()
            .gap(layout::SPACE_1)
            .center_y()
            .child(main.grow(1.0).min_w(0.0))
            .child(
                QuietButton::new("API key")
                    .on_press(move |s: &mut UiAppState| s.open_key_entry(&id))
                    .build(k)
                    .key(format!("btn-api-key-{}", provider.id)),
            );
    }
    let mut block = col().w_full().child(main);
    if entering {
        block = block.child(key_field(state, provider, k));
    }
    block
}

fn key_field(state: &UiAppState, provider: &ProviderInfo, k: &Kit) -> El {
    let entry = &state.settings.key_entry;
    let busy = entry.saving.is_some();
    let status = match provider.api_key {
        Some(ApiKeyStatus::Stored) => "A key is saved. A new one replaces it.",
        Some(ApiKeyStatus::Environment) => {
            "Using the key from your environment. One saved here is used instead."
        }
        _ => "Saved on this computer only, outside your vault.",
    };
    let mut buttons = row().w_full().gap(layout::SPACE_2).center_y().child(
        muted(status, k)
            .wrap()
            .grow(1.0)
            .min_w(0.0)
            .key("api-key-status"),
    );
    if provider.api_key == Some(ApiKeyStatus::Stored) {
        buttons = buttons.child(
            QuietButton::new(if entry.saving == Some(KeyChange::Remove) {
                "Removing…"
            } else {
                "Remove key"
            })
            .disabled(busy)
            .on_press(|s: &mut UiAppState| s.remove_api_key())
            .build(k)
            .key("btn-api-key-remove"),
        );
    }
    buttons = buttons
        .child(
            QuietButton::new("Cancel")
                .disabled(busy)
                .on_press(|s: &mut UiAppState| s.close_key_entry())
                .build(k)
                .key("btn-api-key-cancel"),
        )
        .child(
            QuietButton::new(if entry.saving == Some(KeyChange::Save) {
                "Saving…"
            } else {
                "Save key"
            })
            .disabled(busy || entry.text.text.trim().is_empty())
            .on_press(|s: &mut UiAppState| s.save_api_key())
            .build(k)
            .key("btn-api-key-save"),
        );
    let mut block = col()
        .key("settings-api-key")
        .w_full()
        .gap(layout::SPACE_2)
        .px(layout::SPACE_3)
        .py(layout::SPACE_2)
        .child(
            TextInput::new(&entry.text)
                .secure()
                .placeholder("Paste your API key")
                .label(format!("{} API key", provider.id))
                .width(None)
                .on_edit(|s: &mut UiAppState| &mut s.settings.key_entry.text)
                .on_submit(|s: &mut UiAppState, _tx| s.save_api_key())
                .build(k)
                .autofocus()
                .key("settings-api-key-input"),
        )
        .child(buttons);
    if let Some(error) = &entry.error {
        block = block.child(ds::notice(Severity::Danger, error, "", k).key("api-key-error"));
    }
    block
}

/// A job's model: a field naming it that opens the provider's list underneath.
pub fn picker(state: &UiAppState, job: Job, k: &Kit) -> El {
    let settings = &state.settings;
    let slug = job.slug();
    let open = settings.picker == Some(job);
    let current = settings.model_label(job);
    let field = row()
        .key(format!("settings-model-{slug}"))
        .role("button")
        .label(format!("{} model: {current}", job.title()))
        .expanded(open)
        .w_full()
        .h(ROW_HEIGHT)
        .px(layout::SPACE_3)
        .gap(layout::SPACE_2)
        .center_y()
        .radius(layout::RADIUS_SM)
        .border(layout::BORDER_WIDTH, theme::line_strong())
        .hover_fill(theme::fill_subtle())
        .press_fill(theme::fill_selected())
        .child(
            text(current)
                .font(theme::ui_style(k))
                .color(theme::ink())
                .grow(1.0)
                .min_w(0.0)
                .truncate()
                .a11y_hidden(),
        )
        .child(
            icon(
                if open {
                    &glyphs::CHEVRON_UP
                } else {
                    &glyphs::CHEVRON_DOWN
                },
                16.0,
            )
            .color(theme::ink_muted())
            .a11y_hidden(),
        );
    let field =
        focusable(field, true).on_press(move |s: &mut UiAppState| s.toggle_model_picker(job));
    let mut block = col().w_full().gap(layout::SPACE_2).child(field);
    if open {
        block = block.child(model_list(state, job, k));
    }
    block
}

fn model_list(state: &UiAppState, job: Job, k: &Kit) -> El {
    let settings = &state.settings;
    let chosen = settings.draft_model(job);
    let searching = !settings.model_search.text.trim().is_empty();
    let model_row = |id: String, name: String, detail: String| {
        let on = chosen == id;
        let e = choice_row(format!("model-{id}"), name.clone(), on)
            .w_full()
            .child(
                text(name)
                    .font(theme::ui_style(k))
                    .color(theme::ink())
                    .grow(1.0)
                    .min_w(0.0)
                    .truncate()
                    .a11y_hidden(),
            )
            .child(muted(detail, k).truncate().a11y_hidden());
        focusable(e, true).on_press(move |s: &mut UiAppState| s.pick_settings_model(job, &id))
    };

    let mut rows = Vec::new();
    if !searching && !settings.needs_model() {
        rows.push(model_row(
            String::new(),
            "Provider default".to_owned(),
            String::new(),
        ));
    }
    for model in settings.matching_models() {
        let detail = if model.label == model.id {
            String::new()
        } else {
            model.id.clone()
        };
        rows.push(model_row(model.id, model.label, detail));
    }
    if let Some(custom) = settings.custom_model() {
        rows.push(model_row(
            custom.to_owned(),
            format!("Use “{custom}”"),
            String::new(),
        ));
    }

    let mut block = col()
        .key("settings-model-list")
        .w_full()
        .gap(layout::SPACE_2)
        .child(
            TextInput::new(&settings.model_search)
                .placeholder("Search, or type a model name")
                .label("Search models")
                .width(None)
                .on_edit(|s: &mut UiAppState| &mut s.settings.model_search)
                .on_submit(|s: &mut UiAppState, _tx| s.submit_model_search())
                .build(k)
                .autofocus()
                .key("settings-model-search"),
        );
    if settings.catalog().is_some_and(|catalog| catalog.loading) {
        block = block.child(ds::notice_busy("Asking the provider for its models…", k));
    } else if let Some(error) = settings.catalog().and_then(|c| c.error.as_ref()) {
        block = block.child(
            muted(format!("Could not load the full list. {error}"), k)
                .w_full()
                .wrap()
                .key("settings-models-error"),
        );
    }
    #[allow(clippy::cast_precision_loss)]
    let shown = (rows.len() as f32).min(LIST_MAX_ROWS);
    block.child(
        col()
            .key("settings-model-scroll")
            .w_full()
            .h(shown * ROW_HEIGHT)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .children(rows),
    )
}
