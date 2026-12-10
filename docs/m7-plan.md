# Milestone 7 implementation plan: book-first closed-source learning

This plan extends Milestone 6 so learners can ingest a full PDF textbook, technical paper, Markdown book, or codebase and build structured, closed-source lessons grounded in that material without silently falling back on pretrained knowledge.

## Grounding

### Current behavior (measured on `m6` at `4dceab4`)

- `crates/intersect-memory/src/chunker.rs` extracts PDF pages with `pdf-extract 0.12.1` (splitting pages into ~1,200-char chunks cited as `<filename> p.<page>`), Markdown trees by `#`/`##`/`###` headings, and codebases by ~60-line blocks. It does not extract PDF `/Outlines` bookmark trees or organize sources into `SourceSection` chapters, and has no optional `pdftotext -layout` adapter for complex multi-column or math-heavy PDFs.
- `crates/intersect-daemon/src/runtime.rs:442-495` (`Effect::GenerateCurriculum`) calls `Core::retrieve_source_chunks` for at most 12 chunks (capped at 8,000 characters in `crates/intersect-agents/src/prompt.rs:266-337`) and creates one flat 4 to 10 subskill `Topic`. A 300-page book (~500 to 800 chunks) gets sampled down to ~6 to 8 pages.
- `CurriculumArchitect::map_curriculum_with_sources` instructs the LLM in prose to reference excerpts, but does not structurally require each `ProposedSubskill` to bind to verified `(source_id, chunk_index)` references. `Subskill` in `crates/intersect-domain/src/skill.rs` has no `source_anchors` field.
- `Core::run_tutor_step` (`crates/intersect-daemon/src/core.rs:377-430`) and `assemble_tutor_prompt` (`crates/intersect-agents/src/prompt.rs:113-249`) inject `EXCERPT_CONTEXT` only when grading `UserSubmission::ExcerptInterrogation`. Normal `PromptAndReasonSurface` turns, `Diagnostic`, `FinalAssessment`, `FlawSpotter` (`runtime.rs:601-657`), `SandboxExercise` (`runtime.rs:661-735`), and standalone `Review` (`crates/intersect-daemon/src/review.rs`) receive zero retrieved source chunks, so the tutor falls back on pretrained knowledge between excerpt turns.
- `SessionState.source_ids` (`crates/intersect-engine/src/state.rs:102`) is populated only from explicit `StartTrack.source_ids`. Starting a new session on an existing topic that already has `Topic.sources` (without re-passing `--source`) or running a standalone `Review` does not inherit `Topic.sources`.
- `Topic.parent_topic` already exists in `intersect-domain`, `VaultStore`, and `SqliteIndex`, and is unused by curriculum planning, CLI, and Rune UI. Clicking a topic in Rune Study Desk copies only `topic.title` (`apps/intersect-ui-rune/src/surfaces/launcher.rs:177`), and `StartTrack` re-derives `TopicId::from_title` (`crates/intersect-engine/src/reducer/mod.rs:314`).

### Target behavior

1. **Lossless structure-aware PDF and book ingestion.** `intersect-memory` extracts `SourceSection` hierarchies from PDF `/Outlines` via direct object-graph traversal (not `lopdf::get_toc()`, preserving duplicate titles, `/Dest` arrays, named destinations in catalog `/Dests` and `/Names -> /Dests`, `/A /GoTo` actions, and indirect page refs), Markdown heading outlines, and codebase directory modules, with a deterministic chapter-heading or 12-page window fallback when a PDF has no usable outline. Each `SourceChunk` records its `section_index` and active section `heading`. A pluggable `PdfExtractor` boundary supports pure-Rust `pdf-extract` (always available) plus an optional `pdftotext -layout` adapter (`[sources] pdf_extractor = "auto" | "pure_rust" | "pdftotext"`) that strips only the trailing `\x0c` artifact, preserves interior blank pages, and verifies physical page count against `lopdf::Document::get_pages().len()`.
2. **Revision-pinned scopes, verified subskill anchors, and book chapter trees.** A single `SourceScope { source_id, source_content_hash, section_indices, page_start, page_end }` value pins chapter selections and exact `--pages` ranges to the ingested source's content fingerprint across wire, events, persisted topics, sessions, and resume. `Subskill` persists verified `source_anchors: Vec<SourceChunkRef>` (`source_id`, `chunk_index`, `citation`, `content_hash`). When grounded, `CurriculumArchitect::map_curriculum_with_sources` decodes LLM-emitted `ProposedSourceAnchor { source_id, chunk_index }`, validates every subskill against Rust's candidate chunks, and stamps authoritative `citation` and `content_hash`. Learners can inspect a book's outline (`intersect sources outline <id>` / `get_source_outline`), start a track scoped to specific chapters or exact page ranges (`intersect start --source <id> --chapter <n|title> --pages <start-end>`), or scaffold a parent book container with lazy per-chapter child topics (`intersect book plan <id>` / `plan_book`), launching any existing child topic by explicit `topic_id` without title collision.
3. **Fail-closed grounding on every lesson turn.** Prompts take an explicit `GroundingPolicy` (`Unsourced` vs `ClosedSource { passages }`) instead of overloading an empty slice. Whenever a session, inherited topic, or reviewed subskill requires grounding, Rust resolves passages matching the active `SourceScope` and pinned content hashes (covering the full target set: lead skill, `synthesis_targets`, active `final_exam_item.target_subskills`, and all exam-plan targets). If retrieval returns zero valid passages (missing origin, deleted source, revision drift, or empty section/page range), the daemon fails closed with a recoverable error before calling any LLM provider and without mutating mastery or FSRS state. `GROUNDING_PASSAGES` and `CLOSED_SOURCE_RULE` live strictly in the dynamic tail so static prompt prefixes remain byte-identical.
4. **CLI and Intersect Design System UI.** `intersect-cli` adds `intersect sources {list, outline}`, `intersect book plan`, and `intersect start --topic-id / --chapter / --pages`. `apps/intersect-ui-rune` selects existing topics by explicit `topic_id`, renders chapter-grouped topics with `"Not started"` for unmapped chapters (never `"0 skills"`), treats book containers cleanly, and renders a height-bounded scrollable chapter chooser inside `new_track_card` using `ds::Chip`, verified on a 15-long-chapter-title fixture at `1280x800` dark.

### Scope and constraints

1. **Zero regression on unsourced sessions.** Sessions with `GroundingPolicy::Unsourced` keep identical M1 through M6 prompts, events, and turn cadences.
2. **Honest anti-hallucination boundary.** Rust structurally guarantees authoritative chunks, verified citations, pinned revision hashes, non-empty subskill anchors, verbatim excerpt anchors, and fail-closed refusal when source material is missing or drifted. Semantic entailment of free-text tutor prose relies on `CLOSED_SOURCE_RULE` plus injected `GROUNDING_PASSAGES` (and is documented accurately rather than overclaimed as formal entailment).
3. **Preserve static cacheable prompt prefixes.** `GROUNDING_PASSAGES` and `CLOSED_SOURCE_RULE` live strictly in the dynamic tail.
4. **Backward-compatible vault, events, and protocol v1.** All new fields use `#[serde(default, skip_serializing_if = ...)]`. Existing M1 through M6 vaults, `m1_session.events.jsonl`, and protocol golden fixtures keep loading unchanged.
5. **Offline-deterministic CI.** `pdftotext` is absent on the current host (`which pdftotext` returned not found). Pure-Rust `pdf-extract` (`lopdf`) handles all default tests with synthetic multi-chapter PDFs (including `/Outlines` bookmarks, duplicate titles, and named destinations) and `HashEmbedder`.
6. **Strict Intersect Design System compliance in `apps/intersect-ui-rune/`.** All UI edits obey `apps/intersect-ui-rune/MIGRATION.md` (C/S/R/B/T/L) and keep `new_track_card` height-bounded on 15-chapter books at `1280x800` dark.
7. **Out of scope for M7.** Vision/OCR for scanned image-only PDFs (remains rejected with `SourceError::NoText`), EPUB/HTML parsers, and live cloud-provider end-to-end runs.

### Baseline

Measured on `m6` at `4dceab4`:

- `scripts/check-all.sh`: **ALL CHECKS PASSED** (root workspace 60 suites / 404 tests; Rune UI 87 unit + 5 stub + 2 live daemon tests; 0 clippy warnings across both workspaces).
- `which pdftotext pdfinfo mutool qpdf`: none installed on host.

## Settled design defaults

1. **Lossless PDF `/Outlines` traversal + deterministic fallback.** Walk `/Outlines` manually by `ObjectId` via `pdf_extract::Document` (`lopdf`), preserving sibling order and duplicate titles, resolving `/Dest` arrays, Name/String named destinations in catalog `/Dests` and `/Names -> /Dests` name trees, local `/A /GoTo` actions, and indirect page references to 1-based page numbers. Handle same-page nested sections cleanly (`page_start == page_end`, non-empty chunk spans). If no usable outline exists, detect chapter headings (`Chapter N`, numbered top-level headings) or fall back to deterministic 12-page windows (`Pages 1-12`, `Pages 13-24`, ...).
2. **Revision-pinned `SourceScope` and `SourceChunkRef`.** Every `SourceScope` pins `source_content_hash` and optional `section_indices` plus optional `page_start`/`page_end` (intersecting section and page filters when both are present). Every `SourceChunkRef` pins `content_hash` equal to `SourceChunk.content_hash`. At retrieval time, if a source's indexed `content_hash` does not match a pinned scope or anchor (due to origin edit, re-ingest, or extractor switch), fail closed with a clear error directing the user to re-ingest or re-map rather than silently reading drifted ordinals.
3. **Explicit `GroundingPolicy` (fail closed).** `GroundingPolicy::Unsourced` permits normal pretrained tutoring. `GroundingPolicy::ClosedSource { passages }` requires non-empty verified passages. Any sourced session, sourced topic, or review item with at least one sourced topic/anchor runs under `ClosedSource`: if passage resolution returns empty (missing origin, drifted hash, empty section/page range), the daemon returns a recoverable error before invoking any LLM and without advancing mastery or FSRS.
4. **Shared subskills and chapter-scoped anchors.** `merge_mapped_dag` unions `Subskill.source_anchors` deduplicated by `(source_id, chunk_index, content_hash)`. At retrieval time, Rust filters `subskill.source_anchors` strictly to anchors matching the active session's `SourceScope`s (source ID, revision hash, section, and page range) before spending the passage budget, so Chapter A's anchors cannot crowd out Chapter B's passages. Standalone `Review` collects the deduplicated union of `Topic.sources` / `Topic.source_scopes` across ALL `subskill.topics` memberships (never picking an arbitrary unsourced `topics.first()` when any membership is sourced).
5. **Multi-target grounding budget.** Dynamic-tail `GROUNDING_PASSAGES` reserves at least 1 passage per active target subskill (lead skill, `synthesis_targets`, active `final_exam_item.target_subskills`), capped at `max(5, target_count)` chunks / 6,000 chars on tutor and author turns, `max(12, subskills.len() * 2)` chunks / 12,000 chars on `GenerateFinalExam`, and 16 chunks / 12,000 chars evenly distributed across the scoped sections/pages on `GenerateCurriculum`.
6. **Book containers and explicit `topic_id`.** `plan_book` generates deterministic namespaced child IDs (`<book-slug>-ch<nn>-<section-slug>`, deduplicated with numeric suffix on collision) with `parent_topic: Some(book_topic_id)` and `source_scopes: [SourceScope { ... }]`. Parent book topics (`parent_topic: None`, `subskills: []`, has child topics) act as containers: starting a parent topic directly returns an actionable error listing its child chapters rather than mapping the whole 300-page book into 4 subskills. `StartTrackParams` and `Command::StartTrack` accept optional `topic_id: Option<TopicId>` so clicking or passing an existing child topic preserves its exact ID and inherited `source_scopes`.
7. **Optional `pdftotext` adapter.** `[sources] pdf_extractor = "auto" | "pure_rust" | "pdftotext"` (default `Auto`, omitted when default in `config.toml`). `Auto` uses `pdftotext -layout <path> -` if installed, stripping only one trailing `\x0c`, preserving interior empty pages, and checking page count against `lopdf::Document::get_pages().len()` before chunking; falls back cleanly to pure-Rust `pdf-extract` when absent. `Pdftotext` fails fast if the binary is missing.

## Data shapes and boundaries

### Domain (`crates/intersect-domain`)

Add in `crates/intersect-domain/src/source.rs` (re-exported in `lib.rs`):

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceSection {
    pub source_id: SourceId,
    pub section_index: u32,
    pub title: String,
    pub level: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_end: Option<u32>,
    pub chunk_start: u32,
    pub chunk_end: u32,
}

/// Authoritative, revision-pinned chunk reference persisted on subskills.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceChunkRef {
    pub source_id: SourceId,
    pub chunk_index: u32,
    pub citation: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub content_hash: String,
}

/// Unvalidated anchor emitted by CurriculumArchitect before Rust stamps citation and content_hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ProposedSourceAnchor {
    pub source_id: SourceId,
    pub chunk_index: u32,
}

/// Revision-pinned source scope carried across wire, events, topics, sessions, and retrieval.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceScope {
    pub source_id: SourceId,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_content_hash: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_indices: Vec<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_start: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_end: Option<u32>,
}
```

- Extend `SourceChunk` with `#[serde(default, skip_serializing_if = "Option::is_none")] pub section_index: Option<u32>`.
- Extend `Subskill` (`skill.rs`) with `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub source_anchors: Vec<SourceChunkRef>`.
- Extend `ProposedSubskill` (`protocol.rs`) with `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub source_anchors: Vec<ProposedSourceAnchor>` and `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub resolved_anchors: Vec<SourceChunkRef>` (populated by Rust during validation, never required in LLM output).
- Extend `Topic` (`skill.rs`) and `MappedCurriculum` (`protocol.rs`) with `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub source_scopes: Vec<SourceScope>` and (on `MappedCurriculum`) `#[serde(default, skip_serializing_if = "Option::is_none")] pub parent_topic: Option<TopicId>`.
- Add `validate_and_stamp_grounded_curriculum(curriculum: MappedCurriculum, candidates: &[SourceChunk]) -> Result<MappedCurriculum, String>`: rejects empty `candidates`, rejects any subskill with empty `source_anchors` or any `(source_id, chunk_index)` absent from `candidates`, and populates `resolved_anchors` with authoritative `citation` and `content_hash` stamped from `candidates`.

### Memory (`crates/intersect-memory`)

- Add `PdfExtractorMode` (`Auto`, `PureRust`, `Pdftotext`) and `SourceConfig` (`#[serde(default, skip_serializing_if = "SourceConfig::is_default")] pub sources: SourceConfig`) on `VaultConfig` (`config.rs`).
- Extend `ChunkedSource` (`chunker.rs`) with `pub sections: Vec<SourceSection>` and add `chunk_source_path_with_mode(source_id, path, mode)`. Implement lossless `/Outlines` traversal, heading/12-page fallback, and optional `pdftotext -layout` adapter (with pure parsing helper tested directly against `page one\f\fpage three\f`!).
- Bump `INDEX_SCHEMA_VERSION` from `3` to `4` in `index.rs`:
  - Add `source_sections` table, `section_index` column on `source_chunks`, and `subskill_sources` table (`subskill_id`, `source_id`, `chunk_index`, `citation`, `content_hash`).
  - Add `list_source_sections`, `list_scoped_chunks(&[SourceScope], limit)`, `load_verified_chunks(&[SourceChunkRef])` (checking `content_hash` match!), and `search_source_chunks_vec_scoped` / `search_source_chunks_fts_scoped` (respecting `section_indices` intersected with `page_start..=page_end`).
- Update `SubskillFrontmatter` and `TopicFrontmatter` in `vault/mod.rs` to round-trip `source_anchors` and `source_scopes` and union `source_anchors` non-destructively in `merge_mapped_dag`.

### Protocol (`crates/intersect-protocol`)

Record additive v1 changes in `docs/daemon-protocol.md`:

- `StartTrackParams`: add `#[serde(default, skip_serializing_if = "Option::is_none")] pub topic_id: Option<TopicId>`, `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub source_scopes: Vec<SourceScope>`, and `#[serde(default, skip_serializing_if = "Option::is_none")] pub parent_topic: Option<TopicId>`.
- `TopicSummary`: add `#[serde(default, skip_serializing_if = "Option::is_none")] pub parent_topic: Option<TopicId>`, `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub sources: Vec<SourceId>`, and `#[serde(default)] pub is_book_container: bool`.
- New RPC `get_source_outline` (`GetSourceOutlineParams { source_id }` -> `GetSourceOutlineResult { source: SourceSummary, sections: Vec<SourceSection> }`).
- New RPC `plan_book` (`PlanBookParams { source_id, title: Option<String>, target_level: Option<MasteryLevel>, section_indices: Vec<u32> }` -> `PlanBookResult { parent_topic: TopicSummary, chapter_topics: Vec<TopicSummary> }`).

### Agents (`crates/intersect-agents`)

- Add `pub enum GroundingPolicy<'a> { Unsourced, ClosedSource { passages: &'a [SourceChunk] } }` in `prompt.rs` (re-exported in `lib.rs`).
- Add `pub grounding: GroundingPolicy<'a>` on `TutorPromptParams<'a>`: when `ClosedSource { passages }`, render `GROUNDING_PASSAGES:` and `CLOSED_SOURCE_RULE` strictly in the dynamic tail (static prefix stays byte-identical). `LiveSocraticTutor::next_turn` fails fast with `AgentError::Config` if `ClosedSource` is passed an empty slice!
- Update `assemble_architect_prompt_with_sources` to emit `[chunk_index=N] source_id=... citation=...`, cap at 16 chunks / 12,000 chars, require `source_anchors: [{ "source_id": "...", "chunk_index": 0 }]` per subskill when `ClosedSource`, and run `validate_and_stamp_grounded_curriculum` in `CurriculumArchitect::map_curriculum_with_sources`.
- Add `grounding: GroundingPolicy<'_>` to `ExerciseAuthor::author_flaw_spotter_with_grounding`, `ExerciseAuthor::author_sandbox_exercise_with_grounding`, and `CurriculumArchitect::generate_final_exam_with_grounding` (existing unsourced methods forward `GroundingPolicy::Unsourced`).
- Update `MockLlmProvider` to parse `[chunk_index=N] source_id=...` headers from `SOURCE_EXCERPTS:` and emit valid `source_anchors` on every proposed subskill.

### Engine and Daemon (`crates/intersect-engine`, `crates/intersect-daemon`)

- Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub topic_id: Option<TopicId>`, `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub source_scopes: Vec<SourceScope>`, and `#[serde(default, skip_serializing_if = "Option::is_none")] pub parent_topic: Option<TopicId>` on `Command::StartTrack`, `DomainEvent::SessionStarted`, `Effect::GenerateCurriculum`, and `SessionState` (plus `source_scopes` on `Effect::AuthorExcerptInterrogation`). When `Command::StartTrack.topic_id` is `Some(id)`, use that exact `TopicId` instead of `TopicId::from_title`.
- In `Core`, `SessionRuntime`, `ReviewRuntime`, `session.rs`, and `rpc.rs`:
  - Reject starting a book container topic directly with an actionable `RpcError::InvalidParams` listing its child chapter topics.
  - Resolve effective `source_scopes` at session start/resume by merging explicit `StartTrackParams.{source_ids, source_scopes}` with existing `Topic.{sources, source_scopes}` (stamping `source_content_hash` from the current `SourceRecord` when newly attached, and checking revision consistency when already pinned!).
  - Implement `Core::resolve_closed_source_passages(&self, targets: &[SubskillId], scopes: &[SourceScope], query: &str, budget: usize) -> Result<Vec<SourceChunk>, RuntimeError>`: verifies every scope's `source_content_hash` against `SqliteIndex`, loads matching verified `Subskill.source_anchors` filtered to `scopes`, reserves at least 1 chunk per target subskill via scoped `sqlite-vec` / `FTS5` fallback, and **fails closed** (`RuntimeError::GroundingUnavailable`) if any required target/scope yields zero valid passages!
  - Wire `GroundingPolicy::ClosedSource` into EVERY `InvokeTutorAgent` (including `Diagnostic`, `ColdRecall`, `FrontierClimb`, `CompressedSynthesis` with all `synthesis_targets`, `JustTellMe`, `ForcedRetest`, `DevilsAdvocate`, `SurpriseReview`, `TeachBack`, and `FinalAssessment` with `current_item.target_subskills`), `AuthorArtifact`, `AuthorSandboxExercise`, `GenerateFinalExam` (across all topic subskills), and `ReviewRuntime` (unioning provenance across all `subskill.topics`).
  - Wire `get_source_outline` and `plan_book` RPCs in `rpc.rs` and `session.rs`.

## Waves

Parallelized for 4 fresh OpenCode DeepSeek panes (`agent01` through `agent04`) in isolated git worktrees branched from `m7`.

| Wave | Parallel assignments | Owns | Depends on |
| :--- | :--- | :--- | :--- |
| **0** | `agent01` (foundation) | `crates/intersect-domain/src/{source,skill,protocol,lib}.rs`, `crates/intersect-domain/tests/m7_shapes_tests.rs`, `crates/intersect-memory/src/config.rs`, `crates/intersect-protocol/src/{lib,wire}.rs`, `crates/intersect-protocol/tests/*`, struct literal updates across `crates/*` and `apps/intersect-ui-rune/*`, `docs/daemon-protocol.md` | None |
| **1** | `agent01` (Memory) + `agent02` (Agents) + `agent03` (Rune UI Design System) | `agent01`: `crates/intersect-memory/*`; `agent02`: `crates/intersect-agents/*` (+ `grounding: GroundingPolicy::Unsourced` in `daemon/src/{core,review}.rs`); `agent03`: `apps/intersect-ui-rune/*` (Study Desk `get_source_outline`, explicit `topic_id`, `"Not started"` chapter rows, bounded scrollable chapter `ds::Chip` picker, 15-chapter fixture + `--snap`/`--tree`) | Wave 0 |
| **2** | `agent01` (Engine + Daemon) + `agent02` (CLI complete) | `agent01`: `crates/intersect-domain/src/protocol.rs`, `crates/intersect-engine/*`, `crates/intersect-daemon/*`, `crates/intersect-memory/tests/memory_tests.rs` (`SessionStarted` literals); `agent02`: `crates/intersect-cli/src/{input,client,render,main}.rs`, `crates/intersect-cli/tests/render_input_tests.rs` | Wave 1 |
| **3** | `agent01` (M7 Book E2E + docs) + `agent04` (Adversarial audit) | `agent01`: `crates/intersect-cli/tests/m7_e2e_tests.rs`, `apps/intersect-ui-rune/tests/live_daemon.rs`, `docs/{milestones,roadmap,decisions,ui-rune-notes}.md`; `agent04`: read-only adversarial audit + executable probes across `m6..m7` | Wave 2 |

### Wave 0. Domain shapes, `SourceConfig`, and additive protocol

1. **Outcome.** `SourceSection`, `SourceChunkRef`, `ProposedSourceAnchor`, `SourceScope`, `Subskill.source_anchors`, `Topic.source_scopes`, `SourceChunk.section_index`, `validate_and_stamp_grounded_curriculum`, `SourceConfig`, updated `StartTrackParams` / `TopicSummary`, `get_source_outline`, and `plan_book` compile and round-trip across both workspaces.
2. **Owned files.** `crates/intersect-domain/src/{source,skill,protocol,lib}.rs`, `crates/intersect-domain/tests/m7_shapes_tests.rs`, `crates/intersect-memory/src/config.rs`, `crates/intersect-protocol/src/{lib,wire}.rs`, `crates/intersect-protocol/tests/*`, existing struct-literal updates across `crates/*` and `apps/intersect-ui-rune/*`, and `docs/daemon-protocol.md`.
3. **Dependencies.** None.
4. **Smallest safe unit.** Add value types, `validate_and_stamp_grounded_curriculum` (testing the exact `{ source_id, chunk_index }` architect JSON without `citation`), `SourceConfig`, additive wire structs, and golden fixtures. Keep `DomainEvent`/`Command`/`Effect` changes for Wave 2 alongside their handlers.
5. **Verification.** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p intersect-domain -p intersect-memory -p intersect-protocol`, and `(cd apps/intersect-ui-rune && cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --lib)`.
6. **Stop condition.** Stop if `m1_session.events.jsonl`, any existing protocol golden fixture, or `apps/intersect-ui-rune` fails.

### Wave 1. Parallel memory outlines/v4, closed-book agents, and Rune UI (Design System)

1. **Outcome.**
   - `agent01` (`intersect-memory`): lossless PDF `/Outlines` traversal + heading/12-page fallback, optional `pdftotext -layout` adapter preserving interior blanks and physical page counts, `SqliteIndex` schema v4 (`source_sections`, `subskill_sources`, scoped retrieval, content-hash verification), `SubskillFrontmatter.source_anchors` + `TopicFrontmatter.source_scopes` + union merge in `merge_mapped_dag`, and delete-and-rebuild tests with a synthetic multi-chapter PDF (including duplicate bookmark titles and named destinations).
   - `agent02` (`intersect-agents`): `GroundingPolicy` (`Unsourced` vs `ClosedSource`), dynamic-tail `GROUNDING_PASSAGES` + `CLOSED_SOURCE_RULE` in `LiveSocraticTutor` (failing fast on empty `ClosedSource`), source-grounded `FlawSpotter`/`SandboxExercise`/`FinalExam`, structurally verified `CurriculumArchitect::map_curriculum_with_sources` decoding `ProposedSourceAnchor` and stamping `SourceChunkRef`, updated `MockLlmProvider`, and static-prefix byte-identity tests.
   - `agent03` (`apps/intersect-ui-rune`): `get_source_outline` transport + stub/fixture wiring, clicking a Study Desk topic passes explicit `topic_id` (preventing duplicate chapter title collisions), unmapped planned chapters render `"Not started"` instead of `"0 skills"`, book containers render quietly with grouped child chapters, and selecting a single multi-section source in `new_track_card` reveals a **height-bounded scrollable** chapter `ds::Chip` chooser, verified via headless `--snap` + `--tree` on a **15-long-chapter-title fixture** at `1280x800` dark.
2. **Owned files.** Strictly disjoint: `agent01` owns `crates/intersect-memory/*`; `agent02` owns `crates/intersect-agents/*` (+ `grounding: GroundingPolicy::Unsourced` in `crates/intersect-daemon/src/{core,review}.rs`); `agent03` owns `apps/intersect-ui-rune/*`.
3. **Dependencies.** Wave 0 merged into `m7`.
4. **Smallest safe unit.** Each worker passes its crate fmt, clippy, and targeted tests independently, with zero shared file writes.
5. **Verification.** Per-worker verification plus combined `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p intersect-memory -p intersect-agents`, and `(cd apps/intersect-ui-rune && cargo test)` plus `--snap`/`--tree` check on `launcher_many_chapters` (15 chapters) at `1280x800` dark.
6. **Stop condition.** Stop if `GROUNDING_PASSAGES` mutates the tutor static prefix, if `validate_and_stamp_grounded_curriculum` accepts an ungrounded subskill, if PDF `/Outlines` drops duplicate chapter titles, or if the 15-chapter Study Desk overflows `1280x800`.

### Wave 2. Parallel engine + daemon closed-book wiring and complete CLI commands

1. **Outcome.**
   - `agent01` (`protocol.rs` + `intersect-engine` + `intersect-daemon` + `memory_tests.rs` `SessionStarted` literals): explicit `topic_id` and `SourceScope` on `StartTrack`/`SessionStarted`/`SessionState`/`Effect`, automatic `Topic` source/scope inheritance on start/resume/review, fail-closed `resolve_closed_source_passages` covering full target sets (including `synthesis_targets`, `final_exam_item.target_subskills`, and all exam-plan targets), `GroundingPolicy::ClosedSource` on every tutor/flaw/sandbox/final-exam/review call, book container guard, `get_source_outline` and `plan_book` RPCs, and integration tests covering missing-origin fail-closed (zero provider calls, no mastery change), hash-drift fail-closed, exact `--pages` subrange inside a 12-page fallback section, multi-chapter shared subskill anchor scoping, and multi-target synthesis/exam evidence.
   - `agent02` (`crates/intersect-cli/src/{input,client,render,main}.rs` + `render_input_tests.rs`): `DaemonClient::{get_source_outline, plan_book}`, `Commands::Sources { List, Outline }`, `Commands::Book { Plan }`, `Commands::Start { --topic-id, --chapter, --pages }`, outline rendering, and unit/clap/render tests — parser and `main.rs` match arms land together in one clean wave.
2. **Owned files.** Strictly disjoint: `agent01` owns `crates/intersect-domain/src/protocol.rs`, `crates/intersect-engine/*`, `crates/intersect-daemon/*`, `crates/intersect-memory/tests/memory_tests.rs`; `agent02` owns `crates/intersect-cli/src/*` and `crates/intersect-cli/tests/render_input_tests.rs`.
3. **Dependencies.** Wave 1 merged into `m7`.
4. **Smallest safe unit.** Complete fail-closed grounding in daemon + complete CLI surface, zero compile gaps.
5. **Verification.** `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test -p intersect-domain -p intersect-engine -p intersect-daemon -p intersect-cli --test render_input_tests`, and `(cd apps/intersect-ui-rune && cargo check --all-targets)`.
6. **Stop condition.** Stop if any unsourced M1 through M6 test regresses, if a missing-origin or drifted-hash sourced turn invokes the LLM provider, or if `--pages` widens to the full 12-page fallback section.

### Wave 3. Multi-chapter book E2E, adversarial audit, and closure

1. **Outcome.**
   - `agent01` adds `crates/intersect-cli/tests/m7_e2e_tests.rs` and a third live test in `apps/intersect-ui-rune/tests/live_daemon.rs` proving: ingest a synthetic multi-chapter PDF with `/Outlines`, inspect outline, run `book plan`, launch a specific chapter by `topic_id` (and test an exact `--pages` subrange), verify every subskill carries pinned `source_anchors` within that scope, verify `GROUNDING_PASSAGES` reaches diagnostic, frontier, flaw-spotter, sandbox, final-exam, and standalone review turns, verify deleting `.intersect-index.sqlite` rebuilds sections/vectors cleanly, verify missing-origin/drifted-hash fails closed with zero provider calls, and update `docs/{milestones,roadmap,decisions,ui-rune-notes}.md`.
   - `agent04` runs an independent read-only adversarial audit with executable probes across `m6..m7` (checking fail-closed grounding, revision-drift detection, `lopdf` outline edge cases, `MIGRATION.md` compliance on 15-chapter Study Desk, and multi-target coverage).
2. **Owned files.** `agent01` owns E2E tests and docs; `agent04` is read-only.
3. **Dependencies.** Wave 2 merged into `m7`.
4. **Smallest safe unit.** Proven end-to-end book learning + resolved audit findings + full `scripts/check-all.sh` green.
5. **Verification.** Full host `scripts/check-all.sh` reporting `ALL CHECKS PASSED` and direct visual inspection of updated `1280x800` dark PNG snapshots (including `launcher_many_chapters`).
6. **Stop condition.** Stop if `scripts/check-all.sh` fails or if `agent04` finds any unresolved P0/P1 defect.

## Plan revisions

Recorded after the Codex Astra High (`gpt-6-astra`, `high`) adversarial review of the initial draft (`/tmp/m7-codex-review.md`):

1. **Architect anchor contract (P1-1).** Split unvalidated LLM output `ProposedSourceAnchor { source_id, chunk_index }` from Rust-stamped `SourceChunkRef { source_id, chunk_index, citation, content_hash }` so architect JSON deserializes cleanly before validation stamps citations.
2. **Fail-closed `GroundingPolicy` (P1-2).** Replaced empty-slice overloading with explicit `GroundingPolicy::Unsourced` vs `GroundingPolicy::ClosedSource { passages }`. Sourced turns with zero valid passages now fail closed before any provider call with zero mastery/FSRS mutation.
3. **Revision-pinned scopes and anchors (P1-3).** Added `content_hash` on `SourceChunkRef` and `source_content_hash` on `SourceScope`; retrieval checks hash equality and fails closed on drift rather than silently binding stale ordinals to new text.
4. **Chapter-scoped shared subskills and review provenance (P1-4).** Unioned `source_anchors` in `merge_mapped_dag`, filtered anchors strictly by active `SourceScope` before spending the passage budget, and unioned provenance across all `subskill.topics` in standalone `Review`.
5. **Explicit `topic_id` and book containers (P1-5).** Added `topic_id: Option<TopicId>` to `StartTrackParams` and `Command::StartTrack`, namespaced planned chapter IDs (`<book>-ch<nn>-<section>`), blocked direct mapping of parent book containers, and displayed `"Not started"` for unmapped chapters.
6. **Exact `--pages` preservation via `SourceScope` (P1-6).** Carried `page_start`/`page_end` on `SourceScope` across wire, events, topics, sessions, resume, and retrieval, intersecting with `section_indices`.
7. **Compile-clean wave boundaries (P1-7).** Kept all CLI parser and `main.rs` changes together in Wave 2 (`agent02`), moved Rune UI Study Desk work into Wave 1 (`agent03`), and gave Wave 2 `agent01` ownership of `SessionStarted` literals in `memory_tests.rs`.
8. **P2 tightenings.** Required manual lossless `lopdf` `/Outlines` traversal, interior-blank-preserving `pdftotext` parsing, multi-target evidence reservation across synthesis and final exams, honest framing of structural vs semantic guarantees, and a height-bounded scrollable chapter chooser verified on a 15-long-chapter-title fixture at `1280x800` dark.
