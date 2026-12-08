# Intersect Native Rune Desktop UI (`apps/intersect-ui-rune`)

## Overview
`intersect-ui-rune` is an isolated, native GPU-rendered Rust desktop UI built on `anomalyco/rune` and `rune-kit` inside its own standalone Cargo workspace (`apps/intersect-ui-rune/`).

- **Branch:** merged into `master` (originally scaffolded on `ui-rune`)
- **Pinned `anomalyco/rune` `dev` revision:** `db60aabee07a81cf388500394b7ba930c1611ea2`
- **Zero-Pedagogical-Logic Invariant:** Depends strictly on `intersect-domain = { path = "../../crates/intersect-domain" }` and `intersect-protocol = { path = "../../crates/intersect-protocol" }` (never `intersect-engine`, `intersect-memory`, or `intersect-agents`). Root `Cargo.toml` and `crates/*` remain untouched.

## What Was Built

### Core Foundation (`apps/intersect-ui-rune/src/`)
- `main.rs` — CLI parser (`--vault <path>`, `--fixture <scenario>`, `--daemon-socket <path>`, `--stdio`) that forwards all remaining Rune tooling flags (`--snap`, `--tree`, `--scene`, `--size`, `--theme`, `--settle`, `--list-scenes`) to `rune::App::new(app_spec()).args(rune_args).run()`. A bare launch resolves the vault's default daemon socket and auto-spawns `intersect daemon` if needed; it never falls back to a fixture.
- `launcher.rs` — Pure endpoint resolution, daemon command construction, capped backoff (`250ms` doubling to `5s`), and auto-spawn with an injected `DaemonSystem` so tests never launch a real binary or sleep.
- `lib.rs` — Exports all modules and unit tests covering `CodeSpan` line-coalescing, `view_seq` draft rules, correlation, typed errors, reconnect refusal, empty-draft validation, debrief dispatch splits, `FlawSpotter` M2 line-prefix stripping, and shortcut routing/guards.
- `theme.rs` — Dark-first study desk palette (`Kit::neutral(true)`), mastery `0..=5` OKLCH color ladder, FSRS retrievability freshness color bands, typography helpers, and layout constants.
- `app.rs` — `UiAppState`, `LauncherState`/`LauncherRow`, `SurfaceDraft` (backed by `rune::TextEdit` for all text fields), `coalesce_line_spans`, `apply_transport_event`, `dispatch_command`, `submit_active_surface`, `run_sandbox_tests`, `AppSpec::setup` (installs `rune::Waker`), `AppSpec::poll` (drains transport events + ticks optional countdown timer), and 12 named `AppSpec::scenes`.
- `shortcuts.rs` — One `PRIMARY_ACTIONS` table drives `Cmd+Enter` / `Cmd+Shift+Enter` routing, the status-bar hint, and the cheat sheet. Other chords (`Cmd+M`, `Cmd+]`/`Cmd+[`, `Cmd+Shift+T`, `Cmd+Shift+P`, `Cmd+L`, `Cmd+/`) stay beside it. Guards cover pause, placement review, hint lock, and phases that do not take study shortcuts.
- `transport/`:
  - `mod.rs` — `WorkspaceTransport` trait (dispatch, list, start/resume/review, attach, detach), `TransportEvent` (views, status, typed list/bound/detached results), `ConnectionStatus` (including reconnect attempts), `ResponseError`, `TransportError`.
  - `fixture.rs` — Deterministic in-process fixture driver covering all 7 `SemanticSurface` variants, Placement Review, Paused state, and live command transitions.
  - `daemon_rpc.rs` — JSON-RPC 2.0 + NDJSON client over a Unix socket or a spawned child daemon's pipes, built on the frozen `intersect-protocol` types. Sends `hello` first, reconnects with capped backoff, re-runs `hello` + `attach_session` for the last bound session, and wakes Rune on inbound frames.
- `tests/stub_daemon.rs` — Scripted Unix-socket stub speaking `intersect-protocol` types. It serves `hello`, `attach_session` (with a same-`view_seq` snapshot), and `dispatch_command`, and can be stopped and restarted at the same path to test reconnect end to end.
- `components/`:
  - `header.rs` — Persistent `WorkspaceHeader` bar (topic, phase, stage, stealth-safe `visible_focus` rendered verbatim, difficulty controls, Skill Map toggle, Pause button).
  - `confidence.rs` — Shared `0..=100%` `rune_kit::Slider` with calibration readout.
  - `markdown_view.rs` — Wrapping block Markdown renderer (headings, bullet lists, fenced code blocks, paragraphs).
  - `status_bar.rs` — Connection indicator (including reconnect attempt and delay), "Tutor is thinking…" busy indicator, launcher-aware shortcut hint, validation/transport error readout, and shortcut overlay trigger.
  - `mod.rs` — Pause curtain overlay, shortcut cheat sheet, blocking protocol-mismatch banner, and dismissible "unsent answer" note.

### Study Desk launcher (`apps/intersect-ui-rune/src/surfaces/launcher.rs`)
- Shown whenever no session is bound. Renders `list_sessions`, `list_captures`, and `list_topics` results held in `UiAppState`.
- Continue rows show the topic title, kind, phase/stage, `visible_focus` only, paused, and last activity; activating a live session calls `attach_session`, a paused or unattached one calls `resume_session`.
- New mastery track: topic input, vault-topic chips, target level defaulting to the daemon's vault default (sent as `None`), ambiguous-intent toggle, and capture rows that send `start_track { capture_id }`.
- Review: "Quick" and "Full" cards with no numbers, sending `quick: true/false`. `NothingDue` stays on the launcher with a calm notice.
- Up/Down or Tab moves focus; Enter or Cmd+Enter activates the focused row. `Cmd+L` and the header "Study Desk" button detach without pausing; a paused session offers the same in its curtain.
- Displaced draft text survives the return as the "unsent answer" note.

### All 7 Semantic Surfaces (`apps/intersect-ui-rune/src/surfaces/`)
1. `prompt_reason.rs` — Optional countdown timer badge, optional `explanation_card` & `scaffold_card`, Markdown prompt, separate `reasoning_scratchpad` and `final_answer` `TextArea`s, `confidence_slider`, `Just Tell Me` + `Submit Answer`.
2. `flaw_spotter.rs` — Domain badge, prompt question, clickable 1-indexed artifact lines with Shift-range extend, coalesced `CodeSpan` preview chips, `explanation` `TextArea`, `confidence_slider`, `Submit Flaw Diagnosis`.
3. `teach_back.rs` — Target concept card, numbered `evaluation_criteria` checklist, multiline `structured_explanation` `TextArea`, `confidence_slider`, `Submit Teach-Back`.
4. `skill_map.rs` — Placement Review vs Knowledge Frontier view, clickable `SkillMapNode` cards (`L{m}/L{t}` mastery badge, FSRS freshness readout, `FRONTIER` / `PROPOSED FOCUS` badges, active misconceptions), prerequisite dependency edges, `ConfirmPlacement` or `OverrideFocus` + `ReturnToStudy`. A DAG above five subskills lays the cards out in two columns and the edges in two columns; the 10-subskill `skill_map_large` scene fits 1280x800.
5. `debrief.rs` — Completion badge, `summary_markdown`, `frontier_gains`, `implicit_fire_refreshes` chips, `newly_recorded_misconceptions` callout. Deep-study block debriefs offer `Start Next Block` (`Command::StartNextBlock`) and `End Block` (`Command::EndBlock`), completed tracks offer `Continue` (`Command::ReturnToStudy`), and completed standalone reviews render a read-only `REVIEW COMPLETED` state.
6. `sandbox_exercise.rs` — Language badge, exercise prompt, `test_specs` checklist, `artifact_draft` `TextArea` with `line_home_end(true)`, `last_runner_output` console, `confidence_slider`, `Run Tests` (`submit_final: false`) + `Submit Final`.
7. `excerpt_interrogation.rs` — Two-column split layout (`source_id`, `citation`, `highlighted_anchor` callout, and `excerpt_markdown` on the left; interrogation `question`, separate `scratchpad` & `final_answer` `TextArea`s, `confidence_slider`, and `Submit Answer` on the right).

## Run, Test & Headless Verification Commands

```sh
cd apps/intersect-ui-rune

# Run unit + stub-daemon integration tests
cargo test

# Lint with clippy
cargo clippy --all-targets -- -D warnings

# Launch interactive desktop window against the vault's daemon
cargo run

# Choose a vault / socket / binary explicitly
cargo run -- --vault /path/to/vault
cargo run -- --daemon-socket /path/to/daemon.sock
INTERSECT_SOCKET=/path/to/daemon.sock INTERSECT_BIN=/path/to/intersect cargo run

# Spawn `intersect daemon --stdio` as a child and talk over its pipes
cargo run -- --stdio

# Fixture mode (the only way to get the in-process fixture)
cargo run -- --fixture prompt_reason

# List all registered headless scenes
cargo run -- --list-scenes

# Render any scene headlessly to PNG + AccessKit element tree JSON
cargo run -- --scene prompt_reason --size 1280x800 --theme dark --settle \
  --snap /tmp/snap-prompt_reason.png --tree /tmp/tree-prompt_reason.json
```

## Verification Results
- `cargo test`: **49 unit passed; 4 stub-daemon integration passed; 0 failed**, including the launcher action/binding/detach tests, the transport fixture/hello tests, the `UiAppState` correlation/busy/error/draft tests, the primary-action-table row tests, the transition/draft tests, the skill-map scale test, and the live kill/restart reconnect tests.
- `cargo clippy --all-targets -- -D warnings`: **0 errors, 0 warnings**.
- `scripts/check-all.sh` runs fmt, clippy, and tests for the root workspace and then for `apps/intersect-ui-rune`.
- `--list-scenes`: confirmed all 21 scenes (`prompt_reason`, `flaw_spotter`, `teach_back`, `skill_map`, `skill_map_large`, `placement_review`, `debrief`, `sandbox_exercise`, `excerpt_interrogation`, `paused`, `intent_guard`, `shortcut_help`, `mapping_busy`, `evaluating`, `quick_exit_debrief`, `stale_view_note`, `reconnecting`, `launcher`, `launcher_empty`, `launcher_connecting`, `launcher_nothing_due`).
- Headless `--snap` + `--tree` at `1280x800` dark theme (`--settle`) passed for all 21 scenes with no collapsed viewports. Every zero-height tree node is an anonymous group (flex spacer or text-input internals), the same pattern as the earlier scenes. The populated, empty, connecting, and nothing-due desks fit without scrolling.
- Fixture headers mirror the reducer: the Raft scenes (`intent_guard`, `mapping_busy`, `skill_map_large`, `evaluating`) carry topic `raft-consensus`; the Rust scenes carry `rust-ownership`. `IntentGuard`, `CurriculumMapping`, `PlacementReview`, and `FinalAssessment` keep `FrontierClimb` because the reducer keeps the initial stage there; only the completed-track debrief uses `Debrief`.

## M3 protocol alignment (commit 1a)
- The transport now decodes every inbound frame with `intersect-protocol` types. The hand-rolled `IncomingFrame`, `JsonRpcRequest`, `NotificationParams`, and `RpcErrorPayload` are gone, and the event-name `header_only` heuristic is deleted; `params.header_only` is trusted verbatim.
- `hello` is sent as request id 1 on every connect, before any dispatch. Its shape matches `crates/intersect-protocol/tests/fixtures/hello.request.ndjson` exactly.
- Successful responses are consumed without an "invalid frame" error. Error responses still surface `error.message`; typed `error.data.kind` mapping lands in commit 1b.
- `session_status` notifications decode cleanly and are ignored until commit 1b consumes `busy`.
- `EventEnvelope` and raw `ActiveWorkspaceView` frames are deleted; the frozen daemon never sends them.
- A fixture that fails to decode fails `every_golden_fixture_decodes_through_the_transport`; unknown fixture names fail the test rather than skipping.

## Request correlation, errors, and drafts (commit 1b)
- `WorkspaceTransport::dispatch` returns the JSON-RPC `RequestId`; the transport keeps the set of pending ids and only emits a response event for one of its own requests. `UiAppState.pending_request` is cleared only by the matching response. A `view_updated` broadcast from another client no longer clears in-flight state.
- `hello` results are validated by the transport. A protocol-version mismatch in either the result or a typed `ProtocolMismatch` error emits `TransportEvent::ProtocolMismatch`, which shows a blocking banner naming both versions and refuses every dispatch until the app is updated.
- Error responses branch on the typed `error.data` (`RpcError`), never on message text:
  - `Busy` → "Tutor is still thinking…"
  - `StaleView` → the draft is kept as an "unsent answer" note and the status bar says the view moved on.
  - `NotAttached` → "No session is attached. Return to the launcher to continue."
  - `NothingDue` → "Nothing is due for review."
  - `ProtocolMismatch` → blocking banner.
  - Other typed errors and untyped framing errors show their own message.
- `session_status { busy }` drives the status bar's "Tutor is thinking…" indicator for every client; it is cleared on disconnect and on a protocol mismatch.
- The draft rule tracks the last seen `view_seq`:
  - `header_only` updates keep the draft.
  - A snapshot with an already-seen `view_seq` keeps the draft (reconnect hydration of an unchanged view).
  - Any other view bumps `view_revision` and reseeds the draft.
  - Non-empty displaced text becomes a dismissible "unsent answer" note rendered under the header.
- The fixture transport now mirrors the real protocol: every command returns a request id and queues a matching response, so fixture mode exercises the same in-flight path.

## Discovery, spawn, and reconnect (commit 1c)
- Endpoint resolution lives in `launcher.rs` and is a pure function of `LaunchFlags` plus `LaunchEnv` (which reads `INTERSECT_VAULT`, `INTERSECT_SOCKET`, `INTERSECT_BIN`, `HOME`, and `XDG_RUNTIME_DIR`):
  - `--fixture <scene>` is the only fixture path.
  - `--stdio` spawns `intersect daemon --stdio --vault <vault>`.
  - Otherwise the socket is `--daemon-socket`, then `INTERSECT_SOCKET`, then `intersect_protocol::socket_path` for the resolved vault.
  - The vault is `--vault`, then `INTERSECT_VAULT`, then `~/.intersect/vault`.
- When nothing answers on the socket, the transport spawns `intersect daemon --vault <vault> --socket <path>` detached (binary from `INTERSECT_BIN` or `PATH`), reaps it in a background thread, and waits up to 5 s for the socket to open. The explicit `--socket` keeps the spawned daemon on the same path whether it came from a flag, the environment, or the vault default.
- `--stdio` now pipes a child daemon instead of using the app's own stdin/stdout. The child is killed when the connection loop ends.
- Reconnect retries with `250ms`, `500ms`, `1s`, `2s`, `4s`, then `5s` forever (pure `backoff_delay`). Each attempt sends `hello`, then `attach_session` for the last successfully bound session id, and consumes the attach snapshot. The 1b draft rule keeps the draft because re-attach reuses the same `view_seq`.
- The transport refuses `dispatch` unless its status is `Connected`, and `UiAppState` refuses earlier with "Waiting for the daemon connection — your draft is kept." so a disconnected client never queues commands per keypress.
- The status bar shows `Connecting…`, `Daemon Connected`, `Reconnecting (attempt N, Xms)…`, or `Disconnected (<reason>)` without taking focus. A disconnect reason is also kept in the error slot until the next successful connection.

## Session launcher (commit 2)
- `WorkspaceTransport` now carries the launcher RPCs: `list_sessions`, `list_captures`, `list_topics`, `start_track`, `resume_session`, `start_review`, `attach_session`, and `detach_session`. The daemon transport tags each pending id with the method kind and emits typed events (`SessionsListed`, `CapturesListed`, `TopicsListed`, `SessionBound`, `SessionDetached`) instead of making the UI parse JSON.
- `start_track`, `resume_session`, `start_review`, and `attach_session` all record the returned `SessionAccepted.session_id` on the transport's `last_session`, so reconnect re-attaches after any of them. `detach_session` clears it, and the reconnect test proves a detached session is not re-attached.
- The launcher replaces the old "Waiting for active workspace view…" screen. It is a projection of `list_sessions`, `list_captures`, and `list_topics`; local state is limited to list selection, the topic form, the target level, the ambiguous toggle, and calm notices.
- The target level defaults to `None`, letting the daemon apply the vault's `default_target_level`. No RPC reports that default to the client, so the UI labels the choice "Default" rather than showing a number.
- Session rows render `visible_focus` verbatim and nothing else as focus. The topic id is mapped to its `list_topics` title for display; the hidden focus field does not exist on the wire.
- `NothingDue` and `NotAttached` are handled by typed `data.kind`: the first stays on the launcher with "Nothing is due for review.", the second clears the session and returns to the launcher (keeping any non-empty draft as the "unsent answer" note).
- The desk is a two-column layout at 1280x800: Continue and the new-track form on the left, Review (Quick / Full side by side) and Captured Concepts on the right. The populated, empty, nothing-due, and connecting desks all fit the 712 pt viewport without scrolling.
- A calm connection card shows `Starting the study daemon…` or `Daemon not reachable, retrying in N s…` while the desk is not ready. `ConnectionStatus::label()` never renders a socket path, OS error, or command line; the raw detail goes to stderr and stays available through `ConnectionStatus::detail()`.
- The ambiguous-intent control is a `rune_kit::Switch` with a label and description, not a text button.
- A session row's `Focus:` is a quiet caption, not monospace code; the slug itself stays verbatim.
- Returning to the study desk is available from every session through `Cmd+L`, the header "Study Desk" button, and the pause curtain. It calls `detach_session` and refreshes the lists.
- Keyboard: Up/Down or Tab/Shift+Tab moves the launcher focus; Enter or Cmd+Enter activates the focused row; the first row is focused on open.
- Fixture/headless scenes: `launcher`, `launcher_empty`, `launcher_connecting`, and `launcher_nothing_due`. `--fixture launcher*` seeds the same data without a daemon; `launcher_connecting` also selects the calm connecting status.
- The stub daemon now answers every list and lifecycle method from the golden fixtures, so the launcher and reconnect paths run end to end in the UI suite.

## Primary actions, intent guard, and cheat sheet (commit 3)
- `shortcuts::PRIMARY_ACTIONS` is the single table for `Cmd+Enter` / `Cmd+Shift+Enter`:

  | Context | `Cmd+Enter` | `Cmd+Shift+Enter` |
  | :--- | :--- | :--- |
  | Intent guard | `ConfirmIntent { mastery_track: true }` (full track) | `ConfirmIntent { mastery_track: false }` (skip the track) |
  | Answer surfaces (PromptAndReason, FlawSpotter, TeachBack, ExcerptInterrogation) | Submit | — |
  | Sandbox exercise | Submit Final | Run Tests (`submit_final: false`) |
  | Placement review | `ConfirmPlacement` (override only when a different subskill is selected) | — |
  | Skill map | `ReturnToStudy` | — |
  | Block debrief | `StartNextBlock` | `EndBlock` |
  | Completed track (quick exit or finished track) | Return to the study desk (`detach_session`) | — |
  | Completed review | Return to the study desk (`detach_session`) | — |
  | Study desk | Open the focused row | — |

- `ActionContext` is derived only from `header.phase`, the projected surface, and the debrief mode. `primary_action_row` finds the table row; the key router, the status-bar hint, and the cheat sheet all read the same table.
- `header.phase == IntentGuard` renders `surfaces/intent_guard.rs` instead of the generic answer form. Two action cards dispatch `ConfirmIntent { mastery_track: true/false }`; `submit_active_surface` now routes through the table, so the old `SubmitAnswer` path is gone.
- Phases that are not a study block (IntentGuard, CurriculumMapping, Diagnostic, FinalAssessment, Review, Completed) no longer offer `Cmd+M` or difficulty chords. The status-bar hint drops the chords that are unavailable.
- The `Cmd+/` cheat sheet has a `HERE` line for the current context plus a two-column `PRIMARY ACTIONS` grid generated from the table, then the other chords. Scene `shortcut_help` renders it.
- Scenes: `intent_guard` and `shortcut_help`.
- `ConfirmIntent { mastery_track: false }` does not answer the question. `reducer/mod.rs:420-455` moves to `TrackPhase::Completed` with a track-completed `SessionDebriefSurface` whose summary is "Exited before mastery track initialization (quick answer selected)." The card now says "Skip the mastery track" and "End this session without building a curriculum." Selecting it still ends the session; scene `quick_exit_debrief` shows that debrief.
- `ReturnToStudy` is accepted in `TrackPhase::Completed` (`reducer/mod.rs:856-867`) but restores `previous_study_view` or, when that is `None`, the current debrief. `state.rs:267` (the `TutorTurnCommitted` arm) clears `previous_study_view` on every turn, and `state.rs:434-438` (`TrackCompleted`) does not repopulate it, so at completion the command re-emits the same debrief. Both completed-track and completed-review `Cmd+Enter` therefore detach to the study desk instead. The debrief's button and shortcut both do this.
- Open product question for the human: "skip the mastery track" currently produces no answer at all. If the quick path should answer the question, that is engine scope, not UI scope.

## Transition and connection states (commit 3)
- `CurriculumMapping` renders `surfaces/transition.rs`: a calm "Mapping your curriculum…" card driven by `session_status { busy }`, with the daemon's own mapping line as quiet detail. It accepts no input; `primary_action_row` returns `None` for the phase, so `Cmd+Enter` dispatches nothing.
- `Diagnostic` and `FinalAssessment` keep their answer surface. While `session_status { busy }` is true, a strip above the surface says "Evaluating your diagnostic answer…" or "Scoring your final assessment…" and states that the draft is kept.
- While the daemon is not ready and a session is open, a calm `connection-strip` shows `ConnectionStatus::label()` above the surface. `UiAppState::input_disabled()` now covers paused, in-flight, and not-connected, so every surface's controls disable together while the draft stays visible.
- `Busy` keeps the draft and maps to "Tutor is still thinking…"; `StaleView` keeps it as the "unsent answer" note. Both are covered by tests.
- Scenes: `mapping_busy`, `evaluating`, `stale_view_note`, and `reconnecting`.

## Skill map scale and misconceptions (commit 3)
- `SkillMapSurface` switches to a two-column node grid when the DAG holds more than five subskills (the curriculum maximum is ten). Titles wrap, the mastery / `FRONTIER` / `PROPOSED FOCUS` badges share their own row, and freshness stays right-aligned. The dependency list uses two columns above four edges.
- Scene `skill_map_large` carries 10 subskills, 9 edges, 4 active misconceptions, and proposed focus `raft-consensus-mechanics`. The whole map and its action row fit 1280x800; the five-node `skill_map` scene also fits with its actions visible.
- `active_misconceptions` render per node exactly as the daemon projects them. `newly_recorded_misconceptions` render in the debrief's recorded-misconceptions callout.
- Live belief updates between turns remain a seam: the daemon does not re-project when beliefs or misconceptions change, so the UI shows the latest `SkillMapSurface` / `SessionDebriefSurface` snapshot and waits for the next view.

## Milestone 2 Compatibility
- Covers the M2 `intersect-domain` additions: `TrackPhase::Review`, `Command::StartNextBlock`, `Command::EndBlock`, and `Command::StartReview`.
- Deep-study block debriefs (`phase == DeepStudySession`, `stage == Debrief`, `track_completed: false`) dispatch `StartNextBlock` or `EndBlock`; completed tracks and completed standalone reviews return to the study desk on `Cmd+Enter` (a `detach_session`, no domain command), because `ReturnToStudy` would only re-emit the debrief.
- `flaw_spotter.rs` strips M2 `"{n}: "` / `"{n}:"` line prefixes before rendering alongside its line-number gutter, and the `flaw_spotter` fixture conforms to `validate_flaw_artifact`.
- `JustTellMe` is gated to `DeepStudySession` + `FrontierClimb`, and Skill Map / difficulty controls are disabled in `TrackPhase::Review`.
- The live `intersect-daemon` RPC hookup uses the frozen `intersect-protocol` types, and the client now discovers, spawns, and reconnects to the daemon.

## Remaining M3 Daemon Hookup Items
- Live CLI sync verification (`intersect ui dispatch` updating the open Rune window in real time) lands with the end-to-end daemon test in commit 4.
- The launcher keys, `Cmd+M`, `Cmd+]`/`Cmd+[`, `Cmd+Shift+P`, and `Cmd+Shift+T` are scripted as `UiAppState` + key-event tests rather than Rune `--script` JSON; the cheat-sheet scene is `shortcut_help`.
- The real daemon binary is not built in this worktree yet; the launcher and reconnect paths are verified against `tests/stub_daemon.rs`, and commit 4 swaps in the real `intersect daemon --mock`.
