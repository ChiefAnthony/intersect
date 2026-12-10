# Design system migration

How far each screen of the Rune client is from the **Intersect Design System**
(https://claude.ai/artifact/5i5TJRSj6uMwRSGRi1gBSd; final prototype:
https://claude.ai/artifact/TW2B4DUc9oj8fjtnyMJDho#artboard-Final), and what to change. Tokens already live in
`src/theme.rs`; this list is about the screens that use them.

Audited against the tree at `928a94a` plus the uncommitted `theme.rs`/header change. Line numbers are as of that tree.


> **Status (2026-12-10):** migrated on branch `ui/design-system` by the plan in `MIGRATION-PLAN.md`. Every item below is done except the two marked *Partial*. `scripts/check-all.sh` passes, and all 23 scenes render with 0 elements under the traffic lights.

## How this is ranked

**Usage** comes from what the engine actually emits (`crates/intersect-engine`, `intersect-daemon`):
`PromptAndReasonSurface` 12 call sites, `SessionDebriefSurface` 4, `FlawSpotterSurface` 2, `SkillMapSurface` 1
(plus ⌘M and placement review); Teach-back, Sandbox and Excerpt are not emitted yet (M5) and only run from fixtures.

**Drift** is how many of the deviation kinds below a screen has, and how visible they are.

| Code | Deviation |
|---|---|
| **C** | Colour off-system: hard-coded `oklch`/`oklcha`, `accent_color()` used for labels or borders, `success_color()` used as a general signal, coloured borders on cards or strips (the system allows signal colour only as text or a 6px dot) |
| **S** | Spacing off the 4px grid or off the `space-*` tokens: 1, 2, 3, 6, 7, 10, 14, 18px |
| **R** | Radius off-token: 4, 5, 6px literals instead of `RADIUS_XS/SM/MD/LG/FULL` |
| **B** | Buttons off-system: hand-built pressable cards, `Outline` where the system says quiet, more than one `Submit` (white primary) per view, ASCII `-`/`+` |
| **T** | Type and copy: ALL-CAPS labels, Title Case labels, topic slugs shown instead of names, `Cmd+…` text instead of glyphs |
| **L** | Layout: bordered cards around prose, 1040px column instead of 720, answer inputs inline instead of the glass answer card, no sidebar |

| Rank | Screen | Usage | Drift | Kinds |
|---|---|---|---|---|
| 1 | App shell (header, status bar, strips) | every screen | high | C S R B T L |
| 2 | Prompt & reason | highest | high | C S R B T L |
| 3 | Study Desk (launcher) | every launch | high | C S R B T L |
| 4 | Skill Map + placement review | ⌘M, each new track | high | C S R B T L |
| 5 | Session debrief | end of every block | high | C S R B T |
| 6 | Intent guard | each new track | medium | C S B L |
| 7 | Flaw spotter | some turns | high | C S R B T L |
| 8 | Pause and shortcut overlays | occasional | medium | C S T |
| 9 | Curriculum mapping transition | each new track | low | C S |
| 10 | Teach-back | fixtures only | medium | C S T L |
| 11 | Excerpt interrogation | fixtures only | high | C S R T L |
| 12 | Sandbox exercise | fixtures only | high | C S R B T L |

Shared pieces (markdown, confidence slider) are listed at the end; fix them before the screens that use them.

---

## 1. App shell: `app.rs` `view()`, `components/header.rs`, `components/status_bar.rs`, `components/mod.rs` strips

Every screen sits inside this, so it goes first. The system replaces the header and status bar with a sidebar and a status line.

- [x] **L** Replace `workspace_header` + `status_bar` with the glass **Sidebar** (264px, `glass_sidebar()`, `BLUR_SIDEBAR`), holding the traffic-light row, the Study Desk link, session + ProgressRing, the skill list with MasteryBars, and the footer switches. Toggle with ⌘\.
- [x] **L** Move the window chrome into the sidebar's first row, keeping the inset and drag behaviour the header now has (`cx.titlebar_inset()`, `.window_drag()`). When the sidebar is collapsed, the lights and toggle float at the main area's top-left.
- [x] **C** `header.rs:40` `pill()` with `elevated_bg` fills; stage pill coloured `accent_color()` (`header.rs:108`); difficulty pill coloured `success_color()`/`warning_color()` (`:130`, `:132`). Drop all pills. Phase, stage and focus become the one `status-line` under the title.
- [x] **B** Difficulty `-`/`+` (`header.rs:142`, `:165`) are ASCII hyphens in `GhostMuted` buttons. Use quiet `−`/`+` text buttons in the status line, shown only while the sidebar's Difficulty controls switch is on.
- [x] **B** Skill Map is `Outline`, Study Desk `GhostMuted`, Pause plain `Ghost`: three styles in one row (`header.rs:182`, `:200`, `:212`). Skill Map and Pause move to the shortcut sheet; Study Desk becomes the sidebar link.
- [x] **T** Header shows the topic slug `rust-ownership` (`header.rs:84`); show the display name.
- [x] **S** `header.rs:42` pill `px 8 / py 3`, row gaps 10, 6, 12 (`:91`, `:135`, `:233`).
- [x] **T** Status bar (`status_bar.rs`) prints `Cmd+Enter Submit · Cmd+M …` as text (`:58`). Delete the bar; shortcuts live in the ⌘/ sheet and on the buttons as glyphs.
- [x] **C** Status bar connection label is green `success_color()` (`status_bar.rs:12`), "Tutor is thinking…" is accent (`:39`), errors are red text in the bar (`:52`). Connection becomes a 6px dot in the sidebar footer; errors and "thinking" become a **Notice** under the status line.
- [x] **C** `connection_strip`, `evaluating_strip`, `unsent_answer_note`, `protocol_mismatch_banner` (`components/mod.rs:215–344`) are full-width `elevated_bg` bars with 1px `warning`/`accent`/`danger` borders. Replace them all with one **Notice** line (dot + coloured key words, rest `ink_secondary`); evaluating becomes plain `ink_muted` text, no dot.
- [x] **S** Strip padding `px 20 / py 10`, `py 8`, gaps 10/12 (`mod.rs:220–329`).
- [x] **L** `app.rs:1190`, `:1217`: 1px `border_subtle` rules above and below the viewport. Remove them; the sidebar's edge is the only divider.

## 2. Prompt & reason: `surfaces/prompt_reason.rs`

The surface used most (diagnostic, deep study, final exam, review). It is the reference screen in the final prototype.

- [x] **L** Prompt is a bordered `panel_bg` card (`:100–104`). Render it as bare prose in a 720px column (`CONTENT_WIDTH`), with the title from the markdown `##` as `lesson-title` and the question in `lesson-question` weight.
- [x] **L** Scratchpad, final answer, confidence and buttons sit inline (`:128–245`). Move them into the floating glass **AnswerCard** (760px, `glass_card()`, `BLUR_CARD`, `RADIUS_LG`, `shadow-glass`, 24px from the bottom), with the lesson scrolling under it.
- [x] **L** The scratchpad is always shown. Make it the card's "Scratchpad" chip toggle, off by default, opening side by side with the final answer.
- [x] **L** The scaffold card is always shown (`:110–126`). Make it the **HintToggle** chip ("Show hint"), hidden by default, with the hint as plain `lesson-hint` text.
- [x] **C** Scaffold label is amber `warning_color()` "SCAFFOLD" (`:120–122`). Asking for a hint is not a warning: use no colour.
- [x] **C** Explanation card has a 1px `accent_color()` border and an accent "EXPLANATION" label (`:85–89`). Render the explanation as prose in the column with a sentence-case `label` above; no border.
- [x] **C** Timer badge has a border coloured accent, warning or danger by time left (`:51–65`), on its own row. It moves to the right end of the status line as tabular `ink_muted` text, turning `warning_color()` text only at ≤15s.
- [x] **R S** Timer badge `radius 6`, `px 10 / py 4`; scaffold card `padding 14`; gaps 6 and 10 (`:61–63`, `:114`, `:133`, `:163`).
- [x] **B** "Just Tell Me" is `Outline` (`:218`). Make it a quiet text button; Submit stays the one primary.
- [x] **T** Labels "Reasoning Scratchpad (optional — think out loud)", "Final Answer", "Just Tell Me", "Submit Answer" (`:135`, `:165`). Use sentence case: "Scratchpad", "Your answer", "Just tell me", "Submit".
- [x] **C** Validation error is red text below the inputs (`:197`). Keep it as text, but inside the card above the actions row.
- [x] **S** Outer `padding(24.0)` (`:249`); `MAX_SURFACE_WIDTH` 1040 (`:42`). The system uses a 720 column with `SPACE_12` (48) above the title.

## 3. Study Desk: `surfaces/launcher.rs`

Shown on every launch and on every return.

- [x] **L** All rows are bordered `elevated_bg` cards (`session_card :111`, `review_card :185`, `capture_card :231`, form `:337`). Continue / Review / Captured concepts become flat rows with `fill_selected()` on the focused row, in the sidebar (no-session variant) or the main column.
- [x] **C** Focus is a 2px `accent_color()` border (`focused_border :11–13`). The system's selected state is `fill_selected()` with no border; keyboard focus is a 2px `ink_strong` ring.
- [x] **C** `badge()` (`:32–38`) draws "Study"/"Review" with borders, and "Paused" with an amber `warning_color()` border (`:102`). Drop the badges and put kind and paused state in the row's meta line; "Paused" can be the warning dot.
- [x] **C** `connection_card` (`:47–66`) and the empty/nothing-due cards (`:436–462`) have warning- and accent-coloured borders. Use a **Notice** line and plain `ink_muted` text.
- [x] **R S** Badge `radius 5`, `px 7 / py 2`; card padding 10, 12, 8; gaps 2, 3, 4, 6, 10, 14 (`:34–36`, `:58–59`, `:111–112`, `:185–186`, `:231–232`, `:276–277`, `:406`, `:411`, `:436–437`).
- [x] **B** Whole cards are pressable via `on_press` (`:162`, `:206`, `:265`). Pressable rows are fine; show keyboard focus with the `ink_strong` ring, not a border change.
- [x] **B** Target-level picker uses `Submit` (white primary) for the selected level and `GhostMuted` for the rest (`:281–301`), so the screen can show two white primaries (level + Start Track). Use chips (`aria-pressed` style: `line_strong` outline, `ink` when on); Start Track is the only primary.
- [x] **T** Section titles ALL CAPS via `section_title` (`:19`): "CONTINUE", "REVIEW", "CAPTURED CONCEPTS", "NEW MASTERY TRACK". Use sentence-case `label`.
- [x] **T** Level names come from `MasteryLevel::label()` ("CanTeach"); show "Can teach".
- [x] **L** `MAX_SURFACE_WIDTH` 1040 two-column layout (`:404`). Re-flow to the system's column, or move the lists into the sidebar.

## 4. Skill Map and placement review: `surfaces/skill_map.rs`

- [x] **L** Nodes are bordered cards in a grid (`node_card :18–124`, `node_grid :138`). Show each skill as a row with a **MasteryBar** (five steps, `mastery_color()`, `mastery_empty()`), current focus as `fill_selected()`.
- [x] **C** Node card border turns `accent_color()` for the proposed focus (`:97–100`); badges use `accent` and `success` borders and ink (`:56–79`). Replace them with the bar plus a sentence-case meta line; no coloured borders.
- [x] **C** Misconceptions are amber `warning_color()` text (`:116`). Use a warning dot + text, as a Notice-style line.
- [x] **R S** Badge `radius 5`, `px 7 / py 2` (`:10–12`); card padding 10; gaps 3, 4, 8, 10, 16 (`:89–90`, `:109`, `:151`, `:161`, `:184–190`, `:209–210`).
- [x] **T** "PREREQUISITE DEPENDENCIES" (`:215`). Use a sentence-case label.
- [x] **B** Outside placement review, "Return to Study" is `Outline` (`:313`) beside a `Submit` "Focus: <subskill-id>" that shows the raw id (`:325`). Make Return quiet and label the primary with the skill's name. Placement review's single `Submit` (`:297`) is already right.
- [x] **C** `freshness_color()` is now `ink_secondary` / warning / danger. Check that recall is shown as text or a dot, not a border.

## 5. Session debrief: `surfaces/debrief.rs`

- [x] **C** "TRACK COMPLETED" / "REVIEW COMPLETED" badges have green `success_color()` borders and text (`:47–71`). Use the `lesson-title` and a quiet status line instead. `success_color()` is reserved for the connection dot.
- [x] **C** Frontier gains card has a green border and label (`:97–115`). Render the gains as SkillRows whose MasteryBar shows the before → after level.
- [x] **C** Refresh chips have `accent_color()` borders and text (`:134–142`). Make them plain `ink_secondary` text.
- [x] **C** Misconceptions card has an amber border and label (`:169–177`). Use warning-dot lines.
- [x] **T** "Session Debrief", "FRONTIER GAINS", "IMPLICIT FIRe REFRESHES", "RECORDED MISCONCEPTIONS" (`:36`, `:103`, `:156`, `:175`). Use sentence case.
- [x] **R S** Badge/chip `radius 6`, `px 10 / py 4`, `px 8 / py 4`; card padding 14; gaps 8, 10, 12 (`:47–49`, `:134–136`, `:150`).
- [x] **B** Block debrief pairs an `Outline` "End Block" (`:220`) with the `Submit` "Start Next Block" (`:229`). Make "End block" quiet. The labels are Title Case: use sentence case ("Back to Study Desk" stays, as it is a place name).

## 6. Intent guard: `surfaces/intent_guard.rs`

- [x] **B** `action_card()` (`:8–60`) is a hand-built pressable card: 2px `accent_color()` border plus an `elevated_bg` fill when primary, and an accent shortcut label. Use the system's buttons: one primary ("Start mastery track ⌘↵"), one quiet.
- [x] **L** The prompt is a bordered card (`:101–105`). Render it as prose in the column.
- [x] **S** Card `padding 18`; gaps 2, 6, 14 (`:34–35`, `:83`, `:113`).

## 7. Flaw spotter: `surfaces/flaw_spotter.rs`

- [x] **C** `selected_bg = oklch(0.28, 0.08, 25.0)` (`:98`) is a hard-coded red-tinted selection, and the selected line number is `danger_color()` (`:124`). Selecting a line is not an error: use `fill_selected()` with `ink_strong` text.
- [x] **C** Selected-span chips have `danger_color()` borders (`:173–177`). Use neutral chips (`line_strong`).
- [x] **C** Language tag is an `accent_color()` pill (`:74–81`). Put it in the status line ("rust · 12 lines").
- [x] **L** The artifact is a bordered card of pressable line rows (`:92–137`). Use the **CodeBlock** (`surface_sunken`, `RADIUS_MD`, `ink_decor` line numbers) with selectable rows, and move the explanation, confidence and submit into the **AnswerCard**.
- [x] **R S** Line rows `radius 4`, `px 8 / py 4`; pills `radius 6`, `px 8 / py 3`; gaps 2, 6, 10 (`:74–76`, `:93`, `:110–113`, `:173–175`, `:193`).
- [x] **T** "Flaw Spotter" title (`:67`). Use the prompt question as the title, in sentence case.

## 8. Pause and shortcut overlays: `components/mod.rs`

- [x] **C** Scrims are hard-coded `rune::oklcha(0.10, 0.01, 255.0, 0.84)` / `0.80`, still blue-tinted (`mod.rs:24`, `:178`). Use `theme::scrim()`.
- [x] **C** Overlay cards use solid `panel_bg` with a `border_subtle` border. Make them glass (`glass_card()`, `BLUR_CARD`, `glass_edge()`, `RADIUS_LG`, `shadow-glass`).
- [x] **C** Shortcut chords and the "HERE" label are `accent_color()` (`:85`, `:125`). Use `ink` chords and a sentence-case `ink_muted` label.
- [x] **T** "PRIMARY ACTIONS", "OTHER SHORTCUTS", "HERE" ALL CAPS (`:146`, `:165`, `:123`); "Session Paused", "Keyboard Shortcuts", "Resume Session", "Back to Study Desk" in Title Case. Use sentence case.
- [x] **S** Fixed widths 400 / 780; padding 20, 24; gaps 1, 2, 14, 18 (`:28–30`, `:102`, `:121`, `:153`, `:182–184`).

## 9. Curriculum mapping transition: `surfaces/transition.rs`

- [x] **C** Heading spinner/label in `accent_color()` (`:17`). Use `ink_muted` "Mapping your curriculum…" as a status line with a neutral spinner.
- [x] **S** Fixed `w(640.0)`; gap 14; padding 24 (`:34–36`, `:58`). Use the 720 column.

## 10. Teach-back: `surfaces/teach_back.rs` (fixtures only)

- [x] **C** "TEACH-BACK SYNTHESIS" label and criterion numbers in `accent_color()` (`:48–50`, `:82–84`).
- [x] **L** Concept and criteria are two bordered cards (`:42–68`). Use prose in the column; the explanation goes in the **AnswerCard**.
- [x] **T** "TEACH-BACK SYNTHESIS", "EVALUATION CRITERIA", "Your Structured Explanation" (`:48`, `:70`, `:103`).
- [x] **S** Gaps 6, 10 (`:43`, `:79`, `:101`).

## 11. Excerpt interrogation: `surfaces/excerpt_interrogation.rs` (fixtures only)

- [x] **C** Highlighted anchor box has an `accent_color()` border and label (`:66–74`); the question label is amber `warning_color()` (`:104–106`); the citation is accent (`:53`). Show the anchor as `fill_subtle` highlighted text inside the excerpt, the question in `lesson-question`, and the citation in `ink_muted`.
- [x] **L** Excerpt and question are bordered cards; inputs inline. Use the prose column + **AnswerCard**.
- [x] **R S** Anchor `radius 6`, `padding 12`; gaps 4, 6, 14; outer padding 20 (`:42`, `:49`, `:66–68`, `:95`, `:102`, `:209–210`).
- [x] **T** "HIGHLIGHTED ANCHOR", "INTERROGATION QUESTION", "Reasoning Scratchpad (optional)", "Final Answer" (`:72`, `:104`, `:115`, `:142`).

## 12. Sandbox exercise: `surfaces/sandbox_exercise.rs` (fixtures only)

- [x] **C** Language pill `accent_color()` (`:62–69`); spec bullets accent (`:99`); "RUNNER OUTPUT" label green `success_color()` (`:159–161`). Use the status line for the language, `ink_secondary` bullets, and a sentence-case label; pass/fail as a dot + text. *Partial: no pass/fail dot yet; the runner output is free text, so pass or fail is not guessed from it.*
- [x] **L** Prompt, specs and output are three bordered cards. Use prose + **CodeBlock** for the output; the artifact editor + Run + Submit go in the **AnswerCard**.
- [x] **B** "Run Tests" is `Outline` (`:197`). Make it a quiet button with a shortcut glyph.
- [x] **R S** Pill `radius 6`, `px 8 / py 3`; card padding 14; gaps 6, 10 (`:45`, `:52`, `:62–64`, `:81–82`, `:117`, `:153–154`).
- [x] **T** "Sandbox Exercise", "TEST SPECIFICATIONS", "Artifact Implementation", "RUNNER OUTPUT" (`:55`, `:87`, `:119`, `:159`).

---

## Shared pieces (do these first; they fix several screens at once)

### Markdown renderer: `components/markdown_view.rs`
Used by prompt & reason, intent guard, mapping, excerpt and debrief.
- [x] **R** Code fences render with `radius(6.0)`, `padding(12.0)` (`:38–41`). Match the **CodeBlock**: `RADIUS_MD`, 14×16 padding, `surface_sunken()`, `line()` rim, `ink_decor` line numbers.
- [x] **C** List bullets are `accent_color()` (`:113`). Use `ink_muted`.
- [x] **T** Inline code with backticks shows the literal backticks in the prompt (see the "Frontier Climb" render). Render `code-inline` (mono 0.86em on `fill_subtle()`, `RADIUS_XS`).
- [x] **T** `##` headings: render as `lesson-title` when first, otherwise `heading_style`.
- [x] **S** Block gap 8 (`:9`). Use `SPACE_4` between paragraphs.

### Confidence slider: `components/confidence.rs`
Used by prompt & reason, flaw spotter, excerpt, teach-back and sandbox.
- [x] **T** Shows "50% · Uncertain" with bands Guessing / Uncertain / Fairly sure / High confidence (`:10–16`). The system uses the words Guessing / Unsure / Fairly sure / Certain, centred under 25 / 50 / 75 / 100, with no number shown and the current word in `ink_strong`.
- [x] **B** Add the snapping: within ±3 of 0, 25, 50, 75, 100 snap to that point, 1% steps in between (in `UiAppState::set_confidence_pct` or the slider's `on_change`).
- [x] **S** Fixed slider width 220, gap 12 (`:19`, `:26`). It should fill the actions row.

### Not yet in Rune (needed by several screens)
- [x] Glass **Sidebar**, **AnswerCard**, **Notice**, **HintToggle** chip, **Switch** row, **ProgressRing**, **MasteryBar**: build each once under `components/`, then migrate screens onto them.
- [x] Inter as the UI font (Rune's built-in sans is Inter) and JetBrains Mono for code. *Partial: JetBrains Mono is requested by name and used where installed; otherwise the system mono. Bundling the font files would guarantee it.*
