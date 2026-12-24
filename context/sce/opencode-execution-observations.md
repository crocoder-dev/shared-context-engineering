# OpenCode execution observation intake

`sce hooks conversation-trace` accepts typed OpenCode execution facts and stores
them as [execution observations](agent-trace-execution-observations.md). The
facts share one envelope with the `message` and `message.part` items of the
[normalized mixed-batch path](agent-trace-hooks-command-routing.md). No separate
hook command exists. The mapping lives in
`cli/src/services/hooks/opencode_observation/mod.rs`.

The generated OpenCode plugin produces the facts. See
[Execution facts](opencode-agent-trace-plugin-runtime.md#execution-facts) for the
source events, the turn opening rules, and the correlation state.
[Delegated work and turn end](#delegated-work-and-turn-end) states how the plugin
attributes background work.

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
| `compaction` | `event_id`, `input_id?`, `reason?`, `model?`, `tokens?`, `error?` | `session_consumption_observed` with `kind: compaction`, `reason` as `trigger`, `input_id`, and `outcome`; no row without `tokens` |
| `usage_snapshot` | `event_id`, `tokens` | `session_usage_reported` with `source: session.usage.updated`; the totals are cumulative and [never additive](agent-trace-execution-observations.md#payload-variants) |

- Each row has the session ID `oc_<session_id>`, `agent_id = NULL`, and the SCE
  capture time as `observed_at_ms`. Each key holds the raw session ID.
- The request key is `{ harness, session_id, source, native_id }`. `source` is
  `assistant_message`, and `native_id` holds the fact's `assistant_message_id`.
  An empty `assistant_message_id` makes the fact malformed.
- The request `kind` is `assistant_message`.
- `model_id` is `providerID/id`. It is absent when either part is absent or
  blank.
- The `error` of a request is stored as `type: message`, or as `type` when the
  message is absent.
- The `outcome` of a compaction is `completed` without `error`, `cancelled` when
  `error.type` is `aborted`, and otherwise `failed`. The error text is not stored.
- The `input_id` of a compaction is the native `inputID`, which only a manual
  compaction has. The plugin [pairs it](opencode-agent-trace-plugin-runtime.md#compaction-input)
  with the compaction. The export represents a row with `input_id`
  [as a request](agent-trace-execution-observations.md#opencode-compactions).
- For a request, present `tokens` are `final`. Absent or `null` `tokens` are
  `unreported`. An absent counter stays absent, and a reported `0` stays `0`.

A `step_linked` fact is separate from `step_started`, so a producer can store a
request at once and send its link later.

## Delegated work and turn end

The plugin applies these rules before it sends `step_linked` and `turn_ended`.
Ambiguous or lost evidence removes a link or a turn end. It never moves a request
to another turn.

```mermaid
flowchart LR
  C["subagent call"] -->|"only child input before tool.success"| I["delegated input"]
  I --> E["child execution"]
  E -->|terminal| R["report in the parent session"]
  R --> P["next execution of the parent session"]
  P -->|"root terminal, no open work"| T["turn_ended"]
```

### Which turn background work belongs to

- **Call.** The plugin records a `subagent` call at
  `session.tool.input.started`, with the turn of its execution. The key is the
  session, `assistantMessageID`, and call `id`. A `tool.progress` event
  establishes a delegation only when it matches a recorded `subagent` call.
- **Delegated input.** The plugin collects the `user` items that are enqueued in
  the child from that `tool.progress` to the `tool.success` of the call. Exactly
  one item is the delegated input, and it carries the turn. With no item, several
  items, or `tool.failed`, no item carries the turn.
- **Overlapping calls.** OpenCode enqueues the delegated input before
  `tool.success`, so the only item of a call interval is always the input of that
  call. This also holds when two calls prompt one child at the same time. An item
  of an interval with several items has no turn, unless another call proves it.
- **Requests before the proof.** A child request that starts before
  `tool.success` is stored at once. Its `step_linked` fact follows when the proof
  arrives.
- **Child execution.** Its requests link to a turn only when all its inputs have
  that turn. Its inputs are the delivered `user` items and reports of nested
  children. After an input of another turn, or an input without a turn, joins the
  execution, later requests have no link. The delivery order does not
  matter. A report that waits for the proof of a delegated input delays the link.
  A child execution of unknown origin links no request.
- **Report.** A `synthetic` item with `metadata.source: "subagent"` covers the
  inputs of all child executions that ended after the previous report of that
  `childID`. It carries a turn only when all covered inputs have the same turn.
- **Background shell notice.** A `synthetic` item with `metadata.source: "shell"`
  and a `jobID` opens no turn and carries no turn. The plugin does not correlate
  it with the shell call. It only makes the origin of its execution unknown. A
  root execution that already serves a turn keeps that turn.
- **User-run shell notice.** OpenCode sends the notice of a shell command that the
  user runs without a `jobID`, and it starts no execution. The notice waits for the
  next execution. The plugin ignores its delivery, so it neither establishes nor
  loses the origin. A prompt that is delivered with it opens its own turn.
- **Native evidence.** In the sources of OpenCode `v2.5.1` and `v2.6.7`, every
  background shell notice has a `jobID`, also after a restart, and no user-run
  shell notice has one (`core/src/tool/plugin/shell.ts`: `notify`;
  `core/src/session/execution/restart.ts`: `restartMessage`;
  `core/src/session/session.ts`: `shell`). This holds only for the notices of
  OpenCode itself. A plugin or an API client can send other metadata.
- **Lost origin.** A report without observed inputs also makes the origin of its
  execution unknown.

### When a turn ends

A turn holds the IDs of its open work. A root terminal event writes `turn_ended`
only when no open work remains and all root executions that served the turn have
the same known outcome.

| Open work | Added | Removed |
|---|---|---|
| `subagent` call | `session.tool.input.started` | The proof of the delegated input, or `tool.failed` when no `user` item was enqueued in the child during the call |
| Delegated input | The proof | Delivery or cancellation of the report that covers it |
| Report in a child session | Its enqueue | Delivery or cancellation of the child report that covers it, or its own cancellation |

A shell is never open work.

A delivery removes open work only when the execution serves the same turn. A late
report that is delivered into a root execution of a newer turn does not change
that turn. In a child execution, the late report removes the link of later
requests. In both cases, the older turn gets no `turn_ended`.

### Attribution limitations

- When another user prompt is enqueued in the child during the call, the child
  requests have no link and the turn gets no `turn_ended`.
- When a `subagent` call fails after a `user` item was enqueued in its child, the
  turn gets no `turn_ended`, because the child can still run. An item of another
  client or of an overlapping call has the same effect.
- A turn can store `completed` while a Code Mode, image, or video job still runs.
  The later continuation has no turn.
- **Background shell continuation.** SCE does not attribute the work that follows
  a background shell. When its notice starts a root execution, its requests
  have no link, and a user input that joins this execution opens no turn. The
  requests and the conversation rows are still stored.
- **Background shell and turn end.** A turn can store `completed` or
  `interrupted` while its background shell still runs. The later continuation has
  no turn and writes no second `turn_ended`.
- **Background shell notice before a prompt.** A background shell notice can wait
  in the inbox without starting an execution, for example after a restart. The next
  prompt is delivered with it and opens no turn. The event does not state whether
  the notice started the execution. A user-run shell notice that waits during a
  restart has the same effect, because the new plugin instance did not observe its
  enqueue.
- **Background shell notice during delegated work.** A turn gets no `turn_ended`
  when the notice makes the origin unknown for an execution that must prove or
  receive a report of that turn:
  - The notice joins a child execution that serves delegated input. The report of
    that execution carries no turn.
  - The notice starts an execution, and a subagent report joins it. In a root
    execution, the report carries the turn, but the execution cannot serve it, so
    its requests have no link and the delegated input stays open work. In a child
    execution that receives a nested report, the next report of that child carries
    no turn.
  - In the optional subagent join mode of OpenCode, the notice starts another
    child execution before the single report of the child. That report also covers
    the execution of unknown origin, so it carries no turn.
- A cancelled delegated input stays open work, so the turn gets no `turn_ended`.
- A session that moves to another directory during an execution loses its
  correlation state. Later requests of that execution have no link, and the turn
  gets no `turn_ended`.
- When a child session moves during an execution, or before the report of an
  earlier execution, its next report carries no turn. The requests that follow
  the report have no link, and the turns of the covered inputs get no
  `turn_ended`.
- When a correlation collection exceeds its limit of 4,096 entries, the affected
  requests have no link, or the affected turn gets no `turn_ended`. This applies to
  the inputs of one child execution or one `subagent` call, the requests and calls
  that wait for one proof, and the open work of one turn. It also applies when the
  plugin evicts an unfinished call, a pending input, or a session. The facts are
  still stored. See
  [Correlation state](opencode-agent-trace-plugin-runtime.md#correlation-state).
- When one OpenCode server hosts several directories, facts can be stored twice or
  in the DB of another repository. See
  [Limitation: several locations in one server](opencode-agent-trace-plugin-runtime.md#limitation-several-locations-in-one-server).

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

The intake tests compare the exported rows of the native OC-E18, OC-E20, OC-E21,
and OC-E39 facts with
`cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl`.

## Related context

- [Agent Trace execution observations](agent-trace-execution-observations.md)
- [Agent Trace hooks command routing](agent-trace-hooks-command-routing.md)
- [OpenCode agent-trace plugin runtime](opencode-agent-trace-plugin-runtime.md)
- [Agent Trace export readers](agent-trace-export-readers.md)
