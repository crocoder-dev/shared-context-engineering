# Codex execution observation capture

`sce hooks codex` produces the typed
[execution observations](agent-trace-execution-observations.md) from native
Codex hooks. `sce hooks claude-observation` is the other producer; see
[Claude execution observation capture](claude-execution-observations.md). The
mapping functions live in
`cli/src/services/hooks/codex/execution.rs`. The dispatch arms live in
`cli/src/services/hooks/codex/mod.rs`, `user_prompt_submit.rs`, and `stop.rs`.
The mapping rests on CX-E34/CX-E35/CX-E36 evidence for Codex `0.177.4`.

## Hook-to-observation mapping

| Codex hook | Observations written |
|---|---|
| `UserPromptSubmit` | `turn_started` |
| `Stop` | `turn_ended{completed}` |
| `Interrupt` | `turn_ended{interrupted}` |
| `PreModelRequest` | `request_started`, plus `request_turn_linked` when `turn_id` is present |
| `PostModelRequest` | `request_ended`, plus `request_turn_linked` when `turn_id` is present |

- Every row has `harness = codex` and `session_id = cx_<session_id>`.
  The row `agent_id` is the native `agent_id` for child execution, otherwise
  `NULL`.
- `observed_at_ms` is SCE capture time. Codex hook payloads carry no native
  timestamp.
- Both request hooks write the same `request_turn_linked` payload. Content
  addressing stores one link row per attempt.
- A request hook without `turn_id` writes no link. Absence means the attempt
  is unattributed.

## Field mapping

- `RequestKey::Codex` takes the native `thread_id`, `request_id`, and
  `attempt_number`.
- `TurnKey::Codex` takes the native `turn_id`. Request hooks supply the native
  `thread_id`. Turn hooks carry no `thread_id`, so SCE uses `agent_id` when it
  is present and otherwise `session_id`. CX-E34 shows that the root thread ID
  equals `session_id` and the child thread ID equals `agent_id`.
- `kind` is the native string, stored unchanged. Compaction requests keep
  `kind = "foreground_compaction"`.
- `model_id` is the native `model`. `response_id` and `error` are stored as
  delivered.
- `request_ended.outcome` maps `status`: `completed`, `failed`, and
  `cancelled` map to the same outcome. A missing or unrecognized status maps
  to `unknown`.
- A `token_usage` object maps to `usage.state = final`. A `null` or absent
  `token_usage` maps to `unreported`.
- Counters are renamed only: `input_tokens`, `output_tokens`,
  `cached_input_tokens` → `cache_read_tokens`, `cache_write_input_tokens` →
  `cache_write_tokens`, `reasoning_output_tokens` → `reasoning_tokens`, and
  `total_tokens`.

### Codex counter semantics

The counters keep Codex's native inclusion semantics:

- `input_tokens` includes `cache_read_tokens`.
- `reasoning_tokens` is a subset of `output_tokens`.
- `total_tokens` is `input_tokens + output_tokens`.

Codex reported `cache_write_input_tokens: 0` in every CX-E34/CX-E35 run, and
the research classifies those zeros as unknown. SCE stores the reported value
and does not correct it. Codex `turn.completed.usage` is thread-cumulative and
is not captured.

## Failure behavior

- Each arm opens the repository Agent Trace DB at most once. The opener is an
  `AsyncFnOnce` passed into the dispatcher.
- A blank or missing required identifier (`session_id`, `turn_id` for turn
  hooks, `thread_id`, `request_id`, `attempt_number`, or `kind` for request
  hooks) writes no observation. The arm returns an error before the database
  opens, and the dispatcher logs `sce.hooks.codex.error` and fails open.
- A failed observation insert is logged as
  `sce.hooks.codex.observation_write_failed`. It does not fail the hook.
- `UserPromptSubmit` and `Stop` write the turn observation first, on the same
  connection, then run the unchanged conversation validation and
  persistence. A missing `prompt`, or a `null` or missing
  `last_assistant_message`, still records the turn observation.
- A request that starts but never ends stores no end row. A failed Codex turn
  emits no `Stop`, so it stores no `turn_ended`.

## Child execution

Child request hooks carry the child `thread_id`, `agent_id`, and child
`turn_id`. Child turns emit no `UserPromptSubmit`, so they produce no
`turn_started`. They appear only through `request_turn_linked` with the child
`TurnKey` and a non-null row `agent_id`. A consumer counts top-level turns
from `turn_started` rows with a `NULL` `agent_id`. SCE does not read the child
rollout. The child rollout `task_started.turn_attribution.parent_turn_id` is
the evidence for future parent-turn attribution.

## Hook registration

The generated `.codex/hooks.json` registers `sce hooks codex` for
`Interrupt`, `PreModelRequest`, and `PostModelRequest`. The two model-request
handlers set `"timeout": 5`, because they run before and after every model
attempt. `codex_hook_config.rs` requires all three registrations, so
`sce doctor` reports a document without them as missing registrations and
`sce setup --codex` merges them. See
[codex-integration-runtime.md](codex-integration-runtime.md).

## Replay evidence

`cli/src/services/hooks/fixtures/codex/cx-e34.jsonl` holds the sanitized
CX-E34 hook payloads for runs X1, X3, X4, X6, and X7b, copied unchanged from
the research record. The `replay_tests` module of `execution.rs` replays one
run through the production dispatcher into a scratch repository database. It
asserts stored rows for retry identity and replay idempotence (X7b), turn
attribution (X1), cancelled versus failed outcomes (X4, X7b), a request start
without an end, compaction `kind` (X6), and child identity (X3). These runs also contain
lifecycle hooks, so the X3 and X7b assertions count only the five execution
observation types. The reduced
payloads omit `prompt` and `last_assistant_message`, so the conversation write
rejects them after the turn observation is stored.

A live `codex exec` run loads the repository `.codex/hooks.json` only when
Codex trusts the project. An untrusted project runs without any SCE hook and
stores no observation. `--dangerously-bypass-hook-trust` does not change this;
`codex exec --trust` does.

## Related context

- [Agent Trace execution observations](agent-trace-execution-observations.md)
- [Codex lifecycle observations](codex-lifecycle-observations.md)
- [Codex hook runtime](codex-integration-runtime.md)
- [Codex harness capabilities report](../reports/harness-capabilities/codex.md)
