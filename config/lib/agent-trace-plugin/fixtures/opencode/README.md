# OpenCode 2.5.1 replay fixtures

Plugin-input sequences for `agent-trace-runtime.test.ts`, taken from the
sanitized research fixtures in
`context/reports/harness-capabilities/fixtures/opencode/<ID>/events.jsonl`.

Each line is one record, in capture order:

- `{"source": "hook", "hook": <name>, "payload": …}`: a hook call. `<name>` is
  the registration name: `prompt`, `compaction`, `experimental.idle`, or
  `execute.after` (only the `subagent` tool).
- `{"source": "event", "event": {id, type, durable?, data}}`: one bus event.
  Only these bus events are kept: `session.created`, `session.execution.*`,
  `session.step.*`, `session.compaction.*`, `session.model.selected`,
  `session.usage.updated` (OC-E20 and OC-E27, plugin copies only),
  `permission.asked`, and `permission.replied`.

Payloads keep only the native fields the plugin reads. Two exceptions:

- `session.compaction.ended` keeps its native `model`, `tokens`, and `text`, so
  that the tests can prove that the plugin does not forward them in lifecycle
  items.
- `session.usage.updated` keeps its native `cost`, so that the tests can prove
  that the plugin does not forward it.

`seq` is the research capture sequence number. It is not the bus
`durable.seq`.

`OC-E29.jsonl` is partly reconstructed. The research capture of OC-E29 holds
only its `session.step.ended` bus events. Records with
`"source": "reconstructed"` rebuild the prompt, `session.execution.started`,
both `session.step.started` events, and `session.execution.succeeded` from the
`opencode.db` rows of the same capture:

- the user message id
- the assistant message ids, agents, and models
- `time_created` as `started`
- the `session_message.seq` values as `durable.seq`
