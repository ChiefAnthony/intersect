# Milestone 6 implementation plan

This plan covers Milestone 6 from [milestones.md](milestones.md). It delivers a rebuildable `sqlite-vec` chunk index in `intersect-memory`, an async `Embedder` trait with OpenAI-compatible `/v1/embeddings` and a deterministic offline hash embedder in `intersect-agents`, a single-writer `SourceIngestionWorker` for PDFs, Markdown folders, and codebases in `intersect-daemon`, the CLI commands `intersect ingest <path>` and `intersect start "topic" --source <path>`, and `ExcerptInterrogationSurface` wired end to end across the engine, daemon, CLI, and Rune desktop client.

## Grounding

### Current behavior

Milestones 1 through 5 are merged on `master` at commit `625b56a`. Branch `ui/design-system` (`27fba35`) is already an ancestor of `master`, so `apps/intersect-ui-rune` is no longer frozen in a separate worktree.

- `crates/intersect-domain/src/ids.rs` defines `SourceId`, and `crates/intersect-domain/src/surface.rs` defines `SemanticSurface::ExcerptInterrogationSurface` (`source_id`, `citation`, `excerpt_markdown`, `highlighted_anchor`, `question`) and `UserSubmission::ExcerptInterrogation` (`reasoning_scratchpad`, `final_answer`, `confidence_pct`).
- `crates/intersect-memory/src/vault/mod.rs` already defines `VaultStore::sources_dir` and creates `vault/sources/` in `VaultStore::ensure_layout`, but has no source frontmatter schema, read/write helpers, or `SourceNotFound` error.
- `crates/intersect-memory/src/config.rs` already defines `RoleModels.ingestion`, but `Core::override_models` in `crates/intersect-daemon/src/core.rs` omits it and `VaultConfig` has no embedding settings.
- `crates/intersect-memory/src/index.rs` is at `INDEX_SCHEMA_VERSION = 2` with relational tables and `vault_fts` (`FTS5`), and no `sources`, `source_chunks`, or `sqlite-vec` virtual table. `crates/intersect-memory/src/watcher.rs` ignores `vault/sources/*.md`.
- `crates/intersect-agents/src/provider.rs` implements `OpenAiCompatibleClient` for `/chat/completions`, with no `/embeddings` client or `Embedder` trait. `CurriculumArchitect::map_curriculum` accepts no source excerpts, `ExerciseAuthor` authors only `FlawSpotterArtifact` and `SandboxExerciseArtifact`, and `TutorPromptParams` has no excerpt context field.
- `crates/intersect-engine/src/state.rs` and `crates/intersect-engine/src/reducer/mod.rs` accept `UserSubmission::ExcerptInterrogation` via the default `SubmitAnswer` arm, but never schedule, store, validate, or emit `ExcerptInterrogationSurface`. `pacer::flaw_spotter_due` does not enforce `AUTHORED_SURFACE_COOLDOWN` against `turns_since_sandbox`.
- `crates/intersect-daemon/src/core.rs` omits `ExcerptInterrogationSurface` in `Core::view_question`, so belief extraction would receive an empty question string.
- `crates/intersect-cli/src/main.rs` has no `Commands::Ingest` subcommand and no `--source` flag on `Commands::Start`. `crates/intersect-cli/src/render.rs` falls through to raw JSON for `ExcerptInterrogationSurface`, and `run_interactive_loop` routes it to `prompt_step`, which submits `UserSubmission::PromptAndReason` instead of `UserSubmission::ExcerptInterrogation`.
- `apps/intersect-ui-rune/src/surfaces/excerpt_interrogation.rs`, `apps/intersect-ui-rune/src/app.rs`, `apps/intersect-ui-rune/src/shortcuts.rs`, and `apps/intersect-ui-rune/tests/live_daemon.rs` already render and submit `ExcerptInterrogationSurface`. The Study Desk launcher in `apps/intersect-ui-rune/src/surfaces/launcher.rs` has no source list or source attachment control.

### Target behavior

1. `intersect-memory` persists canonical source records under `vault/sources/<source-id>.md`, deterministically chunks local PDFs, Markdown directories, and codebases with exact citations (`path:start-end`, `path#heading`, or `file.pdf p.N`), registers `sqlite-vec` per `SqliteIndex` connection, stores `sources`, `source_chunks`, and `source_chunk_vecs` (`vec0`), syncs `vault/sources/*.md` in `VaultWatcher`, and rebuilds the SQLite and vector index cleanly after `.intersect-index.sqlite` is deleted.
2. `intersect-agents` exposes an async `Embedder` trait with `OpenAiCompatibleEmbedder` (cloud `/v1/embeddings`) and `HashEmbedder` (deterministic offline feature-hashing embedder), grounds `CurriculumArchitect::map_curriculum` on retrieved source chunks, adds `ExerciseAuthor::author_excerpt_interrogation_with_feedback` with Rust-verified citations and anchors, and injects excerpt grading context only into `TutorPromptParams`'s dynamic tail so the static prompt prefix stays byte-identical.
3. `intersect-engine` tracks session `source_ids` and `pending_excerpt`, schedules `ExcerptInterrogationSurface` during `FrontierClimb` only when a session has attached sources, enforces `AUTHORED_SURFACE_COOLDOWN` symmetrically across `FlawSpotter`, `SandboxExercise`, and `ExcerptInterrogation`, validates excerpt structure and single-question compliance, and never places `grounding_rubric` in `ActiveWorkspaceView`.
4. `intersect-daemon` runs a single-writer `SourceIngestionWorker` (matching `BeliefWorker`'s shutdown drain pattern), serves additive `ingest_source` and `list_sources` RPCs plus optional `source_ids` on `start_track`, grounds curriculum generation and excerpt authoring on `sqlite-vec` retrieval, and grades `UserSubmission::ExcerptInterrogation` with the authoritative excerpt context.
5. `intersect-cli` adds `intersect ingest <path>` and `intersect start "topic" --source <path>`, updates `intersect vault rebuild` to backfill cloud vectors when configured, renders `ExcerptInterrogationSurface` cleanly, and submits `UserSubmission::ExcerptInterrogation` interactively.
6. `apps/intersect-ui-rune` updates `StartTrackParams` call sites, shows ingested sources on the Study Desk launcher so new tracks can attach them, and proves `ExcerptInterrogationSurface` end to end in `apps/intersect-ui-rune/tests/live_daemon.rs`.

### Scope and constraints

1. **Preserve all 5 PRD invariants.** Rust owns citation verification, anchor matching, single-question validation, and surface scheduling. The LLM cannot fabricate a file path, page number, or rewritten quote.
2. **Keep `SemanticSurface::ExcerptInterrogationSurface` frozen.** `apps/intersect-ui-rune/src/surfaces/mod.rs` destructures all 5 fields (`source_id`, `citation`, `excerpt_markdown`, `highlighted_anchor`, `question`) without `..`. Reuse those exact fields; keep hidden grading data (`grounding_rubric`) in `ExcerptInterrogationArtifact` and session events only.
3. **Keep protocol v1 additive and event logs backward-compatible.** Every new field on `StartTrackParams`, `Command::StartTrack`, `DomainEvent::SessionStarted`, `Effect::GenerateCurriculum`, `Topic`, and `MappedCurriculum` must use `#[serde(default, skip_serializing_if = ...)]`. Existing logs (`crates/intersect-memory/tests/fixtures/m1_session.events.jsonl`) and golden protocol fixtures must keep loading unchanged.
4. **Isolate `sqlite-vec` from `intersect-exec`.** `crates/intersect-exec/src/sql.rs` runs in the same daemon process and allows scalar SQL functions in `authorize_sql`. Initialize `sqlite-vec` per connection inside `SqliteIndex` rather than process-wide `sqlite3_auto_extension` so sandboxed SQLite connections never load `sqlite-vec` functions.
5. **Introduce enum variants only with their handlers.** Add new `DomainEvent`, `RuntimeEvent`, and `Effect` variants in Wave 3 alongside their engine and daemon handlers so every wave passes `cargo clippy --workspace --all-targets -- -D warnings` with no placeholder arms.
6. **UI gated on explicit confirmation.** Do not edit any file inside `apps/intersect-ui-rune/` during Waves 0 through 4a. Keep `StartTrackParams` frozen on its 4 existing fields during Waves 0 through 4a and parse `start_track` on the daemon side via `StartTrackWithSourcesParams` (`#[serde(flatten)] base: StartTrackParams` plus `#[serde(default, skip_serializing_if = "Vec::is_empty")] source_ids: Vec<SourceId>`), which uses the exact same canonical JSON wire shape. Pause after Wave 4a passes full verification and get user confirmation before running Wave 4b (Rune UI Study Desk source chips, M5 `Run Tests` banner/confidence polish from [m5-plan.md](m5-plan.md), collapsing `StartTrackWithSourcesParams` into `StartTrackParams`, and the Rune UI M6 live daemon test). Carry-forward items outside that list (M4 `ConfirmIntent { mastery_track: false }`, live remote-provider authored-surface runs, and standalone review pause/resume) remain out of scope.

### Baseline

Measured on `master` at commit `625b56a`:

- Root workspace: `cargo fmt --all --check` passed; `cargo clippy --workspace --all-targets -- -D warnings` passed with 0 warnings.
- Non-socket workspace suites passed: `intersect-domain`, `intersect-engine`, `intersect-memory`, `intersect-protocol`, `intersect-agents`, `intersect-exec`, `intersect-daemon` (`sandbox_runtime_tests`, `mcp_tests`, `session_manager_tests`: 12 passed), and `intersect-cli` (`attribution_repair_tests`: 1 passed; `cli_e2e_tests`: 8 passed; `daemon_cli_tests`: 3 non-socket passed).
- Five Unix-socket tests in `crates/intersect-cli/tests/daemon_cli_tests.rs` failed inside this agent sandbox because socket binding is restricted (the same environment behavior recorded in [m5-plan.md](m5-plan.md)).
- Rune UI workspace (`apps/intersect-ui-rune`): `cargo fmt --check` passed; `cargo clippy --all-targets -- -D warnings` passed with 0 warnings; `cargo test --lib` passed (83 passed, 0 failed).
- Run `scripts/check-all.sh` on the host outside the socket-restricted sandbox at each wave boundary and before closing Milestone 6.

## Settled design defaults

These defaults govern implementation unless changed before Wave 0 starts.

1. **Offline vs cloud embedding fail-fast rule.** Add an optional `[embeddings]` section to `VaultConfig` (`provider`, `model`, `dimensions`), defaulting to unset (`provider: ""`). `EmbedderRegistry::resolve` fails fast with an actionable error when no embedding provider and API key are configured, unless the caller explicitly opts into offline deterministic hashing via `--embedder hash`, `--mock`, or `[embeddings] provider = "hash"` in `vault/config.toml`. When an `OpenAiCompatible` provider is configured in `[embeddings]` and its API key env var is set, `EmbedderRegistry` builds `OpenAiCompatibleEmbedder` targeting `{base_url}/embeddings`.
2. **Authoritative citation stamping.** When authoring an `ExcerptInterrogationArtifact`, Rust retrieves top-K `SourceChunk`s from `SqliteIndex` first. The Exercise Author picks a `chunk_index` from that candidate list and writes `highlighted_anchor`, `question`, and `grounding_rubric`. Rust stamps `source_id`, `citation`, and `excerpt_markdown` directly from the authoritative `SourceChunk`, then validates that `highlighted_anchor` occurs verbatim (whitespace-normalized, matching `apps/intersect-ui-rune/src/surfaces/excerpt_interrogation.rs::find_anchor`) inside `excerpt_markdown` and that `question` passes `validate_single_question`.
3. **Pure-Rust PDF extraction.** Use pure-Rust `pdf-extract` (page-by-page extraction) behind an internal extractor function in `crates/intersect-memory/src/chunker.rs` so builds and CI stay free of external C/C++ shared libraries. Reject unreadable or zero-text (scanned/image-only) PDFs with a clear `SourceError`.
4. **Canonical vault truth vs derived index.** `vault/sources/<source-id>.md` stores source metadata (`id`, `title`, `kind`, `origin_path`, `content_hash`, `ingested_at`, `chunk_count`, `topics`) plus a human-readable summary and file/section outline. Raw chunk rows and float vectors live strictly in `.intersect-index.sqlite` and rebuild from `vault/sources/*.md` plus `origin_path`. Missing external `origin_path` files during rebuild emit a non-fatal warning rather than blocking the vault.
5. **Idempotent source ingestion.** Deterministic `SourceId` is derived from the canonicalized `origin_path` (slugified basename plus short FNV-1a suffix, overridable via `--id`). Re-ingesting an unchanged path (`content_hash` match and vectors present) is a fast no-op; re-ingesting modified content atomically updates `vault/sources/<id>.md` and replaces its `source_chunks` and `source_chunk_vecs` in one SQLite transaction.
6. **Zero impact on unsourced sessions.** `ExcerptInterrogationSurface` is scheduled only when `SessionState.source_ids` is non-empty. Sessions started without `--source` keep existing M1 through M5 turn sequences unchanged.

## Data shapes and boundaries

### Domain (`crates/intersect-domain`)

Add `crates/intersect-domain/src/source.rs` and re-export from `crates/intersect-domain/src/lib.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Pdf,
    Markdown,
    Codebase,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceRecord {
    pub id: SourceId,
    pub title: String,
    pub kind: SourceKind,
    pub origin_path: String,
    pub content_hash: String,
    pub ingested_at: DateTime<Utc>,
    pub chunk_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<TopicId>,
    #[serde(default)]
    pub summary_markdown: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceChunk {
    pub source_id: SourceId,
    pub chunk_index: u32,
    pub citation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    pub content: String,
    pub content_hash: String,
}
```

Add in `crates/intersect-domain/src/surface.rs`:

```rust
/// Engine-held excerpt interrogation item including the hidden grading rubric.
/// `grounding_rubric` stays in session events and state, never in `ActiveWorkspaceView`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExcerptInterrogationArtifact {
    pub source_id: SourceId,
    pub chunk_index: u32,
    pub citation: String,
    pub excerpt_markdown: String,
    pub highlighted_anchor: String,
    pub question: String,
    pub grounding_rubric: String,
}
```

Add `validate_excerpt_artifact_structure(artifact: &ExcerptInterrogationArtifact) -> Result<(), String>` (verifying non-empty `citation`, `excerpt_markdown`, `highlighted_anchor`, `question`, `grounding_rubric`, and whitespace-normalized containment of `highlighted_anchor` in `excerpt_markdown`) and `validate_excerpt_against_chunk(artifact: &ExcerptInterrogationArtifact, chunk: &SourceChunk) -> Result<(), String>` (verifying exact `source_id`, `chunk_index`, and `citation` match against the authoritative chunk).

Add `hash_embed(text: &str, dims: usize) -> Vec<f32>` (pure deterministic signed feature hashing over lowercased word unigrams, word bigrams, and character trigrams, L2-normalized, zero I/O) and `pub const HASH_EMBEDDING_DIMS: usize = 256;` in `crates/intersect-domain/src/source.rs` so both `intersect-memory` and `intersect-agents` share one canonical offline embedder without duplicating code or coupling Wave 1 and Wave 2.

Add `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub sources: Vec<SourceId>` to `Topic` (`crates/intersect-domain/src/skill.rs`) and `MappedCurriculum` (`crates/intersect-domain/src/protocol.rs`).

Add these append-only fields and variants in `crates/intersect-domain/src/protocol.rs` in Wave 3 (together with their engine and daemon handlers):

- `#[serde(default, skip_serializing_if = "Vec::is_empty")] source_ids: Vec<SourceId>` on `Command::StartTrack`, `DomainEvent::SessionStarted`, and `Effect::GenerateCurriculum`.
- `DomainEvent::ExcerptInterrogationPresented { artifact: ExcerptInterrogationArtifact, view: ActiveWorkspaceView }`.
- `RuntimeEvent::ExcerptInterrogationAuthored { artifact: ExcerptInterrogationArtifact }`.
- `Effect::AuthorExcerptInterrogation { subskill_id: SubskillId, source_ids: Vec<SourceId>, difficulty: DifficultyBias }`.

### Memory and `sqlite-vec` (`crates/intersect-memory`)

- Add `EmbeddingConfig` (`provider: String`, `model: String`, `dimensions: usize`, defaulting to unset `provider: ""`, `model: ""`, `dimensions: 0`) with `#[serde(default)]` on `VaultConfig` in `crates/intersect-memory/src/config.rs`.
- Add `crates/intersect-memory/src/vault/sources.rs` with `source_id_for`, `source_path`, `save_source` (atomic write under `VaultWriteLock`), `load_source`, `list_sources`, and `link_source_topic`. Update `TopicFrontmatter` in `vault/mod.rs` to serialize/deserialize `sources: Vec<String>` as `[[source-id]]` wikilinks.
- Add `crates/intersect-memory/src/vec_ext.rs` confining the one `unsafe` FFI call that initializes `sqlite-vec` per `rusqlite::Connection` (`sqlite3_vec_init` on that connection handle only). Verify in a test that an unrelated `rusqlite::Connection::open_in_memory()` does not have `vec0` loaded unless initialized.
- Add `crates/intersect-memory/src/chunker.rs`:
  - `chunk_source_path(source_id: &SourceId, path: &Path) -> Result<ChunkedSource, SourceError>` detecting `SourceKind`: `.pdf` maps to `Pdf`, a directory with code files maps to `Codebase`, a directory of `.md` files maps to `Markdown`, and a single file maps to `File`.
  - PDF chunking: extract per-page text with `pdf-extract`, split long pages on paragraph boundaries (~1200 chars), cite as `<filename> p.<page>`.
  - Markdown chunking: split on `#`/`##`/`###` headings with 1-based line ranges, cite as `<relpath>:<start>-<end> (# <heading>)`.
  - Codebase chunking: walk directory skipping `.git`, `target`, `node_modules`, `dist`, `build`, hidden directories, binary files, and files above 512 KiB; split cleanly on blank-line or declaration boundaries (~60 lines / ~1600 chars) with 1-based line ranges, cite as `<relpath>:<start>-<end>`, and wrap code snippets in fenced Markdown blocks when building `excerpt_markdown`.
  - Reuse `intersect_domain::hash_embed` for offline vector rebuilds when `config.embeddings.provider == "hash"`.
- Bump `INDEX_SCHEMA_VERSION` from `2` to `3` in `crates/intersect-memory/src/index.rs`:
  - Add tables `sources`, `source_topics`, `source_chunks`, and `vec0` virtual table `source_chunk_vecs(chunk_id INTEGER PRIMARY KEY, embedding float[D] distance_metric=cosine)`.
  - Record `embedding_dims` and `embedding_model` in `meta`.
  - Add `upsert_source_with_chunks`, `upsert_chunk_embeddings`, `delete_source`, `chunks_missing_embeddings`, `search_source_chunks_vec(query_vec, source_ids, limit)`, `search_source_chunks_fts(query, source_ids, limit)`, and `list_source_chunks(source_id, limit)`.
  - During synchronous `rebuild_from_vault`: load `vault/sources/*.md`, re-chunk existing `origin_path`s (logging non-fatal warnings for missing paths), populate `sources`, `source_topics`, `source_chunks`, and `vault_fts`, and when `config.embeddings.provider == "hash"`, synchronously populate `source_chunk_vecs` via `hash_embed`.
- Update `crates/intersect-memory/src/watcher.rs`: add `SyncKind::Source` watching `vault/sources/*.md` so external Obsidian edits or deletions sync `sources`, `source_chunks`, and `source_chunk_vecs`.

### Agents and embeddings (`crates/intersect-agents`)

- Add `crates/intersect-agents/src/embedder.rs`:
  - `Embedder` async trait (`model_id`, `dimensions`, `embed_batch`).
  - `HashEmbedder` delegating to `intersect_memory::hash_embed`.
  - `OpenAiCompatibleEmbedder` calling `POST {base_url}/embeddings` via `reqwest::Client`, batching inputs (max 64 per request), validating response dimensions, and sorting by response `index`.
  - `EmbedderRegistry::resolve(&VaultConfig, mock: bool)` returning `Arc<dyn Embedder>`.
- Update `crates/intersect-agents/src/prompt.rs`, `roles.rs`, and `provider.rs`:
  - `CurriculumArchitect::map_curriculum` accepts `source_excerpts: &[SourceChunk]`, appending a bounded `SOURCE_EXCERPTS` block to the architect prompt when non-empty. `MockLlmProvider` incorporates the provided source excerpt terms into generated subskill titles and `initial_notes` when `SOURCE_EXCERPTS` is present.
  - `ExerciseAuthor::author_excerpt_interrogation_with_feedback` sends `ROLE=excerpt_author` with candidate `SourceChunk`s, parses `{ chunk_index, highlighted_anchor, question, grounding_rubric }`, stamps `source_id`, `citation`, and `excerpt_markdown` from the matched candidate chunk, and returns `ExcerptInterrogationArtifact`. `MockLlmProvider` returns a valid response anchored on a verbatim phrase from candidate chunk 0.
  - `TutorPromptParams` gains `excerpt_context: Option<&'a ExcerptInterrogationArtifact>`, rendered strictly in the dynamic tail (`EXCERPT_CONTEXT=...`) only when grading `UserSubmission::ExcerptInterrogation`.

### Engine (`crates/intersect-engine`)

- Add `source_ids: Vec<SourceId>` and `pending_excerpt: Option<ExcerptInterrogationArtifact>` to `SessionState`, and `turns_since_excerpt: u8` to `PacerState` (`crates/intersect-engine/src/state.rs`).
- Clear `pending_excerpt` on `TutorTurnCommitted` and `StudyBlockStarted`. Tick `turns_since_excerpt` in `tick_pacer` during `FrontierClimb` and reset to `0` on `ExcerptInterrogationPresented`.
- In `crates/intersect-engine/src/pacer.rs`:
  - Add `EXCERPT_INTERROGATION_MIN_TURNS: u8 = 3` and `excerpt_interrogation_due(has_sources, focus_level, turns_since_excerpt, turns_since_flaw_spotter, turns_since_sandbox)`.
  - Update `flaw_spotter_due` and `sandbox_exercise_due` so every authored surface checks `AUTHORED_SURFACE_COOLDOWN` against the other two authored surfaces.
- In `crates/intersect-engine/src/reducer/deep_study.rs`:
  - In `finish_frontier_turn`, when `settled && next_mode == TurnMode::Normal`, check `!start_surprise_review`, then `!schedule_excerpt_interrogation`, then `!schedule_flaw_spotter`, and finally `schedule_sandbox_exercise`.
- In `crates/intersect-engine/src/reducer/mod.rs`:
  - Handle `RuntimeEvent::ExcerptInterrogationAuthored { artifact }`: guard `DeepStudySession` + `FrontierClimb` + `!surprise` + `!pending_submission` + `!awaiting_tutor_turn` + `!awaiting_sandbox_check`, run `validate_excerpt_artifact_structure` and `validate_single_question(&artifact.question)`, emit `DomainEvent::ExcerptInterrogationPresented` projecting `SemanticSurface::ExcerptInterrogationSurface` (without `grounding_rubric`), and emit `Effect::UpdateUiSurface`.

### Daemon and additive protocol (`crates/intersect-protocol`, `crates/intersect-daemon`)

Record all new protocol fields and methods under "Changes since freeze" in [daemon-protocol.md](daemon-protocol.md):

- `StartTrackWithSourcesParams`: wraps `#[serde(flatten)] pub base: StartTrackParams` with `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub source_ids: Vec<SourceId>` so the wire JSON stays canonical while `apps/intersect-ui-rune` compiles untouched until Wave 4b confirmation.
- `ingest_source` accepts `IngestSourceParams { path: String, source_id: Option<SourceId>, title: Option<String>, embedder: Option<String> }` and returns `IngestSourceResult { source: SourceSummary, chunk_count: usize, reused_existing: bool }`.
- `list_sources` accepts `ListParams` and returns `ListSourcesResult { sources: Vec<SourceSummary> }`.
- Add `SourceIngestionWorker` in `crates/intersect-daemon/src/ingestion.rs`, owned by `DaemonInner` alongside `BeliefWorker` and `WatcherHandle`, drained on shutdown with `DRAIN_TIMEOUT`.
- Update `Core` (`crates/intersect-daemon/src/core.rs`) to hold `Arc<dyn Embedder>`, override `config.models.ingestion` in `Core::override_models`, return `question` for `ExcerptInterrogationSurface` in `Core::view_question`, and pass `pending_excerpt` into `TutorPromptParams.excerpt_context`.
- Update `SessionRuntime::drain_effects` (`crates/intersect-daemon/src/runtime.rs`) to retrieve source chunks for `Effect::GenerateCurriculum` (when `source_ids` is non-empty), link `source_ids` on the merged topic and sources, and handle `Effect::AuthorExcerptInterrogation` with `sqlite-vec` retrieval (falling back to FTS5 if needed) and bounded 2-retry validation against the authoritative `SourceChunk`.

## Waves

Run every wave from a clean base. Do not start a wave while the previous wave's verification command is red.

| Wave | Name | Owns | Depends on |
| :--- | :--- | :--- | :--- |
| 0 | Source domain types, `hash_embed`, config, and additive protocol (zero UI edits) | `crates/intersect-domain/src/{source,surface,skill,protocol,lib}.rs`, `crates/intersect-domain/tests/*`, `crates/intersect-memory/src/config.rs`, `crates/intersect-protocol/src/{lib,wire}.rs`, `crates/intersect-protocol/tests/*`, `docs/daemon-protocol.md` | None |
| 1 | Vault sources, PDF/Markdown/code chunker, and rebuildable `sqlite-vec` index | `Cargo.toml`, `crates/intersect-memory/Cargo.toml`, `crates/intersect-memory/src/{lib,vec_ext,chunker,index,watcher,vault/mod,vault/sources}.rs`, `crates/intersect-memory/tests/*` | Wave 0 |
| 2 | `Embedder` trait (fail-fast), grounded architect, excerpt author, and tutor dynamic tail | `crates/intersect-agents/src/{lib,embedder,provider,prompt,roles}.rs`, `crates/intersect-agents/tests/*` | Wave 0 |
| 3 | Engine excerpt lifecycle, `SourceIngestionWorker`, and daemon RPCs | `crates/intersect-domain/src/protocol.rs`, `crates/intersect-engine/src/{state,pacer,reducer/mod,reducer/deep_study}.rs`, `crates/intersect-engine/tests/*`, `crates/intersect-daemon/src/{lib,ingestion,core,runtime,session,rpc}.rs`, `crates/intersect-daemon/tests/*` | Waves 1 and 2 |
| 4a | CLI commands (`ingest`, `start --source`, `--embedder`), excerpt loop, and backend e2e (zero UI edits) | `crates/intersect-cli/src/{client,render,input,main}.rs`, `crates/intersect-cli/tests/*`, `docs/{milestones,roadmap,decisions,daemon-protocol}.md` | Wave 3 |
| 4b | Rune UI Study Desk sources, M5 `Run Tests` polish, `StartTrackParams` collapse, and UI live test (gated on user confirmation) | `crates/intersect-protocol/src/wire.rs`, `apps/intersect-ui-rune/src/{app,lib,transport/mod,transport/daemon_rpc,transport/fixture,surfaces/launcher}.rs`, `apps/intersect-ui-rune/tests/{stub_daemon,live_daemon}.rs`, `docs/{milestones,ui-rune-notes}.md` | Wave 4a + user confirmation |

### Wave 0. Source domain types, `hash_embed`, config, and additive protocol (zero UI edits)

1. **Outcome.** All Milestone 6 value types, `hash_embed`, `EmbeddingConfig`, `Topic.sources`, `MappedCurriculum.sources`, and additive wire types (`ingest_source`, `list_sources`, `StartTrackWithSourcesParams`) compile and round-trip through serde across both workspaces with zero edits inside `apps/intersect-ui-rune/` and no unhandled enum variants.
2. **Owned files.** `crates/intersect-domain/src/{source,surface,skill,protocol,lib}.rs`, `crates/intersect-domain/tests/*`, `crates/intersect-memory/src/config.rs`, `crates/intersect-protocol/src/{lib,wire}.rs`, `crates/intersect-protocol/tests/*`, and `docs/daemon-protocol.md` (plus updating any existing `Topic` or `MappedCurriculum` struct literals in `crates/*`).
3. **Dependencies.** None.
4. **Smallest safe unit.** Add `SourceKind`, `SourceRecord`, `SourceChunk`, `HASH_EMBEDDING_DIMS`, `hash_embed`, `ExcerptInterrogationArtifact`, `validate_excerpt_artifact_structure`, `validate_excerpt_against_chunk`, `EmbeddingConfig`, `Topic.sources`, `MappedCurriculum.sources`, and the additive protocol structs (`SourceSummary`, `IngestSourceParams`, `IngestSourceResult`, `ListSourcesResult`, `StartTrackWithSourcesParams`) plus golden JSON fixtures. Keep `StartTrackParams` unchanged on its 4 existing fields so `apps/intersect-ui-rune` compiles untouched. Leave `DomainEvent`, `RuntimeEvent`, `Command`, and `Effect` variants for Wave 3.
5. **Verification.**
   - `cargo fmt --all --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p intersect-domain -p intersect-memory -p intersect-protocol`
   - `(cd apps/intersect-ui-rune && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --lib)`
6. **Stop condition.** Stop if `crates/intersect-memory/tests/golden_fixture_tests.rs` fails on `m1_session.events.jsonl`, if any existing protocol golden fixture changes shape, or if `apps/intersect-ui-rune` fails clippy or unit tests.

### Wave 1. Vault sources, PDF/Markdown/code chunker, and rebuildable `sqlite-vec` index

1. **Outcome.** `intersect-memory` writes and reads `vault/sources/*.md`, chunks local PDFs, Markdown folders, and codebases with exact citations, runs `sqlite-vec` vector similarity queries per `SqliteIndex` connection without exposing `sqlite-vec` to `intersect-exec`, syncs `vault/sources/*.md` via `VaultWatcher`, and rebuilds `sqlite-vec` cleanly after `.intersect-index.sqlite` is deleted.
2. **Owned files.** Root `Cargo.toml` (add `sqlite-vec` and `pdf-extract` workspace deps), `crates/intersect-memory/Cargo.toml`, `crates/intersect-memory/src/{lib,vec_ext,chunker,index,watcher,vault/mod,vault/sources}.rs`, and `crates/intersect-memory/tests/*`.
3. **Dependencies.** Wave 0.
4. **Smallest safe unit.**
   - Confine `sqlite-vec` initialization inside `vec_ext.rs` on `SqliteIndex`'s connection handle only.
   - Implement `vault/sources.rs` and `TopicFrontmatter.sources` wikilink round-tripping.
   - Implement `chunker.rs` (PDF, Markdown, codebase, single file) and `hash_embed`.
   - Bump `INDEX_SCHEMA_VERSION` to `3`, create `sources`, `source_topics`, `source_chunks`, and `source_chunk_vecs` (`vec0`), add vector and FTS chunk search, and rebuild from `vault/sources/*.md` plus `origin_path`.
   - Add `SyncKind::Source` to `watcher.rs`.
5. **Verification.**
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p intersect-memory -p intersect-exec`
   - Tests prove: ingesting a real multi-page PDF fixture and a multi-file Rust/Markdown repo fixture yields exact citations (`file.pdf p.N`, `src/lib.rs:start-end`, `notes.md:start-end (# Heading)`), `search_source_chunks_vec` returns top matching chunks filtered by `source_ids`, deleting `.intersect-index.sqlite` and calling `SqliteIndex::open_or_rebuild` restores identical chunk counts and vector search results, deleting an external `origin_path` produces a non-fatal warning during rebuild instead of crashing, `VaultWatcher` syncs `vault/sources/*.md` edits and deletions, and an unrelated `rusqlite::Connection::open_in_memory()` (plus `SqlEvaluator` adversarial tests) cannot call `vec0` or `vec_version()`.
6. **Stop condition.** Stop if `sqlite-vec` fails to compile or link against `rusqlite 0.35`, if `sqlite-vec` leaks into `SqlEvaluator`'s in-memory SQLite connections, or if deleting `.intersect-index.sqlite` loses source chunks or breaks vector queries.

### Wave 2. `Embedder` trait (fail-fast), grounded architect, excerpt author, and tutor dynamic tail

1. **Outcome.** `intersect-agents` embeds batches via OpenAI-compatible `/v1/embeddings` or explicit offline `HashEmbedder`, fails fast when no embedding provider or API key is configured, grounds curriculum mapping on source chunks, authors verified `ExcerptInterrogationArtifact`s stamped from authoritative `SourceChunk`s, and keeps `EXCERPT_CONTEXT` out of the tutor's static cacheable prefix.
2. **Owned files.** `crates/intersect-agents/src/{lib,embedder,provider,prompt,roles}.rs` and `crates/intersect-agents/tests/*`.
3. **Dependencies.** Wave 0 (runs in parallel with Wave 1 on disjoint crates).
4. **Smallest safe unit.**
   - Implement `Embedder`, `HashEmbedder` (wrapping `intersect_domain::hash_embed`), `OpenAiCompatibleEmbedder` (with request payload, batching, and dimension checks), and `EmbedderRegistry::resolve(&VaultConfig, mock: bool, embedder_override: Option<&str>)` failing fast when no provider/key is configured and neither `--embedder hash`, `--mock`, nor `[embeddings] provider = "hash"` is set.
   - Extend `CurriculumArchitect::map_curriculum` and `assemble_architect_prompt` with `source_excerpts: &[SourceChunk]`.
   - Add `ExerciseAuthor::author_excerpt_interrogation_with_feedback` (`ROLE=excerpt_author`), stamping `source_id`, `citation`, and `excerpt_markdown` from the selected candidate `SourceChunk` and validating via `validate_excerpt_against_chunk` and `validate_excerpt_artifact_structure`.
   - Add `excerpt_context: Option<&'a ExcerptInterrogationArtifact>` to `TutorPromptParams`, rendered only in the dynamic tail when `latest_submission` is `UserSubmission::ExcerptInterrogation`.
   - Update `MockLlmProvider` for `ROLE=excerpt_author` and source-grounded `ROLE=architect`.
5. **Verification.**
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p intersect-agents`
   - Tests prove: `EmbedderRegistry::resolve` fails fast on an unconfigured default `VaultConfig` and succeeds on explicit `--embedder hash`, `--mock`, or `[embeddings] provider = "hash"`; `HashEmbedder` outputs deterministic unit-norm vectors of exact configured length; `OpenAiCompatibleEmbedder` formats `/v1/embeddings` requests and rejects mismatched response dimensions; `author_excerpt_interrogation` rejects fabricated `chunk_index` or non-verbatim anchors and stamps authoritative `citation` and `excerpt_markdown`; and `prompt_stage_tests` proves `EXCERPT_CONTEXT` stays strictly in the dynamic tail while the static prefix remains byte-identical across turns.
6. **Stop condition.** Stop if any existing `intersect-agents` test regresses, if unconfigured embedding resolution silently falls back instead of failing fast, or if `EXCERPT_CONTEXT` mutates the static cacheable prompt prefix.

### Wave 3. Engine excerpt lifecycle, `SourceIngestionWorker`, and daemon RPCs

1. **Outcome.** A source-grounded session ingests sources through `SourceIngestionWorker`, generates a source-grounded curriculum, schedules and presents verified `ExcerptInterrogationSurface` turns, grades `UserSubmission::ExcerptInterrogation` with excerpt context, and never leaks `grounding_rubric` over JSON-RPC.
2. **Owned files.** `crates/intersect-domain/src/protocol.rs`, `crates/intersect-engine/src/{state,pacer,reducer/mod,reducer/deep_study}.rs`, `crates/intersect-engine/tests/*`, `crates/intersect-daemon/src/{lib,ingestion,core,runtime,session,rpc}.rs`, and `crates/intersect-daemon/tests/*`.
3. **Dependencies.** Wave 2.
4. **Smallest safe unit.**
   - Add the Wave 3 `DomainEvent`, `RuntimeEvent`, `Effect`, and `Command::StartTrack.source_ids` additions in `crates/intersect-domain/src/protocol.rs`.
   - Wire `SessionState`, `PacerState`, symmetric `AUTHORED_SURFACE_COOLDOWN`, `excerpt_interrogation_due`, `finish_frontier_turn`, and `RuntimeEvent::ExcerptInterrogationAuthored` in `intersect-engine`.
   - Implement `SourceIngestionWorker` in `crates/intersect-daemon/src/ingestion.rs` (single writer, drained on daemon shutdown), wire `ingest_source` and `list_sources` RPCs in `rpc.rs` and `session.rs`, and pass `StartTrackParams.source_ids` into `SessionRuntime::start_track_pending`.
   - Update `Core` (`embedder`, `override_models` including `ingestion`, `view_question` including `ExcerptInterrogationSurface`, `run_tutor_step` passing `pending_excerpt`) and `SessionRuntime::drain_effects` (`GenerateCurriculum` chunk retrieval + topic/source linking, `AuthorExcerptInterrogation` `sqlite-vec` retrieval + bounded retry).
5. **Verification.**
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p intersect-domain -p intersect-engine -p intersect-daemon`
   - Engine proptest replay determinism stays green.
   - Engine tests prove: sessions with `source_ids` schedule `ExcerptInterrogationSurface`, sessions without `source_ids` never schedule it, `AUTHORED_SURFACE_COOLDOWN` prevents back-to-back authored surfaces across all three authored surface types, and invalid anchors or multi-question outputs are rejected.
   - Daemon tests prove: `ingest_source` is idempotent across repeated calls, `list_sources` returns ingested metadata, `start_track { source_ids }` grounds curriculum generation on real chunks, `ExcerptInterrogationSurface` arrives with a citation verified against `source_chunks`, `grounding_rubric` never appears in serialized `view_updated` or `inspect_workspace` JSON, and submitting `UserSubmission::ExcerptInterrogation` passes `EXCERPT_CONTEXT` to the tutor and advances mastery/FSRS.
6. **Stop condition.** Stop if any existing M1 through M5 engine, simulation, or daemon test changes behavior for unsourced sessions, or if `grounding_rubric` appears anywhere in wire JSON.

### Wave 4a. CLI commands, excerpt loop, and backend end-to-end verification (zero UI edits)

1. **Outcome.** Users can ingest repos and PDFs via `intersect ingest <path>` (failing fast without a configured embedder unless `--embedder hash` or `--mock` is passed), start grounded tracks via `intersect start "topic" --source <path>`, rebuild `sqlite-vec` via `intersect vault rebuild`, and complete verified `ExcerptInterrogationSurface` turns in the CLI with zero changes under `apps/intersect-ui-rune/`.
2. **Owned files.** `crates/intersect-cli/src/{client,render,input,main}.rs`, `crates/intersect-cli/tests/*`, and `docs/{milestones,roadmap,decisions,daemon-protocol}.md`.
3. **Dependencies.** Wave 3.
4. **Smallest safe unit.**
   - In `intersect-cli`: add `DaemonClient::{ingest_source, list_sources}`, `Commands::Ingest` (`--id`, `--title`, `--embedder`), `Commands::Start --source` (auto-ingesting filesystem paths before `start_track` with `StartTrackWithSourcesParams`), `VaultAction::Rebuild` vector backfill (honoring `--embedder` and failing fast if sources exist with no configured embedder), dedicated `ExcerptInterrogationSurface` rendering in `render.rs`, and an interactive `excerpt_interrogation_step` in `main.rs` submitting `UserSubmission::ExcerptInterrogation`.
   - Add `crates/intersect-cli/tests/m6_e2e_tests.rs` proving: fail-fast on unconfigured `intersect ingest`, ingesting a local repo and a real multi-page PDF with `--embedder hash` / `--mock`, deleting `.intersect-index.sqlite`, rebuilding `sqlite-vec` cleanly, starting a track with `--source`, confirming the grounded DAG cites ingested material, and completing an `ExcerptInterrogationSurface` turn with verified citations and anchor matching.
5. **Verification.**
   - Full host run of `scripts/check-all.sh` confirming all root workspace tests (including `m6_e2e_tests`) and untouched `apps/intersect-ui-rune` tests (including `live_daemon`) pass.
   - `git diff --stat apps/intersect-ui-rune` is empty.
6. **Stop condition.** Stop if `scripts/check-all.sh` fails any root or untouched Rune UI test, if deleting `.intersect-index.sqlite` fails to restore `sqlite-vec` search, or if any file inside `apps/intersect-ui-rune/` was modified.

### Wave 4b. Rune UI Study Desk sources, M5 `Run Tests` polish, and UI live verification (gated on user confirmation)

1. **Outcome.** After explicit user confirmation, Rune UI shows ingested sources on the Study Desk, attaches selected `source_ids` via collapsed `StartTrackParams`, removes the M5 `Run Tests` "unsent answer" banner and confidence reset in `apps/intersect-ui-rune/src/app.rs`, and proves `ExcerptInterrogationSurface` end to end in `apps/intersect-ui-rune/tests/live_daemon.rs`.
2. **Owned files.** `crates/intersect-protocol/src/wire.rs`, `apps/intersect-ui-rune/src/{app,lib,transport/mod,transport/daemon_rpc,transport/fixture,surfaces/launcher}.rs`, `apps/intersect-ui-rune/tests/{stub_daemon,live_daemon}.rs`, and `docs/{milestones,ui-rune-notes}.md`.
3. **Dependencies.** Wave 4a plus explicit user confirmation to edit `apps/intersect-ui-rune/`.
4. **Smallest safe unit.**
   - Collapse `StartTrackWithSourcesParams` into `StartTrackParams` (`source_ids: Vec<SourceId>`) and update all Rune UI and CLI call sites in one wave.
   - Add `list_sources` to `WorkspaceTransport`, `DaemonRpcTransport`, `FixtureTransport`, and `LauncherState`, and render selectable source chips in `surfaces/launcher.rs`.
   - Apply the M5 `Run Tests` polish in `apps/intersect-ui-rune/src/app.rs` (skip `keep_draft_as_note()` and preserve `confidence_pct` when incoming and active views are the same `SandboxExerciseSurface`).
   - Extend `apps/intersect-ui-rune/tests/live_daemon.rs` to ingest a local fixture source, start a track with `source_ids`, receive `ExcerptInterrogationSurface` over the real socket, and submit `UserSubmission::ExcerptInterrogation`.
5. **Verification.**
   - Full host run of `scripts/check-all.sh`.
   - Headless `--snap` + `--tree` check on `apps/intersect-ui-rune` for `launcher`, `sandbox_exercise`, and `excerpt_interrogation` at `1280x800` dark.
6. **Stop condition.** Stop if `scripts/check-all.sh` fails or if any Study Desk scene clips at `1280x800`.

## Delegation and authority

- Use the two Rex OpenCode panes `agent01` and `agent02` as orchestrated workers, each in its own git worktree branched from `m6` so concurrent workers never touch the same files. Invoke `poteto-mode` in each worker brief (and `swarm` only when a slice splits cleanly into independent parallel units inside that worker).
- Every worker returns its diff and verification output to the orchestrator; the orchestrator inspects the real diff and runs verification checks directly before merging a worktree into `m6`, sending back concrete fix items when a gate or invariant fails.
- After Wave 0 merges into `m6`, Wave 1 (`agent01` on `intersect-memory`) and Wave 2 (`agent02` on `intersect-agents`) run in parallel on disjoint crates.
- Do not edit `apps/intersect-ui-rune/` before receiving explicit user confirmation after Wave 4a. Do not push, open pull requests, merge to `master`, or delete untracked `intersect-core.txt` without explicit user instruction.

## Plan revisions

Recorded after user direction (2026-12-10):

1. **Fail-fast embedding resolution.** Changed default `EmbeddingConfig.provider` from `"hash"` to unset (`""`) so `EmbedderRegistry::resolve` fails fast unless a cloud provider + API key, `--embedder hash`, `--mock`, or `[embeddings] provider = "hash"` is explicitly configured.
2. **UI confirmation gate + M5 `Run Tests` polish.** Split Wave 4 into Wave 4a (CLI and backend e2e, zero edits under `apps/intersect-ui-rune/`) and Wave 4b (gated on explicit user confirmation, including the M5 `Run Tests` banner/confidence polish from [m5-plan.md](m5-plan.md)). Added `StartTrackWithSourcesParams` during Waves 0 through 4a so the wire JSON stays canonical while `apps/intersect-ui-rune` remains untouched, to be collapsed into `StartTrackParams` in Wave 4b.
3. **Parallel Wave 1 and Wave 2 via shared `hash_embed`.** Placed pure `hash_embed` in `crates/intersect-domain/src/source.rs` in Wave 0 so `agent01` (Wave 1, `intersect-memory`) and `agent02` (Wave 2, `intersect-agents`) run concurrently on disjoint crates.
