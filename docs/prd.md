# Product & Technical PRD: Socratic Deep-Study Engine

**Document Status:** Architecture & Product Baseline (Ready for Agent Decomposition)  
**Target Stack:** Rust (CLI-first core daemon), Rune (`anomalyco/rune` native GPU UI), Obsidian-compatible Markdown + SQLite (`FTS5` + `sqlite-vec`), Pluggable LLM Providers  
**Reference Inspirations:**
* Jane Street Socratic Tutor Skill (`https://github.com/janestreet/agent_skills/blob/master/socratic-tutor/SKILL.md`)
* *The Math Academy Way* by Justin Skycak (`https://www.justinmath.com/files/the-math-academy-way.pdf`)
* LearnHarness (`https://github.com/amosblomqvist/learnharness`)
* Rune Native UI Framework (`https://github.com/anomalyco/rune`)

---

# Part I: Product Vision, Pedagogy & Functionality

## 1. Executive Summary & Core Vision

This project is a native, distraction-free deep-study desktop application designed to take learners from novice exposure to durable, independent mastery. It is built **technical-first** (math, programming, systems, finance, engineering) while remaining naturally adaptable to any conceptual domain (history, law, philosophy, economics).

Rather than acting like a passive scrolling chatbot or a flat flashcard deck, the application functions as a **strict personal study desk** that fuses three proven learning philosophies:
1. The structured curriculum, Knowledge Frontier, and hierarchical spaced repetition of *The Math Academy Way*.
2. The uncompromising questioning rigor and anti-hand-waving standards of Jane Street's Socratic method.
3. The active, belief-tracking workspace and local-first inspectability of LearnHarness.

Designing technical-first serves as the strongest stress test: technical subjects have deep, rigid dependency chains, strict right/wrong edge cases, and demand hands-on verification. General domains run on the exact same core engine with wider, shallower dependency graphs and text/argument-centric challenge modes.

---

## 2. Core Pedagogical Philosophy

Most AI learning tools fail in one of two opposite ways: chatbots explain too quickly and foster an illusion of competence, while flat flashcard apps drown learners in disconnected review queues without building integrated mental models. This product resolves that tension through four core pedagogical rules:

* **Guided entry, Socratic ownership:** Novices have tightly bounded working memory, so unguided discovery on brand-new mechanics causes cognitive overload. When a concept is genuinely unfamiliar, the app provides a tight, minimum-effective-dose foothold (a concise explanation or worked example). The moment the learner engages, the training wheels come off and the tutor switches to strict, one-question-at-a-time Socratic probing.
* **Work strictly at the Knowledge Frontier:** Rather than letting learners browse aimlessly or jump into topics missing critical prerequisites, the app continuously tracks what is solid, what is decaying, and what is newly unlocked—serving challenges right at the edge of current competence.
* **Mastery is earned, never given:** Vague or partial answers are never waved through, and the tutor never flatters. Advancing a skill requires proving understanding across multiple independent checks, including unprompted recall after time has passed—and defending correct answers when the tutor plays devil's advocate.
* **Hierarchical Spaced Repetition (FIRe):** Practicing an advanced skill automatically refreshes the foundational subskills used inside it through Fractional Implicit Repetition (FIRe) and Repetition Compression. Conversely, failing a higher-level problem pinpoints weak prerequisites underneath and triggers targeted repair.

---

## 3. End-to-End Learning Lifecycle

Every subject progresses through a disciplined, repeatable cycle built for long-term retention rather than single-session cramming:

1. **Intent Check & Curriculum Mapping:** Before starting, the app confirms whether the learner wants a quick answer or a full mastery track. For a mastery track, it decomposes the subject into a weighted prerequisite map of 4 to 10 concrete subskills (or a multi-level tree for broad subjects), generated from a topic prompt or grounded directly in the learner's own textbooks, papers, notes, or codebases.
2. **No-Teaching Diagnostic:** New topics begin with a 3-to-5 question placement diagnostic ranging from easy to hard. The app withholds teaching and hints during calibration to establish an honest baseline, then presents an initial skill map (rated 0 to 5 per subskill) and proposes a starting focus that the learner can accept or override.
3. **Structured Deep-Study Sessions:** Sitting down for a focused study block (e.g., 30 to 45 minutes) follows a deliberate training rhythm:
   * **Cold Recall Check:** Opens with unannounced, interleaved recall prompts targeting older concepts approaching memory decay—no warm-up, pure signal.
   * **Frontier Climb:** Focuses on one or two subskills sitting right on the Knowledge Frontier through rapid cycles of micro-scaffolding (only when needed), prediction, flaw spotting, and active problem-solving.
   * **Compressed Synthesis:** Closes with one or two richer, multi-concept problems deliberately chosen to tie newly learned frontier skills together with older due prerequisites, building real transfer while clearing review debt implicitly.
   * **Transparent Debrief:** Summarizes how the Knowledge Frontier advanced, which foundations received implicit review credit, and which new beliefs or misconceptions were recorded.
4. **Unannounced Review & Demotion:** Earlier skills reappear without warning during active sessions. Passing extends their review interval; failing immediately lowers the skill's mastery level and shifts focus back to repair the gap.
5. **Integrative Final Assessment:** Once every subskill meets the target level (Level 4: Independent by default, or Level 5: Can Teach for full mastery), the learner faces a mixed exam containing one unseen transfer/recall item per subskill plus at least one multi-subskill integrative problem. Passing completes the track with a summary of historical weak spots; failing drops missed subskills back into active practice.

---

## 4. Workspace Experience & User-Facing Features

To break out of the passive scrolling-chat trap, the interface operates as an adaptive, single-focus workspace:

* **Challenge-Specific Modes:** The canvas morphs to match the cognitive task rather than dumping walls of chat text:
  * *Prediction & Reasoning:* Commit to an outcome and articulate why before seeing the result.
  * *Flaw Spotting:* Inspect a plausible-but-broken proof, code snippet, or argument and pinpoint the exact failure.
  * *Hands-On Technical Verification:* Write real code, SQL queries, formulas, or state traces that are executed and graded against real output rather than verbal hand-waving.
  * *Source Excerpt Interrogation:* Pull real passages, diagrams, or code blocks from the learner's imported PDFs, papers, or repositories and interrogate why they work.
  * *Teach-Back & Edge Cases:* Explain a concept with clarity sufficient to teach it and survive adversarial edge-case probes to earn Level 5 mastery.
* **Thinking Out Loud & Confidence Calibration:** Input surfaces separate the learner's reasoning scratchpad from their final answer and capture a confidence rating (0 to 100%). Low-confidence correct answers trigger devil's advocate probing to rule out lucky guesses; high-confidence mistakes flag deep misconceptions for priority repair.
* **Living Knowledge & Belief Map:** Instead of opaque percentage bars, the app maintains an inspectable record of every subskill's mastery level (0 to 5), memory freshness, and a human-readable log of the learner's *actual beliefs, reasoning patterns, and recurring misconceptions*. Learners own this vault and can inspect or annotate it directly.
* **First-Class Learner Controls:** Predictable commands remain available at every turn without derailing session state:
  * `show progress` opens the live skill map and decay overview.
  * `harder` / `easier` tunes challenge intensity up or down on demand.
  * `just tell me` exits Socratic mode for one turn to provide a direct explanation, then forces an immediate re-test from a different angle so understanding is verified.
  * Clean pause and resume preserves exact state, open misconceptions, and decay schedules across days or weeks.
* **Ambient Capture & External Workflow Integration:** Beyond dedicated deep-study blocks, learners can push confusing excerpts or concepts into their study queue from the terminal, editor, or external AI coding agents, and run short standalone refresher checks whenever foundational concepts approach decay.

---

# Part II: Technical Architecture & Engineering Specification

## 5. Architectural Thesis & Non-Negotiable Invariants

The system is built as a **local-first, CLI-first pedagogical daemon** paired with a thin, API-driven native desktop client. All pedagogical control flow lives in deterministic Rust code rather than fragile natural-language prompts.

Coding agents implementing this system must preserve five invariants:

1. **Deterministic Control Flow:** The Rust engine owns all phase transitions, mastery promotion gates, spaced-repetition schedules, and escape hatches. LLMs generate questions, micro-scaffolds, and structured verdicts, but cannot directly mutate mastery levels or bypass pedagogical rules.
2. **CLI and UI Are Equal Clients:** Every user action, navigation change, and challenge interaction passes through one typed Command/Event bus exposed by the local daemon. Any session playable in the Rune desktop app must be 100% playable and testable headlessly via the CLI.
3. **Semantic UI API:** Agents manipulate the desktop workspace exclusively through coarse-grained, pedagogical UI commands (e.g., opening a flaw-spotting surface with a specific excerpt), never through layout coordinates or low-level widget trees.
4. **Markdown Is Canonical Truth:** All durable learner state (knowledge graphs, mastery history, beliefs, misconceptions) is stored as human-readable, Obsidian-compatible Markdown files. The SQLite database is strictly a derived, rebuildable index.
5. **Single-Focus Active Recall:** The desktop client never defaults to an unbounded chat feed; it renders the single active pedagogical surface dictated by the engine state.

---

## 6. Rust Cargo Workspace & Crate Boundaries

Organize the repository as a Cargo workspace with strict dependency direction (pure domain types at the bottom, transport and UI at the top):

| Crate | Responsibility | Allowed Internal Dependencies |
| :--- | :--- | :--- |
| `tutor-domain` | Pure data models: Skill DAG, Mastery levels (0 to 5), FIRe/FSRS structs, Beliefs/Propositions, Session phases, Commands, Events, and Semantic UI Surface contracts. Zero I/O. | None |
| `tutor-engine` | Pure event-sourced state machine (`(State, Event) -> (State, Vec<Effect>)`), mastery promotion gates, FIRe credit/penalty propagation, FSRS scheduling, and deep-study session pacing. | `tutor-domain` |
| `tutor-memory` | Obsidian Markdown vault parser/serializer, file watcher, SQLite derived store (relational DAG tables, `FTS5` search, `sqlite-vec` source chunk index), and full rebuild pipeline. | `tutor-domain` |
| `tutor-agents` | Pluggable LLM provider traits, cache-optimized prompt/context assembler, structured output parser/validator, and async background worker pool (memory extraction, ingestion, artifact authoring). | `tutor-domain`, `tutor-memory` |
| `tutor-exec` | Sandboxed technical exercise runner (code, SQL, unit tests, symbolic math) returning deterministic execution artifacts to the engine. | `tutor-domain` |
| `tutor-daemon` | Local runtime wiring `tutor-engine`, `tutor-memory`, `tutor-agents`, and `tutor-exec`. Exposes JSON-RPC 2.0 + event stream over Unix socket / Named Pipe / stdio, plus optional MCP server endpoint. | All core crates |
| `tutor-cli` | Thin CLI binary connecting to `tutor-daemon` (or running embedded in-process for single-shot/headless testing). Supports interactive terminal study and `--json` scripting mode. | `tutor-domain`, `tutor-daemon` |
| `tutor-ui-rune` | Native GPU-rendered desktop client built on `anomalyco/rune`. Subscribes to daemon state/surface streams and dispatches typed user Commands. | `tutor-domain` (client SDK only) |

---

## 7. Core Pedagogical Engine (`tutor-engine`)

### 7.1 Event-Sourced Reducer Pattern
All state mutations pass through a pure reducer:
* **Inputs:** `Command` (from CLI, Rune UI, or external agent) or `RuntimeEvent` (LLM structured verdict received, sandbox execution finished, session resumed).
* **Outputs:** Updated `SessionState`, persisted `DomainEvent` log entry, and a list of typed `Effect`s executed asynchronously by `tutor-daemon` (e.g., `InvokeTutorAgent`, `RunSandboxCheck`, `UpdateUiSurface`, `PersistVaultMutation`, `EnqueueBackgroundExtraction`).

This guarantees deterministic testing, exact pause/resume serialization, and full headless replay without live LLM calls.

### 7.2 Macro Lifecycle & Session Pacing
1. **Track Lifecycle Phases:**
   * `IntentGuard`: Ambiguous requests trigger one disambiguation step before initializing a mastery track.
   * `CurriculumMapping`: Decomposes a topic (or ingested source set) into a weighted prerequisite DAG of 4 to 10 concrete subskills (or a multi-branch parent tree for broad domains).
   * `Diagnostic`: 3 to 5 single-question calibration turns stepping easy to hard. Engine hard-blocks teaching, hints, and direct explanations during this phase.
   * `PlacementReview`: Projects initial 0 to 5 estimates and proposed weakest frontier subskill; accepts learner confirmation or manual override.
   * `DeepStudySession`: Active mastery loop governed by the four-stage session pacer below.
   * `FinalAssessment`: Triggered automatically once all subskills meet or exceed target mastery (default Level 4: Independent; optional Level 5: Can Teach). Queues one unseen transfer/recall item per subskill plus at least one multi-subskill integrative problem. Failure demotes missed subskills and returns to `DeepStudySession`.
   * `Completed`: Emits final mastery snapshot and historical weak-area summary.

2. **Deep-Study Session Pacer (Inside `DeepStudySession`):**
   * **Stage 1 — Cold Recall Check:** Selects due/decaying subskills (retrievability below retention threshold) for interleaved, unassisted recall before showing notes.
   * **Stage 2 — Frontier Climb:** Targets 1 to 2 subskills sitting strictly on the **Knowledge Frontier** (prerequisites mastered, target unmastered). Permits one minimum-effective-dose micro-scaffold for Level 0/1 introductions, then locks into Socratic probing.
   * **Stage 3 — Compressed Synthesis:** Selects 1 to 2 multi-concept problems whose prerequisite subgraphs overlap both newly learned frontier skills and older due skills, clearing review debt via repetition compression.
   * **Stage 4 — Session Debrief:** Projects frontier gains, refreshed foundations, and newly logged belief/misconception updates.

### 7.3 Hard Pedagogical & Scheduling Invariants
* **Single-Question Turn Gate:** Validates tutor responses and rejects/retries outputs containing multiple questions or answer leaks before `failed_attempts` reaches the reveal threshold (2 to 3 failed attempts).
* **First-Class Escape Hatches:** `show_progress`, `set_difficulty(harder | easier)`, `just_tell_me`, `pause_session`, and `resume_session` bypass LLM routing as deterministic commands. `just_tell_me` permits one direct explanation and immediately locks the next turn into `ForcedRetest` from a fresh angle.
* **Mastery Promotion Rules (Levels 0 to 5):**
  * The LLM never assigns `mastery_level` directly. It emits a structured `AssessmentVerdict` (`Correct`, `Partial`, `Vague`, `Incorrect`), detected misconceptions, and check category (`Prediction`, `CausalExplanation`, `FlawDetection`, `TransferApplication`, `SandboxVerified`, `EdgeCase`, `TeachBack`).
  * Advancing 1 level requires at least 2 independent verified checks at the current level, including at least 1 unprompted recall check (no explanation or hint within the recent turn window).
  * Correct answers submitted with learner confidence below 50% automatically trigger a `DevilsAdvocate` confirmation turn before granting evidence credit.
  * Level 5 (`CanTeach`) requires passing both an adversarial edge-case check and a teach-back clarity check.
* **Hybrid FIRe + FSRS Scheduling:**
  * Each subskill stores FSRS memory parameters (stability, difficulty, last reviewed timestamp) alongside weighted DAG prerequisite edges (`requires`).
  * **Downward Implicit Credit (FIRe):** Passing a higher-level subskill propagates fractional FSRS credit downward to its prerequisite nodes, extending their intervals without explicit standalone drills.
  * **Upward Failure Routing:** Failing a subskill during review or synthesis checks whether the failure originates in a prerequisite; if so, it flags/demotes the prerequisite and shifts active focus to repair it.
  * **Unannounced Intra-Session Reviews:** At adaptive turn intervals, the engine silently switches turn mode to `SurpriseReview` on an earlier subskill without altering the top-level focus banner. Failing demotes that subskill by 1 level and interrupts current focus for immediate repair.

---

## 8. API-Driven Protocol & Semantic UI Layer

### 8.1 Daemon Transport & Multi-Client Bus
* **IPC Transport:** JSON-RPC 2.0 for request/response commands plus a persistent event stream over Unix Domain Socket (macOS/Linux) or Named Pipe (Windows). Expose a `--stdio` mode so external agents and headless CI tests can spawn and drive the daemon directly without socket management.
* **Client Symmetry:** `tutor-cli` and `tutor-ui-rune` connect to the same local daemon, subscribe to `StatePatch` and `UiSurfaceChanged` events, and submit identical `Command` payloads.

### 8.2 Semantic UI Surface Contract
The daemon maintains an authoritative `ActiveWorkspaceView` consisting of a persistent header state (phase, session stage, stealth-safe focus indicator) and a single active **Semantic Surface**. Agents and the engine update the UI strictly through typed surface descriptors:

| Surface Type | Pedagogical Purpose | Core Structured Payload | User Submission Payload |
| :--- | :--- | :--- | :--- |
| `PromptAndReasonSurface` | Standard Socratic probe, prediction, or micro-scaffold | Prompt markdown, optional scaffold card, optional timer, hint-lock status | `reasoning_scratchpad`, `final_answer`, `confidence_pct` (0 to 100) |
| `FlawSpotterSurface` | Pinpointing broken logic in code, proofs, or arguments | Numbered line/span artifact, language/domain tag, prompt question | `selected_spans`, `explanation`, `confidence_pct` |
| `SandboxExerciseSurface` | Hands-on coding, SQL, or symbolic math execution | Starter artifact, exercise prompt, runnable test specs, last runner output | `submitted_artifact`, `run_request` / `submit_final`, `confidence_pct` |
| `ExcerptInterrogationSurface` | Deep questioning grounded in user PDFs, papers, or repos | Source citation, rendered excerpt/image crop, highlighted anchor, question | `reasoning_scratchpad`, `final_answer`, `confidence_pct` |
| `TeachBackSurface` | Level 5 mastery verification and adversarial defense | Target concept, evaluation focus criteria | `structured_explanation`, `confidence_pct` |
| `SkillMapSurface` | `show_progress`, Placement Review, and Frontier overview | DAG nodes (mastery 0 to 5, FSRS retrievability, frontier badge), edges, belief highlights | `override_focus(subskill_id)` or `return_to_study` |
| `SessionDebriefSurface` | End-of-block summary | Frontier delta, implicit FIRe refreshes, newly recorded misconceptions | `acknowledge` or `start_next_block` |

### 8.3 Rune Desktop Client (`tutor-ui-rune`)
* **Framework Pinning:** Depend on `anomalyco/rune` (`rune` and `rune-kit` crates) pinned to a specific git `rev` on the `dev` branch for reproducible builds.
* **Pure View Projection:** Follow Rune's functional state-to-element rendering pattern (`fn view(state, cx)`). The Rune client holds only the mirrored `ActiveWorkspaceView` and ephemeral input state (draft text, selections, focus, spring animations)—zero pedagogical logic.
* **Keyboard-First Ergonomics:** Bind global shortcuts for submitting answers, toggling the skill map (`show_progress`), dialing difficulty (`harder`/`easier`), running local sandbox tests, and invoking `just_tell_me`.

---

## 9. Memory & Storage Architecture (`tutor-memory`)

### 9.1 Obsidian-Compatible Vault (Canonical Source of Truth)
All durable learner knowledge lives in a plain user-owned folder that opens natively in Obsidian and syncs cleanly via Git or standard cloud storage:

~~~text
vault/
├── config.toml                  # Learner defaults, retention target, provider config
├── topics/
│   └── distributed-systems.md   # Topic overview + root DAG links
├── subskills/
│   └── raft-leader-election.md  # YAML frontmatter (mastery, FSRS, evidence) + [[prereq]] wikilinks
├── beliefs/
│   └── misconceptions.md        # Structured propositions: learner belief, reasoning, status
├── sessions/
│   └── 2026-12-03-session-01.md # Human-readable session log & debrief summary
└── sources/
    └── ddia-ch5.md              # Source metadata + pointer to local PDF/repo/note path
~~~

**Subskill Markdown Frontmatter Contract:**

~~~yaml
id: raft-leader-election
topic: distributed-systems
mastery_level: 3
target_level: 4
prerequisites:
  - "[[logical-clocks]]"
  - "[[quorum-consensus]]"
prerequisite_weights:
  logical-clocks: 0.4
  quorum-consensus: 0.7
fsrs:
  stability: 4.2
  difficulty: 6.1
  last_reviewed: "2026-12-01T14:30:00Z"
  due: "2026-12-05T14:30:00Z"
evidence_at_current_level:
  - turn: 14
    kind: prediction
    unprompted: true
    confidence: 80
~~~

### 9.2 Rebuildable SQLite Index
A single `.tutor-index.sqlite` file resides beside (or inside a hidden directory within) the vault. Deleting it must cause zero data loss; `tutor-memory` rebuilds it cleanly from the Markdown vault and linked source files on startup.

* **Relational Tables:** `subskills`, `dag_edges` (weighted prerequisite graph for sub-millisecond frontier queries and FIRe propagation), `beliefs`, `session_events` (append-only replay log).
* **Full-Text Search (`FTS5`):** Indexes subskill notes, session summaries, and misconceptions for fast keyword lookups.
* **Vector Index (`sqlite-vec`):** Used **exclusively** for chunked user-attached materials (PDFs, textbooks, codebases, imported notes) via lightweight local embeddings, grounding agent excerpts without forcing vector search onto structured prerequisite queries.
* **File Watcher Sync:** Uses the Rust `notify` crate to watch external edits made in Obsidian and incrementally sync modified Markdown files into SQLite.

---

## 10. Agent Topology & Cost Control (`tutor-agents`)

Because deterministic Rust handles orchestration, LLM spend concentrates strictly on pedagogical reasoning quality while background tasks use fast, low-cost models:

| Role | Model Tier | Execution Mode | Responsibility & Output Contract |
| :--- | :--- | :--- | :--- |
| **Live Socratic Tutor** | Frontier reasoning model | Synchronous (per turn) | Generates one tight question (or micro-scaffold when allowed), chooses the active Semantic UI Surface, and outputs a structured `AssessmentVerdict` evaluating the prior turn. |
| **Curriculum Architect** | Frontier reasoning model | Low-frequency (init / replan / final exam) | Decomposes topics or ingested outlines into a weighted prerequisite DAG and authors integrative final assessment problems. |
| **Memory & Belief Extractor** | Fast / low-cost model | Asynchronous (post-turn background worker) | Extracts concrete propositions, mental models, and recurring misconceptions from learner scratchpads to patch `/beliefs/` in the vault. |
| **Source Ingestion Worker** | Fast / low-cost model | Asynchronous (on file/repo import) | Parses PDFs, Markdown folders, or codebases into semantic chunks, extracts core concepts, and populates `sqlite-vec` + `/sources/`. |
| **Exercise & Artifact Author** | Mid-tier / fast model | On-demand (triggered by Tutor effect) | Generates flaw-spotting snippets, runnable test harnesses for `tutor-exec`, or structured excerpts for rich UI surfaces. |

**Prompt Caching & Bounded Context Strategy:**
1. **Static Cacheable Prefix:** Core Jane Street Socratic rules + current track's compact DAG summary + active misconceptions for the current subskill neighborhood.
2. **Dynamic Tail:** Only the current subskill's short exchange window (3 to 6 turns), active Rust-enforced `TurnMode` constraints (e.g., `ForcedRetest`, `DevilsAdvocate`, `SurpriseReview`), the learner's latest `reasoning_scratchpad`, `final_answer`, `confidence_pct`, and deterministic `tutor-exec` stdout/stderr. Raw multi-hour transcripts are never replayed into the live tutor prompt.

---

## 11. Sandboxed Technical Verification (`tutor-exec`)

`tutor-exec` exposes an extensible `Evaluator` trait to verify practical technical exercises on actual output:

* **Initial Built-in Evaluators:** Rust (`cargo test` / single-file `rustc`), Python (`pytest` / script runner), SQL (in-memory SQLite query verifier), and symbolic/numeric math checking.
* **Isolation & Safety:** Runs with strict wall-clock timeouts, memory ceilings, disabled network access, and ephemeral temporary directories (with an optional container/WASM isolation backend).
* **Engine Integration:** On `SandboxExerciseSurface` submission, `tutor-daemon` executes `tutor-exec` *before* calling the Live Tutor, feeding exact compiler errors, test diffs, or query results directly into the tutor's evaluation context.

---

## 12. CLI & External Agent Ecosystem

* **Core CLI Commands:**
  * `tutor start "topic" [--source path] [--target 4|5]` — Runs intent guard, curriculum mapping, and diagnostic.
  * `tutor study [topic]` — Starts a structured deep-study block (Cold Recall -> Frontier -> Synthesis -> Debrief).
  * `tutor review [--quick]` — Runs a short standalone spaced-repetition refresher on due items.
  * `tutor capture "concept or excerpt" [--source file:line]` — Sends a confusing concept from terminal or editor into the frontier queue.
  * `tutor ingest path/to/pdf-or-repo` — Triggers async source chunking and optional DAG generation.
  * `tutor ui inspect` / `tutor ui dispatch payload.json` — Inspects active desktop UI state or drives Rune surfaces programmatically.
* **MCP Server Mode:** `tutor-daemon --mcp` exposes tools (`get_knowledge_frontier`, `log_misconception`, `queue_study_item`, `open_surface`) so external coding agents (Claude Code, OpenCode, Cursor) can hand off complex newly written code for a quick ownership check inside the desktop app.

---

## 13. Phased Implementation Roadmap (Agent Milestones)

Execute strictly in sequence, keeping all headless pedagogical tests green before introducing GPU UI complexity:

| Milestone | Scope | Verification & Exit Criteria |
| :--- | :--- | :--- |
| **M1: Domain, Vault & Headless Loop** | Build `tutor-domain`, `tutor-engine`, `tutor-memory` (Markdown + relational SQLite), and `tutor-cli` (in-process). Implement Intent Guard, DAG creation, Diagnostic, Teaching loop, escape hatches, and promotion gates with a mock LLM plus one live provider. | Unit and property tests verify every invariant (no premature reveal, mandatory retest, 2-check promotion, low-confidence devil's advocate). Deleting `.tutor-index.sqlite` rebuilds cleanly from Markdown. |
| **M2: FIRe, FSRS & Belief Memory** | Add FSRS scheduling, weighted DAG FIRe credit/penalty propagation, Deep-Study session pacer (Cold Recall -> Frontier -> Synthesis -> Debrief), unannounced surprise reviews, and async Memory/Belief Extractor worker. | Simulated multi-week replay tests confirm downward implicit credit reduces review load, failures demote and reroute to weak prerequisites, and beliefs persist cleanly to Obsidian Markdown. |
| **M3: Local Daemon & Semantic UI API** | Extract `tutor-daemon` over JSON-RPC + event stream (Unix socket + stdio). Implement `ActiveWorkspaceView` and all Semantic Surface contracts; update `tutor-cli` to act purely as a daemon client. | Two concurrent CLI clients (or CLI + automated script) observe synchronized live state updates and can drive every surface via `--json` commands. |
| **M4: Native Rune Desktop Client** | Build `tutor-ui-rune` pinned to `anomalyco/rune` (`dev` rev). Render `PromptAndReasonSurface` (scratchpad + confidence slider), `FlawSpotterSurface`, `SkillMapSurface`, and `SessionDebriefSurface` with keyboard shortcuts. | Full deep-study session runs natively in Rune with zero business logic inside `tutor-ui-rune`; external CLI commands visibly switch surfaces in the running window. |
| **M5: Verifiers, Ingestion & MCP** | Add `tutor-exec` (SQLite/Python/Rust evaluators + `SandboxExerciseSurface`), `sqlite-vec` PDF/repo ingestion (`ExcerptInterrogationSurface`), and `tutor-daemon --mcp` for external coding-agent handoffs. | End-to-end test: ingest local code file -> complete sandboxed coding exercise verified by real test output -> trigger capture from external MCP client -> verify belief logged to vault. |
