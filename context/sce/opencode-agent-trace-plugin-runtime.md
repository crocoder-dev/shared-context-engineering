# OpenCode agent-trace plugin runtime

Current TypeScript runtime source: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, installed as `.opencode/sce-plugins/sce-agent-trace/index.ts` (see [generated-opencode-plugin-registration.md](generated-opencode-plugin-registration.md)). It is an OpenCode 2.x plugin (`export default { id: "sce.agent-trace", setup(ctx) }`); runtime tests are in `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`.

## Capture sources (OpenCode 2.x)

| SCE record | OpenCode 2.x source |
|---|---|
| user `message` + `text` part | `ctx.session.hook("prompt")` → `{ sessionID, messageID, prompt.text }` |
| assistant `message` | bus `session.step.started` (`assistantMessageID`; every model step is its own assistant message) |
| assistant `text` / `reasoning` part | bus `session.text.ended` / `session.reasoning.ended` (`assistantMessageID`, full `text`) |
| `question` part | `ctx.tool.hook("execute.after")` for tool `question` with `status: "completed"`: `input.questions[].question` paired by index with `result.metadata.answers` (joined with `", "`) |
| `patch` parts + diff trace | `execute.after` for `edit` / `write` / `apply_patch` with `status: "completed"` |
| `execution` items (turns, steps, compaction requests, links) | `prompt`, `compaction`, and `experimental.idle` session hooks; `execute.after` for tool `subagent`; bus `session.created`, `session.execution.*`, `session.step.*`, and `session.compaction.*`; see [Turn and step correlation](#turn-and-step-correlation) |
| `lifecycle` items (subagent, compaction, model, permission) | bus `session.created` with `parentID`, `session.compaction.started` / `ended`, `session.model.selected`, `permission.asked`, and `permission.replied`; see [Lifecycle capture](#lifecycle-capture) |

- The title agent's steps (`agent: "title"`) are ignored.
- Bus events are read from `ctx.event.subscribe()` (an async iterable over all bus events) in one background loop that processes events sequentially.
- The loop persists each assistant step, text, reasoning, execution, and lifecycle record with a synchronous `sce` child and does not `await` persistence. An awaited child stops the iterator from pulling later events, and a `--standalone` OpenCode process can exit before it consumes the last step's records.
- The 1.x surfaces (`message.updated`, `message.part.updated`, `summary.diffs`, `session.created/updated` version tracking) are not delivered by 2.x and are not used.

## Conversation-trace handoff

- Envelope: `{ "tool_name": "opencode", "payloads": [{ "type": "message" | "message.part" | "execution" | "lifecycle", ... }] }` to `sce hooks conversation-trace`. `tool_name` is present on every envelope (the 1.x patch envelope omitted it and was rejected by Rust).
- Every part is sent together with its parent `message` item in one envelope. Rust message inserts are idempotent (`ON CONFLICT DO NOTHING`), and hooks and bus events are not ordered against each other, so a part never depends on an earlier message delivery.
- Patch parts attach to the assistant message (`messageID` from the tool hook) that made the edit.

### Part metadata

`message.part` items carry the optional shared part metadata fields `tool_call_id`, `agent_id`, and `agent_type` only when native evidence exists. Rust stores them in the matching `parts` columns (see [agent-trace-db-schema.md](agent-trace-db-schema.md)).

| Field | Source | Parts |
|---|---|---|
| `tool_call_id` | the tool hook `id` of the `execute.after` event | `question` and `patch` parts |
| `agent_id` | the child `ses`, when the session is a known child (see [Turn and step correlation](#turn-and-step-correlation)) | every part of a known child session |
| `agent_type` | the `subagent` tool `input.agent`, else `session.created.data.agent`; the first known value is kept | every part of a known child session with a known agent |

- A root-session part carries no `agent_id` or `agent_type`.
- The child `session.prompt` hook arrives before the `subagent` tool `execute.after` and before `session.created` (OC-E18 event 39). The child prompt part is therefore sent before the child is known and carries no agent metadata.
- Text and reasoning parts carry no `tool_call_id`.
- The metadata does not change the part text, the message row, or the bus part identity.

## Diff trace

- Patch source, in order: `result.metadata.files[].patch` (present for `edit`; unified `Index:` format), else a before/after fallback for `write`: `execute.before` reads the target file (`input.path`, resolved against the location directory), `execute.after` reads it again and runs `git diff --no-index` over temp copies, relabelling paths to the repo-relative path (`--- /dev/null` on create) — the same approach as the Pi extension.
- `sce hooks diff-trace` receives `{ sessionID, diff, time, model_id, tool_name: "opencode", tool_version }`. `model_id` is `providerID/id` from the session's latest `session.step.started` (null when unobserved); `tool_version` is `ctx.app.version`.
- Shell-made file changes are not diff-traced (parity with Claude and Pi, which trace only edit/write tools); shell attribution is covered by mutation scope.
- Rust owns persistence: `oc_`-prefixed session ids, `payload_type="patch"` for OpenCode normalized payloads.

## Failure behavior

- All `sce` invocations fail open: stdout and stderr are ignored, and a missing CLI logs one install hint.
- Hook records (prompt, `question` parts, `patch` parts, diff trace) use an asynchronous child that the hook awaits. The promise resolves on `error` or `close`, so OpenCode waits for intake before it continues (2.x applies no hook timeout).
- Bus-event records (assistant step, text, reasoning, execution, lifecycle) use `spawnSync` with a 2 000 ms timeout and the same arguments and newline-terminated JSON envelope on stdin. A spawn error, non-zero exit, timeout, or thrown exception skips only that record; the event loop continues with later events. Each record blocks the plugin host's event loop until the child exits or the timeout expires.
- Each failed bus-event persistence attempt logs exactly one `console.warn`. The plugin checks the failure in this order and logs only the first match:
  1. ENOENT: the install hint only.
  2. Any other spawn error, including ETIMEDOUT: the error code and message. The SIGTERM that accompanies a timeout is not logged separately.
  3. A signal termination: the signal.
  4. A non-zero exit: the exit status.
  5. A thrown exception: the exception message.
- A bus-event failure warning names the record kind (`step`, `text`, `reasoning`, `execution`, or `lifecycle`) and the session id. It must never contain message text, reasoning text, or the stdin envelope.
- A failure of the bus-event loop itself (the iterator or a handler) is logged with `console.warn` and ends the loop.
- `sce` runs with `cwd` = `ctx.location.directory`, never the OpenCode service process cwd.

## Bus replay deduplication

The plugin skips a repeated `session.text.ended` or `session.reasoning.ended` delivery for a part that it already persisted. It does not deduplicate assistant step `message` records or hook records. Execution items use the durable-seq guard in [Turn and step correlation](#turn-and-step-correlation) instead.

- The part identity is `JSON.stringify([sessionID, assistantMessageID, partType, ordinal])`. `partType` is `text` or `reasoning`. JSON encoding keeps identifiers that contain a delimiter distinct.
- The identity includes `partType` because the bus `ordinal` is a per-kind index. One assistant message can deliver a reasoning part and a text part that both have `ordinal: 0`. The bus `ordinal` is not the native `session_part.ordinal`, which numbers all parts of a message together.
- An `ordinal` is valid when `Number.isInteger(ordinal) && ordinal >= 0`. A record whose `ordinal` is absent or invalid is persisted on every delivery.
- The plugin checks the identity before the `sce` call. It records the identity only after a call that returns no spawn error, no signal, and exit status 0. After any failure in [Failure behavior](#failure-behavior), a later delivery of the same part starts a new call. The plugin itself never retries a call.
- Exit status 0 includes Rust fail-open intake, which stores no row. A redelivery after a fail-open intake is skipped. A timeout counts as a failure, although the child can commit the row before it is killed, so a redelivery after a timeout can store a duplicate row.
- The identity set is a FIFO cache of at most 4096 identities (`MAX_PERSISTED_BUS_PART_IDENTITIES`). After the plugin adds an identity and the set size exceeds 4096, the plugin deletes the oldest identity in insertion order. A skipped redelivery does not refresh the position of its identity. A redelivery of a part whose identity was evicted starts a new call and can store a duplicate row.
- The identity set lives in the `setup` closure. It holds no message or reasoning text and lasts for one plugin instance. A plugin reload, an OpenCode restart, or a second OpenCode process starts with an empty set, so deduplication is not durable and not cross-process. The Agent Trace DB has no unique constraint on `parts`.

## Turn and step correlation

The plugin derives the [execution observation](opencode-execution-observations.md) items from OpenCode 2.5.1 hooks and bus events. Correlation state lives in the `setup` closure and lasts for one plugin instance. A plugin reload, an OpenCode restart, or a second OpenCode process loses the active turn, so the later steps of that turn are stored without a link.

| State | Key | Content |
|---|---|---|
| session correlation | `ses` | `durable.seq` high-water mark, pending first prompt, active turn, execution running, next execution is compaction, background pending, in-flight compaction (`inputID` and the turn active at its start) |
| child sessions | child `ses` | the parent turn captured when the child became known, or none; the child agent type, or none |
| in-flight steps | `[ses, assistantMessageID]` | turn, native `model{id, providerID}`, native `started` |
| ignored title steps | `[ses, assistantMessageID]` | steps whose `step.started` had `agent: "title"` |

Each map is a FIFO cache of at most 4096 entries (`MAX_CORRELATION_ENTRIES`). When an insert makes a map exceed the bound, the plugin deletes the oldest entry in insertion order. An evicted session loses its turn and pending prompt. An evicted child is treated as a root session. An evicted in-flight step ends without model, start time, or link. An evicted title step is treated as an unknown step.

### Replay guard

An `execution.*`, `step.*`, `compaction.*`, or `model.selected` event, or a `session.created` with `parentID`, whose `durable.seq` is at or below the high-water mark of its `durable.aggregateID` changes no state and sends no execution or lifecycle item. A stale `step.started` still sends its assistant `message` item. A guarded event above the mark advances it. Events without `durable` are not guarded. The guard assumes that `durable.seq` increases per session, as in every captured fixture. Content-addressed execution IDs in Rust keep any repeated fact at one row.

### Rules

```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> Pending: prompt hook (no execution running, not a child)
  Pending --> Active: execution.started, no compaction mark / turn_started
  Active --> Active: prompt hook while running (absorbed)
  Active --> Waiting: execution.succeeded, background pending
  Waiting --> Active: execution.started without prompt (continuation)
  Waiting --> Pending: prompt hook (open turn is later replaced without an end)
  Active --> Idle: execution.succeeded, no background / turn_ended completed
  Active --> Idle: execution.interrupted / turn_ended interrupted
  Waiting --> Idle: execution.interrupted / turn_ended interrupted
```

- The turn anchor is the first pending user `messageID`. A second prompt before the execution starts does not replace it.
- `session.execution.started` checks, in this order:
  1. The compaction mark is set: clear the mark. The pending prompt stays pending, and no turn starts.
  2. The session is a known child: clear its pending prompt. No turn starts.
  3. A prompt is pending: start a new turn and send `turn_started`. An open turn is replaced without an end fact.
  4. Otherwise: keep the active turn as a continuation.
- Every `execution.started` resets the background-pending flag. The `experimental.idle` hook sets it while the execution runs, from whether `background` is non-empty. OC-E33 shows the hook is awaited before `execution.succeeded`.
- `execution.succeeded` ends the active turn with `turn_ended{completed}` only when no background work is pending. `execution.interrupted` always ends it with `turn_ended{interrupted}`.
- A child session becomes known from the `subagent` tool `execute.after` (`result.output.sessionID`), which captures the parent's active turn, or from `session.created` with `parentID`, which captures none. A child session never sends turn items. Its items carry `agent_id = <child ses>`, and its steps link to the captured parent turn.
- `session.step.started` (not the title agent) sends one envelope `[message, step_started, request_turn_linked?]`. `session.step.ended` and `session.step.failed` send `[step_ended | step_failed, request_turn_linked?]` with the remembered model and `started` and the native `finish`, `error`, and `tokens`. A step without a turn sends no link.
- `session.compaction.started` with `inputID` records the in-flight compaction with the active turn, if any. Its envelope is `[compaction_started lifecycle, compaction_request_started, compaction_request_turn_linked?]`.
- `session.compaction.ended` with an in-flight compaction clears it. Its envelope is `[compaction_ended lifecycle, compaction_request_ended, compaction_request_turn_linked?]`. `compaction_request_ended` carries the native `model` as `{id, providerID}` and the native `tokens`. The plugin never sends the compaction `text` or `cost`.
- A `compaction.ended` without an in-flight compaction sends only its lifecycle item. `execution.interrupted` clears the in-flight compaction, so an interrupted compaction sends no request end. A second `compaction.started` replaces the in-flight compaction.
- A compaction links only to the active turn of its own session. In OC-E20 and OC-E27 no turn is active, so the compaction request has no link.
- A missing terminal event sends no `turn_ended` or step end. The plugin never writes a synthetic end.
- The background-continuation rule rests on one OC-E18 run.

Replay tests use plugin-input sequences in `config/lib/agent-trace-plugin/fixtures/opencode/`, taken from OC-E18, OC-E20, OC-E21, OC-E27, and OC-E29. The OC-E29 prompt, execution, and step-start records are rebuilt from that capture's `opencode.db` rows; see the fixture README.

## Lifecycle capture

The plugin sends each [OpenCode lifecycle item](opencode-lifecycle-observations.md) in its own synchronous envelope with record kind `lifecycle`. Only the compaction lifecycle envelopes also carry execution items: the compaction request items described in [Rules](#rules). Other lifecycle events add no execution item.

- A `session.created` with `parentID` registers the child session and sends `subagent_started` on the parent session, with `agent_id = <child ses>` and `agent_type = data.agent`. A `session.created` without `parentID` sends nothing.
- `session.compaction.started` and `session.compaction.ended` send only the native `reason` in the lifecycle item. The `inputID`, `model`, and `tokens` go to the compaction request items. The plugin never forwards the compaction `text`.
- `session.model.selected` sends `model` and `previous` as `{id, providerID}`.
- `permission.asked` sends `permission_requested` with `action` and `source.id`. The plugin also stores `{session, action, source.id}` under the permission `id`.
- `permission.replied` removes the stored request. It sends `permission_denied` from the stored fields only for `reply: "reject"`. An unknown or already-consumed `requestID` sends nothing.
- `session.usage.updated` with a `tokens` object sends `session_usage_reported` with the native `tokens` object unchanged. The plugin never forwards the native `cost`. An event without `sessionID` or `tokens` sends nothing.
- Items of a known child session carry `agent_id = <child ses>`.
- The permission request map is a FIFO cache of at most 4096 entries (`MAX_CORRELATION_ENTRIES`), like the correlation maps. A reply to an evicted request sends nothing.
- Permission and `session.usage.updated` events carry no `durable`, so the replay guard does not cover them. A redelivered `permission.asked` sends a second `permission_requested`, and a redelivered `session.usage.updated` sends a second snapshot.

Replay tests use the OC-E18, OC-E20, OC-E23, OC-E27, and OC-E28 sequences in `config/lib/agent-trace-plugin/fixtures/opencode/`.

## Shutdown limitations

Runtime evidence: [OC-E37](../reports/harness-capabilities/fixtures/opencode/OC-E37/). In that experiment, 20 `--standalone` runs and one `opencode serve` lane persisted every delivered step, text, and reasoning record. One synchronous call took 25.8 ms at the median. OC-E37 ran with the earlier 10 000 ms bus-event timeout. No run measured a cold `sce` start.

- A SIGKILL of the plugin host can lose the one bus-event record whose child is running. Later events are never delivered.
- The plugin host does no other work while a bus-event child runs: about 26 ms per record normally, and up to the 2 000 ms timeout when `sce` hangs. A record whose child exceeds the timeout is lost and logs a timeout warning.
- Hook records keep the awaited asynchronous child. This change does not alter their exit behavior.

## Shared boundary with Claude and Pi

- Claude registers generated `.claude/settings.json` command hooks and Rust derives structured patches from raw payloads (`payload_type="structured"`, `cc_` prefix). Pi uses the same normalized diff-trace path as OpenCode with `tool_name: "pi"` and `pi_` prefix.
- Rust remains the only writer of AgentTraceDb rows.
