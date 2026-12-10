use rune::{El, col};

use crate::theme::{self, layout};

/// The frame of a floating card (the answer card, overlay cards): translucent `glass_card()`
/// fill over a `BLUR_CARD` backdrop blur, a 1px `glass_edge()` rim, `RADIUS_LG` corners and
/// the glass shadow. It is a column with no padding or width; set those and add children.
///
/// Glass belongs to the sidebar and floating cards only. Anything that does not float over
/// content uses a flat ground.
pub fn glass_card() -> El {
    let [drop, highlight] = theme::shadow_glass();
    col()
        .fill(theme::glass_card())
        .backdrop_blur(layout::BLUR_CARD)
        .border(layout::BORDER_WIDTH, theme::glass_edge())
        .radius(layout::RADIUS_LG)
        .box_shadow(drop)
        .box_shadow(highlight)
}
