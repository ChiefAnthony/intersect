# Intersect milestone checklist

Use this checklist to resume work cleanly in a new session. Read [roadmap.md](roadmap.md) and [decisions.md](decisions.md) first, and check [prd.md](prd.md) for full product and technical details.

## Quick start for the next agent

1. Verify the current baseline (root workspace, the Rune UI workspace, and the live daemon test):
   ```sh
   scripts/check-all.sh
   ```
2. Optional smoke tests with zero API keys. The CLI uses the free `opencode/deepseek-v4.1-flash-free`; the desktop client below runs against a `--mock` daemon:
   ```sh
   cargo run -p intersect-cli -- --vault /tmp/intersect-smoke start "Binary search invariants"

   cargo build -p intersect-cli --bin intersect
   target/debug/intersect daemon --mock --vault /tmp/intersect-demo --socket /tmp/intersect-demo.sock
   # in another terminal, from apps/intersect-ui-rune:
   INTERSECT_BIN=$PWD/../../target/debug/intersect \
     cargo run -- --vault /tmp/intersect-demo --daemon-socket /tmp/intersect-demo.sock
   ```
3. All eight milestones are implemented. Keep every existing test green, including the golden fixtures in `crates/intersect-memory/tests/fixtures/` and the FIRe simulation in `crates/intersect-engine/tests/simulation_tests.rs`. The M7 plan lives in [m7-plan.md](m7-plan.md), the M8 course-correction plan in [course-correction-plan.md](course-correction-plan.md), and the live-study guide in [live-study-setup.md](live-study-setup.md); the M2 and M5 plans live in [m2-plan.md](m2-plan.md) and [m5-plan.md](m5-plan.md); the M3 and M4 contracts live in [daemon-protocol.md](daemon-protocol.md) and [ui-rune-notes.md](ui-rune-notes.md).

---

## Milestone 1: Domain, vault, engine core, and headless CLI (DONE)

- [x] Rust edition 2024 workspace scaffold (`Cargo.toml`, `.gitignore`, `docs/`).
- [x] `intersect-domain`: validated slug IDs (`TopicId`, `SubskillId`, `SessionId`, `BeliefId`, `SourceId`), numeric `TurnNumber`/`EventSeq`, bounded `MasteryLevel`/`ConfidencePct`/`PrerequisiteWeight`, global DAG cycle validation (`validate_acyclic_union`), multi-topic `knowledge_frontier`, all 7 Semantic UI Surface contracts, and outcome-based `EventEnvelope`/`DomainEvent` types.
- [x] `intersect-engine`: pure reducer (`reduce`) and pure fold replay (`SessionState::replay`) with zero DAG/config/provider args.
- [x] Track lifecycle: `IntentGuard`, `CurriculumMapping` (4 to 10 subskills), `Diagnostic` (3 to 5 turns, zero teaching), `PlacementReview` (seeds estimates on confirm/override and shifts focus off mastered roots), `DeepStudySession`, `FinalAssessment` (1 item per subskill + integrative item; failure demotes missed subskills only), `Completed`.
- [x] Hard invariants: structural single-question gate (allows zero-`?` imperatives, ignores code/quotes), per-mode field allow-list (`scaffold_markdown`, `explanation_markdown`, diagnostic gap stripping), bounded 2-retry loop, `just_tell_me` locking `ForcedRetest` across pause/resume (and clearing held `DevilsAdvocate` credit), 2-check + unprompted promotion, low-confidence `DevilsAdvocate` pass/fail, Level 5 `EdgeCase` + `TeachBack` gate, and `PrereqCheck` demotion.
- [x] `intersect-memory`: Obsidian Markdown vault with YAML frontmatter + `[[wikilinks]]`, non-destructive shared-subskill and topic merges, atomic file writes, `fs4` per-session lockfiles, crash-tolerant `.events.jsonl` (truncates single torn trailing line, fails hard on `seq` gaps), vault-open multi-session reconciliation with `before_level` conflict guard, and rebuildable `.intersect-index.sqlite` (`FTS5` + incremental per-turn upserts).
- [x] `intersect-agents`: `LlmProvider` trait, `MockLlmProvider`, `CliHarnessClient` (`opencode-cli` default with `opencode/deepseek-v4.1-flash-free`, `agy`, `claude-code`, `codex`), `AnthropicClient` (prompt caching `cache_control`), `OpenAiCompatibleClient` (`openai`, `opencode`, `openrouter`), cacheable prompt assembly with explicit JSON schemas, `CurriculumArchitect`, and `LiveSocraticTutor`.
- [x] `intersect-cli`: in-process `SessionRuntime` with events-first commit ordering, bounded architect/tutor retries, resume-time pending-effect recovery (`awaiting_tutor_turn`), interactive terminal loop, `--json` / `--mock` / `--provider` / `--model` flags, and `vault rebuild`.
- [x] Verification: 30/30 workspace tests passing (including `proptest` replay determinism and full `--json --mock` e2e), 0 clippy warnings, cross-model plan and implementation audits SHIP, live `opencode-cli` smoke test verified.

---

## Milestone 2: FIRe, FSRS, session pacer, and belief memory (DONE)

- [x] Pure-Rust FSRS-5 scheduler in `intersect-engine` (`fsrs.rs`), checked against hand-derived reference values. One explicit review per subskill per UTC day.
- [x] Weighted DAG FIRe downward implicit credit (`fire.rs`): max path product of `prerequisite_weights`, cutoff `fire_min_credit`, depth `fire_max_depth`, crossing topics, never crediting unseen skills.
- [x] Upward failure attribution in Cold Recall, surprise reviews, Compressed Synthesis, and `review`. The verdict's nomination or the lowest-retrievability prerequisite gets a `PrereqCheck` before any demotion, and repair frames (depth 2) return focus to the origin once the prerequisite regains its level.
- [x] 4-stage `DeepStudySession` pacer (`pacer.rs`) with turn budgets pinned in `SchedulerConfig`, `StartNextBlock` and `EndBlock`.
- [x] Stealth `SurpriseReview`: the banner focus and turn mode stay masked. A failure demotes by 1 and opens a repair.
- [x] `intersect review [--quick]` as its own state machine (`review.rs`), and `intersect capture "concept" [--source file:line]` plus `intersect start --capture <id>`.
- [x] Background Memory & Belief Extractor writing one file per belief in `vault/beliefs/` (deterministic ids, single writer, 10 s drain on exit).
- [x] Exercise & Artifact Author producing `FlawSpotterSurface` artifacts. The engine schedules them and hard-gates span overlap with an answer key kept out of the view.
- [x] `notify` watcher (`intersect vault watch`, and in the background during interactive study) syncing external Obsidian edits into SQLite (WAL mode).
- [x] Verification: 261 workspace tests, 0 clippy warnings. Measured, 8-seed simulation over 8 weeks: FIRe cuts explicit reviews 48% (7.1 vs 13.8) with staggered study and 39% of total load (10.1 vs 16.5) with synchronized due dates, with true retention within 1 pp or better. The simulated learner assumes practice really exercises prerequisites, which is FIRe's own premise.

Not yet proven, carried forward:
- A live provider run reached deep study (curriculum, diagnostic, placement, 4 study turns) and wrote real beliefs, but at about 12 s per turn it did not reach a block debrief. Live FlawSpotter authoring is unexercised.
- Attribution and repair are covered by engine and simulation tests, not by a CLI end-to-end run.
- A standalone `review` session cannot be resumed after it is paused.
- ~~The repo is not `cargo fmt` clean.~~ Resolved in M3: the workspace is `cargo fmt` clean and `scripts/check-all.sh` enforces it.
- During a surprise review, `just_tell_me` and `override_focus` are refused with a generic "not available right now" error, which slightly undercuts the stealth.

---

## Milestone 3: Local daemon and semantic UI API (DONE)

- [x] New crate `crates/intersect-protocol` (frozen wire types, JSON-RPC framing, typed errors, socket path) and `crates/intersect-daemon` wiring `engine`, `memory`, and `agents`.
- [x] JSON-RPC 2.0 command transport with `ActiveWorkspaceView` snapshot notifications (`view_updated`, `header_only`, `view_seq`) and `session_status { busy }` over Unix Domain Socket (macOS/Linux) and `--stdio`, plus an in-memory duplex transport for `--embedded` and tests. Windows Named Pipes are deferred behind the `Transport` trait. The old `StatePatch` / `UiSurfaceChanged` split was replaced by full snapshots.
- [x] One daemon per vault (vault-level `fs4` lock), one shared `BeliefWorker` and `VaultWatcher`, one actor per session, early-return lifecycle methods, `Busy`/`StaleView`, and reconnect hydration from an authoritative `ActiveWorkspaceView`.
- [x] Refactor `intersect-cli` into a thin daemon client (auto-spawn over the socket; `--embedded` runs the same daemon core over duplex; the legacy direct runtime path is gone from the binary).
- [x] Add `intersect daemon` (`--vault`, `--socket`/`INTERSECT_SOCKET`, `--stdio`, `--idle-timeout`, `--mock`/`--provider`/`--model`), `intersect ui inspect`, and `intersect ui dispatch payload.json`.
- [x] Verification: real Unix-socket end-to-end tests with two concurrent clients prove synchronized views and `view_seq`, `ui dispatch` propagation, reconnect hydration without releasing the session lock, `header_only: true` for `PauseSession`/`ResumeSession`/surface-preserving `SetDifficulty`, exactly one accepted concurrent conflicting command (`Busy`/`StaleView`, never a double-applied turn), a second daemon failing fast, and an `--embedded` CLI opening a daemon-held session failing with `SessionHeld`. A wire no-leak test covers a passing surprise review and a FlawSpotter turn. Clients drive every surface the engine produces today via identical RPC payloads: `PromptAndReasonSurface`, `FlawSpotterSurface`, `SkillMapSurface`, `SessionDebriefSurface`, and the diagnostic/placement variants. `SandboxExerciseSurface` and `ExcerptInterrogationSurface` have no engine producer yet and are M5 and M6 items.
- Live provider end-to-end was not re-run in M3. "Live FlawSpotter authoring is unexercised" remains open from M2.

---

## Milestone 4: Native Rune desktop client (DONE)

The client is `apps/intersect-ui-rune`, a **standalone Cargo workspace** with its own `[workspace]` table. The Rune pins and `[patch.crates-io]` entries live in `apps/intersect-ui-rune/Cargo.toml`, not at the repo root. The root `cargo test --workspace` never builds it; `scripts/check-all.sh` checks both workspaces.

- [x] `apps/intersect-ui-rune` pinned to `anomalyco/rune` `rev = db60aabee07a81cf388500394b7ba930c1611ea2`, with `#![forbid(unsafe_code)]` and dependencies only on `intersect-domain` and `intersect-protocol`.
- [x] Pure `fn view(state, cx)` projection of `ActiveWorkspaceView` with zero pedagogical, scheduling, or vault-write logic. Branching only on `header.phase` / `header.stage` / surface kind to choose affordances is projection.
- [x] Render all 7 surfaces: `PromptAndReasonSurface` (separate scratchpad, final answer, 0 to 100% confidence slider), `FlawSpotterSurface`, `TeachBackSurface`, `SkillMapSurface` (DAG mastery 0 to 5, FSRS freshness, frontier and proposed-focus badges, projected misconceptions, focus override), `SessionDebriefSurface`, `SandboxExerciseSurface`, and `ExcerptInterrogationSurface`. Also Placement Review, Paused, Intent Guard, and the mapping/evaluating/reconnecting transitions.
- [x] Global keyboard shortcuts for submit, `show_progress`, `harder`/`easier`, `just_tell_me`, sandbox run, pause, and study desk. One `PRIMARY_ACTIONS` table drives `Cmd+Enter` / `Cmd+Shift+Enter`, the status hint, and the generated cheat sheet.
- [x] Study-desk launcher driven by `list_sessions`, `list_captures`, and `list_topics`: attach/resume a session, start a mastery track, start a Quick/Full review, and start from a capture. Nothing-due and not-attached stay calm.
- [x] Daemon transport over the frozen `intersect-protocol`: `hello`, request correlation, typed errors, `session_status { busy }`, the `view_seq` draft rule, endpoint resolution, detached auto-spawn, `--stdio` child daemon, and capped-backoff reconnect with re-hello/re-attach plus a resume fallback when a restarted daemon no longer holds the session.
- [x] Verification: 21 headless scenes at 1280x800 dark with `--snap` / `--tree`; 53 UI unit tests; 4 scripted stub-daemon integration tests; and one live end-to-end test against the real `intersect daemon --mock` that drives launcher -> intent -> mapping -> diagnostic -> placement -> a study block -> the block debrief, opens a second client, runs an external `intersect ui dispatch`, and kills/restarts the daemon to prove reconnect and session reopen. `scripts/check-all.sh` fails if `INTERSECT_BIN` is unset instead of skipping.

Not yet proven, carried forward:
- The intent question offers a "quick direct answer", but `ConfirmIntent { mastery_track: false }` ends the session without answering. The UI labels it "Skip the mastery track" until the engine either answers or the option is dropped. Product decision open.
- `resume_session` on a session the daemon already holds fails with an untyped `Internal "already open"`, and a successful resume pushes no snapshot. The client works around both (attach first, then `inspect_workspace`). A typed `AlreadyOpen` error and a resume snapshot would let it drop the workaround.
- Headless `--scene` / `--snap` captures render fixtures only. There is no daemon-backed headless capture, so live rendering is covered by the live data-path test, not by screenshots.
- Belief and misconception changes between turns are not re-projected live; the client shows them at the next view.
- The header clips at window widths below about 1000 px.

---

## Milestone 5: Sandboxed evaluators and MCP handoff (DONE)

Implemented without modifying any file inside `apps/intersect-ui-rune/`. The full plan and review revisions live in [m5-plan.md](m5-plan.md).

- [x] New crate `crates/intersect-exec` with `Evaluator`, `IsolationBackend`, `ExecutionLimits`, and `EvaluatorRegistry`.
- [x] OS process-level `ProcessIsolation` (ephemeral temp dir, wall-clock timeout with process-group kill, POSIX rlimits, bounded stdout/stderr, cleared env, macOS `sandbox-exec` denying network, external writes, and reads under `denied_read_paths` including the vault root).
- [x] Built-in evaluators: Rust (offline single-file `rustc --test`), Python (`python3 -I -B` runner covering `unittest.TestCase` and `def test_*` functions), SQL (in-memory `rusqlite` hardened with `SQLITE_DBCONFIG_DEFENSIVE`, `SQLITE_LIMIT_ATTACHED = 0`, `SQLITE_LIMIT_LENGTH`, `PRAGMA max_page_count`, strict authorizer allow-list denying `Attach`/`Detach`/`Pragma`/`Vacuum`, `progress_handler` step budget, `InterruptHandle` deadline, and row/byte caps), and pure-Rust symbolic/numeric math verifier.
- [x] Daemon pre-tutor execution hook (`Effect::RunSandboxCheck` and `Effect::AuthorSandboxExercise`) with reference-solution self-verification during authoring, non-final `Run Tests` (`submit_final: false`) clearing `pending_submission` without advancing mastery/FSRS/turn counters, final `Submit Final` injecting `SANDBOX_RESULT` into the tutor dynamic tail only (preserving static prompt prefix) and hard-gating `CheckKind::SandboxVerified` verdicts in Rust, plus CLI rendering and interactive `sandbox_step`.
- [x] Additive daemon RPC methods (`get_knowledge_frontier`, `log_misconception`, `create_capture`, `open_surface`) and `intersect daemon --mcp` stdio server bridged to the vault daemon (coexisting with live desktop windows via `DaemonClient` and routing `log_misconception` through the single-writer `BeliefWorker`).
- [x] Verification: `crates/intersect-exec/tests/exec_tests.rs` proves failing then passing SQL, math, Python, and Rust exercises plus adversarial `ATTACH`, `VACUUM INTO`, `zeroblob(64 MiB)`, infinite CTE, timeout kill, and output truncation; `crates/intersect-engine/tests/sandbox_tests.rs` proves multi-run non-final replay and hard-gated verdicts; `crates/intersect-daemon/tests/{sandbox_runtime_tests,mcp_tests}.rs` and `crates/intersect-cli/tests/m5_e2e_tests.rs` prove real execution output feeding the tutor, no hidden test leakage on the wire, and MCP capture, idempotent misconception logging, frontier queries, and live `open_surface` broadcast.

Not yet proven, carried forward:
- Live LLM provider authoring of `SandboxExerciseArtifact` was exercised only against `MockLlmProvider`, not a live remote model.
- Unmodified Rune UI keeps the learner's edited code on `Run Tests` (via echoed `starter_artifact`), but still shows the dismissible "unsent answer" banner and resets the confidence slider to 50% until the optional post-merge UI follow-up in [m5-plan.md](m5-plan.md) lands.

---

## Milestone 6: Source ingestion and excerpt interrogation (DONE)

- [x] `sqlite-vec` vector index in `intersect-memory` (schema v3; rebuildable from `vault/sources/*.md` + linked origin paths). `sqlite-vec 0.1.9` registers per `SqliteIndex` connection via `register_vec0`; `sqlite3_auto_extension` is never called, so `intersect-exec` connections stay isolated.
- [x] `Embedder` trait using cloud OpenAI-compatible `/v1/embeddings` plus deterministic offline hash embedder. Resolution fails fast when no provider/key is configured unless `--embedder hash`, `--mock`, or `[embeddings] provider = "hash"` is set; blank API-key env vars count as unset.
- [x] Single-writer async `SourceIngestionWorker` parsing PDFs (`pdf-extract 0.12.1`, pure Rust), Markdown folders, and codebases into cited chunks, writing `vault/sources/*.md`, and populating `source_chunks` + `source_chunk_vecs`. It drains on daemon shutdown within `DRAIN_TIMEOUT`.
- [x] CLI commands `intersect ingest <path> [--embedder hash]`, `intersect start "topic" --source <path>`, and `intersect vault rebuild [--embedder hash]`.
- [x] `ExcerptInterrogationSurface` wired end-to-end across engine, daemon, and CLI. Rust stamps `source_id`, `citation`, and `excerpt_markdown` from the authoritative `SourceChunk`, validates the anchor and single question, and keeps `grounding_rubric` out of every view, `view_updated`, and `inspect_workspace` payload.
- [x] Verification: `crates/intersect-cli/tests/m6_e2e_tests.rs` runs the real binary: fail-fast ingest, repo + synthetic 2-page PDF ingest, idempotent reuse, index delete + hash rebuild with vector backfill and restored KNN results, sourced grounded track, a verified excerpt citation/anchor with no rubric on the JSON stream, and clean excerpt grading with mastery/FSRS advance.
- [x] Audit hardening: metadata-only `vault/sources/*.md` writes preserve existing vectors; ingest reuse compares indexed source/chunk hashes rather than trusting the vault note alone; a per-source model/dimension change fails fast instead of dropping other sources' vectors.
- [x] **Wave 4b (Rune UI):** Study Desk source chips from `list_sources` (human titles, selection order, cleared on bind, hidden when empty), `StartTrackParams.source_ids` sent directly on start, and the M5 `Run Tests` polish (a non-final rerun preserves edited code and confidence and never fills the unsent-answer note; a different exercise still does). A second ignored live-daemon test ingests a real repo and drives a verified `ExcerptInterrogationSurface` over the Unix socket. Headless `launcher`, `launcher_empty`, `sandbox_exercise`, and `excerpt_interrogation` snapshots at 1280x800 dark have zero off-viewport or traffic-light-overlapping interactive elements.

---

## Milestone 7: Book-first closed-source learning (DONE)

Implemented on `m7` and verified. The plan lives in [m7-plan.md](m7-plan.md).

- [x] Lossless PDF outline extraction: manual `lopdf` `/Outlines` traversal preserving sibling order, duplicate titles, `/Dest` arrays, named destinations, and `/A /GoTo` actions; Markdown heading and codebase module sections; deterministic chapter-heading or 12-page fallback. An optional `pdftotext -layout` adapter preserves interior blank pages and checks physical page count before falling back to pure Rust.
- [x] Schema v4 source index (`source_sections`, scoped chunks, `subskill_sources`) with section/page-scoped vector and FTS retrieval, pinned content-hash verification, and metadata-only source sync that never wipes chunks or vectors.
- [x] Revision-pinned `SourceScope` and `SourceChunkRef` across wire, events, persisted topics, sessions, and resume. `Subskill.source_anchors` are validated against Rust-held candidate chunks and stamped with authoritative citations and hashes.
- [x] `GroundingPolicy::Unsourced` vs `ClosedSource` on tutor, architect, exercise, exam, and review paths. Empty `ClosedSource` fails before any provider call and without advancing mastery or FSRS. `GROUNDING_PASSAGES` and `CLOSED_SOURCE_RULE` stay in the dynamic prompt tail, so static cacheable prefixes remain byte-identical.
- [x] Book planning: `plan_book` creates a parent container with deterministic namespaced child chapter ids, pinned single-section `SourceScope`s, and preserved mapped subskills. Direct starts on a container are rejected with the child chapters listed.
- [x] Explicit `topic_id` start inheritance: exact planned topic identity, inherited sources/scopes/parent, hash stamping, and `verify_source_scopes` fail-fast on missing or drifted revisions.
- [x] CLI `intersect sources {list, outline}`, `intersect book plan`, and `intersect start --topic-id / --chapter / --pages`; daemon RPCs `get_source_outline` and `plan_book`.
- [x] Rune Study Desk book grouping with non-startable headers, `"Not started"` for unmapped planned chapters, exact `topic_id` launch, and a bounded scrollable `ds::Chip` chapter chooser. A third ignored live-daemon test plans and launches a chapter over the real socket.
- [x] Verification: `m7_memory_tests` (outline traversal, fallback, scoped retrieval, index rebuild), `m7_grounding_tests` (missing origin, revision drift, page subranges, chapter-scoped anchors, review provenance, authored surfaces), `m7_book_rpc_tests` (outline, plan, container guard, inherited scopes, drift refusal), and three ignored live daemon tests in `apps/intersect-ui-rune`. The `launcher_many_chapters` scene renders 15 long chapter titles at 1280x800 dark with the chooser bounded to three chip rows and no off-viewport card content.

**What Rust guarantees and what it does not.** Rust structurally guarantees that passages come from authoritative indexed chunks, citations are stamped from those chunks, pinned revision hashes match, every grounded subskill has non-empty verified anchors, excerpt anchors occur verbatim, and a sourced turn with no valid passage fails closed before the provider runs. It does not formally prove that free-text tutor prose is entailed by those passages. That semantic boundary rests on `CLOSED_SOURCE_RULE` plus the injected `GROUNDING_PASSAGES`, and is covered by prompt construction and tests rather than a verifier.

---

## Milestone 8: Socratic & study-loop course correction (CC-0–CC-6) (DONE)

Implemented on `m8-course-correction` across five waves. The plan and per-PR file ownership live in
[course-correction-plan.md](course-correction-plan.md). The goal was to restore Jane Street Socratic
pedagogy, fix live-LLM grading and turn-routing bugs that `MockLlmProvider` hid, remove redundant
authored-turn ceremony and daemon resume workarounds, and make a dense technical book coherent
across days with zero API keys.

- [x] **CC-0 zero-overhead Claude Code.** `CliHarnessClient` emits `--setting-sources ""`,
  `--strict-mcp-config`, and `--disable-slash-commands` alongside `--tools ""` and
  `--no-session-persistence`, so a headless call does not load local hooks, memory, MCP servers, or
  slash commands.
- [x] **CC-1 grounding and turn routing.** `SessionState` and `ReviewSessionState` own
  `active_question`, derived from events rather than daemon notes, and the tutor prompt receives
  `CURRENT_QUESTION` only when a submission is pending. Diagnostic grading carries `NEXT_SUBSKILL`
  so the `N`th call grades one subskill and writes the next question. The final exam shows the
  engine's next item rather than the tutor's question. Retrieval on a focus change no longer reuses
  the previous subskill's question. Per-subskill mastery and focus-filtered beliefs moved out of the
  static prompt prefix so it stays byte-identical within a topic.
- [x] **CC-2 Jane Street prompts and footholds.** `SOCRATIC_RULES_PREFIX` leads with one single
  thing to answer per turn, forced prediction or causal explanation, `REASONING` and
  `CONFIDENCE_PCT` inspection, and no flattery or vague acceptance. `MicroScaffold` is a
  read-alongside foothold capped at three sentences and `MAX_SCAFFOLD_CHARS`; the single-question
  gate rejects multi-clause compounds while keeping short tags; grounding budgets divide evenly
  across candidate chunks.
- [x] **CC-3 visible feedback and surfaces.** Additive `TurnFeedback { verdict, summary }` fills
  `last_feedback` on assessed study turns and renders in the CLI and Rune shell, while diagnostic,
  final-assessment, and passing surprise-review views omit it. `scaffold_card` renders expanded as
  "Foothold". Read-time `SkillMapSurface` enrichment keeps `active_misconceptions` fresh across
  resume and reconnect. `TeachBackSurface` is emitted on teach-back opener turns.
- [x] **CC-4 authored-turn and code gating.** An authored card is announced with a pre-commit
  `Transition` that preserves `last_feedback` instead of a throwaway tutor question, with a single
  tutor-opener fallback when authoring exhausts retries. `allow_code_exercises` is false when every
  attached source is a PDF or Markdown book, gating both sandbox and flaw-spotter scheduling. The
  dead-end ambiguous-intent switch is gone from the Rune launcher while `ConfirmIntent` stays on the
  wire.
- [x] **CC-5 placed topics and resume.** `Topic.placement_completed` persists on placement (both
  `ConfirmPlacement` and `OverrideFocus` from `PlacementReview`) with a legacy fallback for topics
  whose subskills already show `mastery_level > UNSEEN` (ignoring mid-diagnostic FSRS stability so
  mid-diagnostic quits stay unplaced). `StartTrack` starts a placed topic directly in
  `DeepStudySession` and keeps mapping and diagnostic for unplaced topics. `intersect study`
  accepts `--topic-id` and resolves chapter titles and ids before creating a new session.
  `resume_session` is idempotent on an already-open session, triggers recovery if pending work
  stalled, and pushes a full `view_updated` snapshot, so the Rune client dropped its
  `attach_fallback` and `resume_after_bind` workarounds.
- [x] **CC-6 live eval and setup guide.** `crates/intersect-cli/tests/live_llm_eval.rs` adds the
  opt-in ignored `live_book_socratic_eval`, which drives the real binary through ingest, book plan,
  a fresh diagnostic, placement, three assessed `FrontierClimb` turns, and placed-chapter re-entry.
  It defaults to `claude-code` with `sonnet` and `--embedder hash` (zero keys), accepts
  `INTERSECT_EVAL_PDF`, and prints a turn-by-turn transcript. A non-ignored fixture test parses the
  synthetic two-chapter storage-engines book so plain `cargo test` exercises the file.
  [live-study-setup.md](live-study-setup.md) documents the zero-key quickstart, the other harnesses
  and cloud providers, the book workflow, the eval, and the caching facts the code actually
  guarantees.
- [x] Verification: `./scripts/check-all.sh` passed across both workspaces (root fmt, clippy
  `-D warnings`, full workspace tests; Rune fmt, clippy `-D warnings`, unit/stub tests, and 3 live
  daemon end-to-end tests). Measured live run of
  `INTERSECT_LIVE_EVAL=1 cargo test -p intersect-cli --test live_llm_eval -- --ignored --nocapture`
  with `claude-code --model sonnet` and `--embedder hash` passed in 130.9 s (9 turns, 7.8–12.4 s
  per turn: 5 diagnostic turns across distinct subskills with zero hint/feedback leaks, live vault
  misconceptions on `PlacementReview`, cited Foothold and confidence-calibrated feedback on
  `FrontierClimb`, zero code surfaces, and direct `DeepStudySession` re-entry).

Not yet proven, carried forward:
- Live eval has been measured on the bundled 2-chapter storage-engines Markdown book; a full-book
  PDF run (`INTERSECT_EVAL_PDF=/path/to/ddia.pdf`) remains opt-in for the operator.
- The semantic entailment of free-text tutor prose remains a prompt-and-test boundary, not a formal
  verifier, exactly as recorded in Milestone 7.
