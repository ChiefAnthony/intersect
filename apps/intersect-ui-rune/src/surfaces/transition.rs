use rune::{Cx, col, text};
use rune_kit::{Kit, Spinner};

use crate::app::UiAppState;
use crate::components::shell::SurfaceLayout;
use crate::surfaces::prompt_reason::status_items;
use crate::theme::{self, layout};

/// Calm state for `CurriculumMapping`, where the daemon is decomposing the topic and no
/// learner input is possible yet: the title, a quiet status line with a neutral spinner at its
/// right end, and no card.
pub fn view_mapping(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    prompt: &str,
) -> SurfaceLayout {
    let busy = s.session_busy;
    let failed = s.session_error.is_some();

    let body = col()
        .key("mapping-content")
        .w_full()
        .gap(layout::SPACE_4)
        .child(
            text(if failed {
                "This step did not finish."
            } else {
                prompt
            })
            .key("mapping-detail")
            .w_full()
            .wrap()
            .font(theme::lesson_body_style(k))
            .color(theme::ink_body()),
        )
        .child(
            text(if failed {
                "Your place is saved. Retry, or choose another model on the Study Desk first."
            } else {
                "This can take a minute or two. Your place is saved and the desk stays responsive."
            })
            .w_full()
            .wrap()
            .font(theme::lesson_hint_style(k))
            .color(theme::ink_secondary()),
        );

    let spinner = busy.then(|| {
        Spinner::new()
            .size(layout::SPACE_4)
            .color(theme::ink_muted())
            .build(k)
            .key("mapping-spinner")
    });

    SurfaceLayout {
        title: Some(
            if failed {
                "Your study plan isn't ready"
            } else if busy {
                "Mapping your curriculum…"
            } else {
                "Finishing your study plan…"
            }
            .to_owned(),
        ),
        status: status_items(s),
        status_right: spinner,
        body,
        card: None,
        wide: false,
    }
}
