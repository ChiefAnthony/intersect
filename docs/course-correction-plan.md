# Simplification and course-correction implementation plan

## Goal

Restore Jane Street Socratic pedagogy, fix live-LLM grading and turn-routing bugs hidden by `MockLlmProvider`, remove redundant ceremony from authored turns and daemon resume, and make studying a dense technical book like *Designing Data-Intensive Applications* coherent across multiple days without requiring paid API keys.

## Scope and baseline

Base branch is `m7` at `1f7c357` (Wave 3, memory remediation, and real 673-page DDIA PDF verification are merged). Execution runs on branch `m8-course-correction` cut from `1f7c357` using isolated per-worker git worktrees and OpenCode (`DeepSeek V4.1 Flash`) panes in Rex.

## Wave and PR dependency graph

Land seven small PRs across five waves. Every wave leaves `scripts/check-all.sh` green before the next wave begins.

```text
m8-course-correction (cut from m7 @ 1f7c357)
 ├── Wave 1 (parallel):
 │    ├── CC-0  Strip ClaudeCode CLI overhead flags
 │    └── CC-1  Fix mode lag, blind grading, shifted Q/A history, diagnostic NEXT_SUBSKILL, stale query vector, static-prefix invariance, and final exam prompts
 ├── Wave 2 (parallel, after Wave 1 merges):
 │    ├── CC-2  Restore Jane Street Socratic prompts, subskill objectives, read-alongside MicroScaffold foothold, compound-question guard, and even chunk caps
 │    └── CC-3  Show verdict feedback, unhide MicroScaffold, wire read-time SkillMap misconceptions, and emit TeachBackSurface
 ├── Wave 3 (after Wave 2 merges):
 │    └── CC-4  Stop double-calling LLMs on authored turns, gate code exercises on prose books, remove dead-end intent UI
 ├── Wave 4 (after Wave 3 merges):
 │    └── CC-5  Start placed chapters in DeepStudySession, fix CLI study lookup, simplify resume_session
 └── Wave 5 (parallel, after Wave 4 merges):
      ├── CC-6  Zero-key live-LLM DDIA Chapter 5 eval, setup guide, and milestone/decision docs
      └── Audit Independent read-only adversarial audit across m7..m8-course-correction
```

### File ownership per PR

| PR | Wave | Strictly owned files |
| :--- | :--- | :--- |
| `CC-0` | 1 | `crates/intersect-agents/src/provider.rs`, `crates/intersect-agents/tests/*` |
| `CC-1` | 1 | `crates/intersect-domain/src/protocol.rs`, `crates/intersect-agents/src/prompt.rs`, `crates/intersect-agents/tests/prompt_stage_tests.rs`, `crates/intersect-engine/src/{state.rs,review.rs,pacer.rs,reducer/diagnostic.rs,reducer/deep_study.rs,reducer/final_exam.rs}`, `crates/intersect-engine/tests/*`, `crates/intersect-daemon/src/{core.rs,runtime.rs,review.rs}`, `crates/intersect-daemon/tests/*`, `crates/intersect-cli/tests/*` |
| `CC-2` | 2 | `crates/intersect-agents/src/{prompt.rs,roles.rs,provider.rs}`, `crates/intersect-engine/src/validation.rs`, `crates/intersect-agents/tests/*`, `crates/intersect-engine/tests/question_gate_tests.rs` |
| `CC-3` | 2 | `crates/intersect-domain/src/surface.rs`, `crates/intersect-engine/src/reducer/deep_study.rs`, `crates/intersect-daemon/src/session.rs`, `crates/intersect-cli/src/render.rs`, `apps/intersect-ui-rune/src/{app.rs,surfaces/prompt_reason.rs,components/shell.rs}`, matching unit and snapshot tests |
| `CC-4` | 3 | `crates/intersect-domain/src/protocol.rs`, `crates/intersect-engine/src/{state.rs,pacer.rs,reducer/deep_study.rs}`, `crates/intersect-daemon/src/{runtime.rs,session.rs}`, `apps/intersect-ui-rune/src/{app.rs,surfaces/launcher.rs}`, matching tests |
| `CC-5` | 4 | `crates/intersect-domain/src/skill.rs`, `crates/intersect-memory/src/vault/mod.rs`, `crates/intersect-engine/src/reducer/mod.rs`, `crates/intersect-daemon/src/{session.rs,runtime.rs}`, `crates/intersect-cli/src/{input.rs,main.rs}`, `apps/intersect-ui-rune/src/{app.rs,surfaces/launcher.rs}`, `docs/daemon-protocol.md`, matching tests |
| `CC-6` | 5 | `crates/intersect-cli/tests/live_llm_eval.rs`, `docs/live-study-setup.md`, `docs/{milestones.md,decisions.md}` |

---

## PR specifications

### CC-0. Strip ClaudeCode CLI overhead flags

- In `CliHarnessClient::build_command_args` (`crates/intersect-agents/src/provider.rs`), add `--setting-sources ""`, `--strict-mcp-config`, and `--disable-slash-commands` to `HarnessKind::ClaudeCode` so headless invocations do not load local hooks, memory, or MCP servers.
- Update `crates/intersect-agents/tests/` to verify all three flags are emitted for `HarnessKind::ClaudeCode`.

### CC-1. Fix mode lag, blind grading, shifted Q/A history, diagnostic drift, stale query vector, static-prefix invariance, and final exam prompts

- **Engine-owned `active_question`:** Add `pub active_question: Option<String>` to both `SessionState` (`state.rs`) and `ReviewSessionState` (`review.rs`), derived purely from events/views in `apply_event`. When `TutorTurnCommitted` consumes `pending_submission`, push `active_question` (not `output.question`) into `TurnExchange.question`. Add `current_question: Option<&'a str>` to `TutorPromptParams` (`prompt.rs`) rendered as `CURRENT_QUESTION=<one-line>` in the dynamic tail whenever `HAS_SUBMISSION=true`. Pass `state.active_question.as_deref()` into `Core::run_tutor_step` and `BeliefWorker`, and delete `last_question`, `note_question`, `note_view_question`, and `answered_question` from `crates/intersect-daemon/src/core.rs`.
- **Fix one-turn mode lag:** In `crates/intersect-engine/src/reducer/deep_study.rs` (`finish_frontier_turn`), when `TurnTransition::Continue` changes `turn_mode` into a specialized questioning mode (`DevilsAdvocate`, `EdgeCaseProbe`, `TeachBack`, or `MicroScaffold`), discard the grading call's `output.question`, commit a `CommitSurface::Transition`, and call `cx.ask_tutor()` so an opener is generated in the new mode before grading against it. Keep `JustTellMe` -> `ForcedRetest` single-call.
- **Fix Diagnostic drift in `N + 1` calls:** Add optional `next_subskill: Option<SubskillId>` to `Effect::InvokeTutorAgent` (`protocol.rs`) and `TutorPromptParams` (`prompt.rs`). Populate it in `pacer::tutor_effect` when `phase == TrackPhase::Diagnostic && pending_submission.is_some()` and another diagnostic turn remains. Emit `NEXT_SUBSKILL=<id>` plus a diagnostic stage rule in the dynamic tail instructing the tutor to grade `SUBSKILL` and write `question` for `NEXT_SUBSKILL`.
- **Fix Final Exam dropped items:** In `crates/intersect-engine/src/reducer/final_exam.rs`, display `next_item.prompt.clone()` instead of `output.question.clone()`.
- **Fix stale query vector on focus change:** In `crates/intersect-daemon/src/runtime.rs` (`invoke_tutor`), when `state.pending_submission.is_none()`, build the retrieval query strictly from target subskill titles and notes, never from the previous subskill's `active_question`.
- **Fix static-prefix invariance:** Move per-subskill `mastery_level` and focus-filtered `beliefs` out of `static_prefix` into the dynamic tail in `prompt.rs`, so `static_prefix` stays byte-identical across promotions and focus switches within a topic.

### CC-2. Restore Jane Street Socratic prompts, subskill objectives, MicroScaffold foothold, compound-question guard, and even chunk caps

- Add `TOPIC_TITLE`, `SUBSKILL_TITLE`, and `SUBSKILL_NOTES` (plus `NEXT_SUBSKILL_TITLE` and `NEXT_SUBSKILL_NOTES` during Diagnostic) to the tutor dynamic tail in `prompt.rs`.
- Rewrite `SOCRATIC_RULES_PREFIX` to lead with Jane Street's Socratic method (one single thing to answer per turn; force prediction, causal explanation, flaw detection, or transfer; inspect `REASONING` and `CONFIDENCE_PCT`; never flatter, lecture, or accept vague answers; keep permitted explanations to 2 to 4 crisp sentences).
- Add explicit `stage_rules` for `DevilsAdvocate`, `ForcedRetest`, `JustTellMe`, `EdgeCaseProbe`, `TeachBack`, `MicroScaffold`, `DIFFICULTY`, and `Diagnostic` easy-to-hard stepping.
- Make `MicroScaffold` a read-alongside foothold: at most 3 short sentences built from `SUBSKILL_TITLE` and `SUBSKILL_NOTES` with a section pointer, zero verbatim quotes, followed by one prediction question about a consequence the foothold does not state. Add `MAX_SCAFFOLD_CHARS = 700` validation in `validation.rs`.
- Reframe `CLOSED_SOURCE_RULE` so book claims, mechanisms, and terminology stay strictly grounded in `GROUNDING_PASSAGES` (citing pages for book-specific claims) while freely inventing fresh concrete scenarios, counterexamples, and failure traces to test transfer.
- Reject multi-clause compound questions with one `?` (such as `", and what ..."`, `", and how ..."`, `", and would ..."`) in `validate_single_question` while preserving short single-target tags (`"and why?"`, `"and where?"`).
- Divide `MAX_SOURCE_EXCERPT_CHARS` and `TUTOR_GROUNDING_MAX_CHARS` evenly across candidate chunks in both `assemble_architect_prompt_with_rendered_sources` and `append_grounding_tail`.
- Update `MockLlmProvider` (`provider.rs`) to target `NEXT_SUBSKILL` when present during Diagnostic so mock sessions match real diagnostic behavior.

### CC-3. Show verdict feedback, unhide MicroScaffold, wire read-time SkillMap misconceptions, and emit TeachBackSurface

- Add additive `TurnFeedback { verdict: VerdictKind, summary: String }` and `#[serde(default, skip_serializing_if = "Option::is_none")] pub last_feedback: Option<TurnFeedback>` to `ActiveWorkspaceView` (`surface.rs`). Populate it in `deep_study.rs` (omitted in Diagnostic, Final Assessment, and passing Surprise Reviews). Render it cleanly in CLI (`render.rs`) and Rune UI (`components/shell.rs`).
- Render `scaffold_card` expanded by default under `"Foothold"` in `apps/intersect-ui-rune/src/surfaces/prompt_reason.rs`, and delete `hint_open` / `toggle_hint` from `apps/intersect-ui-rune/src/app.rs`.
- Reuse the existing misconception filter in `crates/intersect-daemon/src/session.rs` at read/broadcast time whenever serving `SkillMapSurface` (`view_updated`, `inspect_workspace`, `attach_session`, `resume_session`) so `SkillMapNode.active_misconceptions` stays populated and fresh across resume and reconnect.
- Emit `SemanticSurface::TeachBackSurface` in `deep_study.rs` on `TurnMode::TeachBack` opener turns.

### CC-4. Stop double-calling LLMs on authored turns, gate code exercises on prose books, and remove dead-end intent UI

- In `deep_study.rs` (`finish_frontier_turn`), commit a `CommitSurface::Transition("Preparing an exercise...")` (preserving `last_feedback`) when an authored card is scheduled, instead of displaying a throwaway `PromptAndReasonSurface` question. In `runtime.rs`, fall back to one `InvokeTutorAgent` opener if authoring exhausts retries.
- Add `allow_code_exercises: bool` (default `true` for unsourced or codebase sessions; `false` when attached sources are exclusively `Pdf` or `Markdown`) on `SessionState` and `SessionStarted` (`#[serde(default = "default_true")]`). Gate both `sandbox_exercise_due` and `flaw_spotter_due` on `allow_code_exercises` in `pacer.rs`.
- Remove the dead-end `Ambiguous intent` switch from `new_track_card` in `apps/intersect-ui-rune/src/surfaces/launcher.rs` while keeping `Command::ConfirmIntent` intact for CLI and log replay.

### CC-5. Start placed chapters in DeepStudySession, fix CLI study lookup, and simplify daemon resume

- Add `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pub placement_completed: bool` on `Topic` (`skill.rs`) and `TopicFrontmatter` (`vault/mod.rs`), persisted on `PlacementConfirmed`, with legacy fallback when any subskill in the topic has `mastery_level > 0` or `fsrs.stability > 0.0`.
- In `reducer/mod.rs` (`Command::StartTrack`), start already-placed topics directly in `DeepStudySession` via `start_block` (Cold Recall or Frontier Climb), while unplaced or mid-diagnostic topics still run CurriculumMapping (if unmapped) and Diagnostic.
- Add `--topic-id` and smart existing-topic lookup to `Commands::Study` in `intersect-cli` (`input.rs`, `main.rs`).
- Make `resume_session` in `crates/intersect-daemon/src/session.rs` idempotent on already-open sessions and always push a full `view_updated` snapshot on bind. Document in `docs/daemon-protocol.md` and delete `attach_fallback` and `resume_after_bind` workarounds from `apps/intersect-ui-rune/src/app.rs`.

### CC-6. Zero-key live-LLM DDIA Chapter 5 eval, setup guide, and dogfood gate

- Add an opt-in `#[ignore]` live-LLM eval test in `crates/intersect-cli/tests/live_llm_eval.rs` defaulting to `--provider claude-code --model sonnet --embedder hash` (zero paid API keys) with optional `INTERSECT_EVAL_PDF`, printing the full turn-by-turn transcript for inspection.
- Write `docs/live-study-setup.md` and update `docs/{milestones.md,decisions.md}` with measured live-eval results and zero unmeasured caching claims.
