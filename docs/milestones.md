# Intersect milestone checklist

Use this checklist to resume work cleanly in a new session. Read [roadmap.md](roadmap.md) and [decisions.md](decisions.md) first, and check [prd.md](prd.md) for full product and technical details.

## Quick start for the next agent

1. Verify the current baseline:
   ```sh
   cargo test --workspace
   cargo clippy --workspace --all-targets -- -D warnings
   ```
2. Optional live smoke test with zero API keys (uses free `opencode/deepseek-v4.1-flash-free`):
   ```sh
   cargo run -p intersect-cli -- --vault /tmp/intersect-smoke start "Binary search invariants"
   ```
3. Pick up at **Milestone 2** below. Keep all M1 tests and the golden fixture `crates/intersect-memory/tests/fixtures/m1_session.events.jsonl` green.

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

## Milestone 2: FIRe, FSRS, session pacer, and belief memory (NEXT)

- [ ] Pure-Rust FSRS-5 scheduler in `intersect-engine` (stability, difficulty, retrievability, due timestamps, rating updates).
- [ ] Weighted DAG FIRe downward implicit credit propagation (attenuated by `prerequisite_weights` across ancestor paths with decay cutoff).
- [ ] Upward failure attribution wired into review and synthesis turns (confirming suspected weak prerequisites via `PrereqCheck` before demoting and repairing).
- [ ] Full 4-stage `DeepStudySession` pacer (`ColdRecall` -> `FrontierClimb` -> `CompressedSynthesis` -> `Debrief`).
- [ ] Unannounced intra-session `SurpriseReview` (preserves top-level focus banner; failure demotes by 1 level and interrupts for repair).
- [ ] Standalone `intersect review [--quick]` across due vault subskills and `intersect capture "concept" [--source file:line]`.
- [ ] Async background `Memory & Belief Extractor` worker patching `vault/beliefs/` propositions and misconceptions.
- [ ] `Exercise & Artifact Author` agent role generating `FlawSpotterSurface` artifacts.
- [ ] `notify` file watcher in `intersect-memory` incrementally syncing external Obsidian Markdown edits into SQLite.
- [ ] Verification: simulated multi-week replay tests proving FIRe implicit credit extends prerequisite intervals, failures verify and demote weak prerequisites, surprise reviews keep focus banners stealthy, Obsidian edits sync cleanly, and beliefs persist to Markdown.

---

## Milestone 3: Local daemon and semantic UI API

- [ ] New crate `crates/intersect-daemon` wiring `engine`, `memory`, and `agents`.
- [ ] JSON-RPC 2.0 command transport plus persistent `StatePatch` / `UiSurfaceChanged` event stream over Unix Domain Socket (macOS/Linux), Named Pipe (Windows), and `--stdio`.
- [ ] Authoritative `ActiveWorkspaceView` projection covering all 7 Semantic Surfaces.
- [ ] Refactor `intersect-cli` into a thin daemon client (keeping `--embedded` for single-shot tests).
- [ ] Add `intersect ui inspect` and `intersect ui dispatch payload.json`.
- [ ] Verification: two concurrent CLI clients (or CLI + `--json` driver) stay synchronized on live state updates and drive every surface via identical RPC payloads.

---

## Milestone 4: Native Rune desktop client

- [ ] New crate `crates/intersect-ui-rune` pinned to a specific `anomalyco/rune` (`dev` branch) `rev` with required workspace `[patch.crates-io]` entries.
- [ ] Pure `fn view(state, cx)` mirroring `ActiveWorkspaceView` with zero pedagogical logic.
- [ ] Render `PromptAndReasonSurface` (separate scratchpad, final answer, 0 to 100% confidence slider), `FlawSpotterSurface`, `TeachBackSurface`, `SkillMapSurface` (DAG mastery 0 to 5, FSRS freshness, frontier badge, belief highlights, focus override), and `SessionDebriefSurface`.
- [ ] Global keyboard shortcuts for submit, `show_progress`, `harder`/`easier`, `just_tell_me`, and sandbox run.
- [ ] Verification: full deep-study session runs natively in Rune, verified via Rune headless PNG/element-tree checks; external `intersect ui dispatch` switches surfaces live.

---

## Milestone 5: Sandboxed evaluators and MCP handoff

- [ ] New crate `crates/intersect-exec` with `Evaluator` and `IsolationBackend` traits.
- [ ] OS process-level `IsolationBackend` (ephemeral temp dir, wall-clock timeout, memory/CPU rlimits, cleared env, macOS `sandbox-exec` network-deny; container/WASM pluggable).
- [ ] Built-in evaluators: Rust (`rustc`/`cargo test`), Python (`pytest`/script), SQL (in-memory SQLite verifier), and symbolic/numeric math verifier.
- [ ] Daemon hook executing `intersect-exec` before calling Live Tutor on `SandboxExerciseSurface`, feeding deterministic stdout/stderr/diffs into evaluation context; wire `SandboxExerciseSurface` into CLI and Rune UI.
- [ ] `intersect-daemon --mcp` exposing `get_knowledge_frontier`, `log_misconception`, `queue_study_item`, and `open_surface`.
- [ ] Verification: end-to-end test runs failing then passing coding/SQL exercise verified on real output, and triggers capture + misconception logging from an external MCP client.

---

## Milestone 6: Source ingestion and excerpt interrogation

- [ ] `sqlite-vec` vector index in `intersect-memory` (rebuildable from `vault/sources/` + linked source files).
- [ ] `Embedder` trait using cloud OpenAI-compatible `/v1/embeddings` plus deterministic offline hash embedder for tests.
- [ ] Async `Source Ingestion Worker` parsing PDFs, Markdown folders, and codebases into semantic chunks, writing `vault/sources/*.md`, and populating `sqlite-vec`.
- [ ] CLI commands `intersect ingest <path>` and `intersect start "topic" --source <path>`.
- [ ] `ExcerptInterrogationSurface` wired end-to-end across daemon, CLI, and Rune UI.
- [ ] Verification: end-to-end test ingests a local repo and PDF, deletes `.intersect-index.sqlite`, rebuilds `sqlite-vec` cleanly, generates a grounded DAG, and completes an `ExcerptInterrogationSurface` turn with verified citations.
