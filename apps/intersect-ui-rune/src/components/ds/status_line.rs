use rune::{El, row, spacer, text};
use rune_kit::Kit;

use crate::theme::{self, layout};

const SEPARATOR: &str = " · ";

/// The line under the title: `items` joined by " · " in `ink_muted` 13, and an optional
/// element (the timer, say) pushed to the right end.
pub fn status_line<S: AsRef<str>>(items: &[S], right: Option<El>, k: &Kit) -> El {
    let joined = items
        .iter()
        .map(AsRef::as_ref)
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>()
        .join(SEPARATOR);
    let mut line = row()
        .w_full()
        .gap(layout::SPACE_3)
        .center_y()
        .child(
            text(joined)
                .font(theme::status_line_style(k))
                .color(theme::ink_muted())
                .truncate(),
        )
        .child(spacer());
    if let Some(right) = right {
        line = line.child(right);
    }
    line
}
