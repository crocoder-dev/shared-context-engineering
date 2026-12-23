# OpenCode execution observation intake

`sce hooks conversation-trace` accepts typed OpenCode execution facts and stores
them as [execution observations](agent-trace-execution-observations.md). The
facts share one envelope with the `message` and `message.part` items of the
[normalized mixed-batch path](agent-trace-hooks-command-routing.md). No separate
hook command exists. The mapping lives in
`cli/src/services/hooks/opencode_observation/mod.rs`.

The generated OpenCode plugin produces the facts. See
[Execution facts](opencode-agent-trace-plugin-runtime.md#execution-facts) for the
source events, the turn rules, and the limitations.

The intake keeps no state between deliveries. The producer decides which turn a
fact belongs to and when a turn ends. The intake maps each fact and never infers
a link or an end.

## Envelope

```json
{
  "tool_name": "opencode",
  "payloads": [
    {
      "type": "execution",
      "session_id": "<raw OpenCode session ID>",
      "kind": "step_linked",
      "assistant_message_id": "msg_…",
      "turn": { "session_id": "ses_…", "first_user_message_id": "msg_…" }
    }
  ]
}
```

The intake accepts `type: "execution"` only when `tool_name` is `opencode`. In a
`pi` envelope, the item is skipped as an unsupported type.

- `turn` holds its own `session_id`, because a request of a child session can
  link to a turn of its root session. For `turn_started` and `turn_ended`,
  `turn.session_id` must equal the item `session_id`. Otherwise the fact is
  skipped as malformed.
- `model`, `tokens`, and `error` keep their native OpenCode shape: `model` is
  `{ providerID, id }`, `tokens` is
  `{ input, output, reasoning, cache: { read, write } }`, and `error` is
  `{ type, message }`. The intake ignores other native fields, such as a
  provider response body.

## Fact mapping

Each fact stores at most one row. A field marked `?` can be absent or `null`.

| `kind` | Fields | Row |
|---|---|---|
| `turn_started` | `turn` | `turn_started` |
| `input` | `turn`, `entry_id`, `delivery?` | `input_observed` |
| `turn_ended` | `turn`, `outcome` (`completed` or `interrupted`) | `turn_ended` |
| `step_started` | `assistant_message_id`, `model?` | `request_started` |
| `step_linked` | `assistant_message_id`, `turn` | `request_turn_linked` |
| `step_ended` | `assistant_message_id`, `model?`, `started_at_ms?`, `tokens?` | `request_ended{completed}` |
| `step_failed` | the `step_ended` fields, `error` | `request_ended`: `cancelled` when `error.type` is `aborted`, otherwise `failed` |
| `compaction` | `event_id`, `reason?`, `model?`, `tokens?` | `session_consumption_observed` with `kind: compaction` and `reason` as `trigger`; no row without `tokens` |
| `usage_snapshot` | `event_id`, `tokens` | `session_usage_snapshot` with `source: session.usage.updated` |

- Each row has the session ID `oc_<session_id>`, `agent_id = NULL`, and the SCE
  capture time as `observed_at_ms`. Each key holds the raw session ID.
- The request `kind` is `assistant_message`.
- `model_id` is `providerID/id`. It is absent when either part is absent or
  blank.
- `error` is stored as `type: message`, or as `type` when the message is absent.
- For a request, present `tokens` are `final`. Absent or `null` `tokens` are
  `unreported`. An absent counter stays absent, and a reported `0` stays `0`.

A `step_linked` fact is separate from `step_started`, so a producer can store a
request at once and send its link later.

## Skips, replay, and failure

- The intake validates each fact separately. It skips an unknown `kind`, a
  missing required field, a blank identifier, an unknown turn outcome, or a
  counter that is not a non-negative integer. It logs
  `sce.hooks.conversation_trace.payload_skipped` with `event_type` `execution`.
  Valid sibling facts, messages, and parts are still stored.
- Valid facts go through one `insert_execution_observations` call. Their
  content-addressed `exec-` IDs make a replay write no new row.
- Message, part, and execution inserts are independent. A failed execution
  insert logs `sce.hooks.conversation_trace.agent_trace_db_batch_failed` once,
  counts all valid facts as skipped, and keeps the conversation rows.
- The command exits with status 0 after a skip or a failed insert. Exit status 0
  is therefore no proof of persistence.

The intake tests compare the stored rows of the native OC-E18, OC-E20, and
OC-E21 facts with
`cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl`.

## Related context

- [Agent Trace execution observations](agent-trace-execution-observations.md)
- [Agent Trace hooks command routing](agent-trace-hooks-command-routing.md)
- [OpenCode agent-trace plugin runtime](opencode-agent-trace-plugin-runtime.md)
- [Agent Trace export readers](agent-trace-export-readers.md)
