# Milestone 2 implementation plan

Goal: deliver M2 from [milestones.md](milestones.md). That means FSRS-5, FIRe credit and failure attribution, the 4-stage pacer, stealth surprise reviews, `review` and `capture`, the belief extractor, the FlawSpotter author, and the Obsidian watcher. All M1 tests and the golden fixture must stay green.

Branch: `m2` in the worktree `/Users/anthony/stuff/intersect-m2`, cut from `master@f23cbcf` (after the M1 group 1 fixes). Check `master` at each wave boundary and rebase if it moved. Each swarm slice runs in its own worktree branched from the wave's base commit, and the lead merges the slices back into `m2`.

Items marked **[G]** were settled in the grilling. See section 7.

## 1. Data shapes (wave 0 lands these, everything else builds on them)

### Domain (`intersect-domain`)

```rust
// skill.rs
pub enum FsrsRating { Again = 1, Hard = 2, Good = 3, Easy = 4 }

pub struct SchedulerConfig {          // pinned per session in SessionStarted
    pub desired_retention: f64,       // default 0.9
    pub fsrs_weights: [f64; 19],      // FSRS-5 defaults
    pub fire_min_credit: f64,         // path credit cutoff, default 0.1
    pub fire_max_depth: u8,           // default 4
    pub frontier_turn_budget: u8,     // default 12
    pub cold_recall_max: u8,          // default 3
    pub synthesis_items: u8,          // 1..=2, default 2
    pub surprise_interval: (u8, u8),  // adaptive min..max turns, default (3, 8)
}

pub enum ReviewCredit {
    Explicit { rating: FsrsRating },
    Implicit { source: SubskillId, fraction: f64 },   // FIRe
}

// ids.rs: new slug id
CaptureId

// capture.rs (new)
pub struct SourceRef { pub path: String, pub line: Option<u32> }
pub enum CaptureStatus { Pending, Mapped { topic_id: TopicId }, Dismissed }
pub struct CaptureItem { id: CaptureId, concept: String, source: Option<SourceRef>,
                         captured_at: DateTime<Utc>, status: CaptureStatus }

// surface/artifact
pub struct FlawSpotterArtifact { numbered_artifact: String, language_or_domain: String,
    prompt_question: String, flaw_spans: Vec<CodeSpan>, answer_explanation: String }
```

### Events (append-only, so existing variants stay unchanged)

- `SessionStarted` gains `#[serde(default)] scheduler: SchedulerConfig`, so the fixture still loads.
- New `DomainEvent` variants:
  - `FsrsUpdated { subskill_id, credit: ReviewCredit, before: FsrsState, after: FsrsState }`. One event per touched node, explicit and implicit alike.
  - `StudyBlockStarted { block: u32, cold_recall_queue, frontier_targets, view }`
  - `StageAdvanced { next_stage, synthesis_items: Vec<Vec<SubskillId>>, view }`
  - `SurpriseReviewStarted { target, return_mode }` / `SurpriseReviewResolved { target, passed }`
  - `RepairPushed { origin, repair }` / `RepairPopped { origin }`
  - `FlawSpotterPresented { artifact: FlawSpotterArtifact, view }`
  - `BlockDebriefed { debrief: DebriefSummary, view }`
  - `ReviewSessionStarted { session_id, quick, queue, scheduler, view }`. This is the first event of a standalone review log. `SessionState::replay` rejects it, so `find_latest_session` skips review logs.
  - `ReviewItemScored { subskill_id, passed }` / `ReviewSessionCompleted { debrief, view }`
- New `Command`s: `StartNextBlock`, `EndBlock`.
- New `RuntimeEvent`: `ArtifactAuthored { artifact }`.
- New `Effect`s: `ExtractBeliefs { session_id, turn, subskill_id, scratchpad, answer, misconceptions }`, `AuthorArtifact { subskill_id, difficulty }`.
- New `VaultMutation`: `ApplyFsrsUpdate { session_id, seq, subskill_id, before, after }`. It is idempotent through `last_applied_events`, and the conflict guard compares `before.last_reviewed` with the vault's value, the same way the M1 `before_level` guard works.

### Engine state

```rust
pub struct PacerState {
    block: u32, stage: SessionStage,
    cold_recall_queue: VecDeque<SubskillId>,
    frontier_targets: Vec<SubskillId>,           // 1..=2
    frontier_turns_used: u8,
    synthesis_queue: VecDeque<Vec<SubskillId>>,
    turns_since_surprise: u8,
}
SessionState {
    scheduler: SchedulerConfig,
    pacer: PacerState,
    surprise: Option<SurpriseState { target, return_mode }>,
    repair_stack: Vec<RepairFrame { origin, repair, restore_level }>,   // depth <= 2
    pending_flaw_key: Option<FlawSpotterArtifact>,
    ..existing
}
```

Header rule: while a surprise review is active, `header.visible_focus` stays on the banner focus and `header.turn_mode` is masked to `Normal`. Only `Effect::InvokeTutorAgent` sees `SurpriseReview` and the real target.

## 2. Algorithms (pure, in `intersect-engine`)

- **`fsrs.rs`**: FSRS-5 with the default 19 weights. Covers `retrievability(state, now)`, `next_state(state, rating, now, cfg)` with init, recall, and lapse stability, the difficulty mean-reversion, and `interval(S, retention)` rounded to whole days. Tests use published reference vectors from the open-spaced-repetition implementations.
- **Rating map**: Incorrect or Vague is Again. Partial is Hard. Correct inside the hint window, after a MicroScaffold, or after JustTellMe is Hard. Correct is Good. Correct with confidence ≥ 85 and unprompted is Easy. A held DevilsAdvocate defers the rating until it resolves.
- **One FSRS review per subskill per UTC day [G]**. Later assessed turns that day change mastery evidence only. This avoids the FSRS-5 short-term formula.
- **`fire.rs`**: `implicit_credit(dag, source, cfg) -> BTreeMap<SubskillId, f64>`. Each ancestor gets the product of edge weights along its path, keeping the max over all paths. Propagation stops below `fire_min_credit` or deeper than `fire_max_depth`, and it crosses topics. It fires only on a Good or Easy explicit review. It credits only nodes with `stability > 0`, never unseen ones.
- **Implicit application [G]**: `S' = S + f·(S_good − S)`, with D unchanged, `last_reviewed = now`, and due recomputed.
- **`scheduling.rs`**: `schedule_outcome(dag, subskill, rating, now, cfg) -> Vec<FsrsUpdate>`. This is the one helper both reducers call. It applies the explicit update plus the FIRe fan-out.
- **Upward attribution**: on a failure in ColdRecall, SurpriseReview, CompressedSynthesis, or review mode, the target is the verdict's `suspected_weak_prereq` if valid. Otherwise **[G]** the engine nominates the prerequisite with the lowest retrievability that sits below retention. A PrereqCheck pass gives the prereq Good and returns. A fail demotes the prereq by 1, records Again, and pushes a repair frame. The frame pops once the repair skill regains `restore_level`. ForcedRetest never routes away, which keeps the M1 rule.

## 3. Pacer state machine (inside `DeepStudySession`)

```text
PlacementConfirmed / StartNextBlock
  -> StudyBlockStarted(cold queue = stability>0 && R<retention, lowest R first, cap 3)
ColdRecall:   one hint-locked turn per item; empty queue -> FrontierClimb
FrontierClimb: targets = first 1..2 frontier nodes; ends at turn budget or when all targets reach target
              (surprise reviews interleave here only)
CompressedSynthesis: items = {worked frontier skill} ∪ {up to 2 lowest-R due ancestors}; explicit credit to each member
Debrief:      BlockDebriefed(frontier gains, implicit refreshes from FsrsUpdated::Implicit,
              misconceptions from verdicts, pending captures) -> StartNextBlock | EndBlock(pause)
All topic skills at target -> M1 final-assessment path (unchanged)
```

- **Cold recall failure [G]**: demote by 1 and record Again, then queue the skill as a synthesis member. It does not interrupt the block.
- **Surprise reviews**: the interval is `clamp(max − due_count, min, max)` turns. The candidate is an earlier topic skill at mastery ≥ 1, not a current target, with the lowest R. A pass records Good and counts as unprompted evidence, then returns silently. A fail demotes by 1, records Again, pushes a repair frame, and changes the banner, which ends the stealth.
- **FlawSpotter (engine-scheduled) [G]**: in FrontierClimb, when focus mastery ≥ Guided and the last flaw-spotter is ≥ 4 turns ago, the engine emits `AuthorArtifact` after the tutor commits its verdict. `ArtifactAuthored` validates the artifact (numbered lines, spans in range) and commits `FlawSpotterPresented`. On submission, Rust hard-gates span overlap: no overlap means Incorrect. The tutor grades the explanation using the answer key.

## 4. Memory, agents, CLI

- **Vault**: `ApplyFsrsUpdate`, and reconcile is extended to replay `FsrsUpdated`. Beliefs go one per file (`beliefs/<belief-id>.md`, deterministic id = subskill + proposition hash, so re-runs converge), and the loader stays compatible with M1 multi-belief files. Captures go one per file in `captures/<id>.md`.
- **Index**: SQLite in WAL mode, plus a `captures` table, belief upserts, and an `fsrs_due` column for the review queue query.
- **Watcher** (`notify` + debounce): `VaultWatcher::spawn(root) -> Handle` runs on its own thread with its own SQLite connection. It upserts or deletes rows for subskill, topic, belief, and capture `.md` files. A parse error logs and skips. It runs during interactive sessions and from `intersect vault watch`.
- **Agents**: `MemoryBeliefExtractor` (`models.extractor`) returns `{ beliefs: [...], resolves: [BeliefId] }`. `ExerciseAuthor` (`models.author`) returns a `FlawSpotterArtifact`. Both get mock responses keyed on `ROLE=extractor` and `ROLE=author`.
- **Extractor worker**: a single-writer tokio task fed by an mpsc queue. The provider becomes `Arc<dyn LlmProvider>`. The CLI drains the queue for up to 10 s on exit. A crash loses queued extractions **[G]**, but verdict misconceptions stay in the event log.
- **CLI**: `intersect review [--quick]` runs the due queue across the vault, capped at 5 with `--quick` and 20 without. `intersect capture "concept" [--source file:line]`. `intersect start --capture <id>` **[G]**. FlawSpotter and Debrief get both interactive and `--json` rendering. `intersect vault watch`.

## 5. Swarm waves

| Wave | Slice | Owns (files) | Depends on | Model |
| --- | --- | --- | --- | --- |
| 0 | S0 shared types + state projection | `intersect-domain/*`, `engine/state.rs` (new fields + `apply_event` arms), fixture test | — | sonnet high |
| 1 | S1 FSRS + FIRe + scheduling | `engine/src/{fsrs,fire,scheduling}.rs`, `engine/tests/scheduling_tests.rs` | S0 | sonnet high |
| 1 | S2 memory | `memory/src/{vault,index,watcher}.rs`, `memory/Cargo.toml`, `memory/tests/*` | S0 | sonnet medium |
| 1 | S3 agents | `agents/src/{roles,prompt,provider}.rs`, `agents/tests/*` | S0 | sonnet medium |
| 2 | S4 deep-study reducer | `engine/src/{reducer,mastery,pacer}.rs`, `engine/tests/engine_tests.rs` | S1 | sonnet high |
| 2 | S5 review reducer | `engine/src/review.rs`, `engine/tests/review_tests.rs` | S1 | sonnet high |
| 3 | S6 CLI runtime | `cli/src/*`, `cli/tests/*` | S2, S3, S4, S5 | sonnet high |
| 3 | S7 multi-week simulation | `engine/tests/simulation_tests.rs` | S4, S5 | sonnet high |

The lead merges each wave into `m2`. Between waves the lead runs `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`. No wave starts on a red base.

## 6. Verification (exit criteria)

- [ ] **FIRe reduces load**: an 8-week simulated learner on a 6-node DAG with daily `review` sessions. FIRe on versus `fire_min_credit = 1.0` (off) must give at least 20% fewer explicit reviews at the same final retention. Both numbers are printed.
- [ ] **Attribution**: a synthesis failure with a decayed prereq produces PrereqCheck, then demotion, then a repair frame, then a return to the origin.
- [ ] **Stealth**: across a simulated block, every surprise-review view keeps `visible_focus` and `turn_mode != SurpriseReview`.
- [ ] **Replay**: proptest replay determinism still holds with the new events, and the M1 fixture loads.
- [ ] **Watcher**: editing `subskills/x.md` in a tempdir vault updates the SQLite row within 2 s, and a bad edit doesn't crash.
- [ ] **Beliefs**: a mock extractor run leaves `beliefs/*.md` files that reload, and a rerun creates no duplicates.
- [ ] **E2E**: a `--json --mock` run covers a full block of all 4 stages, then `review --quick`, then `capture`.
- [ ] **Live smoke**: `opencode-cli` runs one block end to end.

## 7. Settled decisions (grill, 2026-12-03)

1. Run all waves on `f23cbcf`. Check `master` before each wave and rebase on any change.
2. `SchedulerConfig` is pinned in `SessionStarted` with `serde(default)`. `reduce()` keeps its signature.
3. One FSRS review per subskill per UTC day. The first assessed turn sets the rating, and later turns change mastery evidence only.
4. FIRe implicit credit: `S' = S + f·(S_good − S)`, D unchanged, `last_reviewed = now`. Skills with `stability == 0` never get credit.
5. Attribution fallback: if the LLM names no prereq, the engine picks the lowest-R prereq below retention. A PrereqCheck turn always comes before demotion.
6. Cold Recall failure: demote by 1, record Again, and fold the skill into this block's synthesis. No interrupt.
7. FlawSpotter is engine-scheduled (focus ≥ Guided, ≥ 4 turns since the last one). The answer key lives only in events. Rust hard-gates span overlap.
8. Belief extraction is best-effort, with a single-writer task and a 10 s drain on exit. A crash loses queued jobs.
9. Capture covers persist + FTS + listing in the debrief + `intersect start --capture <id>`. No auto-routing (that's M5).
10. Standalone review is its own `ReviewSessionState` / `reduce_review` with its own log. It shares `scheduling.rs` and the attribution helpers.
11. Blocks are turn-based (3 cold recall, 12 frontier, 2 synthesis by default). Wall-clock time is never used.
12. Each slice runs in its own worktree. The lead reviews, merges into `m2`, and gates on test + clippy. Engine/CLI slices run on sonnet high, memory/agents on sonnet medium. Nothing gets pushed and no PRs are opened.
13. A repair frame pops only when the repaired skill regains its pre-failure level. Stack depth is at most 2.
14. A surprise-review pass records FSRS Good and adds unprompted evidence at the target's current level.
15. Synthesis pass: explicit Good to every member. Fail: Again to the frontier skill, and attribution over the ancestor members. No blanket Again.
16. Standalone review failure: Again plus attribution. The reviewed skill itself is not demoted.
17. The final wave updates `milestones.md`, `roadmap.md`, and `decisions.md` to show only what verification proved.
