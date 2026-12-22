# OpenCode execution observation capture

`sce hooks conversation-trace` turns OpenCode `execution` items into the typed
[execution observations](agent-trace-execution-observations.md) for OpenCode.
OpenCode is the third producer, next to
[Codex](codex-execution-observations.md) and
[Claude](claude-execution-observations.md). The item parsing and the field
mapping live in `cli/src/services/hooks/opencode_execution.rs`. The envelope
wiring lives in `cli/src/services/hooks/conversation_trace.rs`.

The mapping rests on OpenCode 2.5.1 evidence: OC-E18, OC-E20, OC-E21, OC-E27,
OC-E29, and OC-E35 under `context/reports/harness-capabilities/fixtures/opencode/`.

The OpenCode agent-trace plugin sends the `execution` items in its synchronous
bus-event envelopes. The plugin correlates turns, steps, and child sessions as
described in
[Turn and step correlation](opencode-agent-trace-plugin-runtime.md#turn-and-step-correlation).
Replays of OC-E18, OC-E20, OC-E21, OC-E27, and OC-E29 in
`config/lib/agent-trace-plugin/agent-trace-runtime.test.ts` show the following:

- OC-E29 produces one turn with one link per step.
- OC-E18 produces one root turn across both parent executions. Every parent and
  child step links to that turn.
- OC-E21 produces an aborted `step_failed` item and an interrupted turn end.
- In OC-E20 and OC-E27, each compaction execution produces one compaction
  request without a link, and no turn and no step item.

## Item shape

An `execution` item travels in the normalized
`{ tool_name, payloads: [...] }` envelope, beside `message` and `message.part`
items. It is accepted only when `tool_name` is `opencode`.

| Field | Rule |
|---|---|
| `type` | `execution` |
| `observation` | One of `turn_started`, `turn_ended`, `step_started`, `step_ended`, `step_failed`, `request_turn_linked`, `compaction_request_started`, `compaction_request_ended`, `compaction_request_turn_linked` |
| `session_id` | Native `ses_…` of the session that emitted the native event. Required, non-blank. |
| `generated_at_unix_ms` | Capture time. Stored as `observed_at_ms`. Required, non-negative. |
| `agent_id` | Optional. The child session `ses_…` for a child-session item. Non-blank when present. |

Each `observation` carries native fields:

| `observation` | Fields |
|---|---|
| `turn_started` | `first_user_message_id` |
| `turn_ended` | `first_user_message_id`, `outcome` (`completed` or `interrupted`) |
| `step_started` | `assistant_message_id`, `model{id, providerID}`? |
| `step_ended` | `assistant_message_id`, `model`?, `started`?, `finish`?, `tokens`? |
| `step_failed` | `assistant_message_id`, `model`?, `started`?, `error{type, message}`?, `tokens`? |
| `request_turn_linked` | `assistant_message_id`, `turn{session_id, first_user_message_id}` |
| `compaction_request_started` | `input_id` |
| `compaction_request_ended` | `input_id`, `model`?, `tokens`? |
| `compaction_request_turn_linked` | `input_id`, `turn{session_id, first_user_message_id}` |

`tokens` keeps the native shape `{input, output, reasoning, cache{read, write}}`.

## Observation mapping

| `observation` | Observation written |
|---|---|
| `turn_started` | `turn_started` with `TurnKey::OpenCode{session_id, first_user_message_id}` |
| `turn_ended` | `turn_ended` with the same key and the given outcome |
| `step_started`, `compaction_request_started` | `request_started` |
| `step_ended`, `step_failed`, `compaction_request_ended` | `request_ended` |
| `request_turn_linked`, `compaction_request_turn_linked` | `request_turn_linked` |

- A step request uses `RequestKey::OpenCode{session_id, source: assistant_message, native_id: assistant_message_id}`.
- A compaction request uses `RequestKey::OpenCode{session_id, source: compaction_input, native_id: input_id}`.
- A link's turn key takes its `session_id` from `turn.session_id`. A child-session
  request can therefore link to a turn of its parent session.
- The row `session_id` is `oc_<session_id>`. The row `agent_id` is the item
  `agent_id`, or `NULL`.

## Field mapping

| Field | Rule |
|---|---|
| `kind` | `step` or `compaction`. These are SCE labels, because OpenCode has no native request kind. |
| `model_id` | `providerID/id`. Absent when `model` is absent or either part is empty. A compaction `request_started` has no `model_id`. |
| `started_at_ms` | The native `step.started.started`. Absent when not delivered. Always absent for a compaction, because OpenCode delivers no compaction start time. |
| `error` | The native `step_failed` `error.message`. Absent otherwise. |
| `response_id`, `api_request_id`, `provider_request_id` | Absent. OpenCode delivers none of them. |

| Terminal item | `outcome` |
|---|---|
| `step_ended` with `finish: "error"` | `failed` |
| any other `step_ended` | `completed` |
| `step_failed` with `error.type: "aborted"` | `cancelled` |
| any other `step_failed` | `failed` |
| `compaction_request_ended` | `completed` |

`usage` follows one rule for every terminal item:

- A `tokens` object maps to `final`. `input` → `input_tokens`, `output` →
  `output_tokens`, `reasoning` → `reasoning_tokens`, `cache.read` →
  `cache_read_tokens`, `cache.write` → `cache_write_tokens`.
- An absent counter stays absent. A reported `0` stays `0`. `total_tokens` is
  always absent, because OpenCode reports no total.
- A `null` or absent `tokens` maps to `unreported`, never to zeros.
- Native `cost` is not stored.

## Compaction requests

A manual compaction is one LLM invocation, so SCE stores it as one request.
The raw `session.compaction.ended` payload carries `model` and
`tokens{input, output, reasoning, cache{read, write}}`, but no id.
`session.compaction.started.inputID` (`msg_…`) identifies the compaction, and
the plugin pairs the start and end events per session.

| Evidence | `model_id` | `usage` (final) |
|---|---|---|
| OC-E20 | `opencode/big-pickle` | input 5017, output 200, reasoning 0, cache read 768, cache write 0 |
| OC-E27 | `opencode/deepseek-v4.1-flash-free` | input 672, output 118, reasoning 0, cache read 5120, cache write 0 |

- The compaction counters equal the jump in the cumulative
  `session.usage.updated` before `compaction.ended`. SCE stores the native
  `compaction.ended.tokens` and never derives a counter from
  `session.usage.updated`.
- OpenCode delivers no compaction failure event. An interrupted compaction
  stores no `request_ended`.
- A `compaction.ended` without a seen `compaction.started` stores no request.
- The compaction `text` is never stored. The `compaction_started` and
  `compaction_ended` [lifecycle facts](opencode-lifecycle-observations.md) add
  no further request.
- Automatic compaction was not reproduced. It follows this mapping only if it
  emits the same events.

## Session usage evidence

Title generation consumes tokens, but OpenCode emits no step, message, or id
for it. Its consumption is visible only in the cumulative
`session.usage.updated` totals. In OC-E27, a snapshot with input 92 and
output 7 arrives before the first `step.started`. In OC-E35, the `session_v2`
totals exceed the step sum in 26 of 26 titled sessions.

SCE therefore stores every `session.usage.updated` as one
[`session_usage_reported`](opencode-lifecycle-observations.md) row, not as a
request:

- The row holds the native cumulative counters unchanged. For example, the
  post-compaction snapshots are input 9605 and output 307 in OC-E20, and input
  5257 and output 179 in OC-E27.
- SCE stores no delta, no total, and no cost. It does not attribute any part of
  a snapshot to title generation, a compaction, or a step.
- Request usage never comes from these snapshots.

## Persistence and failure

```mermaid
flowchart LR
  E[envelope] --> P[parse items]
  P -->|message| M[insert_messages]
  P -->|message.part| Q[insert_parts]
  P -->|execution| X[insert_execution_observations]
  P -->|invalid| S[skipped + payload_skipped warn]
  M --> Q --> X
```

- Each envelope makes at most one `insert_execution_observations()` call, after
  the message and part inserts. Rows use the content-addressed `exec-<sha256>`
  identity, so a replayed envelope adds no execution row.
- An item with an unknown `observation`, a malformed field, a blank identifier,
  or a negative `generated_at_unix_ms` is skipped and logged as
  `payload_skipped` with event type `execution`. Valid sibling items still
  persist.
- An `execution` item in a non-`opencode` envelope, such as `pi`, is skipped the
  same way and stores nothing.
- An execution insert failure is logged once as `agent_trace_db_batch_failed`
  with event type `execution`. The envelope's message and part rows stay stored,
  and the command still succeeds.
- The success line appends `persisted_executions=<n>` after `skipped=<n>`.

## Contract fixture

`cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl`
holds the outbound rows for OC-E18 (a root turn, a linked parent step, a child
step linked to the parent turn, the completed turn end), OC-E21 (an aborted
step and its interrupted turn end), and OC-E20 (an unlinked compaction request
with its native model and tokens). The `execution_observation_export` test
feeds the native values through the intake parser and checks that the export
equals the file.

## Related context

- [Agent Trace execution observations](agent-trace-execution-observations.md)
- [Agent Trace hooks command routing](agent-trace-hooks-command-routing.md)
- [OpenCode agent-trace plugin runtime](opencode-agent-trace-plugin-runtime.md)
- [Agent Trace export readers](agent-trace-export-readers.md)
