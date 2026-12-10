use rune::{Align, Cx, ScrollSpec, col, row, text};
use rune_kit::{Kit, Spinner};

use crate::app::UiAppState;
use crate::components::shell::SurfaceLayout;
use crate::theme;

/// Calm full-viewport state for `CurriculumMapping`, where the daemon is decomposing the
/// topic and no learner input is possible yet.
pub fn view_mapping(
    s: &UiAppState,
    k: &Kit,
    _cx: &mut Cx<UiAppState>,
    prompt: &str,
) -> SurfaceLayout {
    let busy = s.session_busy;

    let mut heading = row().w_full().gap(12.0).center_y();
    if busy {
        heading = heading.child(
            Spinner::new()
                .size(18.0)
                .color(theme::accent_color())
                .build(k),
        );
    }
    heading = heading.child(
        text(if busy {
            "Mapping your curriculum…"
        } else {
            "Finishing your study plan…"
        })
        .key("mapping-title")
        .font(theme::title_style(k))
        .color(theme::text_primary()),
    );

    let content = col()
        .key("mapping-content")
        .w(640.0)
        .self_center()
        .gap(14.0)
        .child(heading)
        .child(
            text(prompt)
                .key("mapping-detail")
                .w_full()
                .wrap()
                .font(theme::body_style(k))
                .color(theme::text_secondary()),
        )
        .child(
            text("This can take a few seconds. Your place is saved and the desk stays responsive.")
                .font(theme::caption_style(k))
                .color(theme::text_muted()),
        );

    SurfaceLayout::legacy(
        s,
        col()
            .key("mapping-surface")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .padding(24.0)
            .align(Align::Center)
            .child(content),
    )
}
