# OpenCode lifecycle observation capture

`sce hooks conversation-trace` turns OpenCode `lifecycle` items into the
[shared lifecycle observations](agent-trace-shared-lifecycle-observations.md).
The item parsing and the mapping live in
`cli/src/services/hooks/opencode_lifecycle.rs`. The envelope wiring lives in
`cli/src/services/hooks/conversation_trace.rs`. The OpenCode agent-trace plugin
sends the items; see
[Lifecycle capture](opencode-agent-trace-plugin-runtime.md#lifecycle-capture).

The mapping rests on OpenCode 2.5.1 evidence: OC-E18, OC-E20, OC-E23, OC-E27,
and OC-E28 under `context/reports/harness-capabilities/fixtures/opencode/`.

## Native-event-to-observation mapping

| Native event | Shared observation | Fields | Row `session_id` | Row `agent_id` |
|---|---|---|---|---|
| `session.created` with `parentID` | `subagent_started` | `agent_type` = `data.agent`; no `turn` | `oc_<parent ses>` | child `ses` (required) |
| `session.compaction.started` | `compaction_started` | `trigger` = `reason`; no `turn` | `oc_<ses>` | child `ses` for a known child, else `NULL` |
| `session.compaction.ended` | `compaction_ended` | `trigger` = `reason`; no `turn` | `oc_<ses>` | child `ses` for a known child, else `NULL` |
| `session.model.selected` | `model_changed` | `from_model` = `previous`, `to_model` = `model`, both `providerID/id`; no `source` | `oc_<ses>` | child `ses` for a known child, else `NULL` |
| `permission.asked` | `permission_requested` | `tool_name` = `action`, `tool_call_id` = `source.id` | `oc_<ses>` | child `ses` for a known child, else `NULL` |
| `permission.replied` with `reply: "reject"` | `permission_denied` | `tool_name` and `tool_call_id` of the matching `permission.asked`; no `reason` | `oc_<ses>` of the asked event | child `ses` for a known child, else `NULL` |
| `session.usage.updated` | `session_usage_reported` | `tokens` = native cumulative `tokens`, counters mapped as for [request usage](opencode-execution-observations.md#field-mapping) | `oc_<ses>` | child `ses` for a known child, else `NULL` |

- Every row has `harness = opencode`. `observed_at_ms` is the plugin capture
  time.
- No lifecycle row stores `permission_mode`, compaction `text`, compaction
  `model` or `tokens`, or the native compaction `inputID`. The compaction
  `inputID`, `model`, and `tokens` are stored in the
  [compaction request](opencode-execution-observations.md#compaction-requests).
- A `session_usage_reported` row holds the native cumulative counters
  unchanged. It holds no delta, no total, and no cost. An absent counter stays
  absent. See
  [session usage evidence](opencode-execution-observations.md#session-usage-evidence).
- A `session.created` without `parentID` stores nothing.
- A `permission.replied` with any other reply, such as `once`, stores nothing.
  A reply without a matching `permission.asked` stores nothing.
- Every row uses the UUIDv7 lifecycle insert, because no OpenCode lifecycle
  fact has a `turn`. A redelivered event that reaches Rust stores a new row.
  The plugin replay guard blocks redelivered events that carry `durable`;
  permission and `session.usage.updated` events carry no `durable`.
- OpenCode 2.5.1 delivers no native event for `subagent_ended`,
  `session_started` in headless mode, `session_ended`, or
  `working_directory_changed`. SCE writes none of them. The native
  `permission.rejected` and `session.tool.failed` events are not mapped.

## Item shape

A `lifecycle` item travels in the normalized `{ tool_name, payloads: [...] }`
envelope. It is accepted only when `tool_name` is `opencode`.

| Field | Rule |
|---|---|
| `type` | `lifecycle` |
| `observation` | One of `subagent_started`, `compaction_started`, `compaction_ended`, `model_changed`, `permission_requested`, `permission_denied`, `session_usage_reported` |
| `session_id` | Native `ses_…` of the row session. Required, non-blank. |
| `generated_at_unix_ms` | Capture time. Stored as `observed_at_ms`. Required, non-negative. |
| `agent_id` | Optional. Non-blank when present, except on `subagent_started` (see below). |
| `agent_type` | `subagent_started` only. Optional. |
| `reason` | Compaction only. Optional. |
| `model`, `previous` | `model_changed` only. Optional native `{id, providerID}`. |
| `action` | Permission only. Required, non-blank. |
| `tool_call_id` | Permission only. Optional. |
| `tokens` | `session_usage_reported` only. Required native `{input?, output?, reasoning?, cache?{read?, write?}}` object; `null` or absent skips the item. |

## Persistence and failures

- Lifecycle items are inserted after the message, part, and execution inserts
  of the same envelope. Each item makes its own `insert_agent_observation()`
  call.
- A `subagent_started` item keeps its `agent_id` as delivered. A blank or
  absent child id reaches the shared insert, which rejects it before any write
  with `SubagentIdentityError::MissingAgentId`.
- An insert failure is logged as `agent_trace_db_batch_failed` with event type
  `lifecycle` and count 1. Other rows of the envelope stay stored, and the
  command still succeeds.
- An item with an unknown `observation`, a malformed field, a blank required
  field, a negative `generated_at_unix_ms`, or a non-`opencode` envelope is
  skipped and logged as `payload_skipped` with event type `lifecycle`. Valid
  sibling items still persist.
- When the envelope holds at least one `lifecycle` item, the success line
  appends `, persisted_lifecycle=<n>` after `persisted_executions=<n>`. Other
  envelopes keep the line unchanged.

## Related context

- [Agent Trace shared lifecycle observations](agent-trace-shared-lifecycle-observations.md)
- [OpenCode execution observations](opencode-execution-observations.md)
- [OpenCode agent-trace plugin runtime](opencode-agent-trace-plugin-runtime.md)
- [Agent Trace hooks command routing](agent-trace-hooks-command-routing.md)
