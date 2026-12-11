# Intersect daemon wire protocol (v1, frozen)

**Freeze commit:** the commit that introduced `crates/intersect-protocol` (Commit 3a).
**Protocol version:** `1` (`intersect_protocol::PROTOCOL_VERSION`).
**Status:** frozen. Every later change is additive and is listed under
[Changes since freeze](#changes-since-freeze). Clients may depend on
`crates/intersect-protocol` by path exactly as they depend on `intersect-domain`; they must not
hand-roll a parallel copy of these types.

The crate depends only on `intersect-domain` and serde. It has no dependency on
`intersect-engine`, `intersect-memory`, `intersect-agents`, or an async runtime.

## 1. Transport and framing

- One JSON object per line (NDJSON) over a Unix Domain Socket, `--stdio`, or an in-memory
  duplex transport used by `--embedded` and tests.
- JSON-RPC 2.0 framing: every frame has `"jsonrpc":"2.0"`.
- A request carries `id`, `method`, and `params`. Its **one** response carries the same `id`
  and either `result` or `error`.
- A notification carries `method` and `params` and **never** an `id`.
- Requests may omit `params` when the method takes none (`list_*`, `detach_session`). The daemon
  also accepts `{}`.
- The socket is created with mode `0600`. The default path is
  `$XDG_RUNTIME_DIR/intersect/<vault-hash>.sock`, falling back to
  `~/.intersect/run/<vault-hash>.sock`. `<vault-hash>` is 12 lowercase hex characters from a
  deterministic FNV-1a hash of the canonicalized vault path; the socket never lives inside the
  vault and stays well under macOS's ~104-byte Unix socket limit. A daemon that holds the
  vault lock removes a stale socket file before binding.

## 2. Handshake and versioning

The first request on a connection should be `hello`:

```json
{"jsonrpc":"2.0","id":1,"method":"hello","params":{"protocol_version":1,"client_name":"rune-desktop"}}
```

Success result:

```json
{"jsonrpc":"2.0","id":1,"result":{"protocol_version":1,"daemon_version":"0.1.0","vault":"/Users/learner/.intersect/vault"}}
```

- A client that sends a different `protocol_version` gets `ProtocolMismatch` with
  `data: {"kind":"protocol_mismatch","client_version":<n>,"server_version":1}` and is not
  served.
- **v1 fallback:** a connection that sends any other request before `hello` is served as
  protocol version 1 and the daemon logs a warning. This keeps the current Rune client
  connecting, which never sends `hello`.
- `hello` is idempotent and does not bind a session.

## 3. Connection-to-session binding

- A connection attaches to **at most one** session at a time.
- `start_track`, `resume_session`, `start_review`, and `attach_session` bind the connection to
  the returned `session_id`.
- `dispatch_command` routes to the bound session. On an unbound connection it returns
  `NotAttached`.
- `detach_session` unbinds the connection without pausing the session. The session keeps
  running for other attached clients.
- `inspect_workspace` with no `session_id` inspects the bound session. With a `session_id` it
  reads any open session without changing the binding.

## 4. Methods

All request params and results are the Rust types in `intersect_protocol::wire`. Results are
JSON-RPC success results; the examples below are the golden fixtures under
`crates/intersect-protocol/tests/fixtures/`.

### 4.1 `dispatch_command`

Params are either the **bare `Command`** object the v1 client already sends, or an envelope
with an optional optimistic-concurrency guard:

```json
{"jsonrpc":"2.0","id":2,"method":"dispatch_command","params":{"type":"submit_answer","submission":{"type":"prompt_and_reason","reasoning_scratchpad":"quorum intersection","final_answer":"a majority agrees","confidence_pct":80}}}
```

```json
{"jsonrpc":"2.0","id":3,"method":"dispatch_command","params":{"command":{"type":"submit_answer","submission":{"type":"prompt_and_reason","reasoning_scratchpad":"quorum intersection","final_answer":"a majority agrees","confidence_pct":80}},"expected_seq":41}}
```

`DispatchCommandParams` is an untagged enum `Bare(Command) | Envelope { command, expected_seq }`.
The forms are unambiguous because `Command` is internally tagged on `type`, while the envelope
has no top-level `type`.

Result (returned as soon as the command is accepted):

```json
{"jsonrpc":"2.0","id":2,"result":{"accepted":true,"view_seq":42}}
```

- `expected_seq` present and stale: `StaleView { current_seq }`, and the command does nothing.
- `expected_seq` absent: the command proceeds (v1 compatibility).
- While the bound session's effect cascade is in flight, another mutating `dispatch_command`
  returns `Busy` instead of queueing. Read methods are always served.
- `view_seq` in the result is the session sequence **at acceptance**, before the cascade. The
  resulting views arrive as notifications.

### 4.2 `list_topics`

Params `{}` (or omitted). Result:

```json
{"jsonrpc":"2.0","id":4,"result":{"topics":[{"topic_id":"raft-consensus","title":"Raft Consensus","target_level":4,"subskill_count":4}]}}
```

### 4.3 `list_sessions`

Params `{}` (or omitted). Result:

```json
{"jsonrpc":"2.0","id":5,"result":{"sessions":[{"session_id":"sess-00000001","kind":"study","topic":"raft-consensus","phase":"deep_study_session","stage":"frontier_climb","paused":false,"last_activity_at":"2026-12-08T12:00:00Z","visible_focus":"raft-consensus-mechanics","attached_clients":1}]}}
```

`visible_focus` is the **only** focus field. `SessionSummary` deliberately has no
`active_subskill`: while a stealth surprise review runs, the engine's active target is the
hidden subskill and must not be on the wire. `last_activity_at` is the timestamp of the newest
event in the session log. `kind` is `study` or `review`.

### 4.4 `list_captures`

Params `{}` (or omitted). Result `{"captures":[CaptureItem, ...]}`. `CaptureItem` is the
`intersect-domain` type; it contains no engine state.

### 4.5 `start_track`

```json
{"jsonrpc":"2.0","id":7,"method":"start_track","params":{"topic":"Raft Consensus","capture_id":"cap-00000001","target_level":4,"ambiguous":false}}
```

- `topic` and `capture_id` are optional, but at least one is required. `capture_id` does what
  `intersect start --capture <id>` does today; `topic` is the raw prompt.
- `target_level` falls back to the vault's `default_target_level`.
- `ambiguous` mirrors `intersect start --ambiguous` and defaults to `false`.
- Binds the connection and returns early: `{"session_id":..., "view_seq":...}`.
- Unknown capture: `NotFound`. Bad params: `InvalidParams`.

### 4.6 `resume_session`

```json
{"jsonrpc":"2.0","id":8,"method":"resume_session","params":{"session_id":"rev-00000002"}}
```

- With `session_id`, replays that log. `rev-…` ids reopen a standalone review; other ids open a
  study session.
- With `session_id` omitted, resumes the latest open study session, matching
  `intersect resume`. Review sessions must be named explicitly.
- Idempotent: resuming a session that is already open in memory returns its live handle instead
  of failing with "session is already open". A paused session (open or reopened from disk) is
  resumed first, so the reply always describes the active session.
- Binds the connection and returns `{"session_id":..., "view_seq":...}`, followed immediately by
  one full `view_updated` snapshot with `header_only: false` and one `session_status`
  notification, exactly like `attach_session`.
- Unknown or completed session: `NotFound`.

### 4.7 `start_review`

```json
{"jsonrpc":"2.0","id":9,"method":"start_review","params":{"quick":true}}
```

- `quick` mirrors `intersect review --quick`.
- Binds the connection and returns early: `{"session_id":..., "view_seq":...}`.
- An empty due queue is **not** opened as an empty session: it returns
  `NothingDue` (`data: {"kind":"nothing_due"}`).

### 4.8 `attach_session`

```json
{"jsonrpc":"2.0","id":10,"method":"attach_session","params":{"session_id":"sess-00000001"}}
```

- Binds the connection and returns `{"session_id":..., "view_seq":...}`.
- Immediately sends one full snapshot notification with the current `view` and `view_seq`,
  `header_only: false` (see §6).
- A session whose `fs4` lock is held by another process returns `SessionHeld { socket_path }`.

### 4.9 `detach_session`

```json
{"jsonrpc":"2.0","id":11,"method":"detach_session","params":{}}
```

Unbinds this connection without pausing the session. Result `{"session_id":"..."}`. Calling it
while unbound returns `NotAttached`.

### 4.10 `inspect_workspace`

```json
{"jsonrpc":"2.0","id":12,"method":"inspect_workspace","params":{"session_id":"sess-00000001"}}
```

Result:

```json
{"jsonrpc":"2.0","id":12,"result":{"session_id":"sess-00000001","kind":"study","topic":"raft-consensus","phase":"deep_study_session","stage":"frontier_climb","view_seq":12,"paused":false,"attached_clients":1,"busy":false,"view":{"header":{"topic_id":"raft-consensus","phase":"deep_study_session","stage":"frontier_climb","visible_focus":"raft-consensus-mechanics","turn_mode":"normal","difficulty":"standard","paused":false},"surface":{"type":"prompt_and_reason_surface","prompt_markdown":"Why does a leader need a majority before committing?","hint_locked":false}}}}
```

`view` is the authoritative `ActiveWorkspaceView`. `busy` is true while the actor is inside an
effect cascade. No `SessionState`, `ReviewSessionState`, `DomainEvent`, hidden surprise target,
`FlawSpotterArtifact.flaw_spans`, or `answer_explanation` is ever included.

## 5. Notifications

Notifications are id-less JSON-RPC 2.0 frames. They go to every connection attached to the
session, the originator included.

### 5.1 `view_updated`

```json
{"jsonrpc":"2.0","method":"view_updated","params":{"session_id":"sess-00000001","view_seq":12,"view":{...ActiveWorkspaceView...},"header_only":false}}
```

- `view` and `header_only` stay at the top level of `params` because that is where the current
  Rune client reads them. `session_id` and `view_seq` are additive fields the v1 client ignores.
- Notifications carry the full `ActiveWorkspaceView` snapshot, not a patch. This replaces the
  `StatePatch` / `UiSurfaceChanged` split named in `docs/milestones.md`.
- `view_seq` is a per-session monotonically increasing counter. A client tracks it, sends it
  back as `expected_seq`, and uses it to detect missed frames.

### 5.2 `header_only` rule

The daemon computes the flag in exactly one place:

```
header_only = prev.surface == next.surface && prev.header != next.header
```

- If `prev.header == next.header` and `prev.surface == next.surface`, no notification is sent.
- The flag is never derived from a list of command or event names.
- `PauseSession`, `ResumeSession`, and a `SetDifficulty` that keeps the surface emit
  `header_only: true`.

### 5.3 `session_status`

```json
{"jsonrpc":"2.0","method":"session_status","params":{"session_id":"sess-00000001","busy":true,"view_seq":12}}
```

Emitted whenever a session actor enters (`busy: true`) or leaves (`busy: false`) an effect
cascade, including before the early `start_track` / `resume_session` / `start_review` /
`dispatch_command` result is flushed. Every attached client can show a calm "thinking" state.
It carries no view and no session state.

When a cascade fails (the model call timed out, the CLI harness exited with an error, the reply
was unusable), the `busy: false` frame also carries `error`: one line for the learner, for
example `"agy failed: not signed in"`. It is absent otherwise, and an attach or resume snapshot
repeats it until the next cascade starts. It never quotes a model reply. Call `resume_session`
with the session id to retry the step the session still owes; the snapshot that follows is
already `busy: true`.

## 6. Attach and reconnect hydration

- `attach_session` immediately sends one full snapshot notification with
  `header_only: false` and the current `view_seq`.
- A client that reconnects after a disconnect calls `attach_session` again. The session lock is
  not released and an in-flight cascade is not disturbed; the snapshot reflects the current
  authoritative view.
- The daemon holds each session's `fs4` lock while the session is open. An `--embedded` CLI that
  tries to open a session the daemon holds gets `SessionHeld { socket_path }`, never a hang.

## 7. Errors

Every error is a JSON-RPC error object with a stable numeric `code`, a human-readable
`message`, and a typed `data` payload. The v1 Rune client reads only `message`; newer clients
branch on `data.kind`.

```json
{"jsonrpc":"2.0","id":3,"error":{"code":-32002,"message":"stale view: the current view_seq is 41","data":{"kind":"stale_view","current_seq":41}}}
```

| `data.kind` | JSON-RPC `code` | `data` fields | Meaning |
| --- | --- | --- | --- |
| `busy` | `-32001` | — | A mutating command is already in flight for the bound session. |
| `stale_view` | `-32002` | `current_seq` | `expected_seq` did not match; nothing was applied. |
| `not_attached` | `-32003` | — | The connection has no bound session. |
| `session_held` | `-32004` | `socket_path` | Another process holds the session's `fs4` lock. |
| `protocol_mismatch` | `-32005` | `client_version`, `server_version` | `hello` versions differ. |
| `nothing_due` | `-32006` | — | `start_review` found an empty due queue. |
| `not_found` | `-32007` | `what` | Unknown session, topic, or capture. |
| `engine` | `-32010` | `message` | The deterministic engine or validation rejected the command. |
| `invalid_params` | `-32602` | `message` | Params did not match the method's type. |
| `internal` | `-32603` | `message` | Unexpected daemon failure. |

Standard JSON-RPC codes `-32700` (parse), `-32600` (invalid request), and `-32601` (method not
found) are also used at the framing layer.

**Synchronous vs asynchronous errors.** Errors raised while accepting or validating a command
are returned in the response. After an early return, a tutor/provider failure inside the
cascade is logged by the daemon; the session's authoritative view stays at the last committed
step. A dedicated asynchronous error notification is not part of v1 (see
[Changes since freeze](#changes-since-freeze)); if it is added, it must be additive.

## 8. Read-only projection and no-leak rule

Responses and notifications carry only:

- `ActiveWorkspaceView` (header and `SemanticSurface`), whose header masks a surprise target as
  `Normal` with the banner focus, and
- purpose-built metadata: ids, kind, phase, stage, `view_seq`, paused, attached count, busy,
  topic summaries, captures, and topic/session lists.

They never carry `SessionState`, `ReviewSessionState`, raw `DomainEvent`s, the hidden
surprise-review subskill, or `FlawSpotterArtifact.flaw_spans` / `answer_explanation`. A
`FlawSpotterSurface` contains only the numbered artifact, language/domain, and prompt question.

## 9. Compatibility with the current Rune client

Checked line by line against `apps/intersect-ui-rune/src/transport/daemon_rpc.rs`.

| Current client behavior | Status | Handoff 2 action |
| --- | --- | --- |
| Sends `dispatch_command` with `params: <Command>` (bare) | ✅ Compatible | None; keep the bare form or add `expected_seq`. |
| Never sends `hello` | ✅ Served with a warning as v1 | Send `hello` first and check `protocol_version`. |
| Sends no `expected_seq` | ✅ Allowed | Track `view_seq` and send it as `expected_seq`. |
| `IncomingFrame::JsonRpcNotification { method, params }` with `params.view` + `params.header_only` | ✅ Compatible for `view_updated`; unknown fields ignored | Follow the `header_only` flag; delete the event-name heuristic. |
| The event-name `header_only` heuristic in `parse_ndjson_line` (`header_updated`, `difficulty_changed`, `session_paused`, `session_resumed`) | ⚠️ Dead for `view_updated`, but still applied to legacy `EventEnvelope` frames | Delete the heuristic and trust `params.header_only`. |
| Any inbound `ViewUpdated` clears `awaiting_response` | ❌ Broadcasts from other clients clear it | Correlate by request `id`; do not clear on broadcasts. |
| Success responses (`{id,result}`) | ❌ No matching `IncomingFrame`; parsed as an "invalid daemon NDJSON frame" error | Add a response arm, match `id`, ignore successful results. |
| JSON-RPC errors (`error.message`) | ✅ Compatible | Branch on `error.data.kind`; keep showing `message`. |
| `session_status` notifications (no `view`) | ❌ `JsonRpcNotification` requires `params.view`; parsed as an invalid frame | Add a status arm or ignore unknown notification methods; use `busy` for the thinking state. |
| `EventEnvelope { event, view, header_only }` frames | ✅ Still parses but the daemon never sends them | Delete the dead arm. |
| Raw `ActiveWorkspaceView` frames | ✅ Still parses but the daemon never sends them | Delete the dead arm. |
| Connection starts unbound and the client only dispatches | ❌ `dispatch_command` returns `NotAttached` | Call `start_track` or `attach_session` after connecting. |
| No `list_*` / `inspect_workspace` use | ✅ Additive | Use `list_topics`, `list_sessions`, `inspect_workspace` as needed. |
| No reconnection backoff | ✅ Additive | Track `view_seq`, re-attach, and re-hydrate from the attach snapshot. |

**Summary for Handoff 2:** depend on `crates/intersect-protocol` by path and delete the
hand-rolled frame types; send `hello`; start or attach a session before dispatching; send
`expected_seq`; correlate responses by `id` and stop clearing `awaiting_response` on broadcasts;
handle `Busy`, `StaleView`, and `NotAttached` by `data.kind`; use `session_status.busy`; trust
`header_only`; track `view_seq` and re-attach on reconnect.

## 10. Changes since freeze

No existing request, result, notification, or error shape has changed since the freeze.

### Additive `session_status.error`

`session_status` gained an optional `error` string (section 5.3). It is omitted when there is no
error, so older clients are unaffected.

### Additive M5 RPC methods (MCP bridge and external surface opening)

Four additive methods support `intersect daemon --mcp` and external workflows while keeping protocol version `1` and all existing clients compatible:

1. **`get_knowledge_frontier`** (`GetKnowledgeFrontierParams` -> `GetKnowledgeFrontierResult`). Accepts an optional `topic_id` and returns per-topic frontier subskills, mastery levels, FSRS retrievability, due counts, and active misconceptions.
2. **`log_misconception`** (`LogMisconceptionParams` -> `LogMisconceptionResult`). Accepts `subskill_id`, `proposition`, and `reasoning_pattern`, writing a deterministic `BeliefRecord` with `BeliefStatus::ActiveMisconception` atomically to the vault and SQLite index.
3. **`create_capture`** (`CreateCaptureParams` -> `CreateCaptureResult`). Accepts `concept` and an optional `source: SourceRef`, writing a pending `CaptureItem` to `vault/captures/<id>.md` and the SQLite index.
4. **`open_surface`** (`OpenSurfaceParams` -> `OpenSurfaceResult`). Accepts an optional `session_id` (defaulting to the sole open session), a `SemanticSurface`, and optional engine-held `sandbox_artifact` or `flaw_artifact` payloads. The response and resulting `view_updated` broadcast carry only the projected `ActiveWorkspaceView` and never leak hidden `test_code`, `reference_solution`, `flaw_spans`, or `answer_explanation`.

### Additive M6 source ingestion wire shapes

Milestone 6 adds source ingestion and excerpt interrogation. The following shapes are additive under protocol version `1`; the daemon serves them directly.

1. **`ingest_source`** (`IngestSourceParams` -> `IngestSourceResult`). `IngestSourceParams` carries `path: String` plus optional `source_id: SourceId`, `title: String`, and `embedder: String`. `IngestSourceResult` returns a `SourceSummary`, the resulting `chunk_count`, and `reused_existing: bool` for an unchanged re-ingest. `embedder` accepts the special value `auto`: use the vault's `[embeddings]` provider, and fall back to offline `hash` when the vault configures none (a client that omits `embedder` keeps the fail-fast behaviour).
2. **`list_sources`** (`ListParams` -> `ListSourcesResult`). Returns every ingested `SourceSummary`.
3. **`SourceSummary`** exposes `source_id`, `title`, `kind` (`pdf`, `markdown`, `codebase`, or `file`), `origin_path`, `chunk_count`, `ingested_at`, and linked `topics`. It never carries raw chunk text, vectors, or the excerpt grading rubric.
4. **`start_track` with sources.** `StartTrackParams` carries `source_ids: Vec<SourceId>` directly (the intermediate `StartTrackWithSourcesParams` was removed). The v1 four-field JSON `{"topic":…,"capture_id":…,"target_level":…,"ambiguous":…}` still deserializes, and an empty `source_ids` is omitted rather than serialized as `[]`.

### Additive M7 source outline and book planning wire shapes

Milestone 7 adds book-first closed-source learning. The following shapes are additive under protocol version `1`; every new field on an existing shape is serde-defaulted and omitted when default, so M1 through M6 payloads and golden fixtures stay byte-identical.

1. **`get_source_outline`** (`GetSourceOutlineParams` -> `GetSourceOutlineResult`). Accepts `source_id` and returns the `SourceSummary` plus the ordered `SourceSection` outline (section index, title, level, optional page range, and chunk span).
2. **`plan_book`** (`PlanBookParams` -> `PlanBookResult`). Accepts `source_id`, an optional `title`, an optional `target_level`, optional `section_indices`, and an optional `study_language` (`en` or `sv`). `study_language` overrides the vault's `study_language` setting and the language detected at ingest for this book's container and chapter topics (`Topic.study_language`); any other value is `InvalidParams`, and omitting it keeps the previous behaviour. Returns the parent book-container `TopicSummary` and one planned chapter `TopicSummary` per section.
3. **`StartTrackParams` additively carries `topic_id: Option<TopicId>`, `source_scopes: Vec<SourceScope>`, and `parent_topic: Option<TopicId>`.** `topic_id` launches an existing topic by exact id instead of deriving one from the prompt; `source_scopes` pins chapter or page selections to the ingested source's content hash; `parent_topic` records the book container for a chapter topic. All three are omitted when unset.
4. **`TopicSummary` additively carries `parent_topic: Option<TopicId>`, `sources: Vec<SourceId>`, and `is_book_container: bool`.** `is_book_container` is omitted when `false`, so existing topic lists serialize exactly as before. A book container is a parent topic with no subskills whose children are the planned chapter topics.
5. **Source grounding value types.** `SourceSection`, `SourceChunkRef`, `ProposedSourceAnchor`, and `SourceScope` live in `intersect-domain` and travel through these wire shapes. `SourceChunkRef` and `SourceScope` pin a `content_hash` / `source_content_hash` so retrieval can fail closed on revision drift instead of binding stale chunk ordinals to new text.

### Additive provider and model settings

Two additive methods let a client switch the LLM provider and per-role models without editing `config.toml` or restarting. Protocol version stays `1`.

1. **`get_settings`** (`GetSettingsParams {}` -> `SettingsResult`). Params may be omitted.
2. **`update_settings`** (`UpdateSettingsParams` -> `SettingsResult`). The result is the state after the write.

```json
{"jsonrpc":"2.0","id":9,"method":"update_settings","params":{"default_provider":"claude-code","model":"sonnet","models":{"extractor":"haiku"},"efforts":{"tutor":"high"}}}
{"jsonrpc":"2.0","id":9,"result":{"default_provider":"claude-code","models":{"tutor":"sonnet","architect":"sonnet","extractor":"haiku","ingestion":"sonnet","author":"sonnet"},"efforts":{"tutor":"high","architect":"","extractor":"","author":""},"providers":[{"id":"claude-code","kind":"cli_harness","available":true,"suggested_models":["sonnet","opus","haiku","fable"],"recommended_models":{"tutor":"opus","architect":"opus","extractor":"haiku","ingestion":"haiku","author":"sonnet"},"effort_levels":["low","medium","high","xhigh","max"],"recommended_efforts":{"tutor":"high","architect":"high","extractor":"low","author":"medium"}},{"id":"anthropic","kind":"http","available":false,"unavailable_reason":"ANTHROPIC_API_KEY is not set","suggested_models":["claude-sonnet-5-5","claude-opus-5-5","claude-haiku-5-5"]}]}}
```

- `SettingsResult`: `default_provider`, `models` (`tutor`, `architect`, `extractor`, `ingestion`, `author`; an empty string means the provider default), `efforts` (`tutor`, `architect`, `extractor`, `author`; an empty string means the provider default; defaults to all empty from an older daemon), and `providers`, sorted available first, then by `id`. The `ingestion` model is unused: source ingestion makes no model call. The key stays in `config.toml` and on the wire for compatibility, but no client offers a control for it and it has no effort.
- `ProviderInfo`: `id` (key in `config.providers`), `kind` (`cli_harness` or `http`), `available`, `unavailable_reason` (omitted when available), `suggested_models` (static presets; any model string is still accepted), `recommended_models` (optional; the daemon's suggested split per job: `tutor`, `architect`, `extractor`, `ingestion`, `author`; absent for a provider with no known split), `effort_levels` (the effort levels this provider accepts, in rising order; empty when it takes none), and `recommended_efforts` (optional; per-job levels, present only when the provider accepts every level it recommends).
- Per-job models and efforts: the `tutor` (asks questions and judges answers), `architect` (course planner), `author` (exercise writer) and `extractor` (note-taker, tracks understanding after each answer) each have their own model and effort. Recommended split: `claude-code` tutor `opus`, architect `opus`, author `sonnet`, extractor `haiku`; `anthropic` the same on `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`; `agy` tutor and architect `gemini-4-neon`, author and extractor `gemini-4-hydrogen`; `opencode-cli` its one suggested model for every job. Recommended effort: tutor `high`, architect `high`, author `medium`, extractor `low`. Effort levels: `claude-code` and `anthropic` take `low`, `medium`, `high`, `xhigh`, `max`; `agy` takes `low` to `xhigh`; `codex` takes `low` to `ultra`; `pi` takes `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`; the other providers take none (effort is not confirmed for them), so no effort is sent and the UI hides the choice. An empty effort sends no effort flag, and the harness arguments are byte-identical to before this setting existed.
- Availability: a CLI harness is available when its binary resolves on `PATH` or in `~/.opencode/bin`, `~/.local/bin`, or `/opt/homebrew/bin` (reason `claude not found on PATH`). An HTTP provider is available when a key was saved for it or its `api_key_env` is set and non-blank (reason `ANTHROPIC_API_KEY is not set`).
- `UpdateSettingsParams`: all fields optional. `default_provider` must name a configured provider. `model` sets all five roles; `models` (a `PartialRoleModels` of optional per-role strings) is applied after it. `efforts` (a `PartialRoleEfforts` of optional per-role strings; an empty string clears the role back to the provider default) sets only the roles it names. Empty params change nothing.
- Switching provider never carries a model or effort across: when `default_provider` changes, every job the update does not name takes the new provider's recommendation, or is cleared to the provider default when it has none. Naming a job (in `models`, or all of them with `model`) keeps what was named. A `model` in the same update clears the efforts the update does not name, since the old levels may not fit the new provider. Setting the same provider again changes nothing extra.
- Errors: an unknown `default_provider`, or a provider that cannot be constructed (an HTTP provider whose API key is unset), is `InvalidParams`, and nothing is written. So is an effort the provider (after the update) does not accept, or any effort for a provider that takes none; the message lists the accepted levels. A CLI harness whose binary is missing is accepted and reported through `available`.
- Persistence: the daemon validates, then writes `vault/config.toml` atomically (temp file and rename). Unrelated fields, including keys this version does not know, are kept. A provider the file did not define is added to the file when selected.
- Presets: the built-in provider presets (`opencode-cli`, `agy`, `claude-code`, `codex`, `pi`, `anthropic`, `openai`, `opencode`, `openrouter`) are merged into every loaded config for ids the file lacks, so an older vault still offers `claude-code`. The file wins for ids it defines. The merge alone never rewrites the file.
- Effect: no restart. New and resumed sessions use the new settings. Open sessions also switch live: every session shares one provider client and reads the per-role models and efforts for each call (the note-taker worker too), so the next LLM call after `update_settings` returns uses the new provider, model and effort. A call already in flight finishes on the old one. Under `--mock` the provider client is not replaced (models still change).
- **`list_models`** (`ListModelsParams { provider }` -> `ListModelsResult { provider, models, error? }`): the models the provider offers right now, each `{ id, label, effort_levels }`. `effort_levels` is what that model accepts; it can be narrower than the provider's own list and is omitted when the model takes none. The daemon asks the provider (its CLI or its HTTP model list), which can take a few seconds. When it cannot be asked, `error` says why and `models` holds the built-in presets. An unknown provider is `InvalidParams`.
- **`set_api_key`** (`SetApiKeyParams { provider, key }` -> `SettingsResult`): saves an HTTP provider's API key; an empty key removes it. Keys are kept in `~/.intersect/credentials.toml` (or `$INTERSECT_CREDENTIALS_FILE`), readable only by its owner and outside the vault, filed under the provider's `api_key_env`. A saved key wins over the environment variable. The key is never returned, logged, or quoted in an error. If the provider is in use, its client is rebuilt. `InvalidParams` for an unknown provider, one that takes no key, or a key with spaces.
- `ProviderInfo.api_key` (optional): `missing`, `stored` or `environment`; absent for a provider that takes no key.
- A daemon started with `--provider` / `--model` reports and applies those per-invocation overrides until `update_settings` replaces them.

### Additive vault maintenance methods

Two additive methods run the work `intersect vault rebuild` does, so a client never needs the terminal. The CLI calls the same code (`intersect_daemon::maintenance`). Protocol version stays `1`.

1. **`rebuild_vault`** (`RebuildVaultParams {}` -> `RebuildVaultResult`). Rebuilds the SQLite index strictly from the vault's Markdown and event logs. The result carries `topics`, `subskills`, `dag_edges`, `sources`, and `vectors` (a rebuild drops source-chunk vectors, so `vectors` is usually `0` until `backfill_embeddings` runs). Params may be omitted.
2. **`backfill_embeddings`** (`BackfillEmbeddingsParams` -> `BackfillEmbeddingsResult`). Embeds every source chunk that has no vector. `embedder` is optional and accepts a configured provider, `hash`, or `auto` (see `ingest_source`); omitted uses the vault's `[embeddings]` config. The result carries `backfilled` (chunks that received a vector) and `vectors` (vectors in the index afterwards). It resolves no embedder, so cannot fail on configuration, when no chunk is missing a vector.

```json
{"jsonrpc":"2.0","id":11,"method":"rebuild_vault","params":{}}
{"jsonrpc":"2.0","id":11,"result":{"topics":3,"subskills":12,"dag_edges":9,"sources":1,"vectors":0}}
{"jsonrpc":"2.0","id":12,"method":"backfill_embeddings","params":{"embedder":"auto"}}
{"jsonrpc":"2.0","id":12,"result":{"backfilled":42,"vectors":42}}
```

- Both run on the source-ingestion worker, queued behind any ingest already running, so index writes stay single-writer.
- `rebuild_vault` reconciles every session log, so it is refused with an `Engine` error ("a study session is open; close it before rebuilding the index") while any session is mid-turn or has an attached client. A session that is open but idle and detached does not block it. `backfill_embeddings` only adds vectors and is never refused for that reason.
- An embedder that cannot be configured (for example `[embeddings]` names a provider whose API key is unset) is `InvalidParams` with the configuration hint.

### `intersect daemon` CLI contract (Handoff 2)

1. **Vault flag placement.** `intersect daemon` accepts `--vault <path>` and honors
   `INTERSECT_VAULT`. `--vault` is a global clap argument, so both
   `intersect daemon --vault <v>` and `intersect daemon --stdio --vault <v>` parse.
2. **Socket selection.** `intersect daemon --socket <path>` (or `INTERSECT_SOCKET`) overrides
   the protocol `socket_path` default. Client commands accept `--daemon-socket <path>` (or
   `INTERSECT_SOCKET`); when omitted they use `default_socket_path(vault)`.
3. **`--stdio` lifecycle.** `intersect daemon --stdio` serves one NDJSON connection on
   stdin/stdout, and on stdin EOF drains `BeliefWorker` within `DRAIN_TIMEOUT`, stops
   `VaultWatcher`, releases the vault lock, and exits with status 0. A dead client cannot leave
   an orphan daemon.
4. **Provider flags after the subcommand.** `--mock`, `--provider`, and `--model` are global
   and are accepted after `daemon` as well as before it. `--idle-timeout <secs>` configures the
   Unix-socket idle-exit grace (default 1800 s); `--stdio` ignores it.

Two implementation notes that use the existing wire contract:

- `intersect --embedded` starts the same daemon core over the in-memory duplex transport. It
  deliberately does **not** take `<vault>/.intersect-daemon.lock`, so it can coexist with a live
  daemon; it still takes the per-session `fs4` lock and reports
  `SessionHeld { socket_path }` (reading the daemon lock file for the live socket) when that
  session is already open.
- `intersect review` with nothing due renders the protocol's `NothingDue` error as the
  historical "Nothing is due for review right now." debrief instead of opening an empty session.


### Additive removal and reset methods

Protocol version stays 1. Every new field is `#[serde(default)]`; an older client simply never
calls these methods.

| Method | Params | Result |
| --- | --- | --- |
| `preview_removal` | `{ target }` | `RemovalPreview` |
| `delete_topic` | `{ topic_id, delete_sources? }` | `RemovalResult` |
| `reset_topic` | `{ topic_id }` | `RemovalResult` |
| `delete_session` | `{ session_id }` | `RemovalResult` |
| `delete_source` | `{ source_id }` | `RemovalResult` |
| `delete_capture` | `{ capture_id }` | `RemovalResult` |

`target` is tagged by `kind`: `topic` (`topic_id`, `delete_sources`), `reset_topic`
(`topic_id`), `session` (`session_id`), `source` (`source_id`), `capture` (`capture_id`).
`RemovalPreview` carries `operation`, `target`, `title`, `is_book`, `chapters`, `skills`,
`shared_skills_kept`, `sessions`, `beliefs`, `sources`, `removable_sources` and `blocked_by`.
Preview and execution share one planner, so the counts a confirm card shows are the counts
that execute. `RemovalResult` is `{ preview, trash_path }`.

- **Delete** (`delete_topic`) removes the topic, its sessions, skills no other remaining topic
  uses and beliefs left with no skill. A book removes all its chapters; a chapter leaves the
  book and its siblings. A skill shared with another track survives with this topic stripped
  from it. `delete_sources: true` also removes sources no remaining topic uses.
- **Start over** (`reset_topic`) keeps the topic, its sources, scopes, language and skill map.
  It removes the topic's sessions, sets `placement_completed` to false, returns skills only
  this topic owns to new (mastery, FSRS state and evidence) and drops beliefs about them. Each
  skill's `notes_markdown` stays: it is the planner's scope for the skill and feeds the tutor
  prompt and passage retrieval, and start over does not re-run the planner.
  Shared skills keep their progress. On a book it applies to every chapter. The next
  `start_track` begins with the diagnostic and makes no architect call.
- `delete_source` is refused with an `Engine` error naming the tracks that still use the
  source. Learner files outside the vault (`origin_path`) are never touched by any method.
- **Recoverable.** Nothing is unlinked. Deleted files move, and edited files are first copied,
  to `<vault>/.trash/<UTC timestamp>-<id>/` with their vault-relative paths plus a
  `manifest.json` (operation, target, files). `trash_path` is that folder. Nothing in the
  vault (DAG load, index rebuild, reconcile, watcher) reads `.trash`.
- **Open sessions.** If a session the operation removes (or an open review holding a removed
  or reset skill) is in the middle of a model call, the method fails with an `Engine` error
  ("in the middle of a model call"). An idle one is closed, its lock released, and attached
  clients get the notification below. Late belief-extraction results for closed sessions or
  removed skills are dropped.
- **Crash safety.** The vault write lock is held; edits are applied before moves and the
  session event log moves last, so a crash leaves a vault that opens and a rerun finishes.

New notification, id-less: `session_closed` with `{ session_id, reason }`, sent to clients
bound to a session the daemon closed because of a removal. A client viewing it returns to its
session list. `intersect delete topic|session|source|capture <id>` and
`intersect reset <topic-id>` call these methods (preview, then `--yes` or an interactive y/N).
