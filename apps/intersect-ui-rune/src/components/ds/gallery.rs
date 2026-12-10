//! The `ds_gallery` scene: every design-system component in every state, for review.

use intersect_domain::MasteryLevel;
use rune::{El, ScrollSpec, col, el, row, text};
use rune_kit::{Kit, shell};

use super::{
    Chip, CodeBlock, IconButton, PrimaryButton, QuietButton, Severity, SkillRow, SwitchRow,
    glass_card, level_name, mastery_bar, notice, notice_busy, progress_ring, progress_ring_label,
    status_line,
};
use crate::app::UiAppState;
use crate::components::confidence::confidence_slider;
use crate::components::markdown_view::markdown_view;
use crate::theme::{self, layout};

/// Width of the sidebar-style groups (switch rows, skill rows).
const SIDEBAR_GROUP_WIDTH: f32 = layout::SIDEBAR_WIDTH - layout::SPACE_8;
/// Height of the stage the glass card floats over.
const STAGE_HEIGHT: f32 = 214.0;
const CARD_INSET: f32 = layout::SPACE_4;

const SAMPLE_MARKDOWN: &str = "## Borrowing and moves\n\nWhat does `Drop` do when a `Vec<String>` goes out of scope? Name the order.\n\n- Fields drop in declaration order.\n- A moved value is not dropped twice.\n\n```rust\nlet a = vec![1, 2];\nlet b = a;\n```";
const SAMPLE_CODE: &str = "fn longest(a: &str, b: &str) -> &str {\n    if a.len() > b.len() { a } else { b }\n}\n\nlet s = longest(\"ab\", \"c\");";
const STAGE_PROSE: &str = "The learner reads here while the answer card floats above, and the lesson keeps scrolling underneath it. The blur softens whatever passes behind the card so the words stay readable without a heavy panel.";

fn section(title: &str, body: El, k: &Kit) -> El {
    col()
        .gap(layout::SPACE_2)
        .child(
            text(title)
                .font(theme::label_style(k))
                .color(theme::ink_muted()),
        )
        .child(body)
}

fn caption(content: &str, k: &Kit) -> El {
    text(content)
        .font(theme::micro_style(k))
        .color(theme::ink_muted())
}

fn controls(k: &Kit) -> El {
    let buttons = col()
        .gap(layout::SPACE_2)
        .child(
            row()
                .gap(layout::SPACE_3)
                .center_y()
                .child(
                    PrimaryButton::new("Submit")
                        .shortcut("cmd+enter")
                        .on_press(|_: &mut UiAppState| {})
                        .build(k),
                )
                .child(PrimaryButton::new("Submit").disabled(true).build(k)),
        )
        .child(
            row()
                .gap(layout::SPACE_2)
                .center_y()
                .child(QuietButton::new("Just tell me").build(k))
                .child(QuietButton::new("Pause").shortcut("cmd+shift+p").build(k))
                .child(QuietButton::new("Back").disabled(true).build(k))
                .child(IconButton::new(&shell::SIDEBAR, "Toggle sidebar").build()),
        );

    let chips = row()
        .gap(layout::SPACE_2)
        .child(Chip::new("Scratchpad").pressed(false).build(k))
        .child(Chip::new("Scratchpad").pressed(true).build(k))
        .child(Chip::new("Show hint").expanded(false).build(k))
        .child(Chip::new("Hide hint").expanded(true).build(k));

    let switches = col()
        .w(SIDEBAR_GROUP_WIDTH)
        .child(SwitchRow::new("Difficulty controls", false).build(k))
        .child(SwitchRow::new("Difficulty controls", true).build(k));

    let notices = col()
        .w(SIDEBAR_GROUP_WIDTH + layout::SPACE_8)
        .gap(layout::SPACE_3)
        .child(notice(
            Severity::Warning,
            "Daemon not reachable.",
            "Retrying in 4 s, your draft is kept.",
            k,
        ))
        .child(notice(
            Severity::Danger,
            "Protocol mismatch.",
            "Update the app to keep studying.",
            k,
        ))
        .child(notice_busy("Tutor is thinking…", k));

    col()
        .gap(layout::SPACE_6)
        .child(section("Buttons", buttons, k))
        .child(section("Chips", chips, k))
        .child(section("Switch rows", switches, k))
        .child(section("Notices", notices, k))
}

fn mastery(k: &Kit) -> El {
    let levels = (0..=5u8).map(|n| MasteryLevel::new(n).expect("0..=5 is a level"));
    let mut bars = col().gap(layout::SPACE_2);
    for level in levels {
        bars = bars.child(
            row()
                .gap(layout::SPACE_3)
                .center_y()
                .child(mastery_bar(level))
                .child(caption(level_name(level), k)),
        );
    }

    let mut rings = row().gap(layout::SPACE_6);
    for done in [0, 2, 5] {
        rings = rings.child(
            col()
                .gap(layout::SPACE_1)
                .items_center()
                .child(progress_ring(done, 5))
                .child(caption(&progress_ring_label(done, 5), k).w(layout::SPACE_8 * 3.0)),
        );
    }

    let skills = col()
        .w(SIDEBAR_GROUP_WIDTH)
        .child(
            SkillRow::new("Ownership basics", MasteryLevel::INDEPENDENT)
                .on_press(|_: &mut UiAppState| {})
                .build(k),
        )
        .child(
            SkillRow::new("Borrowing and moves", MasteryLevel::DEVELOPING)
                .selected(true)
                .on_press(|_: &mut UiAppState| {})
                .build(k),
        )
        .child(SkillRow::new("Lifetimes in structs", MasteryLevel::UNSEEN).build(k))
        .child(SkillRow::new("Smart pointers", MasteryLevel::CAN_TEACH).build(k));

    let status = col().w(layout::CONTENT_WIDTH / 2.0).child(status_line(
        &["Deep study", "Borrowing and moves"],
        Some(
            text("04:12")
                .font(theme::status_line_style(k))
                .color(theme::ink_muted()),
        ),
        k,
    ));

    col()
        .gap(layout::SPACE_6)
        .child(section("Mastery bars, 0 to 5", bars, k))
        .child(section("Progress ring", rings, k))
        .child(section("Skill rows", skills, k))
        .child(section("Status line", status, k))
}

fn lesson(k: &Kit) -> El {
    let code = CodeBlock::new(SAMPLE_CODE)
        .language("rust")
        .key_prefix("gallery-line")
        .selected(&[2, 3])
        .build_selectable(k, |_: &mut UiAppState, _line, _shift| {});

    let card_width = layout::CARD_WIDTH / 2.0;
    let card = glass_card()
        .w(card_width)
        .padding(layout::SPACE_4)
        .gap(layout::SPACE_3)
        .absolute(CARD_INSET, CARD_INSET)
        .child(
            text("Your answer")
                .font(theme::label_style(k))
                .color(theme::ink_secondary()),
        )
        .child(confidence_slider(
            "gallery-confidence",
            60,
            false,
            card_width - layout::SPACE_8,
            k,
        ))
        .child(
            row()
                .w_full()
                .gap(layout::SPACE_2)
                .center_y()
                .child(QuietButton::new("Just tell me").build(k))
                .child(el().grow(1.0))
                .child(
                    PrimaryButton::new("Submit")
                        .shortcut("cmd+enter")
                        .on_press(|_: &mut UiAppState| {})
                        .build(k),
                ),
        );
    let stage = el()
        .w_full()
        .h(STAGE_HEIGHT)
        .child(
            text(STAGE_PROSE)
                .w_full()
                .wrap()
                .font(theme::lesson_body_style(k))
                .color(theme::ink_body())
                .absolute(0.0, 0.0),
        )
        .child(card);

    col()
        .gap(layout::SPACE_6)
        .child(section("Markdown", markdown_view(SAMPLE_MARKDOWN, k), k))
        .child(section("Code block, lines 2 and 3 selected", code, k))
        .child(section("Glass card with the confidence slider", stage, k))
}

/// Every component and state on one page.
pub fn gallery(k: &Kit) -> El {
    col()
        .key("ds-gallery")
        .w_full()
        .h_full()
        .padding(layout::SPACE_6)
        // Start below the chrome row, where the window draws its traffic lights.
        .pt(layout::CHROME_ROW_TOP + layout::CHROME_ROW_HEIGHT + layout::SPACE_4)
        .gap(layout::SPACE_6)
        .fill(theme::surface())
        .child(
            text("Design system gallery")
                .font(theme::lesson_title_style(k))
                .color(theme::ink_strong()),
        )
        .child(
            row()
                .w_full()
                .gap(layout::SPACE_8)
                .items_start()
                .child(controls(k))
                .child(mastery(k))
                .child(lesson(k).grow(1.0).min_w(0.0)),
        )
}

/// Every Markdown construct the lesson renderer draws.
const MARKDOWN_GALLERY: &str = r#"# Borrowing and moves

A paragraph with **bold**, *italic*, `inline code`, a [link to the nomicon](https://doc.rust-lang.org/nomicon/) and inline math $e^{i\pi}+1=0$ set on the text baseline.

## Display math

$$\sum_{k=1}^{n} k = \frac{n(n+1)}{2}$$

```math
\int_0^\infty e^{-x^2}\,dx = \frac{\sqrt{\pi}}{2}
```

### Lists

- Fields drop in declaration order
  - Tuple fields drop left to right
  - A moved value is not dropped twice
- Temporaries drop at the end of the statement

1. Borrow the value
2. Use the reference
3. Let the borrow end

> A shared reference may alias; a mutable one may not, which is what lets the compiler keep values in registers.

| Reference | Aliasing | Mutation |
| :-------- | :------: | -------: |
| `&T` | many | no |
| `&mut T` | one | yes |

```rust
fn longest<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.len() > b.len() { a } else { b }
}
```
"#;

/// The `markdown_gallery` scene: every construct `markdown_view` renders, in a scrolling column.
pub fn markdown_gallery(k: &Kit) -> El {
    col()
        .key("markdown-gallery")
        .w_full()
        .h_full()
        .fill(theme::surface())
        .scroll(ScrollSpec::default())
        .px(layout::SPACE_6)
        // Start below the chrome row, where the window draws its traffic lights.
        .pt(layout::CHROME_ROW_TOP + layout::CHROME_ROW_HEIGHT + layout::SPACE_4)
        .pb(layout::SPACE_12)
        .child(
            col()
                .w(layout::CONTENT_WIDTH)
                .child(markdown_view(MARKDOWN_GALLERY, k)),
        )
}
