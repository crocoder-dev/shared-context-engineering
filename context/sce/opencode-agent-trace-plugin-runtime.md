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

- The title agent's steps (`agent: "title"`) are ignored.
- Bus events are read from `ctx.event.subscribe()` (an async iterable) in one background loop that processes events sequentially. The plugin does not filter events by location. In OpenCode `v2.6.7`, it also receives the session events of other locations of the same server. See [Limitation: several locations in one server](#limitation-several-locations-in-one-server).
- The loop persists each assistant step, text, and reasoning record with a synchronous `sce` child and does not `await` persistence. An awaited child stops the iterator from pulling later events, and a `--standalone` OpenCode process can exit before it consumes the last step's records.
- Turns, requests, compactions, and usage totals come from other bus events. See [Execution facts](#execution-facts).
- The 1.x surfaces (`message.updated`, `message.part.updated`, `summary.diffs`, and version tracking from `session.created/updated`) are not used.

## Conversation-trace handoff

- Envelope: `{ "tool_name": "opencode", "payloads": [{ "type": "message" | "message.part" | "execution", ... }] }` to `sce hooks conversation-trace`. `tool_name` is present on every envelope (the 1.x patch envelope omitted it and was rejected by Rust).
- Every part is sent together with its parent `message` item in one envelope. Rust message inserts are idempotent (`ON CONFLICT DO NOTHING`), and hooks and bus events are not ordered against each other, so a part never depends on an earlier message delivery.
- Patch parts attach to the assistant message (`messageID` from the tool hook) that made the edit.

## Execution facts

The plugin correlates bus events into the execution facts of the [OpenCode execution observation intake](opencode-execution-observations.md), which owns the fact fields and the row mapping. The native event order is recorded in [OC-E38](../reports/harness-capabilities/fixtures/opencode/OC-E38/), and the stored rows of live standalone and `serve` sessions in [OC-E39](../reports/harness-capabilities/fixtures/opencode/OC-E39/).

| Bus event | Facts |
|---|---|
| `session.inbox.delivered` of a `user` item | `turn_started` when the item opens a turn, then `input` |
| `session.step.started` | `step_started`, and `step_linked` when the execution has a proven turn; both share the envelope of the assistant `message`. A link that is proven later is a separate envelope. |
| `session.step.ended` / `session.step.failed` | `step_ended` / `step_failed` with the model and native `started` time of the matching start |
| `session.execution.succeeded` / `session.execution.interrupted` | `turn_ended`, by the [turn end rules](opencode-execution-observations.md#when-a-turn-ends) |
| `session.compaction.ended` / `session.compaction.failed` with `tokens` | `compaction`, with the `input_id` of a manual compaction and the `error` of a failed one |
| `session.usage.updated` | `usage_snapshot` |

A `step_failed` fact and a failed `compaction` fact hold only the error `type` and `message`, never the provider response body.

### Compaction input

`session.compaction.started` has an `inputID` only for a manual compaction. `session.compaction.ended` never has one, so the plugin keeps the `inputID` of the start as one optional field of the session state.

- An ended compaction gets the kept `inputID` only when its `reason` is `manual`. A failed compaction uses only the `inputID` of its own event.
- Each ended or failed compaction clears the field, with or without `tokens`. A new start replaces it, or clears it when the event has no `inputID`. `session.deleted` and `session.moved` remove it with the session.
- A compaction without an observed start has no `input_id`. The plugin never uses the event ID in its place.

### Turn rules

- One execution serves at most one turn. A delivered `user` item opens a turn only when the execution has no turn, the plugin observed `session.execution.started`, the session is a confirmed root, and the origin of the execution is not unknown.
- The origin of an execution is unknown when a delivered item has no observed enqueue, when a `user` item is delivered while the root status is unknown, when a request starts before any delivery, or when a background shell notice or a report without observed inputs is delivered. The execution then opens no turn, and its requests are stored without a link. A root execution that already serves a turn keeps it. The next execution starts with a new origin.
- A known compaction item, or a known synthetic item without a lost origin, does not make the origin unknown. A later `user` item can open the turn.
- The notice of a user-run shell has no `jobID` and does not change the origin. An execution that only delivered this notice before its first request has an unknown origin.
- Every later `user` item of that execution, `steer` or `queue`, is stored as an input of the same turn with its current delivery mode.
- A session is a confirmed root when `session.created` or `ctx.session.get` shows no `parentID`. The plugin does the lookup in the awaited `prompt` hook. OpenCode enqueues the input after that hook, so the result is known before delivery. After a failed lookup, the plugin logs nothing and opens no turn.
- `succeeded` has the outcome `completed`. `interrupted` has the outcome `interrupted`, unless the reason is absent or `shutdown`. `failed` has no known outcome.
- [Delegated work and turn end](opencode-execution-observations.md#delegated-work-and-turn-end) owns the attribution of child sessions and reports, the effect of shell notices, and the conditions for `turn_ended`.

### Limitation: queued inputs share one turn

OpenCode can process several queued prompts in one execution. It publishes one terminal event for all of them and no boundary between them. SCE stores them as one turn, keyed by the first user message.

- The turn count can be lower than the number of user prompts. Each prompt stays visible as one `input_observed` row.
- All requests of the execution link to that turn. SCE cannot state which prompt caused a request.
- The grouping depends on timing. The same prompt opens its own turn when it arrives after the execution ends.

### Limitation: input before the first request of a resumed execution

After a restart, OpenCode can resume earlier work in a new execution. The plugin does not observe the restart notice. It detects the resumed work only when a request starts before any delivery.

- If a known item is delivered before that first request, the origin counts as observed. A `user` item of that execution can then open a turn, and requests that continue the earlier work link to it.
- SCE has no restart recovery. It does not read the pending inbox or the earlier turn from OpenCode.

### Limitation: several locations in one server

One OpenCode server can host several directories. OpenCode loads one plugin instance for each location, and each instance runs `sce` in its own directory. In the live validation of OpenCode `v2.6.7`, every running instance received the session events of all locations. The plugin does not compare the location of an event or session with its own location.

- **Wrong repository.** An instance stores assistant messages, text, reasoning, and execution facts of sessions from other directories in the Agent Trace DB of its own repository, also when the repositories are unrelated.
- **Duplicates.** Two directories of one repository share one DB, and each instance has its own deduplication state. Text and reasoning parts are stored twice. Identical execution facts write no second row. An instance that starts during a step did not observe the step start, so it stores a second `request_ended` row without `model_id` and `started_at_ms`.
- **Native filter.** The source of `v2.6.7` contains a location filter (`core/src/bus.ts`: `local`), which passes all events when no location service is available. The observed delivery shows that the plugin subscription is not filtered. The cause was not established, so do not rely on this filter.
- **Status.** The defect is confirmed and open. It existed before the execution facts, and its correction is separate work. The correction must track the location of each session, because some session events, such as `session.execution.started`, `session.execution.succeeded`, and `session.usage.updated`, arrive without an event location.

A server with one location is not affected. The reproduction and the location of the evidence are in the [plan](../plans/opencode-turn-request-capture.md#deferred-issue-cross-directory-event-isolation).

### Correlation state

The state is in memory and belongs to one plugin instance. It holds the root status, the pending inbox items, the unreported inputs, the current execution, and the [compaction input](#compaction-input) of each session. The execution holds its origin, the items that decide its turn, and its open step. One more map holds the unfinished `subagent` calls with their collected child inputs. The plugin keeps no state for shells. The open work belongs to the turn.

- A delivery or cancellation removes the inbox item. A terminal event removes the execution. The end of a call removes the call, and the next report of a child removes its unreported inputs. `session.deleted` removes the session.
- `session.moved` also removes the session, with its pending items, unreported inputs, and execution. The removal does not depend on which instance receives the later events. If an instance misses the end of an execution, a session that returns during another execution would otherwise continue its earlier turn. The routing code of `v2.6.7` intends to send later events only to the destination (`core/src/bus.ts`: `prepareRoutes`), but in the live run the instances of both locations received the events before and after the move, including the end of the execution. The removal is therefore not a location filter and does not correct the [limitation for several locations](#limitation-several-locations-in-one-server). After a move during an execution, the remaining requests of that execution have no link, their `request_ended` rows have no `model_id` and no `started_at_ms`, and the turn gets no `turn_ended`.
- Each map holds at most 4,096 entries (`MAX_TRACKED_ENTRIES`) and deletes the oldest entry first. When the unreported inputs of a child exceed that limit, they become one lost input.
- The limit applies to the entries of each map. It does not bound the items or callbacks that one entry references, so the limit is not a strict memory bound. OpenCode has no limit on the inputs or the duration of one execution, and its step limit is optional. The plugin relies on native lifecycle events to release the nested collections:

  | Nested collection | Released by |
  |---|---|
  | `turnSources` and `reportableInputs` of an execution | The terminal event. In a child, the reportable inputs then become unreported inputs. A root execution holds at most one turn source and no reportable inputs. |
  | `childInputs` of a call | `tool.success` or `tool.failed` |
  | `onSettled` callbacks of an item | The proof of the delegated input, or the end of all calls that collected it |
  | `coveredWork` of a report | Delivery or cancellation of the report |
  | `openWork` of a turn | Delivery or cancellation of the covering reports. Work that is never reported stays until nothing references the turn. |

- The plugin does not use the `experimental.idle` hook, because the hook cannot replace turn attribution. A completed job can leave its list of running jobs before the notice is admitted. The hook does not run after a failure or an interruption, and an entry does not identify its originating turn.
- Missing state removes only a link, a turn, a turn end, or the model and start time of a request. It never moves a request to another turn, except in the resumed execution limitation above and in one eviction case: with the optional subagent join mode, a child session can be evicted while an unreported execution waits for its report. A later joined report then covers only the inputs observed after the eviction.

## Diff trace

- Patch source, in order: `result.metadata.files[].patch` (present for `edit`; unified `Index:` format), else a before/after fallback for `write`: `execute.before` reads the target file (`input.path`, resolved against the location directory), `execute.after` reads it again and runs `git diff --no-index` over temp copies, relabelling paths to the repo-relative path (`--- /dev/null` on create) — the same approach as the Pi extension.
- `sce hooks diff-trace` receives `{ sessionID, diff, time, model_id, tool_name: "opencode", tool_version }`. `model_id` is `providerID/id` from the session's latest `session.step.started` (null when unobserved); `tool_version` is `ctx.app.version`.
- Shell-made file changes are not diff-traced (parity with Claude and Pi, which trace only edit/write tools); shell attribution is covered by mutation scope.
- Rust owns persistence: `oc_`-prefixed session ids, `payload_type="patch"` for OpenCode normalized payloads.

## Failure behavior

- All `sce` invocations fail open: stdout and stderr are ignored, and a missing CLI logs one install hint.
- The `prompt` hook also awaits the root lookup of [Turn rules](#turn-rules).
- Hook records (prompt, `question` parts, `patch` parts, diff trace) use an asynchronous child that the hook awaits. The promise resolves on `error` or `close`, so OpenCode waits for intake before it continues (2.x applies no hook timeout).
- Bus-event records (assistant step, text, reasoning, and execution facts) use `spawnSync` with a 2 000 ms timeout and the same arguments and newline-terminated JSON envelope on stdin. A spawn error, non-zero exit, timeout, or thrown exception skips only that record; the event loop continues with later events. Each record blocks the plugin host's event loop until the child exits or the timeout expires.
- Each failed bus-event persistence attempt logs exactly one `console.warn`. The plugin checks the failure in this order and logs only the first match:
  1. ENOENT: the install hint only.
  2. Any other spawn error, including ETIMEDOUT: the error code and message. The SIGTERM that accompanies a timeout is not logged separately.
  3. A signal termination: the signal.
  4. A non-zero exit: the exit status.
  5. A thrown exception: the exception message.
- A bus-event failure warning names the record kind (`step`, `text`, `reasoning`, `turn`, `request`, `compaction`, or `usage`) and the session id. It must never contain message text, reasoning text, or the stdin envelope.
- A failure of the bus-event loop itself (the iterator or a handler) is logged with `console.warn` and ends the loop.
- `sce` runs with `cwd` = `ctx.location.directory`, never the OpenCode service process cwd.

## Bus event order

The plugin relies on the native delivery order of OpenCode. It does not read, compare, or store `durable.seq`. The evidence is the source of OpenCode `v2.6.7`; the paths below are relative to its `packages/` directory. This order is implementation behavior of that version, so reassess it on each OpenCode upgrade.

- **Within one session:** delivered durable events arrive in `durable.seq` order. OpenCode holds one lock per aggregate while it commits an event and publishes it to the live PubSub channel (`core/src/bus.ts`: `publishEvent`, `publishAll`, `notify`; `core/src/effect/keyed-mutex.ts`). `ctx.event.subscribe()` without a type filter reads that one channel (`core/src/plugin/host.ts`, `plugin/src/promise/adapter.ts`).
- **Across sessions:** each session has its own sequence, so `durable.seq` cannot order the events of a parent and a child. The [delegation rules](opencode-execution-observations.md#delegated-work-and-turn-end) rely on OpenCode publishing the related events one after the other (`core/src/tool/plugin/subagent.ts`, `core/src/session/execution.ts`). `session.tool.progress` and `session.usage.updated` are ephemeral and have no `durable.seq` (`schema/src/session-event.ts`).
- **Between hooks and bus events:** hooks have no `durable.seq`. Turn and request correlation depends on one hook only, `prompt`. OpenCode awaits it before it enqueues the input (`core/src/session/session.ts`, `core/src/session/prompt.ts`).
- **Not guaranteed:** order does not mean complete delivery. The live channel is volatile and does not deliver events from before the subscription or across a disconnect. Order also does not prove persistence in the Agent Trace DB. The correlation state advances before the `sce` call and does not depend on its result.

Upstream tests: `core/test/bus.test.ts` covers the sequence per aggregate, the order of batch and concurrent notifications, and the suppression of stale replays. `core/test/bus-session-routing.test.ts` covers the order for a slow stream subscriber. No inspected upstream test covers concurrent publishers through the async iterator of a plugin.

## Replay assumptions

This section separates three statements that reviews must not mix. The evidence is the source of OpenCode `v2.6.7` (commit `e78283a2`): [`plugin/host.ts`](https://github.com/anomalyco/opencode/blob/v2.6.7/packages/core/src/plugin/host.ts), [`bus.ts`](https://github.com/anomalyco/opencode/blob/v2.6.7/packages/core/src/bus.ts), and the plugin adapter. It is source inspection; no live reconnect or replay run was done.

### 1. Native subscriber behavior

- **Live only.** `ctx.event.subscribe()` without types calls `bus.subscribe()`, which streams the in-memory `pubsub.live` channel. The `Subscribe` contract in `bus.ts` says: "every event published from now on, nothing before or across a disconnect".
- **No replay at start.** Plugin initialization, a restart, or a new subscription gets a new live stream and no earlier events. The promise adapter does not reconnect a closed stream (`plugin/src/promise/adapter.ts`: `makeStreams`), and the SCE plugin subscribes once. The effect of a gap is missing events, not repeated ones.
- **The event log is separate.** `bus.log({ aggregateID, after, follow })` reads stored events of one aggregate. It does not publish them to the live channel, and the SCE plugin does not use it.
- **`bus.replay` is a third path.** It commits an external event at a supplied sequence.
  - A sequence gap is an error. A sequence at or below the cursor is not committed and not published. With event persistence on, a stored event that differs is also an error; with it off, a stale event is dropped without a comparison.
  - It publishes to live subscribers only a newly committed event, and only with `publish: true`. `bus.remove` deletes the cursor, so this protection does not extend across a removal.
  - No caller of `bus.replay` was found in the TypeScript production source of `v2.6.7`, only in tests and models.

### 2. Injected test events

A test can push any sequence into a fake `subscribe()`. This shows how the plugin reacts to an input. It does not show that OpenCode produces that input.

The common example is a `session.step.started` of an earlier turn that arrives again during a later turn. It is **not an established production failure** in `v2.6.7`: no inspected path delivers a committed event a second time to the same live subscription, and a new plugin instance receives no history.

If the event is injected anyway, the plugin links the old request to the later turn as well. In a scratch probe of the current plugin source, one injected duplicate had these effects:

| Duplicate during the next turn | Extra row content | Distinct request keys / turn keys |
|---|---|---|
| `step.started` | a second `request_turn_linked`, to the later turn | unchanged |
| `step.ended` | a second `request_ended` without model and start time | unchanged |
| `inbox.delivered` | none | unchanged |
| `inbox.enqueued` and `inbox.delivered` | a second `input_observed`, in the later turn | unchanged |

Counts by distinct key, as the [shared contract](agent-trace-execution-observations.md) requires, did not grow. Counts of rows or links would grow. The probe covers only these cases.

### 3. The SCE-210 sequence requirement

SCE-210 requires the durable aggregate sequence and no replay-related inflation of request or turn counts. The issue text is not stored in this repository.

- **Open specification gap.** The plugin does not read `durable.seq`, so the first part is not implemented as written. The native order and the content-addressed rows are a substitute, not an implementation. Only the issue owner can accept this deviation.
- **No demonstrated defect.** The gap alone is not evidence of a wrong count at runtime. Report it as a compliance gap, not as a production bug.
- **Limits of a sequence check.** It could reject repeated durable events within one session and plugin instance. It cannot order different sessions, hooks, or ephemeral events, and it would not correct the [limitation for several locations](#limitation-several-locations-in-one-server), which is a confirmed defect with another cause.

### Validity

These findings do not prove exactly-once delivery or absolute replay safety. They apply to `v2.6.7` only. Check them again on an OpenCode upgrade, or when the plugin uses another subscription mechanism, for example `bus.log`, a server event stream, or its own reconnect. A report of a replay defect needs a native path or a captured event trace, not only an injected event.

## Bus replay deduplication

The plugin skips a repeated `session.text.ended` or `session.reasoning.ended` delivery for a part that it already persisted. It does not deduplicate step records, hook records, or execution facts. The content-addressed row IDs of the intake make an identical execution fact write no new row.

- The part identity is `JSON.stringify([sessionID, assistantMessageID, partType, ordinal])`. `partType` is `text` or `reasoning`. JSON encoding keeps identifiers that contain a delimiter distinct.
- The identity includes `partType` because the bus `ordinal` is a per-kind index. One assistant message can deliver a reasoning part and a text part that both have `ordinal: 0`. The bus `ordinal` is not the native `session_part.ordinal`, which numbers all parts of a message together.
- An `ordinal` is valid when `Number.isInteger(ordinal) && ordinal >= 0`. A record whose `ordinal` is absent or invalid is persisted on every delivery.
- The plugin checks the identity before the `sce` call. It records the identity only after a call that returns no spawn error, no signal, and exit status 0. After any failure in [Failure behavior](#failure-behavior), a later delivery of the same part starts a new call. The plugin itself never retries a call.
- Exit status 0 includes Rust fail-open intake, which stores no row. A redelivery after a fail-open intake is skipped. A timeout counts as a failure, although the child can commit the row before it is killed, so a redelivery after a timeout can store a duplicate row.
- The identity set is a FIFO cache of at most 4096 identities (`MAX_PERSISTED_BUS_PART_IDENTITIES`). After the plugin adds an identity and the set size exceeds 4096, the plugin deletes the oldest identity in insertion order. A skipped redelivery does not refresh the position of its identity. A redelivery of a part whose identity was evicted starts a new call and can store a duplicate row.
- The identity set lives in the `setup` closure. It holds no message or reasoning text and lasts for one plugin instance. A plugin reload, an OpenCode restart, a second OpenCode process, or the plugin instance of another location starts with an empty set, so deduplication is not durable, not cross-process, and not shared between locations. The Agent Trace DB has no unique constraint on `parts`.

A redelivered event does not always produce an identical fact. The first `session.step.ended` or `session.step.failed` clears the open step of the execution. A hypothetical redelivery then sends a fact without the model and `started_at_ms`. If the first fact held either value, the payloads differ, and the intake can store a second `request_ended` row for the same request key. No native redelivery to one plugin subscriber was found in the inspected OpenCode version. Delivery of one event to the instances of several locations is confirmed and can store such a second row. See [Limitation: several locations in one server](#limitation-several-locations-in-one-server).

## Shutdown limitations

Runtime evidence: [OC-E37](../reports/harness-capabilities/fixtures/opencode/OC-E37/). In that experiment, 20 `--standalone` runs and one `opencode serve` lane persisted every delivered step, text, and reasoning record. One synchronous call took 25.8 ms at the median. OC-E37 ran with the earlier 10 000 ms bus-event timeout. No run measured a cold `sce` start.

- A SIGKILL of the plugin host can lose the one bus-event record whose child is running. Later events are never delivered.
- The plugin host does no other work while a bus-event child runs: about 26 ms per record normally, and up to the 2 000 ms timeout when `sce` hangs. A record whose child exceeds the timeout is lost and logs a timeout warning.
- Hook records keep the awaited asynchronous child. This change does not alter their exit behavior.

## Shared boundary with Claude and Pi

- Claude registers generated `.claude/settings.json` command hooks and Rust derives structured patches from raw payloads (`payload_type="structured"`, `cc_` prefix). Pi uses the same normalized diff-trace path as OpenCode with `tool_name: "pi"` and `pi_` prefix.
- Rust remains the only writer of AgentTraceDb rows.
