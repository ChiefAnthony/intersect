# Intersect architecture decisions

This document records the settled design decisions that refine [prd.md](prd.md) for implementation.

## Naming and workspace

- Workspace crates use `intersect-*` (`intersect-domain`, `intersect-engine`, `intersect-memory`, `intersect-agents`, `intersect-protocol`, `intersect-exec`, `intersect-daemon`, `intersect-cli`); the Rune desktop client lives in `apps/intersect-ui-rune`.
- The CLI binary is `intersect`, the default vault path is `~/.intersect/vault` (overridable via `--vault` or `INTERSECT_VAULT`), and the derived SQLite index is `.intersect-index.sqlite`.
- The Cargo workspace uses Rust edition 2024 from M1 so `anomalyco/rune` integrates in M4 without an edition migration.

## Canonical storage and single authority

- `vault/subskills/*.md` is canonical truth for durable learner mastery, prerequisites, FSRS state, evidence, and notes.
- `vault/sessions/<session-id>.events.jsonl` is canonical truth for in-session control flow and turn replay, paired with a human-readable `<session-id>.md` debrief.
- Every JSONL line is wrapped in `EventEnvelope { schema_version, seq, at, event }`. Existing `DomainEvent` variants follow an append-only policy and must load `crates/intersect-memory/tests/fixtures/m1_session.events.jsonl`.
- Commit order is strict: acquire `vault/sessions/<id>.lock` (`fs4`), append and `fsync` `.events.jsonl`, then apply idempotent atomic `.md` updates and incremental SQLite upserts.
- `Subskill` stores a per-session `last_applied_events: BTreeMap<SessionId, EventSeq>` map. Opening a vault runs `reconcile_all_sessions` to heal any crash between event fsync and Markdown write while checking `before_level` so one session never undoes another session's newer promotion on a shared subskill.
- `load_session_events` truncates a single torn trailing JSONL line after a crash and fails hard on mid-file corruption or sequence gaps.
- Deleting `.intersect-index.sqlite` loses zero active or historical state; `SqliteIndex::open_or_rebuild` reconstructs relational tables and `FTS5` from the vault.

## Domain model and replay

- `Subskill` is a first-class vault node with `topics: Vec<TopicId>` so prerequisites can be shared across topics without duplication. `merge_mapped_dag` never overwrites existing subskill mastery, evidence, or body notes, and never overwrites existing topic `overview_markdown`.
- `DeepStudySession` scopes to one active `Topic` subgraph. Standalone `review` (M2) spans due subskills across the whole vault.
- `DomainEvent` records resolved outcomes, never raw inputs. `SessionState::replay` is a pure fold over `EventEnvelope` with zero DAG, config, or provider arguments.
- `SessionState.awaiting_tutor_turn` tracks whether an agent turn is still owed so `resume_session` recovers cleanly from interrupted mapping, diagnostic, study, `just_tell_me`, or final-exam steps.

## LLM providers and CLI harnesses

- Local self-hosted model runtimes (Ollama, vLLM, bundled ONNX) are skipped.
- Default execution uses local AI CLI harnesses via `CliHarnessClient` (`WireProtocol::CliHarness`) with zero API keys required:
  - `opencode-cli` (`opencode run --archived --format json`, defaulting to free `opencode/deepseek-v4.1-flash-free`)
  - `agy` (`agy -p --output-format json --disable-slash-commands`)
  - `claude-code` (`claude -p --output-format json --tools "" --no-session-persistence`)
  - `codex` (`codex exec --ephemeral --skip-git-repo-check --sandbox read-only --json`)
- Direct cloud HTTP providers remain supported via `AnthropicClient` (with `cache_control: ephemeral` on the static prefix) and `OpenAiCompatibleClient` with presets for `anthropic`, `openai`, `opencode`, `openrouter`, and custom `base_url`.
- M6 `sqlite-vec` chunk embeddings use OpenAI-compatible `/v1/embeddings` behind an `Embedder` trait plus a deterministic offline hash embedder for tests.

## Milestone 6 source ingestion

- **Fail-fast embeddings.** Embedder resolution errors before any vault/index write unless the caller opts into offline hashing with `--embedder hash`, `--mock`, or `[embeddings] provider = "hash"`. Missing, blank, and whitespace-only API-key env vars all count as unset so misconfiguration cannot silently fall back.
- **Per-connection `sqlite-vec`.** `vector` uses `sqlite-vec 0.1.9` initialized by `register_vec0` on each `SqliteIndex` connection only; `sqlite3_auto_extension` is never called, so `intersect-exec`'s sandboxed `SqliteEvaluator` connections cannot call `vec0` or `vec_version()`.
- **Pure-Rust extraction.** PDFs use `pdf-extract 0.12.1` (re-exported `lopdf` in tests); no external PDF binary, C/C++ shared library, or `bytemuck`/`zerocopy` dependency. Per-page extraction verifies the page count and rejects zero-text/scanned PDFs.
- **Authoritative citation stamping.** Rust picks the authoritative `SourceChunk`, stamps `source_id`, `citation`, and `excerpt_markdown`, and validates the highlighted anchor (whitespace-normalized) plus the single-question rule. `grounding_rubric` lives only in the session event and grading prompt; it never enters `ActiveWorkspaceView`, `view_updated`, or `inspect_workspace`.
- **Single writer and consistency.** One `SourceIngestionWorker` serializes ingestion, preserves existing topics/titles on re-ingest, and drains on daemon shutdown within `DRAIN_TIMEOUT`. Metadata-only `vault/sources/*.md` writes update topics without re-chunking or erasing vectors. Reuse compares indexed source/chunk hashes, not the vault note alone. A per-source embedding model/dimension change fails fast with a `vault rebuild --embedder …` instruction instead of dropping other sources' vectors.
- **Direct wire shape.** `StartTrackParams` owns `source_ids` directly; `StartTrackWithSourcesParams` was deleted after every caller migrated. The four-field legacy JSON still deserializes and an empty list is omitted.
- **Study Desk sources.** The launcher lists `SourceSummary` rows, shows `ds::Chip` toggles only when sources exist (sentence-case "Sources" label, human `title`, selection order preserved), sends the selected ids on start, and clears the selection on `SessionBound`.
- **Sandbox rerun is not a transition.** When a non-final `Run Tests` echoes the same exercise prompt and language, the UI keeps the edited code and confidence, reseeds only the echoed artifact, and does not create an unsent-answer note. A different exercise still records the displaced draft and resets confidence to 50%.
- **Rune M6 evidence.** Two ignored live-daemon tests run under `scripts/check-all.sh`: the M4 session/reconnect flow and an M6 flow that ingests a repo, selects it on the desk, drives to an `ExcerptInterrogationSurface`, verifies the citation/anchor, and grades it over the real socket.

## Deterministic Rust seam and milestone split

- Rust enforces structural single-question checks (allowing zero-`?` imperatives and ignoring fenced/inline code and quoted literals) and per-`(phase, turn_mode)` field allow-lists (`scaffold_markdown`, `explanation_markdown`, `verdict.explanation_of_gap`) with up to 2 retries. Free-text answer leakage inside `question` is mitigated by prompt rules in M1.
- FIRe upward failure routing requires a targeted `PrereqCheck` turn before demoting a prerequisite nominated by a verdict. Wrong answers during `ForcedRetest` never route away to `PrereqCheck`.
- PRD Milestone 5 is split into M5 (`intersect-exec` sandboxed evaluators + `intersect-daemon --mcp`) and M6 (`sqlite-vec` source ingestion + `ExcerptInterrogationSurface`) so each milestone stays compact and independently verifiable.

## Milestone 2 scheduling and memory

These were settled before implementation. [m2-plan.md](m2-plan.md) section 7 has the full list.

- `SchedulerConfig` (retention, FSRS-5 weights, FIRe cutoff and depth, pacer budgets) is pinned in `SessionStarted` and `StartTrack`, so replay stays config-free. An all-default config is omitted on write so M1 log lines round-trip byte for byte.
- `serde_json` runs with `float_roundtrip`, because computed FSRS floats in `.events.jsonl` must replay bit-exact.
- FSRS records one explicit review per subskill per UTC day. Diagnostic answers that show memory, every final-exam answer, and every assessed deep-study or review turn count as reviews.
- FIRe implicit credit moves stability `f` of the way toward a Good review (`S' = S + f*(S_good - S)`), keeps difficulty, and resets `last_reviewed`.
- Blocks are measured in turns, never wall-clock time. Cold Recall failures demote and fold into synthesis rather than interrupting. Standalone `review` never demotes the reviewed skill, only a prerequisite that fails its `PrereqCheck`.
- A standalone review skips queued items that the session already refreshed (`ReviewItemSkipped`). Without the skip, synchronized due dates wasted about 6 of 16 reviews per simulated run.
- Command stealth during a surprise review: `just_tell_me` is the normal explanation turn on the banner focus with `ForcedRetest` locked, while the engine grades the hidden target as a failed surprise review (demotion, Again rating, repair push) and never moves the banner. `override_focus` ends the surprise with `SurpriseReviewDeferred` and no FSRS grade, so the item stays due for a later review; the surprise cadence counter resets so the deferral does not immediately re-trigger. Both command sequences expose the same `ActiveWorkspaceView` shape as the same command on a non-surprise turn and never name the hidden subskill.
- Beliefs and captures are one file each, so the background extractor, the watcher, and Obsidian never contend for a shared file. The index runs in WAL mode so the watcher holds its own connection.

## Milestone 3 daemon

- The wire contract is frozen in `crates/intersect-protocol` (protocol version 1). `intersect-daemon`, `intersect-cli`, and the Rune client share those types by path; the crate depends only on `intersect-domain` and serde.
- `view_seq` is the session's **last durable `EventSeq`**, not a separate counter. Verified in commit 3c: every `active_view` change is caused by an applied `DomainEvent` (commands that append events apply them through the same `EventBuilder`), so `state.last_seq` strictly advances on each view change. Resume seeds the sequence from the replayed `last_seq`. Commands that append events without changing the view do not emit a notification and do not advance the client's `expected_seq`.
- `header_only` is computed in exactly one place in the session actor: `prev.surface == next.surface && prev.header != next.header`. Equal views send nothing; the flag is never derived from method or event names.
- One daemon per vault holds `<vault>/.intersect-daemon.lock` and the vault-level `fs4` lock. Shared services start once: the belief worker and watcher. Every session actor borrows the one `BeliefWorker` (single-writer rule from the M2 plan), and opens its own SQLite connection.
- Session actors own their `SessionState` / `ReviewSessionState` and `SessionLock`. Lifecycle methods return once the session is bound; the effect cascade continues in the actor, bracketed by `session_status { busy }` notifications and view snapshots on the per-session broadcast channel.
- **Snapshots, not patches.** Notifications carry the full `ActiveWorkspaceView`; this replaces the `StatePatch` / `UiSurfaceChanged` split named in the M3 plan. `view_updated` params keep `view` and `header_only` at the top level, plus `session_id` and `view_seq`.
- **Transports.** Unix Domain Socket (macOS/Linux), `--stdio`, and an in-memory duplex pair sit behind one `Transport` trait. Windows Named Pipes are deferred behind the same trait until a Windows test environment exists; M3 ships the Unix transports.
- **Wire freeze.** `crates/intersect-protocol` is the single source of wire types (protocol version 1, JSON-RPC 2.0 framing, typed errors, socket path). It depends only on `intersect-domain` and serde. After the freeze, protocol changes are additive and recorded under "Changes since freeze" in `docs/daemon-protocol.md`. The `intersect daemon` CLI contract for Handoff 2 is recorded there; no message shape changed after the freeze.
- **Daemon lifecycle.** `intersect daemon` owns the vault-level lock and shared services; the canonical `intersect` CLI auto-spawns a detached daemon (bounded connect + `hello` readiness), and an idle Unix-socket daemon exits after a configurable grace, draining `BeliefWorker` and stopping `VaultWatcher`. `--stdio` serves one connection and shuts down on stdin EOF.
- **Embedded coexistence.** `intersect --embedded` runs the same daemon core over duplex without taking `<vault>/.intersect-daemon.lock`, so it can coexist with a live daemon. It still takes per-session `fs4` locks and returns `SessionHeld { socket_path }` (from the daemon lock file) when a session is held. It skips vault reconciliation while a live daemon holds the lock, so it cannot truncate a log the daemon is appending.
- No settled M3 rule was changed during implementation. The recorded additions are the snapshots-over-patches replacement, the Named Pipe deferral, the embedded lock/reconcile behavior, and the frozen wire contract.

## Milestone 4 Rune desktop client

- **Standalone workspace.** `apps/intersect-ui-rune` has its own `[workspace]`, Rune pins, and `[patch.crates-io]` entries. It depends only on `intersect-domain` and `intersect-protocol`; the root workspace does not build it. `scripts/check-all.sh` checks both.
- **Projection, not pedagogy.** The view branches only on the projected `header.phase`, `header.stage`, surface kind, and debrief mode to choose affordances. It never decides an outcome, computes a schedule, or writes the vault.
- **Primary-action table.** `shortcuts::PRIMARY_ACTIONS` is the single source for `Cmd+Enter` / `Cmd+Shift+Enter`, and the cheat sheet. There is no status-bar hint any more: the table drives the key routing and the cheat sheet only. `Cmd+Enter` means: confirm the intent guard's mastery track; submit an answer (Submit Final on a sandbox); confirm placement; return to study from a skill map; start the next block from a block debrief; and return to the study desk from a completed track or completed review. `Cmd+Shift+Enter` means: skip the mastery track, run sandbox tests, or end a block. `docs/ui-rune-notes.md` must be updated, not hand-edited around, when this table changes.
- **Draft rule.** Keep the `SurfaceDraft` when a `view_updated` is `header_only` or when its `view_seq` equals the last seen sequence (reconnect hydration of an unchanged view). Otherwise reseed it, keeping any non-empty displaced text as a dismissible "unsent answer" note. `StaleView` keeps the draft as that note. A non-empty draft is never silently discarded.
- **Calm connection text.** `ConnectionStatus::label()` is the only text rendered. It says `Starting the study daemon…`, `Daemon connected`, `Daemon not reachable, retrying in N s (attempt N)…`, or `Study daemon not reachable`, and never includes a socket path, OS error, or command line. The raw reason goes to stderr and `ConnectionStatus::detail()`. While disconnected, dispatch is refused with a visible reason and the draft stays.
- **Completed tracks return to the desk.** `ReturnToStudy` in `TrackPhase::Completed` re-emits the same debrief because `previous_study_view` is cleared on every committed turn. The debrief's primary action and `Cmd+Enter` therefore call `detach_session` and return to the study desk instead. Completed tracks also hide Pause and difficulty, which the engine would reject.
- **Attach first, resume on `NotFound`.** A launcher row always tries `attach_session`, because the daemon can attach to any session it still holds, paused or live. A paused open session is attached and then sent `ResumeSession`, so the row delivers the resume it advertises. Only `NotFound` falls back to `resume_session`, which is the one call that reopens a session from its event log after the daemon restarted.
- **Reconnect recovery.** Reconnect sends `hello`, then `attach_session` for the last bound session. `NotFound` falls back to `resume_session`; `SessionHeld` or `already open` (another client reopened first) falls back to attach. The handshake has a bounded retry budget and a short delay so two clients can reopen one session concurrently. A resume is followed by `inspect_workspace` because resume binds without a snapshot.
- **Live gate.** `apps/intersect-ui-rune/tests/live_daemon.rs` is `#[ignore]` so plain `cargo test` stays offline, but `scripts/check-all.sh` builds `intersect`, exports `INTERSECT_BIN`, and runs it with `--ignored`. It fails when `INTERSECT_BIN` is unset. M4 is not complete unless that test passes.
- **Open product question.** "Skip the mastery track" / the intent guard's quick path does not answer the question. `ConfirmIntent { mastery_track: false }` completes the session with no tutor effect. If the quick path should produce an answer, that is engine/tutor scope, not UI scope.

## Milestone 5 sandboxed evaluators and MCP handoff

- **UI-isolated delivery.** Milestone 5 modifies zero files in `apps/intersect-ui-rune/`. Existing `SemanticSurface`, `UserSubmission`, `Command`, `TrackPhase`, `SessionStage`, `TurnMode`, and `RpcError` definitions stay frozen so parallel UI worktrees compile and merge without conflict. New M5 transitions live strictly in `DomainEvent`, `RuntimeEvent`, `Effect`, and additive JSON-RPC methods (`get_knowledge_frontier`, `log_misconception`, `create_capture`, `open_surface`).
- **SQLite containment.** `SqlEvaluator` hardens every in-memory connection before running authored setup SQL or learner SQL: `SQLITE_DBCONFIG_DEFENSIVE`, `SQLITE_DBCONFIG_TRUSTED_SCHEMA = false`, `SQLITE_LIMIT_ATTACHED = 0`, `SQLITE_LIMIT_LENGTH`, `PRAGMA max_page_count`, a strict authorizer allow-list denying `Attach`, `Detach`, `Pragma`, `Vacuum`, and virtual tables, `progress_handler` VM step budgets, `InterruptHandle` wall-clock deadlines, and row and serialized byte caps.
- **Process isolation.** `ProcessIsolation` runs child processes (`rustc --test` offline, `python3 -I -B`) inside an ephemeral `TempDir` with cleared environment, bounded pipe readers, POSIX `rlimits` + `setpgid` process-group kill on timeout, and macOS `sandbox-exec` denying network, writes outside the temp dir, and reads inside `denied_read_paths` (including the Intersect vault root).
- **Non-final `Run Tests` state rule.** On `UserSubmission::SandboxExercise { submit_final: false, .. }`, the engine runs `Effect::RunSandboxCheck`, echoes `submitted_artifact` into `SandboxExerciseSurface.starter_artifact` alongside `last_runner_output` (so unmodified UI clients retain learner edits), clears `pending_submission`, `awaiting_sandbox_check`, and `awaiting_tutor_turn`, and leaves `state.turn` unchanged so repeated test runs cannot age out `within_hint_window` or advance mastery/FSRS. Only `submit_final: true` triggers `InvokeTutorAgent` and hard-gates `CheckKind::SandboxVerified` (capping failed runs below `VerdictKind::Correct`).
- **MCP daemon bridge.** `intersect daemon --mcp` implements MCP JSON-RPC 2.0 over stdio directly on `serde_json` and `tokio::io` and bridges through `DaemonClient` to the vault's Unix-socket daemon (or `--embedded` duplex in tests), so it coexists with an open Rune window, routes `log_misconception` through the single-writer `BeliefWorker`, and broadcasts `open_surface` live via `view_updated`.
- **Authored-surface cooldown.** `pacer::AUTHORED_SURFACE_COOLDOWN` enforces at least two normal `FrontierClimb` turns after a `FlawSpotter` before scheduling a `SandboxExercise`, preventing back-to-back authored surfaces.
