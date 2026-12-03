# Intersect roadmap (M1 to M6)

Intersect is a local-first, CLI-first Socratic deep-study engine written in Rust (edition 2024). All pedagogical control flow lives in deterministic Rust code.

See [prd.md](prd.md) for the complete product and technical specification, [decisions.md](decisions.md) for settled architecture choices, and [milestones.md](milestones.md) for the active implementation checklist.

## Non-negotiable invariants

1. **Deterministic control flow.** `intersect-engine` owns phase transitions, mastery promotion gates, spaced-repetition schedules, and escape hatches. LLMs generate prompts, micro-scaffolds, and structured verdicts, and cannot directly mutate mastery levels.
2. **CLI and UI are equal clients.** Every action passes through one typed `Command` and `DomainEvent` model. Every session playable in Rune is playable and testable headlessly via the CLI.
3. **Semantic UI API.** The engine updates workspaces through coarse-grained semantic surface descriptors, never low-level layout coordinates.
4. **Canonical vault truth and single authority.** `vault/subskills/*.md` owns durable mastery, prerequisites, and notes. `vault/sessions/<id>.events.jsonl` owns append-only in-session control flow and replay. `.intersect-index.sqlite` is strictly derived and rebuildable without data loss.
5. **Single-focus active recall.** Workspaces render the single active pedagogical surface dictated by engine state.

## Crate boundaries

- `intersect-domain`: Pure domain types, validated IDs, DAG validation, Semantic Surface contracts, Commands, Events, Effects. Zero I/O.
- `intersect-engine`: Pure event-sourced reducer, outcome-based replay, mastery gates, structural prompt/field validation, FSRS-5 and FIRe scheduling, session pacer. Depends on `intersect-domain`.
- `intersect-memory`: Obsidian-compatible Markdown vault, crash-tolerant versioned `.events.jsonl`, per-session lockfiles, startup reconciliation, rebuildable SQLite (`FTS5`, later `sqlite-vec`), file watcher. Depends on `intersect-domain`.
- `intersect-agents`: `LlmProvider` trait (AI CLI harnesses `opencode-cli`, `agy`, `claude-code`, `codex` + cloud HTTP providers `anthropic`, `openai`, `opencode`, `openrouter`), cacheable prompt assembly, structured role adapters, async background workers. Depends on `intersect-domain`, `intersect-memory`.
- `intersect-exec`: Sandboxed evaluators (`Evaluator` + `IsolationBackend`) for Rust, Python, SQLite SQL, and math. Depends on `intersect-domain`.
- `intersect-daemon`: Local runtime exposing JSON-RPC 2.0 + event stream over Unix socket, Named Pipe, and `--stdio`, plus `--mcp`. Depends on all core crates.
- `intersect-cli`: Thin CLI supporting interactive terminal study and `--json` scripted control. Depends on `intersect-domain`, `intersect-daemon` (in-process runtime in M1/M2).
- `intersect-ui-rune`: Native GPU client pinned to `anomalyco/rune` (`dev` rev). Pure `fn view(state, cx)` with zero pedagogical logic. Depends on `intersect-domain`.

## Milestones

| Milestone | Status | Scope | Exit criteria |
| :--- | :--- | :--- | :--- |
| **M1: Domain, vault, engine core, and headless CLI** | **Done** | `intersect-domain`, `intersect-engine`, `intersect-memory` (Markdown + `.events.jsonl` + lockfiles + reconciliation + SQLite/`FTS5`), `intersect-agents` (mock + CLI harnesses + cloud HTTP + Tutor/Architect), `intersect-cli` (in-process interactive + `--json` / `--mock`). | Unit and property tests prove all structural invariants, replay determinism, crash reconciliation, non-destructive shared-subskill merge, and full SQLite rebuild. Live CLI harness smoke test passes. |
| **M2: FIRe, FSRS, session pacer, and belief memory** | **Done** | Pure-Rust FSRS-5, weighted DAG FIRe downward credit and upward prerequisite verification, 4-stage pacer (Cold Recall, Frontier Climb, Compressed Synthesis, Debrief), stealth `SurpriseReview`, `intersect review [--quick]`, `intersect capture`, async Memory and Belief Extractor, Exercise Author (`FlawSpotterSurface`), `notify` Obsidian watcher. | Simulated multi-week replay confirms FIRe implicit credit reduces review load, failures verify and demote prerequisites, surprise reviews preserve focus banners, and Obsidian edits sync cleanly. |
| **M3: Local daemon and semantic UI API** | Pending | `intersect-daemon` JSON-RPC 2.0 + event stream (`StatePatch`, `UiSurfaceChanged`) on Unix socket, Named Pipe, `--stdio`. All 7 Semantic Surfaces. Thin `intersect-cli` client + `intersect ui inspect` / `intersect ui dispatch`. | Two concurrent clients observe synchronized live state and drive every surface via `--json` commands. |
| **M4: Native Rune desktop client** | Pending | `intersect-ui-rune` pinned to `anomalyco/rune` (`dev` rev) + `[patch.crates-io]`. Pure view rendering PromptAndReason, FlawSpotter, TeachBack, SkillMap, SessionDebrief with keyboard shortcuts. | Full deep-study session runs natively in Rune with zero business logic in UI; external CLI dispatch switches surfaces live. |
| **M5: Sandboxed evaluators and MCP handoff** | Pending | `intersect-exec` (Rust, Python, SQLite SQL, math evaluators; process isolation + `sandbox-exec` behind `IsolationBackend`), pre-tutor execution on `SandboxExerciseSurface`, `intersect-daemon --mcp` (`get_knowledge_frontier`, `log_misconception`, `queue_study_item`, `open_surface`). | Failing then passing code/SQL exercise feeds real output to tutor; external MCP client queues study item and logs misconception to vault. |
| **M6: Source ingestion and excerpt interrogation** | Pending | `sqlite-vec` chunk index (rebuildable from `vault/sources/`), cloud `/v1/embeddings` `Embedder` trait + test embedder, async PDF/Markdown/repo ingestion worker, `intersect ingest`, `intersect start --source`, `ExcerptInterrogationSurface`. | Ingest repo and PDF, rebuild `sqlite-vec` after deleting SQLite, generate grounded DAG, complete `ExcerptInterrogationSurface` turn with verified citations. |
