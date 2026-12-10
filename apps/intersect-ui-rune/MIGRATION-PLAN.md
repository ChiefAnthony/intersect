# Design system migration: agent plan

Executes every item in `MIGRATION.md`. The target is the Intersect Design System
(https://claude.ai/artifact/5i5TJRSj6uMwRSGRi1gBSd) and the final prototype
(https://claude.ai/artifact/TW2B4DUc9oj8fjtnyMJDho#artboard-Final). Tokens are already in `src/theme.rs`.

## Who does the work

- **Workers: Claude Sonnet 5.5 sub-agents, high effort, each in its own git worktree** (`isolation: "worktree"`). This matches the configured model for refactoring (`feature, refactoring: sonnet high`). The orchestrating session tracks them, merges them and checks them visually.
- **Orchestrator (this session):** writes the briefs, merges each wave, runs the gates, renders every scene and ticks `MIGRATION.md`.
- **Optional cross-model review before the final merge:** Codex or OpenCode in a Rex pane (both are installed), reviewing the integrated diff against `MIGRATION.md`. Reviews only, no edits.

OpenCode/Codex are not the workers: each agent must read Rune's source to learn its APIs, render scenes headless, and hand back a branch. Worktree sub-agents do that with the least babysitting.

## Rules every agent follows

1. **Read first:** `MIGRATION.md` (its own sections), `src/theme.rs`, and `docs/decisions.md` + `docs/ui-rune-notes.md` for behaviour that must not change.
2. **Tokens only.** No colour literals, `oklch`/`oklcha`, or spacing/radius numbers outside `theme.rs`. Use `layout::SPACE_*`, `RADIUS_*`, and the colour functions. Need a token that doesn't exist? Add it to `theme.rs` in its own commit and say so in the report.
3. **No behaviour changes.** Commands, shortcuts, `PRIMARY_ACTIONS`, draft handling and transport stay as they are. Element `.key(...)` names stay unless a screen element is deleted.
4. **Own your files only** (ownership table below). If a file outside your list needs a change, stop and report it instead of making it.
5. **Gates before handing back,** all from `apps/intersect-ui-rune`:
   - `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`
   - Render each of your scenes with `./target/debug/intersect-ui-rune --scene <name> --chrome --snap <scratch>/<name>.png`. The `--chrome` report must say **0 overlapping elements**. Look at every PNG.
6. **Report:** the branch name, the `MIGRATION.md` items done (by line), anything skipped and why, and the PNG paths.

## Waves

The work runs in three waves; each starts only after the previous one is merged and green.

```
Wave 1  F1 Components ─┐
                       ├─ merge, gates, scenes
Wave 2  F2 Shell ──────┘─ merge, gates, scenes
Wave 3  S1 Prompt │ S2 Desk │ S3 Map+Debrief │ S4 Flaw+Overlays │ S5 M5 surfaces   (parallel)
Wave 4  orchestrator: merge, full check-all.sh, all 21 scenes, optional Codex review, tick MIGRATION.md
```

Waves 1 and 2 are sequential because every screen depends on the components and on the shell's layout contract. Splitting them avoids one huge agent and gives a checkpoint after the component API is set.

### Wave 1: F1 Components (1 agent)

Builds the design-system components every screen uses. No screen changes.

- New `src/components/ds/` module, one file per component, each built only from `theme.rs`:
  - `primary_button`: white, one per view, glyph shortcut.
  - `quiet_button`: `ink_secondary` text.
  - `chip`: toggle with pressed/expanded state and `line_strong` outline.
  - `icon_button`: 28px.
  - `switch_row`: label + track, for the sidebar footer.
  - `notice`: 6px dot in warning or danger, key words coloured, the rest `ink_secondary`; a "busy" variant in plain `ink_muted`.
  - `mastery_bar`: five 8×4 steps, `mastery_color()` and `mastery_empty()`, with an accessible label.
  - `progress_ring`: 40px, white arc.
  - `skill_row`: name + `mastery_bar`, with a selected state.
  - `code_block`: `surface_sunken`, `RADIUS_MD`, `ink_decor` line numbers, optional selectable rows with a callback (for the flaw spotter).
  - `status_line`: items joined by " · ", optional right-aligned item.
  - `glass_card`: `glass_card()` + `BLUR_CARD` + `glass_edge()` + `RADIUS_LG` + shadow; the frame only.
- `components/markdown_view.rs`:
  - Inline code renders as `code-inline`, with no literal backticks.
  - Code fences use `code_block`.
  - Bullets are `ink_muted`.
  - The first `##` heading can be pulled out as the title (`markdown_title(&str) -> (Option<String>, String)`).
- `components/confidence.rs`:
  - Shows the words Guessing / Unsure / Fairly sure / Certain centred under 25 / 50 / 75 / 100, with no number; the current word is `ink_strong`.
  - Snaps within ±3 of 0, 25, 50, 75 and 100, with 1% steps in between; add a unit test for the snapping.
  - Fills the width it's given.
- Font: find out whether this Rune revision can load Inter and JetBrains Mono (bundled files or the system font). If it can, wire them into `theme::kit()`. If not, report what's missing and leave the default.
- Add a scene `ds_gallery` that shows every component (for review), registered in `app_spec()`.
- **Owns:** `src/components/ds/**`, `components/markdown_view.rs`, `components/confidence.rs`, `theme.rs`, a `ds_gallery` entry in `app.rs` `app_spec()` only.

### Wave 2: F2 Shell (1 agent)

Replaces the header and status bar with the sidebar + lesson column + floating answer card, and moves every screen onto it with its content unchanged.

- **Layout contract** in `src/components/shell.rs`. `view_surface` returns a `SurfaceLayout`:
  ```rust
  pub struct SurfaceLayout {
      pub title: Option<String>,      // lesson-title; None = surface draws its own heading
      pub status: Vec<String>,        // status-line items (stage, skill name)
      pub status_right: Option<El>,   // timer
      pub body: El,                   // the 720px lesson column content
      pub card: Option<El>,           // goes in the floating glass AnswerCard
      pub wide: bool,                 // Skill Map / Study Desk may use full width
  }
  ```
  Wrap each existing surface so it returns its current content as `body` with `card: None`. Screen agents split it up in wave 3.
- **Sidebar** (`components/sidebar.rs`):
  - Layout: glass (`glass_sidebar()`, `BLUR_SIDEBAR`), `SIDEBAR_WIDTH`, one `line()` edge.
  - Top to bottom: the chrome row (traffic lights via `cx.titlebar_inset()`, `.window_drag()`, toggle icon button), the Study Desk link (⌘L), the session (`progress_ring` + display name + "n of m skills at target"), the skill list (`skill_row` per header/skill data available to the client), and pinned to the bottom the "Difficulty controls" switch, a Shortcuts ⌘/ row and the connection dot.
  - With no session open, it calls `surfaces::launcher::sidebar_section(state, k)`, a stub that S2 fills.
  - Collapsing (⌘\) floats the lights and toggle at the main area's top-left. Add the chord to `shortcuts.rs` `OTHER_SHORTCUTS`.
- **Main area:**
  - A `surface()` ground.
  - A scrolling column (`CONTENT_WIDTH`, `SPACE_12` above the title) holding the title, the status line (the − Standard + difficulty controls appear when the switch is on), the notice and the body.
  - The `card`, when present, floats `SPACE_6` above the bottom at `CARD_WIDTH`, and the column gets enough bottom padding that its last line clears it.
- **Delete** `components/header.rs` and `components/status_bar.rs`. Move the topic display name, phase/stage and focus into the status line and sidebar; drop the pills.
- **Notices:** replace `connection_strip`, `evaluating_strip`, `unsent_answer_note` and `protocol_mismatch_banner` with `ds::notice`, one at a time with the most severe first. Keep the unsent answer's Dismiss as a quiet button.
- **Overlays:** move pause and the shortcut sheet out of `components/mod.rs` into `components/overlays.rs` as-is (S4 restyles them).
- **Docs:** `docs/decisions.md` and `docs/ui-rune-notes.md` say the status-bar hint is generated from `PRIMARY_ACTIONS`. Update both to say the hint is gone and that the table now drives the routing and the cheat sheet only.
- **Owns:** `app.rs` `view()`, `components/{shell,sidebar,overlays,mod}.rs`, deleting `header.rs` and `status_bar.rs`, `surfaces/mod.rs`, a one-line signature change in each `surfaces/*.rs` (to return `SurfaceLayout`), `shortcuts.rs`, the two docs.

### Wave 3: screens (5 agents in parallel)

Each agent takes its screens from their wave-2 form to the final design, splitting content into `title` / `status` / `body` / `card` and working through its `MIGRATION.md` sections line by line. File ownership doesn't overlap.

| Agent | Screens (`MIGRATION.md` §) | Owns | Scenes to render |
|---|---|---|---|
| **S1 Prompt** | 2 Prompt & reason, 6 Intent guard, 9 Mapping | `surfaces/{prompt_reason,intent_guard,transition}.rs` | prompt_reason, intent_guard, mapping_busy, evaluating, stale_view_note, reconnecting |
| **S2 Study Desk** | 3 Study Desk, incl. `sidebar_section` (Continue / Review / Captured concepts as rows) | `surfaces/launcher.rs` | launcher, launcher_empty, launcher_connecting, launcher_nothing_due |
| **S3 Map + Debrief** | 4 Skill Map, 5 Debrief | `surfaces/{skill_map,debrief}.rs` | skill_map, skill_map_large, placement_review, debrief, quick_exit_debrief |
| **S4 Flaw + Overlays** | 7 Flaw spotter, 8 Pause and shortcut overlays | `surfaces/flaw_spotter.rs`, `components/overlays.rs` | flaw_spotter, paused, shortcut_help |
| **S5 M5 surfaces** | 10 Teach-back, 11 Excerpt, 12 Sandbox | `surfaces/{teach_back,excerpt_interrogation,sandbox_exercise}.rs` | teach_back, excerpt_interrogation, sandbox_exercise |

Specific to S1: the scratchpad becomes the card's "Scratchpad" chip (off by default, side by side when on); the scaffold becomes the "Show hint" chip; the scratchpad and hint toggle states are UI-only fields on `UiAppState`. That is the one `app.rs` change S1 may make: add the two booleans and reset them on `view_revision`. Report it.

### Wave 4: integration (orchestrator)

1. Merge S1–S5 in order and resolve any `app.rs` state-field conflicts.
2. `scripts/check-all.sh` (fmt, clippy `-D warnings`, all tests, live daemon end-to-end).
3. Render all 21 scenes plus `ds_gallery` with `--chrome` (0 overlaps each) and compare them against the final prototype.
4. Optional: Codex in a Rex pane reviews the full diff against `MIGRATION.md`.
5. Tick `MIGRATION.md`, list anything deferred, and hand back for review. No commits to `master` without approval: the work stays on a branch.

## Risks

- **Rune glass.** `backdrop_blur` on elements is supported, but blur over the window itself (true vibrancy) may need `SystemMaterial`. F2 reports which it used. Solid `elevated_bg` is the fallback.
- **Font.** If Inter can't be loaded, the type scale still applies with the default sans.
- **Wave 3 merge conflicts** are limited to `app.rs` (S1's state fields) and to tokens added to `theme.rs`. Agents report both.
