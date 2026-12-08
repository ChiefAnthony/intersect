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
- `app.rs` — `UiAppState`, `SurfaceDraft` (backed by `rune::TextEdit` for all text fields), `coalesce_line_spans`, `apply_transport_event`, `dispatch_command`, `submit_active_surface`, `run_sandbox_tests`, `AppSpec::setup` (installs `rune::Waker`), `AppSpec::poll` (drains transport events + ticks optional countdown timer), and 9 named `AppSpec::scenes`.
- `shortcuts.rs` — Pure `route_key_event` + `handle_key_event` covering `Cmd+Enter`, `Cmd+Shift+Enter`, `Cmd+M`, `Cmd+]`, `Cmd+[`, `Cmd+Shift+T`, `Cmd+Shift+P`, and `Cmd+/`, enforcing `paused`, `PlacementReview`, and `hint_locked` guards.
- `transport/`:
  - `mod.rs` — `WorkspaceTransport` trait, `TransportEvent`, `ConnectionStatus` (including reconnect attempts), `ResponseError`, `TransportError`.
  - `fixture.rs` — Deterministic in-process fixture driver covering all 7 `SemanticSurface` variants, Placement Review, Paused state, and live command transitions.
  - `daemon_rpc.rs` — JSON-RPC 2.0 + NDJSON client over a Unix socket or a spawned child daemon's pipes, built on the frozen `intersect-protocol` types. Sends `hello` first, reconnects with capped backoff, re-runs `hello` + `attach_session` for the last bound session, and wakes Rune on inbound frames.
- `tests/stub_daemon.rs` — Scripted Unix-socket stub speaking `intersect-protocol` types. It serves `hello`, `attach_session` (with a same-`view_seq` snapshot), and `dispatch_command`, and can be stopped and restarted at the same path to test reconnect end to end.
- `components/`:
  - `header.rs` — Persistent `WorkspaceHeader` bar (topic, phase, stage, stealth-safe `visible_focus` rendered verbatim, difficulty controls, Skill Map toggle, Pause button).
  - `confidence.rs` — Shared `0..=100%` `rune_kit::Slider` with calibration readout.
  - `markdown_view.rs` — Wrapping block Markdown renderer (headings, bullet lists, fenced code blocks, paragraphs).
  - `status_bar.rs` — Connection indicator (including reconnect attempt and delay), "Tutor is thinking…" busy indicator, validation/transport error readout, and shortcut overlay trigger.
  - `mod.rs` — Pause curtain overlay, shortcut cheat sheet, blocking protocol-mismatch banner, and dismissible "unsent answer" note.

### All 7 Semantic Surfaces (`apps/intersect-ui-rune/src/surfaces/`)
1. `prompt_reason.rs` — Optional countdown timer badge, optional `explanation_card` & `scaffold_card`, Markdown prompt, separate `reasoning_scratchpad` and `final_answer` `TextArea`s, `confidence_slider`, `Just Tell Me` + `Submit Answer`.
2. `flaw_spotter.rs` — Domain badge, prompt question, clickable 1-indexed artifact lines with Shift-range extend, coalesced `CodeSpan` preview chips, `explanation` `TextArea`, `confidence_slider`, `Submit Flaw Diagnosis`.
3. `teach_back.rs` — Target concept card, numbered `evaluation_criteria` checklist, multiline `structured_explanation` `TextArea`, `confidence_slider`, `Submit Teach-Back`.
4. `skill_map.rs` — Placement Review vs Knowledge Frontier view, clickable `SkillMapNode` cards (`L{m}/L{t}` mastery badge, FSRS freshness readout, `FRONTIER` / `PROPOSED FOCUS` badges, active misconceptions), prerequisite dependency edges, `ConfirmPlacement` or `OverrideFocus` + `ReturnToStudy`.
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
- `cargo test`: **29 unit passed; 1 stub-daemon integration passed; 0 failed**, including the launcher policy tests, the transport fixture/hello tests, the `UiAppState` correlation/busy/error/draft tests, and the live kill/restart reconnect test.
- `cargo clippy --all-targets -- -D warnings`: **0 errors, 0 warnings**.
- `scripts/check-all.sh` runs fmt, clippy, and tests for the root workspace and then for `apps/intersect-ui-rune`.
- `--list-scenes`: confirmed all 9 scenes (`prompt_reason`, `flaw_spotter`, `teach_back`, `skill_map`, `placement_review`, `debrief`, `sandbox_exercise`, `excerpt_interrogation`, `paused`).
- Headless `--snap` + `--tree` at `1280x800` dark theme (`--settle`) passed for all 9 scenes with `zero_rects=[]` (zero collapsed viewports) and verified text wrapping via visual inspection of the rendered PNGs.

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
- When nothing answers on a derived default socket, the transport spawns `intersect daemon --vault <vault>` detached (binary from `INTERSECT_BIN` or `PATH`), reaps it in a background thread, and waits up to 5 s for the socket. An explicit socket is never auto-spawned because the daemon has no documented way to bind a custom path; the status bar shows the connection error instead.
- `--stdio` now pipes a child daemon instead of using the app's own stdin/stdout. The child is killed when the connection loop ends.
- Reconnect retries with `250ms`, `500ms`, `1s`, `2s`, `4s`, then `5s` forever (pure `backoff_delay`). Each attempt sends `hello`, then `attach_session` for the last successfully bound session id, and consumes the attach snapshot. The 1b draft rule keeps the draft because re-attach reuses the same `view_seq`.
- The transport refuses `dispatch` unless its status is `Connected`, and `UiAppState` refuses earlier with "Waiting for the daemon connection — your draft is kept." so a disconnected client never queues commands per keypress.
- The status bar shows `Connecting…`, `Daemon Connected`, `Reconnecting (attempt N, Xms)…`, or `Disconnected (<reason>)` without taking focus. A disconnect reason is also kept in the error slot until the next successful connection.

## Milestone 2 Compatibility
- Covers the M2 `intersect-domain` additions: `TrackPhase::Review`, `Command::StartNextBlock`, `Command::EndBlock`, and `Command::StartReview`.
- Deep-study block debriefs (`phase == DeepStudySession`, `stage == Debrief`, `track_completed: false`) dispatch `StartNextBlock` or `EndBlock`; completed tracks dispatch `ReturnToStudy`; completed standalone reviews (`phase == Completed`, `track_completed: false`) are terminal and dispatch no follow-up command.
- `flaw_spotter.rs` strips M2 `"{n}: "` / `"{n}:"` line prefixes before rendering alongside its line-number gutter, and the `flaw_spotter` fixture conforms to `validate_flaw_artifact`.
- `JustTellMe` is gated to `DeepStudySession` + `FrontierClimb`, and Skill Map / difficulty controls are disabled in `TrackPhase::Review`.
- The live `intersect-daemon` RPC hookup uses the frozen `intersect-protocol` types, and the client now discovers, spawns, and reconnects to the daemon.

## Remaining M3 Daemon Hookup Items
- Live CLI sync verification (`intersect ui dispatch` updating the open Rune window in real time) lands with the end-to-end daemon test in commit 4.
- Scripted headless interaction tests (`--script`) exercising `Cmd+M`, `Cmd+]`, `Cmd+Shift+P`, and `Cmd+Enter` are commit 3 work.
- The real daemon binary is not built in this worktree yet; the reconnect path is verified against `tests/stub_daemon.rs`, and commit 4 swaps in the real `intersect daemon --mock`.
