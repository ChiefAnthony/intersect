# Milestone 5 implementation plan

This plan covers Milestone 5 from [milestones.md](milestones.md) without editing any file inside `apps/intersect-ui-rune/`. It delivers a new `crates/intersect-exec` crate for sandboxed Rust, Python, SQLite SQL, and math execution, pre-tutor execution wired into `SandboxExerciseSurface` across the engine, daemon, and CLI, and `intersect daemon --mcp` exposing `get_knowledge_frontier`, `log_misconception`, `queue_study_item`, and `open_surface`.

## Grounding

### Current behavior

Milestones 1 through 4 are complete on `master` at commit `928a94a`.

- `crates/intersect-domain/src/surface.rs` already defines `SemanticSurface::SandboxExerciseSurface`, `TestSpec`, and `UserSubmission::SandboxExercise`.
- `crates/intersect-domain/src/skill.rs` already defines `CheckKind::SandboxVerified`.
- `apps/intersect-ui-rune/src/surfaces/sandbox_exercise.rs` already renders `SandboxExerciseSurface`, and `apps/intersect-ui-rune/src/app.rs` dispatches `UserSubmission::SandboxExercise` with `submit_final: false` on `Cmd+Shift+Enter` (**Run Tests**) and `submit_final: true` on `Cmd+Enter` (**Submit Final**).
- `apps/intersect-ui-rune/tests/live_daemon.rs` already answers `SandboxExerciseSurface` in `answer_active_surface` by submitting `starter_artifact` with `submit_final: true`.
- No crate in the workspace executes learner code, SQL, or math. Neither `intersect-engine` nor `intersect-agents` produces `SandboxExerciseSurface`.
- `crates/intersect-cli/src/render.rs` falls through to raw JSON for `SandboxExerciseSurface`, and `crates/intersect-cli/src/main.rs` routes it to `prompt_step` instead of a sandbox input loop.
- `crates/intersect-daemon/src/session.rs` enforces one daemon per vault with `VaultDaemonLock` and one shared `BeliefWorker`. `Commands::Daemon` in `crates/intersect-cli/src/main.rs` supports `--socket`, `--stdio`, and `--idle-timeout`, with no `--mcp` mode.

### Target behavior

1. `crates/intersect-exec` executes Rust, Python, SQLite SQL, and math submissions behind `Evaluator` and `IsolationBackend` traits with strict timeouts, output caps, cleared environments, ephemeral temp directories, POSIX resource limits, and macOS `sandbox-exec` network denial.
2. `intersect-agents` authors `SandboxExerciseArtifact` payloads via `ExerciseAuthor` and injects deterministic execution results into `TutorPromptParams`'s dynamic tail so the static prompt prefix stays byte-identical.
3. `intersect-engine` schedules `SandboxExerciseSurface` during `FrontierClimb`, updates `last_runner_output` on `submit_final: false` without advancing mastery or FSRS, and hard-gates final verdicts on `submit_final: true` so failing runs never earn `VerdictKind::Correct` and always record `CheckKind::SandboxVerified`.
4. `intersect-daemon` runs `intersect-exec` before invoking `LiveSocraticTutor` on `SandboxExerciseSurface`, validates authored exercises against their reference solution before presenting them, and exposes additive JSON-RPC methods for external tools.
5. `intersect-cli` renders `SandboxExerciseSurface` cleanly, supports interactive test runs and final submission, and provides `intersect daemon --mcp` as a stdio MCP server bridged to the vault's Unix-socket daemon.

### Scope and UI-isolation constraints

Parallel sub-agents are editing `apps/intersect-ui-rune/` in a separate worktree. To keep future merges free of conflicts and keep the UI build green, Milestone 5 obeys five constraints.

1. **Zero edits in `apps/intersect-ui-rune/`.** All changes stay in `crates/*`, root `Cargo.toml`, and `docs/*`.
2. **Freeze existing `SemanticSurface` shapes and UI-matched enums.** `apps/intersect-ui-rune/src/surfaces/mod.rs` destructures every field of `SemanticSurface::SandboxExerciseSurface` without `..`, and `apps/intersect-ui-rune/src/transport/fixture.rs` matches every variant of `Command` exhaustively. Do not add fields to existing `SemanticSurface` variants. Do not add variants to `Command`, `SemanticSurface`, `UserSubmission`, `TrackPhase`, `SessionStage`, `TurnMode`, or `RpcError`.
3. **Add new M5 state transitions only in backend-owned enums.** New events and actions live in `DomainEvent`, `RuntimeEvent`, `Effect`, and additive JSON-RPC methods in `crates/intersect-protocol`. `apps/intersect-ui-rune` never matches `DomainEvent`, `RuntimeEvent`, or `Effect`, and `apps/intersect-ui-rune/tests/stub_daemon.rs` has a wildcard arm for unknown RPC methods.
4. **Preserve learner drafts on `Run Tests` without UI edits.** On `submit_final: false`, the engine echoes the learner's latest `submitted_artifact` in `SandboxExerciseSurface.starter_artifact` alongside `last_runner_output: Some(summary)` while keeping the original starter in `SessionState`. Because `apps/intersect-ui-rune/src/app.rs` seeds `artifact_draft` from `starter_artifact`, unmodified Rune clients retain the learner's code across test runs.
5. **Keep mock sandbox execution fast.** `MockLlmProvider` uses an in-memory `SqlEvaluator` exercise by default so unmodified `apps/intersect-ui-rune/tests/live_daemon.rs` stays fast and green.

### Baseline

Measured on `master` at commit `928a94a`:

- `cargo fmt --all --check` passed.
- `cargo clippy --workspace --all-targets -- -D warnings` passed with zero warnings.
- `cargo test --workspace` passed `intersect-agents` (33 tests), `attribution_repair_tests` (1 test), `cli_e2e_tests` (8 tests), and the 3 non-socket tests in `crates/intersect-cli/tests/daemon_cli_tests.rs`.
- Five Unix-socket tests in `crates/intersect-cli/tests/daemon_cli_tests.rs` failed inside this agent's sandbox because the sandbox restricts socket binding. Run `scripts/check-all.sh` on the host outside the socket-restricted sandbox at each wave boundary and before closing Milestone 5.

## Settled design defaults

These defaults govern implementation unless changed before Wave 0 starts.

1. **MCP daemon bridge.** `intersect daemon --mcp` speaks MCP JSON-RPC 2.0 over stdin and stdout and connects to the vault's Unix-socket daemon (auto-spawning it when absent, or using an in-memory duplex daemon in `--embedded` and tests). It never takes `VaultDaemonLock` directly, so it coexists with an open Rune desktop window and broadcasts `open_surface` updates live.
2. **Session rule for `open_surface`.** `open_surface` accepts an optional `session_id`. When omitted, it targets the sole open study session. If zero or multiple sessions are open, it returns a clear `RpcError::NotFound` or `RpcError::InvalidParams` error rather than starting a session implicitly.
3. **Carry-forward scope.** Unrelated M4 items (`AlreadyOpen` error typing, `ConfirmIntent { mastery_track: false }` quick-answer behavior, and header layout below 1000 px) stay out of Milestone 5.
4. **Evaluator runtimes.** `RustEvaluator` compiles and runs single-file `rustc --test` offline by default. `PythonEvaluator` prefers `pytest` when installed and falls back to stdlib `unittest`. `SqlEvaluator` runs in-memory `rusqlite` behind strict SQLite authorizer and limit containment (defensive config, zero attached databases, denied `ATTACH`, `DETACH`, `PRAGMA`, and `VACUUM`, `SQLITE_LIMIT_LENGTH`, `PRAGMA max_page_count`, `progress_handler` step budget, wall-clock `InterruptHandle` deadline, and row and byte caps). If hard OS process memory limits are later required for SQL, `SqlEvaluator` can run in a helper subprocess behind `IsolationBackend`. `MathEvaluator` runs pure Rust with no subprocess.
5. **MCP framing.** Implement the small MCP stdio protocol (`initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`) directly on `serde_json` and `tokio::io` in `crates/intersect-daemon/src/mcp.rs` instead of pulling an external MCP SDK crate.

## Data shapes and boundaries

### Domain (`crates/intersect-domain`)

Add these types in `crates/intersect-domain/src/surface.rs` and re-export them from `crates/intersect-domain/src/lib.rs`:

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxLanguage {
    Rust,
    Python,
    Sql,
    Math,
}

impl SandboxLanguage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Python => "python",
            Self::Sql => "sql",
            Self::Math => "math",
        }
    }
}

/// Engine-held sandbox exercise including hidden tests and reference solution.
/// Hidden fields live only in session events and state, never in ActiveWorkspaceView.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxExerciseArtifact {
    pub language: SandboxLanguage,
    pub starter_artifact: String,
    pub exercise_prompt: String,
    pub test_specs: Vec<TestSpec>,
    pub test_code: String,
    pub reference_solution: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxRunResult {
    pub passed: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub summary: String,
}
```

Add `validate_sandbox_artifact(artifact: &SandboxExerciseArtifact) -> Result<(), String>` to reject empty prompts, empty starter code, empty `test_specs`, empty `test_code`, or empty `reference_solution`.

Add these append-only variants in `crates/intersect-domain/src/protocol.rs` in the waves that implement their handlers (leaving all existing variants untouched so `crates/intersect-memory/tests/fixtures/m1_session.events.jsonl` stays byte-compatible):

- **Added in Wave 2** (with engine and daemon handlers):
  - `DomainEvent::SandboxExercisePresented { artifact: SandboxExerciseArtifact, view: ActiveWorkspaceView }`
  - `DomainEvent::SandboxRunRecorded { result: SandboxRunResult, submit_final: bool, view: ActiveWorkspaceView }`
  - `RuntimeEvent::SandboxExerciseAuthored { artifact: SandboxExerciseArtifact }`
  - `RuntimeEvent::SandboxCheckCompleted { result: SandboxRunResult, submit_final: bool }`
  - `Effect::AuthorSandboxExercise { subskill_id: SubskillId, difficulty: DifficultyBias }`
  - `Effect::RunSandboxCheck { artifact: SandboxExerciseArtifact, submitted_artifact: String, submit_final: bool }`
- **Added in Wave 4** (with MCP and daemon `open_surface` handlers):
  - `DomainEvent::ExternalSurfaceOpened { surface: SemanticSurface, sandbox_artifact: Option<SandboxExerciseArtifact>, flaw_artifact: Option<FlawSpotterArtifact>, view: ActiveWorkspaceView }`
  - `RuntimeEvent::ExternalSurfaceRequested { surface: SemanticSurface, sandbox_artifact: Option<SandboxExerciseArtifact>, flaw_artifact: Option<FlawSpotterArtifact> }`

### Engine state (`crates/intersect-engine/src/state.rs`)

Extend `SessionState` and `PacerState` in Wave 2 with replay-only fields:

- `SessionState.pending_sandbox_exercise: Option<SandboxExerciseArtifact>`
- `SessionState.pending_sandbox_result: Option<SandboxRunResult>`
- `SessionState.awaiting_sandbox_check: bool`
- `PacerState.turns_since_sandbox: u8`

State projection rules:

1. On `DomainEvent::LearnerSubmitted { turn, submission, .. }`:
   - For `UserSubmission::SandboxExercise { submit_final, .. }`, store `pending_submission = Some(submission)`, set `awaiting_sandbox_check = true`, and set `awaiting_tutor_turn = false`. Only advance `self.turn` when `submit_final` is true so repeated non-final test runs cannot escape `within_hint_window`.
   - For all other submissions, keep existing behavior (`pending_submission = Some(submission)`, `awaiting_tutor_turn = true`, `self.turn = *turn`).
2. On `DomainEvent::SandboxRunRecorded { result, submit_final, view }`:
   - Always clear `awaiting_sandbox_check = false` and set `active_view = view`.
   - When `submit_final` is false (**Run Tests**), clear `pending_submission = None`, clear `pending_sandbox_result = None`, keep `awaiting_tutor_turn = false`, and keep `pending_sandbox_exercise` intact. Replay at this boundary leaves the session idle and ready for another test run or final submission.
   - When `submit_final` is true (**Submit Final**), retain `pending_submission`, store `pending_sandbox_result = Some(result)`, and set `awaiting_tutor_turn = true`.
3. On `DomainEvent::TutorTurnCommitted`:
   - Clear `pending_submission`, `pending_sandbox_exercise`, `pending_sandbox_result`, and `awaiting_sandbox_check`.
4. Guards and recovery:
   - `Command::SubmitAnswer` and `Command::OverrideFocus` reject while `state.pending_submission.is_some() || state.awaiting_tutor_turn || state.awaiting_sandbox_check`.
   - `pending_recovery_effects` in `crates/intersect-daemon/src/runtime.rs` checks `state.awaiting_sandbox_check` before `owes_tutor` and re-emits `Effect::RunSandboxCheck` from `pending_sandbox_exercise` and `pending_submission`. After a completed non-final run, `pending_submission`, `awaiting_sandbox_check`, and `awaiting_tutor_turn` are all clear, so `pending_recovery_effects` returns empty.

### Execution crate (`crates/intersect-exec`)

Depends only on `intersect-domain` plus workspace runtime crates (`rusqlite`, `tempfile`, `thiserror`, `serde`, `serde_json`, `tokio`, `libc`).

```rust
pub struct RunSpec {
    pub program: String,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub denied_read_paths: Vec<PathBuf>,
    pub stdin: Option<String>,
    pub limits: ExecutionLimits,
}

pub struct ExecutionLimits {
    pub timeout: Duration,
    pub max_memory_bytes: u64,
    pub max_cpu_seconds: u64,
    pub max_output_bytes: usize,
    pub max_sql_value_bytes: usize,
    pub max_sql_pages: u32,
    pub max_sql_rows: usize,
    pub max_sql_vm_steps: u64,
    pub deny_network: bool,
}

pub trait IsolationBackend: Send + Sync {
    fn run<'a>(
        &'a self,
        spec: &'a RunSpec,
    ) -> BoxFuture<'a, Result<RawProcessOutput, ExecError>>;
}

pub trait Evaluator: Send + Sync {
    fn language(&self) -> SandboxLanguage;
    fn evaluate<'a>(
        &'a self,
        artifact: &'a SandboxExerciseArtifact,
        submitted: &'a str,
        limits: &'a ExecutionLimits,
    ) -> BoxFuture<'a, Result<SandboxRunResult, ExecError>>;
}
```

- `ProcessIsolation` implements `IsolationBackend`. It clears the environment, keeps minimal `PATH` and `TMPDIR` pointing into the ephemeral `TempDir`, sets POSIX `rlimits` (`RLIMIT_CPU`, `RLIMIT_FSIZE`, `RLIMIT_NOFILE`, and `RLIMIT_AS` where supported), enforces `timeout` with process-group kill, truncates stdout and stderr at `max_output_bytes`, and wraps commands in macOS `sandbox-exec` with network denied, writes restricted to the temp directory, and reads denied on `denied_read_paths` (including the Intersect vault root so learner code cannot read hidden session logs or answer keys).
- `SqlEvaluator` hardens its in-memory `rusqlite::Connection` before running any authored setup SQL, learner SQL, or assertion SQL. It enables `SQLITE_DBCONFIG_DEFENSIVE`, disables `SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION`, `SQLITE_DBCONFIG_ENABLE_ATTACH_WRITE`, `SQLITE_DBCONFIG_ENABLE_ATTACH_CREATE`, and `SQLITE_DBCONFIG_TRUSTED_SCHEMA`, sets `SQLITE_LIMIT_ATTACHED = 0`, `SQLITE_LIMIT_LENGTH = max_sql_value_bytes`, `SQLITE_LIMIT_SQL_LENGTH`, `SQLITE_LIMIT_EXPR_DEPTH`, and `SQLITE_LIMIT_COMPOUND_SELECT`, sets `PRAGMA max_page_count` before installing a strict authorizer allow-list (allowing safe in-memory DDL and DML while denying `Attach`, `Detach`, `Pragma`, `Vacuum`, and external file actions), enforces `max_sql_vm_steps` via `progress_handler`, enforces wall-clock `timeout` via `Connection::get_interrupt_handle`, and caps fetched rows at `max_sql_rows` and serialized output at `max_output_bytes`.
- `EvaluatorRegistry` maps `SandboxLanguage` to `Arc<dyn Evaluator>` for `SqlEvaluator`, `MathEvaluator`, `PythonEvaluator`, and `RustEvaluator`.

### Additive daemon protocol (`crates/intersect-protocol`)

Record every new method under "Changes since freeze" in [daemon-protocol.md](daemon-protocol.md):

- `get_knowledge_frontier`. Accepts an optional `topic_id` and returns per-topic frontier subskills, mastery levels, FSRS retrievability, due counts, and active misconceptions.
- `log_misconception`. Accepts `subskill_id`, `proposition`, and `reasoning_pattern`, then writes `BeliefRecord { status: ActiveMisconception, .. }` atomically through the daemon's vault and SQLite index using `belief_id_for`.
- `create_capture`. Accepts `concept` and an optional `source: SourceRef`, then writes `CaptureItem` to `vault/captures/<id>.md` and the SQLite index.
- `open_surface`. Accepts an optional `session_id`, a `surface: SemanticSurface`, an optional `sandbox_artifact: SandboxExerciseArtifact`, and an optional `flaw_artifact: FlawSpotterArtifact`. It reduces `RuntimeEvent::ExternalSurfaceRequested` on the target session actor and broadcasts `view_updated` to all attached clients.

## Waves

Run every wave from a clean base. Do not start a wave while the previous wave's verification command is red.

| Wave | Name | Owns | Depends on |
| :--- | :--- | :--- | :--- |
| 0 | Shared value types and additive protocol | `crates/intersect-domain/src/{surface,lib}.rs`, `crates/intersect-domain/tests/*`, `crates/intersect-protocol/src/{lib,wire}.rs`, `crates/intersect-protocol/tests/*`, `docs/daemon-protocol.md` | None |
| 1 | Sandboxed evaluator crate | `Cargo.toml`, `crates/intersect-exec/*` | Wave 0 |
| 2 | Sandbox events, engine, agents, and daemon hook | `crates/intersect-domain/src/protocol.rs`, `crates/intersect-agents/src/{prompt,roles,provider}.rs`, `crates/intersect-agents/tests/*`, `crates/intersect-engine/src/{state,pacer,reducer/mod,reducer/deep_study}.rs`, `crates/intersect-engine/tests/*`, `crates/intersect-daemon/Cargo.toml`, `crates/intersect-daemon/src/{core,runtime}.rs`, `crates/intersect-daemon/tests/*` | Wave 1 |
| 3 | CLI rendering and interactive sandbox loop | `crates/intersect-cli/src/{render,input,main}.rs`, `crates/intersect-cli/tests/*` | Wave 2 |
| 4 | MCP stdio server, `open_surface` events, and milestone closure | `crates/intersect-domain/src/protocol.rs`, `crates/intersect-engine/src/{state,reducer/mod}.rs`, `crates/intersect-daemon/src/{session,rpc,mcp,lib}.rs`, `crates/intersect-daemon/tests/*`, `crates/intersect-cli/src/{client,main}.rs`, `crates/intersect-cli/tests/*`, `docs/{milestones,roadmap,decisions,daemon-protocol}.md` | Wave 3 |

### Wave 0. Shared value types and additive protocol

1. **Outcome.** All Milestone 5 value types and additive protocol payloads compile and round-trip through serde across the entire workspace without modifying any Rune UI file or introducing unhandled enum variants.
2. **Owned files.** `crates/intersect-domain/src/{surface,lib}.rs`, `crates/intersect-domain/tests/*`, `crates/intersect-protocol/src/{lib,wire}.rs`, `crates/intersect-protocol/tests/*`, and `docs/daemon-protocol.md`.
3. **Dependencies.** None.
4. **Smallest safe unit.** Add `SandboxLanguage`, `SandboxExerciseArtifact`, `validate_sandbox_artifact`, `SandboxRunResult`, and the four additive protocol method constants and wire structs plus golden fixture tests. Do not add `DomainEvent`, `RuntimeEvent`, or `Effect` variants until Waves 2 and 4 add their real handlers. Keep existing `Command`, `SemanticSurface`, `UserSubmission`, `TrackPhase`, `SessionStage`, `TurnMode`, and `RpcError` definitions unchanged.
5. **Verification.**
   - `cargo fmt --all --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p intersect-domain -p intersect-memory -p intersect-protocol`
   - `(cd apps/intersect-ui-rune && cargo check --all-targets)` (regression check proving zero breakage in the untouched UI workspace)
6. **Stop condition.** Stop if `cargo clippy --workspace --all-targets -- -D warnings` fails, if `apps/intersect-ui-rune` fails `cargo check --all-targets`, or if `crates/intersect-memory/tests/golden_fixture_tests.rs` fails to load `m1_session.events.jsonl`.

### Wave 1. Sandboxed evaluator crate (`crates/intersect-exec`)

1. **Outcome.** `crates/intersect-exec` evaluates Rust, Python, SQLite SQL, and math submissions with deterministic passing and failing results, strict filesystem and memory containment, bounded output, timeout kills, and network denial.
2. **Owned files.** Root `Cargo.toml` (add `"crates/intersect-exec"` to `members` and `libc` to workspace dependencies if needed) and all files under `crates/intersect-exec/`.
3. **Dependencies.** Wave 0.
4. **Smallest safe unit.** Build `IsolationBackend` and `ProcessIsolation` first, confining `unsafe` strictly to POSIX `setrlimit` inside one small `isolation/unix.rs` module and adding `denied_read_paths` enforcement in the macOS `sandbox-exec` profile. Build `SqlEvaluator` with the full SQLite containment stack (defensive db configs, `SQLITE_LIMIT_ATTACHED = 0`, `SQLITE_LIMIT_LENGTH`, `PRAGMA max_page_count`, strict authorizer allow-list denying `Attach`, `Detach`, `Pragma`, `Vacuum`, and file I/O, `progress_handler` step budget, `InterruptHandle` wall-clock timeout, and row and output byte caps) applied to both authored setup SQL and learner SQL. Build `MathEvaluator` (pure-Rust expression parser plus multi-point numeric tolerance check), `PythonEvaluator` (`pytest` or stdlib `unittest`), and `RustEvaluator` (single-file `rustc --test` offline). Expose `EvaluatorRegistry::default_local()`.
5. **Verification.**
   - `cargo test -p intersect-exec`
   - Tests prove failing then passing SQL queries with row diffs, `ATTACH DATABASE` rejected with zero reads or writes to an outside file, `VACUUM INTO` rejected without creating an external file, oversized `SELECT zeroblob(67108864)` rejected at `SQLITE_LIMIT_LENGTH` without allocating the blob, infinite SQL recursive CTEs aborted by the step limit or deadline, failing then passing math formulas with tolerance, failing then passing Python tests, failing then passing single-file Rust tests, wall-clock timeouts killing spinning child processes, output truncation at the byte cap, and macOS `sandbox-exec` rejecting an outbound socket attempt and a read inside `denied_read_paths` (run on host when nested Seatbelt returns `EPERM`).
6. **Stop condition.** Stop if `ATTACH` or `VACUUM INTO` touches any external file, if an oversized `SELECT` bypasses `max_sql_value_bytes`, if a timed-out test leaves orphan child processes behind, or if `ProcessIsolation` permits writes outside the temp directory.

### Wave 2. Sandbox events, engine, agents, and daemon pre-tutor hook

1. **Outcome.** A deep-study session authors, presents, runs repeatedly without blocking, and grades a `SandboxExerciseSurface` end to end with real `intersect-exec` output injected into `LiveSocraticTutor` and hard-gated in Rust.
2. **Owned files.** `crates/intersect-domain/src/protocol.rs`, `crates/intersect-agents/src/{prompt,roles,provider}.rs`, `crates/intersect-agents/tests/*`, `crates/intersect-engine/src/{state,pacer,reducer/mod,reducer/deep_study}.rs`, `crates/intersect-engine/tests/*`, `crates/intersect-daemon/Cargo.toml`, `crates/intersect-daemon/src/{core,runtime}.rs`, and `crates/intersect-daemon/tests/*`.
3. **Dependencies.** Wave 1.
4. **Smallest safe unit.**
   - In `intersect-domain`, add `DomainEvent::{SandboxExercisePresented, SandboxRunRecorded}`, `RuntimeEvent::{SandboxExerciseAuthored, SandboxCheckCompleted}`, and `Effect::{AuthorSandboxExercise, RunSandboxCheck}` in `crates/intersect-domain/src/protocol.rs`.
   - In `intersect-agents`, add `ExerciseAuthor::author_sandbox_exercise_with_feedback`, a `ROLE=sandbox_author` prompt, a deterministic SQL exercise in `MockLlmProvider`, and an optional `sandbox_result: Option<&SandboxRunResult>` field on `TutorPromptParams` rendered only in the dynamic tail (`SANDBOX_RESULT=...`). Keep the static prefix identical across turns.
   - In `intersect-engine`, add the `SessionState` fields and projection arms in `state.rs`, and handle `SandboxExerciseAuthored`, `SubmitAnswer` for `UserSubmission::SandboxExercise` (emitting `Effect::RunSandboxCheck`), `SandboxCheckCompleted`, and `gate_sandbox_verdict`. On `submit_final: false`, clear `pending_submission`, `awaiting_sandbox_check`, and `awaiting_tutor_turn`, keep `state.turn` unchanged, retain `pending_sandbox_exercise`, and update `starter_artifact` and `last_runner_output` without advancing mastery or FSRS. On `submit_final: true`, keep `pending_submission`, store `pending_sandbox_result`, trigger `InvokeTutorAgent`, set `CheckKind::SandboxVerified`, and cap failed runs below `VerdictKind::Correct`. Guard `SubmitAnswer` and `OverrideFocus` on `awaiting_sandbox_check`. Schedule `AuthorSandboxExercise` in `FrontierClimb` without colliding with `FlawSpotter` or `SurpriseReview`.
   - In `intersect-daemon`, wire `EvaluatorRegistry` into `Core` (passing the vault root in `denied_read_paths`), update `pending_recovery_effects` in `runtime.rs` to check `awaiting_sandbox_check` before `owes_tutor`, handle `Effect::AuthorSandboxExercise` (retrying if `validate_sandbox_artifact` or running `reference_solution` through `intersect-exec` fails), and handle `Effect::RunSandboxCheck`. Preserve the wire no-leak invariant so `test_code` and `reference_solution` never appear in `ActiveWorkspaceView`.
5. **Verification.**
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p intersect-domain -p intersect-agents -p intersect-engine -p intersect-daemon`
   - Engine proptest replay determinism stays green.
   - Engine and replay test runs two consecutive non-final `Run Tests` submissions, replays the event log after the second non-final run, confirms `pending_submission.is_none()`, `!awaiting_sandbox_check`, `!awaiting_tutor_turn`, `state.turn` unchanged, and `pending_recovery_effects` empty, then completes a `Submit Final` submission on the same exercise.
   - Static-prefix prompt test confirms `SANDBOX_RESULT` never alters the static prefix.
   - Daemon test executes a failing SQL submission (`submit_final: false`), confirms `last_runner_output` contains the real failure diff and mastery is unchanged, then executes a passing submission (`submit_final: true`) and confirms real passing output reaches the tutor and records `CheckKind::SandboxVerified`.
   - Wire no-leak test asserts `test_code` and `reference_solution` never appear in serialized `view_updated` or `inspect_workspace` JSON.
6. **Stop condition.** Stop if `MockLlmProvider` breaks any existing M1, M2, or M3 test, if a second `Run Tests` call fails with `TutorTurnPending`, or if `apps/intersect-ui-rune/tests/live_daemon.rs` stops reaching the block debrief.

### Wave 3. CLI rendering and interactive sandbox loop

1. **Outcome.** Learners and scripts can play a `SandboxExerciseSurface` interactively and in `--json` mode via `intersect`.
2. **Owned files.** `crates/intersect-cli/src/{render,input,main}.rs` and `crates/intersect-cli/tests/*`.
3. **Dependencies.** Wave 2.
4. **Smallest safe unit.**
   - Add a `SemanticSurface::SandboxExerciseSurface` arm to `render_surface` in `crates/intersect-cli/src/render.rs` showing language, prompt, `test_specs`, current starter or draft code, and `last_runner_output`.
   - Add `sandbox_step` in `crates/intersect-cli/src/main.rs` reading code inline (terminated by an `END` sentinel) or from `@<file-path>`, asking whether to `run` (`submit_final: false`) or `submit` (`submit_final: true`), and honoring command words (`pause`, `show progress`, `just tell me`, `harder`, `easier`, `quit`).
   - Add CLI integration tests covering both `--json` and interactive rendering for a failing test run followed by a passing final submission.
5. **Verification.**
   - `cargo test -p intersect-cli`
   - Trunk regression check on host running `scripts/check-all.sh` to confirm root workspace tests and unmodified `apps/intersect-ui-rune` tests (including `live_daemon`) all pass.
6. **Stop condition.** Stop if `scripts/check-all.sh` regresses any existing CLI or Rune UI test.

### Wave 4. `intersect daemon --mcp`, `open_surface` events, and milestone closure

1. **Outcome.** External coding agents connect over MCP stdio to query the knowledge frontier, log misconceptions, queue study captures, and open a `SemanticSurface` live for attached clients.
2. **Owned files.** `crates/intersect-domain/src/protocol.rs`, `crates/intersect-engine/src/{state,reducer/mod}.rs`, `crates/intersect-daemon/src/{session,rpc,mcp,lib}.rs`, `crates/intersect-daemon/tests/*`, `crates/intersect-cli/src/{client,main}.rs`, `crates/intersect-cli/tests/*`, and `docs/{milestones,roadmap,decisions,daemon-protocol}.md`.
3. **Dependencies.** Wave 3.
4. **Smallest safe unit.**
   - Add `DomainEvent::ExternalSurfaceOpened` and `RuntimeEvent::ExternalSurfaceRequested` in `crates/intersect-domain/src/protocol.rs` together with their projection and reducer arms in `crates/intersect-engine/src/{state,reducer/mod}.rs`.
   - Implement the four additive RPC handlers (`get_knowledge_frontier`, `log_misconception`, `create_capture`, `open_surface`) in `crates/intersect-daemon/src/{session,rpc}.rs`. Route `log_misconception` through the vault and SQLite index atomically so it does not race `BeliefWorker`. Route `open_surface` through the target session actor via `RuntimeEvent::ExternalSurfaceRequested`, updating `active_view` and broadcasting `view_updated`.
   - Implement `crates/intersect-daemon/src/mcp.rs` handling MCP JSON-RPC 2.0 over stdio (`initialize`, `notifications/initialized`, `ping`, `tools/list`, `tools/call`) for `get_knowledge_frontier`, `log_misconception`, `queue_study_item`, and `open_surface`.
   - Add `--mcp` to `Commands::Daemon` in `crates/intersect-cli/src/main.rs` (mutually exclusive with `--stdio`). Connect the MCP stdio handler to the vault's Unix-socket daemon via `DaemonClient::connect_or_spawn`, with `--embedded` duplex support for isolated tests.
   - Write end-to-end tests driving `intersect daemon --mcp` from an external client subprocess. Verify tool listing, `get_knowledge_frontier`, `queue_study_item` (checking `vault/captures/*.md` and `list_captures`), `log_misconception` (checking `vault/beliefs/*.md` and idempotent re-calls), and `open_surface` while a second client is attached to the daemon (checking `view_updated` arrives with the opened `SandboxExerciseSurface`, then running a failing and passing submission).
   - Update [milestones.md](milestones.md), [roadmap.md](roadmap.md), [decisions.md](decisions.md), and [daemon-protocol.md](daemon-protocol.md) with only verified facts.
5. **Verification.**
   - Full host run of `scripts/check-all.sh` (root fmt, clippy, workspace tests, `intersect` build, Rune UI fmt, clippy, unit tests, stub-daemon tests, and `live_daemon` ignored test).
   - Dedicated M5 end-to-end test in `crates/intersect-cli/tests/m5_e2e_tests.rs` passing on real `intersect-exec` output and real MCP stdio framing.
6. **Stop condition.** Stop if `intersect daemon --mcp` fails to coexist with a running Unix-socket daemon or leaks hidden exercise fields across RPC or MCP responses.

## Delegation and authority

- Each wave can run in a separate worktree branched from the wave's base commit when sub-agents are used, because Waves 1, 2, 3, and 4 touch disjoint crates after Wave 0 lands.
- Do not push, open pull requests, merge branches, or delete `intersect-core.txt` without explicit user instruction.

## Optional post-merge handoff for the Rune UI worktree

Milestone 5 works with the unmodified Rune UI. Once the parallel UI worktree is ready for a small polish pass, one change in `apps/intersect-ui-rune/src/app.rs` removes the only cosmetic rough edge on `Run Tests`:

- In `UiAppState::apply_transport_event`, if both `self.active_view` and the incoming `view` are `SemanticSurface::SandboxExerciseSurface` with identical `exercise_prompt` and `language`, skip `self.keep_draft_as_note()` and preserve `SurfaceDraft::SandboxExercise.confidence_pct` instead of showing a dismissible "unsent answer" banner on every test run.

## Plan revisions

Recorded after the executable adversarial review of the initial draft (2026-12-10):

1. **SQL containment (P1).** Executable probes against `rusqlite 0.35` proved an in-memory connection with only `progress_handler` allows `ATTACH DATABASE` to read and overwrite external files, allows `VACUUM INTO` to create external files, and allows `SELECT zeroblob(67108864)` in five VM steps. Revised `SqlEvaluator` in Wave 1 to require defensive db configs, `SQLITE_LIMIT_ATTACHED = 0`, `SQLITE_LIMIT_LENGTH`, `PRAGMA max_page_count`, a strict authorizer allow-list denying `Attach`, `Detach`, `Pragma`, `Vacuum`, and external file actions, `InterruptHandle` wall-clock deadlines, and row and output byte caps across both authored and learner SQL, plus explicit adversarial tests. Also added `denied_read_paths` to `ProcessIsolation` so macOS `sandbox-exec` blocks reads of the Intersect vault.
2. **Non-final `Run Tests` state projection (P1).** Executable probes against `intersect-engine` proved leaving `pending_submission` set after `submit_final: false` causes the next `SubmitAnswer` to fail with `TutorTurnPending` and causes `pending_recovery_effects` to treat the session as owing a tutor turn. Revised Wave 2 so `SandboxRunRecorded { submit_final: false, .. }` clears `pending_submission`, `awaiting_sandbox_check`, and `awaiting_tutor_turn`, leaves `state.turn` unchanged so repeated test runs cannot escape `within_hint_window`, and keeps `pending_sandbox_exercise` intact, with a multi-run plus replay test required in Wave 2.
3. **Wave 0 compile gate and ownership (P2).** A compile probe proved adding `Effect` variants in Wave 0 fails `crates/intersect-daemon/src/runtime.rs`'s exhaustive `match effect` before Wave 2 runs. Moved `DomainEvent`, `RuntimeEvent`, and `Effect` additions into Wave 2 (sandbox lifecycle) and Wave 4 (`open_surface`) so every wave introduces enum variants together with their real handlers and passes `cargo clippy --workspace --all-targets -- -D warnings` with no placeholders.
