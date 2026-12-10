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
- `app.rs` — `UiAppState`, `LauncherState`/`LauncherRow`, `SurfaceDraft` (backed by `rune::TextEdit` for all text fields), `coalesce_line_spans`, `apply_transport_event`, `dispatch_command`, `submit_active_surface`, `run_sandbox_tests`, `AppSpec::setup` (installs `rune::Waker`), `AppSpec::poll` (drains transport events + ticks optional countdown timer), and 26 named `AppSpec::scenes`.
- `shortcuts.rs` — One `PRIMARY_ACTIONS` table drives `Cmd+Enter` / `Cmd+Shift+Enter` routing and the cheat sheet; the status-bar hint is gone with the status bar. Other chords (`Cmd+M`, `Cmd+]`/`Cmd+[`, `Cmd+Shift+T`, `Cmd+Shift+P`, `Cmd+L`, `Cmd+/`, `Cmd+\`) stay beside it. `Cmd+\` shows or hides the sidebar; it works on the launcher and in a session. Guards cover pause, placement review, hint lock, and phases that do not take study shortcuts.
- `transport/`:
  - `mod.rs` — `WorkspaceTransport` trait (dispatch, list, start/resume/review, attach, detach, source outline), `TransportEvent` (views, status, typed list/bound/detached/outline results), `ConnectionStatus` (including reconnect attempts), `ResponseError`, `TransportError`.
  - `fixture.rs` — Deterministic in-process fixture driver covering all 7 `SemanticSurface` variants, Placement Review, Paused state, and live command transitions.
  - `daemon_rpc.rs` — JSON-RPC 2.0 + NDJSON client over a Unix socket or a spawned child daemon's pipes, built on the frozen `intersect-protocol` types. Sends `hello` first, reconnects with capped backoff, re-runs `hello` + `attach_session` for the last bound session, resumes when `attach_session` returns `NotFound`, re-attaches on `SessionHeld`, hydrates a resumed view with `inspect_workspace`, and wakes Rune on inbound frames.
- `tests/stub_daemon.rs` — Scripted Unix-socket stub speaking `intersect-protocol` types. It serves `hello`, `attach_session` (with a same-`view_seq` snapshot), and `dispatch_command`, and can be stopped and restarted at the same path to test reconnect end to end.
- `tests/live_daemon.rs` — Three ignored-by-default live tests against the real `intersect daemon --mock`, run by `scripts/check-all.sh` with `INTERSECT_BIN` set: a full session with reconnect, an ingested-source excerpt flow, and a book plan plus exact chapter launch.
- `components/`:
  - `shell.rs` — `SurfaceLayout` (title, status items, status-line right item, body, answer-card content, wide flag) and the window shell: lesson column (title, status line, the one active notice, body), the floating glass answer card, and the pause and shortcut overlays. Phase, stage and the stealth-safe `visible_focus` (rendered verbatim) are the status line; with the sidebar's Difficulty controls switch on during a study block it also carries quiet − / + buttons and the difficulty word. Notices, most severe first: protocol mismatch, daemon not reachable ("Your draft is kept."), unsent answer (with Dismiss), error, evaluating, tutor thinking.
  - `sidebar.rs` — The 264px glass sidebar (chrome row with the traffic-light clearance and toggle, Study Desk link, session ring, name and progress, skill list on the Skill Map, and the pinned Difficulty controls switch, Shortcuts row and connection dot). With no session open, its middle comes from `surfaces::launcher::sidebar_section`. Collapsed, the toggle floats at the main area's top-left. Pause and Skill Map are reachable by their chords (`Cmd+Shift+P`, `Cmd+M`) and listed in the shortcut sheet.
  - `overlays.rs` — Pause curtain overlay and shortcut cheat sheet.
  - `confidence.rs` — Shared `0..=100%` `rune_kit::Slider` with calibration readout.
  - `markdown_view.rs` — Wrapping block Markdown renderer (headings, bullet lists, fenced code blocks, paragraphs).

### Study Desk launcher (`apps/intersect-ui-rune/src/surfaces/launcher.rs`)
- Shown whenever no session is bound. Renders `list_sessions`, `list_captures`, and `list_topics` results held in `UiAppState`.
- Continue rows show the topic title, kind, phase/stage, `visible_focus` only, paused, and last activity; activating a live session calls `attach_session`, a paused or unattached one calls `resume_session`.
- New mastery track: topic input, vault-topic chips, target level defaulting to the daemon's vault default (sent as `None`), ambiguous-intent toggle, and capture rows that send `start_track { capture_id }`.
- Review: "Quick" and "Full" cards with no numbers, sending `quick: true/false`. `NothingDue` stays on the launcher with a calm notice.
- Up/Down or Tab moves focus; Enter or Cmd+Enter activates the focused row. `Cmd+L` and the sidebar's "Study Desk" link detach without pausing; a paused session offers the same in its curtain.
- Displaced draft text survives the return as the "unsent answer" note.

### All 7 Semantic Surfaces (`apps/intersect-ui-rune/src/surfaces/`)
Each surface returns a `components::shell::SurfaceLayout`: a title, status-line items (stage and the stealth-safe `visible_focus` only), the body for the 720pt lesson column, and the inputs for the floating glass answer card. Styling follows the design system (`MIGRATION.md`, `src/theme.rs`, `src/components/ds/`): one primary button per view, sentence case, colour only for mastery and warnings.
1. `prompt_reason.rs` — Markdown prompt with the closing question emphasised; the timer at the status line's right end; "Show hint" chip for the scaffold; answer card with the final answer, a "Scratchpad" chip that opens the reasoning field beside it, the confidence slider, "Just tell me" and "Submit".
2. `flaw_spotter.rs` — The prompt question, a selectable `CodeBlock` (1-indexed lines, Shift-range extend, coalesced `CodeSpan`s), language and line count in the status line; answer card with the explanation, the selected lines, confidence, "Just tell me" and "Submit".
3. `teach_back.rs` — The concept as title, `evaluation_criteria` as quiet bullets; answer card with the structured explanation, confidence and "Submit".
4. `skill_map.rs` — Placement review or skill map: one row per `SkillMapNode` (mastery bar and level, freshness coloured only when stale, frontier and proposed focus as words, misconceptions as warning lines), prerequisites by skill title, `ConfirmPlacement` or `OverrideFocus` + `ReturnToStudy`. The sidebar keeps the last skill map for the session's topic, so its progress ring and skill list show on every screen.
5. `debrief.rs` — Status line names the completion (block, track, review); `summary_markdown` in the column; `frontier_gains` as rows with the change and a mastery bar; refreshes as plain text; misconceptions as warning lines. Block debriefs offer "Start next block" (`Command::StartNextBlock`) and "End block" (`Command::EndBlock`); completed tracks and reviews go back to the Study Desk.
6. `sandbox_exercise.rs` — Prompt, `test_specs` as bullets, `last_runner_output` in a `CodeBlock`; answer card with the `artifact_draft` editor (`line_home_end(true)`), "Run tests" (`submit_final: false`), confidence and "Submit".
7. `excerpt_interrogation.rs` — The excerpt in the column with `highlighted_anchor` marked in place and the citation beneath; the question emphasised; answer card with scratchpad and final answer side by side, confidence and "Submit".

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
- `cargo test`: **93 unit passed; 6 stub-daemon integration passed; 3 live daemon integration ignored; 0 failed**, including the launcher action/binding/detach and book/chapter tests, the transport fixture/hello/reconnect-fallback tests, the `UiAppState` correlation/busy/error/draft tests, the primary-action-table row tests, the transition/draft tests, the skill-map scale test, and the stub kill/restart reconnect tests.
- `cargo test -- --ignored` with `INTERSECT_BIN` set: **3 live end-to-end passed** against the real `intersect daemon --mock`. See "Live daemon verification" below.
- `cargo clippy --all-targets -- -D warnings`: **0 errors, 0 warnings**.
- `scripts/check-all.sh` runs fmt, clippy, and tests for the root workspace, builds the root `intersect` binary, then runs fmt, clippy, tests, and the ignored live tests for `apps/intersect-ui-rune`. It exports `INTERSECT_BIN`; the live tests fail rather than skipping when the variable is unset.
- `--list-scenes`: confirmed all 26 scenes (`prompt_reason`, `flaw_spotter`, `teach_back`, `skill_map`, `skill_map_large`, `skill_map_prerequisites`, `placement_review`, `debrief`, `sandbox_exercise`, `excerpt_interrogation`, `paused`, `intent_guard`, `shortcut_help`, `mapping_busy`, `evaluating`, `quick_exit_debrief`, `stale_view_note`, `reconnecting`, `launcher`, `launcher_empty`, `launcher_many_chapters`, `launcher_connecting`, `launcher_nothing_due`, `prompt_reason_collapsed`, `ds_gallery`, `markdown_gallery`).
- Headless `--snap` + `--tree` at `1280x800` dark theme (`--settle`) passed for all scenes with no collapsed viewports. Every zero-height tree node is an anonymous group (flex spacer or text-input internals), the same pattern as the earlier scenes. The populated, empty, connecting, nothing-due, and many-chapters desks fit without scrolling.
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
  - `StaleView` → the draft is kept as an "unsent answer" note, and the error slot records that the view moved on (the unsent-answer notice outranks it while it shows).
  - `NotAttached` → "No session is attached. Return to the launcher to continue."
  - `NothingDue` → "Nothing is due for review."
  - `ProtocolMismatch` → blocking banner.
  - Other typed errors and untyped framing errors show their own message.
- `session_status { busy }` drives the "Tutor is thinking…" notice under the status line for every client; it is cleared on disconnect and on a protocol mismatch.
- The draft rule tracks the last seen `view_seq`:
  - `header_only` updates keep the draft.
  - A snapshot with an already-seen `view_seq` keeps the draft (reconnect hydration of an unchanged view).
  - Any other view bumps `view_revision` and reseeds the draft.
  - Non-empty displaced text becomes a dismissible "unsent answer" note rendered as a notice under the status line.
- The fixture transport now mirrors the real protocol: every command returns a request id and queues a matching response, so fixture mode exercises the same in-flight path.

## Discovery, spawn, and reconnect (commit 1c)
- Endpoint resolution lives in `launcher.rs` and is a pure function of `LaunchFlags` plus `LaunchEnv` (which reads `INTERSECT_VAULT`, `INTERSECT_SOCKET`, `INTERSECT_BIN`, `HOME`, and `XDG_RUNTIME_DIR`):
  - `--fixture <scene>` is the only fixture path.
  - `--stdio` spawns `intersect daemon --stdio --vault <vault>`.
  - Otherwise the socket is `--daemon-socket`, then `INTERSECT_SOCKET`, then `intersect_protocol::socket_path` for the resolved vault.
  - The vault is `--vault`, then `INTERSECT_VAULT`, then `~/.intersect/vault`.
- When nothing answers on the socket, the transport spawns `intersect daemon --vault <vault> --socket <path>` detached (binary from `INTERSECT_BIN` or `PATH`), reaps it in a background thread, and waits up to 5 s for the socket to open. The explicit `--socket` keeps the spawned daemon on the same path whether it came from a flag, the environment, or the vault default.
- `--stdio` now pipes a child daemon instead of using the app's own stdin/stdout. The child is killed when the connection loop ends.
- Reconnect retries with `250ms`, `500ms`, `1s`, `2s`, `4s`, then `5s` forever (pure `backoff_delay`). Each attempt sends `hello`, then `attach_session` for the last successfully bound session id, and consumes the attach snapshot. The 1b draft rule keeps the draft because re-attach reuses the same `view_seq`. If the daemon restarted and no longer holds the session, `attach_session` returns `NotFound`; the transport falls back to `resume_session` and then `inspect_workspace` to hydrate. If another client reopened the session first (`SessionHeld` or `already open`), it falls back to attach. The handshake retries are bounded and spaced so two clients can reopen one session concurrently.
- The transport refuses `dispatch` unless its status is `Connected`, and `UiAppState` refuses earlier with "Waiting for the daemon connection — your draft is kept." so a disconnected client never queues commands per keypress.
- The sidebar footer shows the connection as a 6px dot and short text (`Connected`, `Connecting…`, `Reconnecting…` in warning, `Disconnected` in danger, `Offline fixture`) without taking focus; with a session open, the notice under the status line carries the full `ConnectionStatus::label()`. A disconnect reason is also kept in the error slot until the next successful connection.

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
- Returning to the study desk is available from every session through `Cmd+L`, the sidebar "Study Desk" link, and the pause curtain. It calls `detach_session` and refreshes the lists.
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

- `ActionContext` is derived only from `header.phase`, the projected surface, and the debrief mode. `primary_action_row` finds the table row; the key router and the cheat sheet read the same table.
- `header.phase == IntentGuard` renders `surfaces/intent_guard.rs` instead of the generic answer form. Two action cards dispatch `ConfirmIntent { mastery_track: true/false }`; `submit_active_surface` now routes through the table, so the old `SubmitAnswer` path is gone.
- Phases that are not a study block (IntentGuard, CurriculumMapping, Diagnostic, FinalAssessment, Review, Completed) no longer offer `Cmd+M` or difficulty chords. The router refuses the chords that are unavailable.
- The `Cmd+/` cheat sheet has a `HERE` line for the current context plus a two-column `PRIMARY ACTIONS` grid generated from the table, then the other chords. Scene `shortcut_help` renders it.
- Scenes: `intent_guard` and `shortcut_help`.
- `ConfirmIntent { mastery_track: false }` does not answer the question. `reducer/mod.rs:420-455` moves to `TrackPhase::Completed` with a track-completed `SessionDebriefSurface` whose summary is "Exited before mastery track initialization (quick answer selected)." The card now says "Skip the mastery track" and "End this session without building a curriculum." Selecting it still ends the session; scene `quick_exit_debrief` shows that debrief.
- `ReturnToStudy` is accepted in `TrackPhase::Completed` (`reducer/mod.rs:856-867`) but restores `previous_study_view` or, when that is `None`, the current debrief. `state.rs:267` (the `TutorTurnCommitted` arm) clears `previous_study_view` on every turn, and `state.rs:434-438` (`TrackCompleted`) does not repopulate it, so at completion the command re-emits the same debrief. Both completed-track and completed-review `Cmd+Enter` therefore detach to the study desk instead. The debrief's button and shortcut both do this.
- Open product question for the human: "skip the mastery track" currently produces no answer at all. If the quick path should answer the question, that is engine scope, not UI scope.

## Transition and connection states (commit 3)
- `CurriculumMapping` renders `surfaces/transition.rs`: a calm "Mapping your curriculum…" card driven by `session_status { busy }`, with the daemon's own mapping line as quiet detail. It accepts no input; `primary_action_row` returns `None` for the phase, so `Cmd+Enter` dispatches nothing.
- `Diagnostic` and `FinalAssessment` keep their answer surface. While `session_status { busy }` is true, a notice under the status line says "Evaluating your diagnostic answer…" or "Scoring your final assessment…" and states that the draft is kept.
- While the daemon is not ready and a session is open, a calm `connection-strip` notice shows `ConnectionStatus::label()` under the status line. `UiAppState::input_disabled()` now covers paused, in-flight, and not-connected, so every surface's controls disable together while the draft stays visible.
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

## Live daemon verification (commit 4)
`apps/intersect-ui-rune/tests/live_daemon.rs` spawns `intersect daemon --mock` on a temp vault and a temp socket, then drives `DaemonRpcTransport` + `UiAppState` with no window:

1. A fresh vault's `start_review(false)` returns `NothingDue`; the desk stays put with "Nothing is due for review." and no session is bound.
2. The launcher starts an ambiguous track, so `IntentGuard` renders; `confirm_intent(true)` enters `CurriculumMapping`, which is bracketed by `session_status { busy: true }` then `false`.
3. The test answers diagnostic turns with low-confidence `idk` answers, confirms placement, answers one study block (including FlawSpotter lines when they appear), and stops at the block debrief.
4. While in deep study it runs `intersect --daemon-socket <s> --vault <v> --mock --json ui dispatch <payload> --session <id>` for `show_progress` and `return_to_study`, and asserts the live client's projected surface switches.
5. A second `DaemonRpcTransport` attaches to the same session. A pause from the second client updates both, and both report the same `view_seq`. While the first client has a real in-flight request, replaying the second client's real broadcast does not clear the first client's `pending_request`.
6. The daemon is killed mid-session, restarted on the same vault and socket, and the client reconnects. `attach_session` returns `NotFound`; the transport resumes the session from its event log, falls back to attach if another client reopened it first, and hydrates with `inspect_workspace`. `EndBlock` then pauses the debrief, proving the connection is bound.
7. The client returns to the desk and reopens the paused row. The launcher attaches to the open session and sends `ResumeSession`; the session reopens unpaused.

The stub-daemon tests stay in `tests/stub_daemon.rs` for fast fault injection. The live test is `#[ignore]` only so plain `cargo test` stays offline; `scripts/check-all.sh` builds the root binary, exports `INTERSECT_BIN`, and runs it with `--ignored`. It fails, not skips, when `INTERSECT_BIN` is unset.

## Launching a live session

Build the daemon/CLI once from the repo root:

```sh
cargo build -p intersect-cli --bin intersect
```

**Zero flags (the normal path).** From `apps/intersect-ui-rune`:

```sh
INTERSECT_BIN=/path/to/intersect-h2/target/debug/intersect cargo run
```

The app resolves the vault from `--vault`, then `INTERSECT_VAULT`, then `~/.intersect/vault`; resolves that vault's default socket; and if nothing answers, spawns `intersect daemon --vault <vault> --socket <path>` detached. If `intersect` is already on `PATH`, `INTERSECT_BIN` is optional.

**Attach to a daemon you started:**

```sh
intersect daemon --mock --vault /tmp/intersect-demo --socket /tmp/intersect-demo.sock
# in another terminal, from apps/intersect-ui-rune:
INTERSECT_BIN=/path/to/intersect-h2/target/debug/intersect \
  cargo run -- --vault /tmp/intersect-demo --daemon-socket /tmp/intersect-demo.sock
```

Drop `--mock` on the daemon to use the configured provider. `--daemon-socket` / `INTERSECT_SOCKET` takes precedence over the vault-derived path.

**Stdio child daemon:**

```sh
INTERSECT_BIN=/path/to/intersect-h2/target/debug/intersect \
  cargo run -- --stdio --vault /tmp/intersect-demo
```

**Fixture mode (offline visual iteration only):**

```sh
cargo run -- --fixture prompt_reason
```

**External dispatch into the open app:**

```sh
printf '{"type":"show_progress"}' > /tmp/payload.json
intersect --daemon-socket /tmp/intersect-demo.sock --vault /tmp/intersect-demo \
  ui dispatch /tmp/payload.json --session <session-id>
```

`intersect ui inspect --session <id>` prints the authoritative view and metadata. The Rune window receives the same `view_updated` broadcast and switches surfaces.

**Headless scene:**

```sh
cargo run -- --fixture prompt_reason --scene prompt_reason --size 1280x800 \
  --theme dark --settle --snap /tmp/prompt.png --tree /tmp/prompt.tree.json
```

## Settled UI decisions
- **Primary actions.** The table in "Primary actions, intent guard, and cheat sheet (commit 3)" is the source of truth. The key router and the cheat sheet are generated from it; there is no status-bar hint.
- **Draft rule.** `header_only` and same-`view_seq` updates keep the draft; a new surface reseeds it and keeps non-empty displaced text as the "unsent answer" note. `StaleView` keeps the draft as that note.
- **Calm connection text.** Only `ConnectionStatus::label()` is rendered. Raw socket/path/OS detail goes to stderr and `detail()`.
- **Completed work returns to the desk.** A completed track's debrief and a completed review both `detach_session` back to the study desk, because `ReturnToStudy` only re-emits the debrief at completion. Completed tracks hide Pause and difficulty because the engine rejects them.
- **Attach first.** Any launcher row attaches to a session the daemon still holds; a paused row then resumes it. `NotFound` falls back to `resume_session`, the only call that reopens a session after a daemon restart.
- **Reconnect.** Re-hello, re-attach, resume on `NotFound`, attach on `SessionHeld`/`already open`, then `inspect_workspace` to hydrate. The handshake retries are bounded so two clients can reopen one session concurrently.

## Milestone 6 sources and excerpt interrogation
- `transport::WorkspaceTransport::list_sources` maps to `methods::LIST_SOURCES` and `TransportEvent::SourcesListed`; the Study Desk refreshes it with sessions, captures, and topics.
- The new-track card shows a sentence-case "Sources" row directly below "Target level" only when `launcher.sources` is non-empty. Chips are `ds::Chip` toggles labelled with `SourceSummary.title`, preserve selection order, and wrap inside the card width. The status line appends "N sources".
- `start_track` sends `StartTrackParams.source_ids` directly; the selection is cleared on `SessionBound`. Empty desks render exactly as before.
- Sandbox `Run Tests`: an echoed `SandboxExerciseSurface` with the same `exercise_prompt` and `language` keeps the edited artifact and confidence and does not create an unsent-answer note; a different exercise still records the displaced draft and resets confidence to 50%.
- Headless evidence: `launcher`, `launcher_empty`, `sandbox_exercise`, and `excerpt_interrogation` at `1280x800` dark render 23/14/8/8 interactive elements with zero off-viewport or traffic-light-overlapping elements; the `launcher` tree shows the two source chips, and `launcher_empty` has no Sources row.
- `crates/intersect-ui-rune/tests/live_daemon.rs` gained a second ignored live test: an M6 flow that ingests a real repo, selects it, drives to an `ExcerptInterrogationSurface`, verifies the citation/anchor, and grades it over the real Unix socket.

## Milestone 7 book-first Study Desk
- `transport::WorkspaceTransport::get_source_outline` maps to `methods::GET_SOURCE_OUTLINE` and `TransportEvent::SourceOutlineLoaded`. Outlines are cached per `SourceId`; a pending request is not repeated, and an unavailable outline stays quiet so the whole source still starts.
- Study Desk topic rows launch by exact `topic_id`, not by re-slugifying the display title. `selected_topic` is kept separately from the input text, and the id is sent only while the input still names that topic, so two chapters titled `"Introduction"` never collide.
- Book containers render as quiet, non-startable headers (`"Book · 3 chapters"`) with their child chapters indented one 12 pt step beneath them. Unmapped planned chapters show `"Not started"` instead of `"0 skills"`. Focus traversal skips the container and moves across startable children.
- Selecting exactly one multi-section source reveals a `Chapters` (PDF) or `Sections` label and a height-bounded scroll viewport of `ds::Chip` rows. The viewport is 100 pt, three chip rows on the 4px grid; each chip is capped at 320 pt and truncates long titles with a page badge. Selecting zero or two or more sources hides the chooser and clears the selected sections.
- Toggled chapter chips become one `SourceScope { source_id, source_content_hash: "", section_indices: sorted, page_start: None, page_end: None }` beside `source_ids`. Starting a track clears chapters and sources on `SessionBound`, and switching sources clears the previous chapters.
- The taller card keeps the desk scrollable: while the chooser is visible, `launcher-content` adds 140 pt of bottom padding on the 4px grid, so the last topic can scroll clear of the glass card without changing the shell.
- Headless scene `launcher_many_chapters` renders a book container, three children (one mapped, two `"Not started"`), and a selected 15-chapter book with two chapters toggled at 1280x800 dark. The tree reports the chapter viewport at 100 pt, three chip rows, zero warnings, and no non-scroll element outside the viewport.
- `tests/live_daemon.rs` adds a third ignored live test: ingest a three-chapter Markdown book, plan it with `intersect book plan`, wait for the book and sources on the desk, load the live outline, toggle and clear a chapter, launch a planned chapter by `topic_id`, and assert the bound view keeps the exact planned `TopicId`.

## Open product question
The intent guard's quick path ("Skip the mastery track") still produces no answer. `ConfirmIntent { mastery_track: false }` ends the session with a track-completed debrief and no tutor effect. If the quick path should answer the question, that requires an engine/tutor effect, not UI work. The UI card describes the actual outcome so it does not promise an answer.

## Headless scenes from live state
Rune's `--scene` hook replaces the app state with the named fixture before capture, and `--settle` only settles layout plus an optional `App::settle_ready` predicate. This app does not define a daemon-aware `settle_ready`, so a headless capture cannot wait for a live socket, mapping cascade, or a resumed session. The 26 fixture scenes remain the visual evidence; the live end-to-end tests are the data-path evidence. Rendering live state would need a new daemon-aware capture mode, not a fixture scene.

## Remaining M3 follow-ups
- The launcher keys, `Cmd+M`, `Cmd+]`/`Cmd+[`, `Cmd+Shift+P`, `Cmd+Shift+T`, and the primary-action rows are scripted as `UiAppState` + key-event tests rather than Rune `--script` JSON; `shortcut_help` renders the generated table.
- Live belief updates between turns remain a seam; the daemon does not re-project on belief writes.

## Study Desk parity with the CLI
- Add a source (`Add file...`, `Add folder...`, or files dropped on the window), plan a book from it (title prefilled, study language Auto/English/Swedish), quick capture, and `Rebuild index` / `Backfill embeddings` in the settings panel. The UI keeps only drafts and progress; the daemon owns every rule. Sources are ingested with the wire embedder `auto` (the vault's `[embeddings]`, else `hash`), so the UI has no embedding logic.
- The native dialog is Rune's `native-file-dialog` feature. Headless captures drive it with `--script` events (`tap` `btn-add-file`, then `file-dialog` with `paths`; or `drop_files`). The fixture transport answers every new call offline (extension decides the source kind; a folder reports two skipped entries; an unknown extension fails).
- Scenes: `launcher_add_source`, `launcher_settings_maintenance`, `launcher_long_list`. The floating card used to cover the last rows because scroll-container bottom padding does not add scroll range; the shell now appends a real end-room child under the column, and `launcher_long_list` scrolled to the end shows the last topic and source rows fully above the card at 1280x800 dark.

## Models and effort per job
- The settings panel ("Provider and models") has a provider list and four job cards: Tutor (raised, "Strong model": asks the questions and judges your answers), Course planner, Exercise writer, Note-taker (tracks what you understand after each answer). Each card has a model field (empty means "provider default"), the provider's suggested models as one-press chips, and an Effort row (`Default` plus the provider's `effort_levels`, hidden when the provider takes none). `Use recommended` (hidden when the provider has none) fills models and efforts from the daemon's `recommended_models` / `recommended_efforts`.
- Apply sends only the jobs that changed, through `models` and `efforts`; it never sends `model`. Picking another provider fills the rows from that provider's recommendation, else empties them, keeping text the operator typed; efforts the new provider does not take are dropped. The daemon applies the same rule itself when a client changes `default_provider` alone. `ingestion` has no row: it makes no model call.
- The body scrolls (`settings-body`); the header and the Close / Apply footer stay pinned, so the panel fits 1280x800 and 900x600 with eight providers. The Study Desk line reads `claude-code · opus` when all four jobs share a model and `claude-code · opus + helpers` otherwise.
- Scenes: `launcher_settings` (top; scroll with `--script` `{"type":"scroll"}` for the end), `launcher_one_model` (Study Desk line for one model on every job).
