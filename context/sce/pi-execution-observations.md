# Pi execution observation capture

`sce hooks pi-observation` is the intake that turns Pi facts into typed
[execution observations](agent-trace-execution-observations.md) and
[shared lifecycle observations](agent-trace-shared-lifecycle-observations.md).
It is the third execution producer, after [Codex](codex-execution-observations.md)
and [Claude](claude-execution-observations.md). The command is hidden from
`sce hooks --help`. The intake lives in
`cli/src/services/hooks/pi_observation/mod.rs`. The mapping is based on the PI-E32,
PI-E35, and PI-E20 evidence for Pi `1.10.0`, in
`context/reports/harness-capabilities/fixtures/pi/`.

The Pi extension groups native Pi events into executions and decides which
facts belong to which turn. The intake does not read Pi session files, and it
keeps no state between deliveries. The extension sends `execution_started`,
`input`, `turn_end`, and `agent_settled` facts for executions. It also sends
`session_start`, `session_shutdown`, `model_select`, and `session_compact`
facts, which do not depend on an execution.

## Execution grouping in the extension

`createPiExecutionTracker` in `config/lib/pi-plugin/sce-pi-extension.ts` owns
the grouping. It has one active execution at a time.

```mermaid
stateDiagram-v2
    [*] --> Pending: input, or agent_start
    Pending --> Pending: input, agent_start
    Pending --> Anchored: first turn_end resolves the turn entry
    Pending --> TurnUnknown: first walk fails, request still sent
    Anchored --> Anchored: input, agent_start, turn_end, agent_before_settle
    TurnUnknown --> TurnUnknown: turn_end sends the request only
    Anchored --> [*]: agent_settled with boolean aborted
    Pending --> [*]: agent_settled sends nothing
    TurnUnknown --> [*]: agent_settled sends nothing
```

- **Open and close.** The first `input` opens an execution, or `agent_start`
  when no execution is active. `agent_settled` closes it. An `input` or
  `agent_start` during an active execution joins that execution. This covers
  steering, follow-up, and the second `agent_start` of a continuation.
- **Reset.** `session_before_switch`, `session_shutdown`, and `session_start`
  discard the active execution and its pending inputs. An event whose
  `sessionManager.getSessionId()` differs from the active execution's session
  also discards it.
- **Entry resolution.** At each `turn_end`, the extension walks `parentId`
  from `messageEntryId` through `ctx.sessionManager.getEntry`. The walk has at
  most 64 steps. On the first `turn_end`, it stops at the first `user` or
  `custom_message` entry, which becomes the turn entry (`turnEntryId`). On a
  later `turn_end`, it stops at the previous successfully resolved
  `messageEntryId`, so each walk reads only new entries. A failed walk leaves
  that boundary unchanged, so the next walk can still reach the entries it
  missed. The extension keeps only this one boundary, not a set of walked
  entries.
- **Input membership.** The extension keeps at most 16 pending inputs per
  execution, each with its native `text` and `streamingBehavior`, and ignores
  later inputs. A new `user` or `custom_message` entry takes the
  `streamingBehavior` of the one pending input whose `text` equals the entry's
  text, and that input is removed. No match, or more than one match, leaves
  `streamingBehavior` absent. For example, an input that another extension
  handles never gets an entry, and it does not shift the delivery of later
  entries. The `custom_message` of a continuation has no matching input.
- **Requests and unknown turns.** Every `turn_end` with a `messageEntryId`
  sends a `turn_end` fact, also when no execution is active. When the first
  walk hits the bound or a missing entry, the turn stays unknown for the whole
  execution. Its `turn_end` facts have no `turnEntryId`, and the extension
  sends no `execution_started`, `input`, or `agent_settled` fact for it. An
  execution with no `turn_end` sends nothing, such as on SIGINT before the
  first request ends. A later walk that fails drops only that walk's `input`
  facts.
- **Terminal.** `agent_settled` sends `agent_settled{aborted}` only when the
  turn is known and `aborted` is a boolean. A missing or non-boolean
  `aborted` sends nothing. It also sends nothing when the last
  `agent_before_settle.outcome` of the execution is `error`.
- **Forks.** A forked session's first walk stops at its own new `user` entry,
  so copied history is never walked or sent. In PI-E32 P6 and P7, each fork
  delivered one `turn_end`, for the fork's new request only.

The extension trims each `turn_end` message to `provider`, `model`,
`responseId`, `stopReason`, `timestamp`, and the six `usage` counters. It never
sends message content or `cost`. It never reads session statistics.

## Lifecycle and compaction facts in the extension

The extension sends one single-fact batch for each of these Pi events, whether
or not an execution is active. The batch uses the session ID that Pi reports
for the event, so a fork's shutdown and start facts carry different session IDs.

| Event | Native fields sent |
|---|---|
| `session_start`, `session_shutdown` | `reason` |
| `model_select` | `provider` and `id` of `model` and `previousModel`, `source` |
| `session_compact` | `reason`, `compactionEntry.id`, and the six `usage` counters when the entry has `usage` |

- `session_start` and `session_shutdown` also reset the active execution.
  `model_select` and `session_compact` leave it unchanged.
- The extension does not send the compaction summary, `cost`, session file
  paths, or other model configuration.
- Pi delivers no `session_shutdown` on SIGINT or SIGKILL, so those exits store
  no `session_ended`.

## Delivery

Each execution sends one batch per `turn_end` and one batch at
`agent_settled`:

| Event | Facts in the batch |
|---|---|
| First `turn_end` | `execution_started`, the turn entry's `input`, `turn_end` |
| Later `turn_end` | the `input` of each new entry, `turn_end` |
| `turn_end` with an unknown turn | `turn_end` without `turnEntryId` |
| `agent_settled` | `agent_settled` |

The extension pipes each batch to `sce hooks pi-observation` through
`runSceHook`. This fire-and-forget helper is shared with `conversation-trace`
and `diff-trace`. A missing `sce` binary logs install guidance, and no
delivery is retried.

## Intake envelope

STDIN holds one JSON batch for one Pi session:

```json
{"sessionId": "<raw Pi session id>", "facts": [{"kind": "turn_end", "...": "..."}]}
```

Each fact is tagged by `kind` and uses native Pi field names.

| `kind` | Fields |
|---|---|
| `execution_started` | `turnEntryId` |
| `input` | `turnEntryId`, `entryId`, `streamingBehavior?` |
| `turn_end` | `turnEntryId?`, `messageEntryId`, `message` (`provider?`, `model?`, `responseId?`, `stopReason?`, `timestamp?`, `usage?`) |
| `agent_settled` | `turnEntryId`, `aborted` |
| `session_compact` | `reason?`, `compactionEntry` (`id`, `usage?`) |
| `session_start` | `reason?` |
| `session_shutdown` | `reason?` |
| `model_select` | `model` (`provider?`, `id?`), `previousModel?`, `source?` |

- `turnEntryId` is the turn's `TurnKey::Pi` entry: the first persisted `user`
  or `custom_message` entry of the execution.
- `usage` holds the native Pi counters `input`, `output`, `cacheRead`,
  `cacheWrite`, `reasoning`, and `totalTokens`. Each counter is optional.
- The intake ignores other native fields, such as `cost`, `role`, or
  `contextWindow`.

## Fact mapping

Every row uses the session ID `pi_<sessionId>`, `agent_id = NULL`, and the SCE
capture time as `observed_at_ms`. Every key holds the raw Pi session ID.

| `kind` | Rows written |
|---|---|
| `execution_started` | `turn_started` |
| `input` | `input_observed`, with `streamingBehavior` as `delivery` |
| `turn_end` | `request_ended` keyed by `RequestKey::Pi { entry_id: messageEntryId }`; `request_turn_linked` to the turn only when `turnEntryId` is present |
| `agent_settled` | `turn_ended`: `completed` when `aborted` is `false`, `interrupted` when `aborted` is `true` |
| `session_compact` | `session_consumption_observed` keyed by `ConsumptionKey::Pi { entry_id: compactionEntry.id }` when the entry has `usage`; then `compaction_ended{trigger: reason}` |
| `session_start` | `session_started{source: reason}` |
| `session_shutdown` | `session_ended{reason}` |
| `model_select` | `model_changed{from_model, to_model, source}`, with each model as `provider/id` |

`request_ended` fields:

- `kind` is `assistant_message`. Pi has no native request kind.
- `model_id` is `provider/model`. It is absent when either part is absent.
- `response_id` is the message `responseId`. It is absent when the
  `responseId` is null or blank.
- `started_at_ms` is the message `timestamp`.
- `outcome` is `completed` for `stopReason` `stop`, `length`, or `toolUse`. It
  is `cancelled` for `aborted`, `failed` for `error`, and `unknown` for any other
  value.
- `usage` is `final` for `stop`, `length`, or `toolUse` with a `usage` object.
  It is `provisional` for any other stop reason with a `usage` object. A `0`
  in a `provisional` row is not confirmed zero consumption. Without a `usage`
  object, `usage` is `unreported`.
- Counters map `input`, `output`, `cacheRead`, `cacheWrite`, `reasoning`, and
  `totalTokens` to `input_tokens`, `output_tokens`, `cache_read_tokens`,
  `cache_write_tokens`, `reasoning_tokens`, and `total_tokens`. An absent
  counter stays absent.

`session_consumption_observed` has `kind: compaction`, the native `reason` as
`trigger`, `final` usage, and no `model_id`, because the compaction entry
carries no model. `session_started` has no `model_id`, because Pi
`session_start` carries no model.

The contract fixture
`cli/src/services/agent_trace_export/fixtures/execution_observations/pi.jsonl`
holds the outbound execution rows for the native PI-E32 and PI-E20 values. The
intake tests check that those native batches store exactly these rows.

## Writes, replay, and failure

- The intake parses and maps the whole batch before it opens the Agent Trace
  DB. Invalid JSON, an unknown `kind`, a missing required field, a blank
  identifier, or a counter that is not a non-negative integer rejects the whole
  batch. The intake logs `sce.hooks.pi_observation.error` and writes nothing.
- An empty batch does not open the DB.
- Execution rows go through one `insert_execution_observations` call. Their
  `exec-` IDs are content-addressed, so a replayed batch writes no new
  execution row.
- Lifecycle rows go through `insert_agent_observation` with `harness = pi`.
  They get UUIDv7 IDs, like root Codex lifecycle rows, so a replayed lifecycle
  fact writes a new row.
- The two write paths fail independently. A DB open or write failure is logged,
  and the command still prints nothing and exits successfully.

## Unsupported Pi events

Pi `1.10.0` has no permission event, no working-directory event, and no native
subagent. The extension has no handler, and the intake has no fact kind, for
`session_before_compact` or `session_compact_failed`.

## Real-runtime smoke

The `execution-observations` lane of the
[Pi real-runtime smoke](pi-real-runtime-smoke.md) checks this capture end to end
with real sessions: a steered prompt, an aborted prompt, a fork, and a
single-prompt `--mode json` exit. It last passed with Pi `1.10.0` and SCE
`0.4.0-pre-alpha-v19`.

## Related context

- [Agent Trace execution observations](agent-trace-execution-observations.md)
- [Agent Trace shared lifecycle observations](agent-trace-shared-lifecycle-observations.md)
- [Pi extension runtime](pi-extension-runtime.md)
- [Agent Trace hooks command routing](agent-trace-hooks-command-routing.md)
- [Pi real-runtime smoke](pi-real-runtime-smoke.md)
