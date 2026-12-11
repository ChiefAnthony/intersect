# Live study setup

This guide covers running Intersect against a real model: the zero-key local harnesses, optional
cloud providers, the book study workflow, and the opt-in live Socratic eval.

## Zero-key quickstart

Intersect ships with local CLI harnesses, so a full study loop needs no paid API key. The default
`claude-code` preset is the one used by the live eval.

```sh
# One-time build.
cargo build -p intersect-cli --bin intersect

# Ingest a book with the offline hash embedder.
target/debug/intersect ingest ./ddia.pdf --embedder hash \
  --title "Designing Data-Intensive Applications"

# Plan the book, then study a chapter by title.
target/debug/intersect book plan <source-id> --title "Designing Data-Intensive Applications"
target/debug/intersect --provider claude-code --model sonnet study "Chapter 5: Replication"
```

The CLI auto-spawns a detached daemon on the vault socket. Add `--embedded` when you want the same
daemon core in one process, for example inside a script:

```sh
target/debug/intersect --embedded --provider claude-code --model sonnet --json \
  start "Storage engine crash recovery"
```

`--provider` and `--model` are global flags. They override `default_provider` and the model used for
every role in `vault/config.toml` for that invocation.

### Switching provider and model without editing config

```bash
target/debug/intersect config show                       # default provider, models per role, availability
target/debug/intersect config use claude-code                  # switch provider; each job takes its recommended model, else the provider default
target/debug/intersect config use claude-code --model sonnet   # default provider; every role to sonnet
target/debug/intersect config recommended                      # apply the provider's suggested split: strong tutor, cheaper helpers
target/debug/intersect config model opus --role tutor --effort high   # one job (tutor, architect, extractor, author), with its effort
target/debug/intersect config model haiku                      # every role
target/debug/intersect config effort low --role extractor      # effort only (`default` clears it; providers that take none refuse it)
```

The jobs: `tutor` asks the questions and judges your answers, `architect` plans courses, `author`
writes exercises, `extractor` takes notes on what you understand after each answer. `ingestion` is
unused (source ingestion makes no model call); its `config.toml` key stays for compatibility, and
`config show` marks it unused. Effort is per job (`[efforts]` in `config.toml`, only written once
one is set), takes the levels `config show` lists for the provider, and an empty effort leaves the
provider's own default. In the desktop app all of this is in the Study Desk settings panel.

All three accept `--json`. They talk to a running daemon when one answers on the vault socket, so
an open desktop app and its open sessions pick the change up on their next LLM call. With no daemon
running they use an in-process one and write `vault/config.toml` atomically. For `config use`,
`--model` is the new model for every role, not a per-invocation override. `config use` refuses an
unknown provider, and a provider that cannot start (for example an unset API key). Older vaults get
the built-in presets (`claude-code`, `opencode-cli`, `codex`, `agy`, `pi`) merged in automatically.

### What `claude-code` strips

`CliHarnessClient::build_command_args` runs Claude Code headlessly with:

- `--setting-sources ""`: do not load local Claude Code settings, hooks, or memory.
- `--strict-mcp-config`: do not start any MCP server configured for the user.
- `--disable-slash-commands`: do not expand local slash commands.
- `--tools ""` and `--no-session-persistence`: no tool calls and no stored session.

Each tutor or architect call is a fresh headless process. The user's local Claude Code setup does
not change what Intersect asks or how the answer is parsed.

### Embeddings

Ingestion writes vectors. Pass `--embedder hash` to embed offline with the deterministic hash
embedder; no key is read. For vector retrieval during study, set the same embedder in the vault
config:

```toml
[embeddings]
provider = "hash"
model = "hash"
dimensions = 256
```

Without an `[embeddings]` section the retrieval query has no embedder and scoped search falls back
to full-text search. Ingestion still requires an embedder and fails fast unless you pass
`--embedder hash`, set the config above, or run with `--mock`.

## Other harnesses and cloud providers

The built-in `[providers]` table in `vault/config.toml` defines every shipped preset:

| Provider id    | Kind                  | Requires                    |
| :------------- | :-------------------- | :-------------------------- |
| `opencode-cli` | local CLI harness     | the `opencode` binary       |
| `claude-code`  | local CLI harness     | the `claude` binary         |
| `codex`        | local CLI harness     | the `codex` binary          |
| `agy`          | local CLI harness     | the `agy` binary            |
| `pi`           | local CLI harness     | the `pi` binary, signed in  |
| `anthropic`    | Anthropic HTTP API    | `ANTHROPIC_API_KEY`         |
| `openai`       | OpenAI-compatible API | `OPENAI_API_KEY`            |
| `opencode`     | OpenAI-compatible API | `OPENCODE_API_KEY`          |
| `openrouter`   | OpenAI-compatible API | `OPENROUTER_API_KEY`        |

`opencode-cli` is the default provider and targets the free
`opencode/deepseek-v4.1-flash-free` model unless `--model` or `[models]` says otherwise.

Add a custom OpenAI-compatible endpoint under `[providers]`. The protocol value is
`open_ai_compatible`, as serialized by the config enum:

```toml
[providers.my-endpoint]
protocol = "open_ai_compatible"
base_url = "http://localhost:8080/v1"
api_key_env = "MY_ENDPOINT_API_KEY"

[embeddings]
provider = "my-endpoint"
model = "text-embedding-3-small"
dimensions = 1024
```

An API key can also be saved in the app: open **Provider and models** (`Cmd+,`) and press the
provider. Saved keys live in `~/.intersect/credentials.toml`, outside the vault, and win over the
environment variable.

Blank and whitespace-only API-key environment variables count as unset. Missing keys fail fast
instead of silently falling back.

## Book study workflow

A book is a parent container with one child topic per outline section. The flow is:

```sh
# 1. Ingest the PDF, Markdown file/folder, or codebase.
intersect ingest ./ddia.pdf --embedder hash --title "Designing Data-Intensive Applications"

# 2. List sources, then plan the book. Each outline section becomes a chapter topic.
intersect sources list
intersect sources outline <source-id>
intersect book plan <source-id> --title "Designing Data-Intensive Applications"

# 3. Study a chapter by title or by exact topic id.
intersect study "Chapter 5: Replication"
intersect start --topic-id <chapter-topic-id>
```

`intersect topics` groups planned chapters under their book container. A fresh chapter runs
curriculum mapping and the placement diagnostic. A placed chapter starts directly in
`DeepStudySession`, so `intersect start --topic-id <chapter-topic-id>` on a placed chapter skips
mapping and diagnostic.

`intersect study` with no argument resumes the latest open study session. `intersect study
<chapter>` first looks for an open session for that topic and attaches to it, including a paused
one; otherwise it starts the topic.

The Rune desktop Study Desk offers the same path without the shell: sources appear as chips, books
group their chapters under a quiet header, and a chapter row launches the exact `topic_id`.

## Running the opt-in live Socratic eval

`crates/intersect-cli/tests/live_llm_eval.rs` contains one ignored live test. The guard flag
prevents an accidental `--ignored` run from spending tokens.

```sh
INTERSECT_LIVE_EVAL=1 cargo test -p intersect-cli --test live_llm_eval -- --ignored --nocapture
```

Without `INTERSECT_LIVE_EVAL=1` the test prints a skip line and returns. The same file also holds a
non-ignored fixture test, so plain `cargo test --workspace` always compiles and exercises it.

Environment variables:

| Variable                 | Default       | Meaning                                             |
| :----------------------- | :------------ | :-------------------------------------------------- |
| `INTERSECT_LIVE_EVAL`    | unset         | Must be `1` or the live test skips.                 |
| `INTERSECT_EVAL_PROVIDER`| `claude-code` | Provider preset passed to the binary.               |
| `INTERSECT_EVAL_MODEL`   | `sonnet`      | Model passed to the binary.                         |
| `INTERSECT_EVAL_PDF`     | unset         | Optional real PDF; otherwise a synthetic two-chapter storage-engines Markdown book is used. |
| `INTERSECT_EVAL_CHAPTER` | unset         | Optional 1-based chapter index or title substring; defaults to the first `Chapter` entry. |
| `INTERSECT_EVAL_TITLE`   | unset         | Optional `--title` for `book plan`; defaults to the source title for PDFs. |

Run against a real book:

```sh
INTERSECT_LIVE_EVAL=1 INTERSECT_EVAL_PDF=/path/to/ddia.pdf \
  cargo test -p intersect-cli --test live_llm_eval -- --ignored --nocapture
```

The eval drives the real `intersect` binary through ingest, book plan, a fresh diagnostic,
placement confirmation, three assessed `FrontierClimb` turns, and a placed-chapter re-entry. It
prints every question, foothold, feedback line, and latency, then asserts:

- Diagnostic turns keep `scaffold_card` and `last_feedback` empty and ask one non-empty question.
- Placement confirmation persists `placement_completed: true` on the topic note.
- Assessed study turns carry `last_feedback` unless the engine commits a clean transition.
- No `SandboxExerciseSurface` or `FlawSpotterSurface` appears for a prose book.
- A placed chapter re-enters directly in `DeepStudySession`.

## Prompt caching: what the code guarantees

The tutor request is split into a static system prefix and a dynamic prompt tail. The static prefix
holds the Socratic rules, the JSON output schema, and a mastery-free topic DAG (subskill ids, target
levels, prerequisites). The dynamic tail holds per-turn state: current question, next subskill,
mastery levels, focus-filtered beliefs, and grounding passages.

- The static prefix is byte-identical within a topic across promotions and focus switches. Mastery
  and belief state moved out of the prefix into the tail so this holds.
- `AnthropicClient` marks the static system block with `cache_control: ephemeral`.
- The CLI harnesses pass the static prefix separately to Claude Code (`--system-prompt`) or prepend
  it to the prompt for the other harnesses.

Prefix reuse is provider-side behavior. Intersect makes no measured speedup or token-cost claim,
because caching depends on the provider and harness that serves the request.
