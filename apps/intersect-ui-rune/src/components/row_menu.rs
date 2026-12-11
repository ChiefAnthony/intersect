//! The quiet "…" control on a Study Desk row and the small menu it opens. The menu is a row of
//! quiet buttons right under the item, so it is reachable with Tab and closes with Esc.

use rune::{El, Icon, col, row, spacer};
use rune_kit::Kit;

use super::ds::{IconButton, QuietButton};
use crate::app::UiAppState;
use crate::removal::{RemovalAction, RemovalItem};
use crate::theme::layout;

/// Three dots in a row, drawn the way the kit draws its own 16px glyphs.
pub static MORE: Icon = Icon {
    name: "intersect-more",
    view: 16.0,
    body: r#"<circle cx="3.5" cy="8" r="1.1" fill="currentColor"/><circle cx="8" cy="8" r="1.1" fill="currentColor"/><circle cx="12.5" cy="8" r="1.1" fill="currentColor"/>"#,
};

/// The "…" button for `item`; it opens or closes that row's menu.
pub fn more_button(s: &UiAppState, item: &RemovalItem) -> El {
    let target = item.clone();
    IconButton::new(&MORE, item.menu_label())
        .disabled(!s.transport_ready() || s.removal.confirm.is_some())
        .on_press(move |state: &mut UiAppState| state.open_row_menu(target.clone()))
        .build()
        .key(format!("btn-row-more-{}", item.key()))
}

/// The open menu under a row: "Start over…" for tracks, books, chapters and the sessions on
/// them, then "Delete…".
fn menu_tray(s: &UiAppState, item: &RemovalItem, k: &Kit) -> El {
    let key = item.key();
    let mut tray = row()
        .key(format!("row-menu-{key}"))
        .role("menu")
        .label(item.menu_label())
        .w_full()
        .gap(layout::SPACE_2)
        .center_y()
        .pr(layout::SPACE_3)
        .on_escape(|s: &mut UiAppState, _| s.close_row_menu())
        .child(spacer());
    if let Some(target) = s.start_over_item(item) {
        tray = tray.child(
            QuietButton::new("Start over…")
                .on_press(move |state: &mut UiAppState| {
                    state.ask_removal(target.clone(), RemovalAction::StartOver)
                })
                .build(k)
                .key(format!("btn-start-over-{key}")),
        );
    }
    let target = item.clone();
    tray.child(
        QuietButton::new("Delete…")
            .on_press(move |state: &mut UiAppState| {
                state.ask_removal(target.clone(), RemovalAction::Delete)
            })
            .build(k)
            .key(format!("btn-delete-{key}")),
    )
}

/// `main` (the row's own pressable part) with the "…" button after it, and the menu under both
/// when this row's menu is open. The row keeps the width it had; the button takes its own 28px.
pub fn with_row_menu(main: El, item: RemovalItem, s: &UiAppState, k: &Kit) -> El {
    let open = s.removal.menu.as_ref() == Some(&item);
    let mut block = col().w_full().child(
        row()
            .w_full()
            .gap(layout::SPACE_1)
            .center_y()
            .child(main.grow(1.0).min_w(0.0))
            .child(more_button(s, &item)),
    );
    if open {
        block = block.child(menu_tray(s, &item, k));
    }
    block
}
