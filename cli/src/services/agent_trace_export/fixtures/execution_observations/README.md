# SCE execution observation contract (proposed)

This directory holds the SCE-proposed remote contract for execution
observations. It is not a vendored Control Plane contract: the vendored
contract lives in `../control_plane/` and stays byte-identical to its source.
The test module `execution_observation_export` in
`cli/src/services/agent_trace_export/mod.rs` reads these files. No production
code reads them.

| File | Content |
|---|---|
| `codex.jsonl` | Outbound `agent_observations` rows that the export reader produces for Codex execution observations. One row per line, with `payload` as a JSON string. Values come from the CX-E34 research run on Codex `0.177.4`. |
| `claude.jsonl` | Outbound `agent_observations` rows that the export reader produces for Claude execution observations, in the same format. Native values come from the CL-E31 and CL-E36 research runs on Claude Code `2.1.346`, as committed in `cli/src/services/hooks/fixtures/claude/2.1.346/`. |
| `pi.jsonl` | Outbound `agent_observations` rows that the export reader produces for Pi execution observations, in the same format. Native values come from the PI-E32, PI-E35, and PI-E20 research runs on Pi `1.10.0`, as committed in `context/reports/harness-capabilities/fixtures/pi/`. |
| `opencode.jsonl` | Outbound `agent_observations` rows that the export reader produces for OpenCode execution observations, in the same format. Native values come from the OC-E18, OC-E20, and OC-E21 research runs on OpenCode `2.5.1` and the OC-E39 run on OpenCode `2.6.7`, as committed in `context/reports/harness-capabilities/fixtures/opencode/`. |

In all files, `observedAtMs` values are illustrative capture times.

## Row columns

| Column | Rule |
|---|---|
| `observationId` | `exec-<sha256>`: lowercase hex SHA-256 of the stored `payload` string. A replayed native event produces the same ID and writes no new row. The exported payload can differ from the stored one, so a consumer must not recompute the ID from it. |
| `sessionId` | Codex: `cx_<session_id>`. Claude: the hook `session_id`, unchanged. Pi: `pi_<session_id>`. OpenCode: `oc_<session_id>`. |
| `agentId` | The native `agent_id` for child execution, otherwise `null`. For Claude, this is the subagent `agentId`. |
| `harness` | `codex`, `claude`, `pi`, or `opencode`, taken from the payload key. |
| `observedAtMs` | SCE capture time of the first insert. It is never native execution time. |

## Keys

| Key | Fields | Identity |
|---|---|---|
| `RequestKey` (`codex`) | `harness`, `thread_id`, `request_id`, `attempt_number` | One request attempt. The logical request is the key without `attempt_number`. |
| `RequestKey` (`claude`) | `harness`, `source`, `native_id` | One Claude request. Claude retries are invisible, so the key has no attempt. |
| `TurnKey` (`codex`) | `harness`, `thread_id`, `turn_id` | One turn. |
| `TurnKey` (`claude`) | `harness`, `prompt_id` | One Claude turn. `prompt_id` is the hook `prompt_id`, which equals the transcript `turnPromptId`. |
| `RequestKey` (`pi`) | `harness`, `session_id`, `entry_id` | One Pi request. `entry_id` is the `turn_end.messageEntryId` of the assistant entry. Pi retries are invisible, so the key has no attempt. |
| `TurnKey` (`pi`) | `harness`, `session_id`, `entry_id` | One Pi execution, from the first `input` to `agent_settled`. `entry_id` is the first persisted `user` or `custom_message` entry of the execution. |
| `ConsumptionKey` (`pi`) | `harness`, `session_id`, `entry_id` | Token consumption that has no request, such as a compaction. `entry_id` is the `compaction` entry ID. |
| `RequestKey` (`opencode`) | `harness`, `session_id`, `source`, `native_id` | One OpenCode model step, or one exported [manual compaction](#opencode-compactions). Provider attempts that reuse one assistant message are one request, so the key has no attempt. |
| `TurnKey` (`opencode`) | `harness`, `session_id`, `first_user_message_id` | One OpenCode turn. `first_user_message_id` is the user message that opened the turn. |
| `ConsumptionKey` (`opencode`) | `harness`, `session_id`, `event_id` | One compaction event. `event_id` is the native ID of `session.compaction.ended` or `session.compaction.failed`. |
| `UsageSnapshotKey` (`opencode`) | `harness`, `session_id`, `event_id` | One report of cumulative session totals. `event_id` is the native ID of the usage event. |

Each Pi key holds the raw Pi session ID, without the `pi_` prefix. Each OpenCode
key holds the raw OpenCode session ID, without the `oc_` prefix.

The Claude `source` is one of these values:

| `source` | `native_id` |
|---|---|
| `api_message` | The API `message.id` (`msg_…`). Parallel-block records of one message share it and give one request. |
| `model_call` | The model-call record's `came.requestId` (`req_…`). SCE never generates a `msg_` ID for it. |

The OpenCode `source` is one of these values:

| `source` | `native_id` |
|---|---|
| `assistant_message` | The native `assistantMessageID` of the model step (`msg_…`). |
| `compaction_input` | The native `inputID` of a manual compaction (`msg_…`). SCE uses it only in the export. |

## Payload types

| `type` | Fields |
|---|---|
| `turn_started` | `turn` |
| `turn_ended` | `turn`, `outcome` (`completed` or `interrupted`) |
| `request_started` | `request`, `kind`, `model_id?` |
| `request_ended` | `request`, `kind`, `model_id?`, `outcome` (`completed`, `failed`, `cancelled`, or `unknown`), `response_id?`, `api_request_id?`, `provider_request_id?`, `started_at_ms?`, `error?`, `usage` |
| `request_turn_linked` | `request`, `turn` |
| `input_observed` | `turn`, `entry_id`, `delivery?` |
| `session_consumption_observed` | `consumption`, `kind`, `model_id?`, `trigger?`, `outcome?`, `usage` |
| `session_usage_reported` | `snapshot`, `source`, `tokens` |

`input_observed` records one persisted `user` or `custom_message` entry that
belongs to a turn, including an input absorbed into a running turn. `delivery`
is the native delivery mode of the paired input, such as Pi `streamingBehavior`
(`steer` or `followUp`). It is absent when no paired input has a delivery mode.

`session_consumption_observed` records token consumption that no request key
covers. `kind` is the native consumption kind, such as `compaction`. `trigger`
is the native trigger, such as `manual` or `threshold`. `outcome` has the values
of `request_ended` and is set only by OpenCode. `usage` follows the
`usage` rules below. A consumer counts it once per `consumption` key and does
not attribute it to a request.

`session_usage_reported` records the cumulative token totals that the harness
reported for one session at one time. `snapshot` is the `UsageSnapshotKey`.
`source` names the native report and is always `session.usage.updated`. `tokens`
holds the token counters directly, without a `state` tag. The totals already
include the usage of requests and compactions. A consumer must not add these
totals to the totals of another report, to `request_ended` usage, or to
`session_consumption_observed` usage. SCE computes no difference between
reports. The Control Plane warehouse keeps `tokens` and drops `snapshot` and
`source` from the approved payload. Its raw payload keeps them.

`kind` is the native request kind string, such as `sampling` or
`foreground_compaction`, stored unchanged.

`api_request_id` and `provider_request_id` are set only by Claude.
`started_at_ms` is set by Claude, Pi, and OpenCode. Each one is omitted when absent, so Codex payloads and their IDs are
unchanged.

| Field | Claude source |
|---|---|
| `api_request_id` | The assistant record's `requestRef`, which is the `api-request.id`. |
| `provider_request_id` | The assistant record's `requestId` (`req_…`). It is absent for `model_call`, because the key already holds the `req_…` ID. |
| `started_at_ms` | The native `api-request.timestamp`, reached through `requestRef`. It is absent when the record is not linked. It is native execution time, unlike `observedAtMs`. |

`usage` has a `state` tag:

| `state` | Fields |
|---|---|
| `final` | Token counters reported when the attempt ended. |
| `provisional` | Token counters that a later report may replace. A `final` row with the same `request` key supersedes every `provisional` row. When a key has only `provisional` rows, their order is not guaranteed, and the consumer counts one request whose usage is an estimate. Codex never emits this state. Claude emits it for a snapshot without `stop_reason`. Pi emits it for an aborted or failed request. |
| `unreported` | No counters. This makes no claim that the attempt was free. |

The token counters are `input_tokens`, `output_tokens`, `cache_read_tokens`,
`cache_write_tokens`, `reasoning_tokens`, and `total_tokens`. Each one is
optional. An absent counter stays absent, and a reported `0` stays `0`.

## Claude mapping

| Field | Rule |
|---|---|
| `turn_started` | Written on `UserPromptSubmit`. |
| `turn_ended` | `completed` on `Stop`, `interrupted` on `Interrupt`. A turn with neither has no `turn_ended`. `StopFailure` writes none. |
| `kind` | `assistant_message` for an API message. This is an SCE label, because Claude has no native kind. For `model_call`, the native `source` (such as `compact`), or `model_call` when `source` is absent. |
| `usage.state` | `final` when `stop_reason` is present, otherwise `provisional`. An aborted `model_call` is `provisional`. A provisional snapshot and its final snapshot are two `request_ended` rows with one key. The `final` row supersedes the `provisional` rows, and a consumer counts one request and one usage per key. |
| `outcome` | `completed` with a `stop_reason`, `cancelled` when `isAborted` is `true`, otherwise `unknown`. |
| Counters | `input_tokens` → `input_tokens`, `output_tokens` → `output_tokens`, `cache_read_input_tokens` → `cache_read_tokens`, `cache_creation_input_tokens` → `cache_write_tokens`. `reasoning_tokens` and `total_tokens` are absent. |
| `response_id` | Absent. For `api_message`, the key already holds `message.id`. |
| `request_turn_linked` | One row per distinct prompt that the transcript parent walk reaches from the message's records. A sidechain uses its root record's `promptId`. An unattributed request and a `model_call` have no link. |
| Fork copies | A record whose `requestSessionId` differs from its `sessionId` gives no request row and no link. |

The legacy `claude_model_usage` row and `request_ended` with
`source: api_message` describe the same API message. They join on
`message_id` = `native_id`. A consumer counts usage once per message:
`request_ended` holds the usage state and normalized counters, and the legacy
row holds the raw cache TTL split and iteration detail. A compaction call has no
legacy row.

The rows in `claude.jsonl` cover a sequential CL-E31 turn with its final
request, link, and completed end; a background subagent request linked through
its sidechain root; an interrupted CL-E31 turn; the CL-E36 provisional
interrupted message, which stays unattributed; and the CL-E36 compaction call.

Rows 10 and 11 are a synthetic supersession scenario. Their values are not
native: the session `synthetic-supersession-session`, the request key
`msg_synthetic_supersession`, the request IDs, the timestamps, and the counters
are illustrative. The two rows are a `provisional` and a `final` `request_ended`
snapshot with one `request` key and no link. A consumer counts one request with
the `final` usage, as the `request_ended` rule per request key states.

## Pi mapping

| Field | Rule |
|---|---|
| `turn_started` / `turn_ended` | One turn per Pi execution. `turn_ended` is `completed` on `agent_settled{aborted: false}` and `interrupted` on `agent_settled{aborted: true}`. An execution without `agent_settled`, or whose last `agent_before_settle.outcome` is `error`, has no `turn_ended`. |
| `kind` | `assistant_message`. This is an SCE label, because Pi has no native kind. |
| `model_id` | The assistant message `provider/model`, such as `openai-codex/gpt-5.6-luna`. |
| `outcome` | `completed` for `stopReason` `stop`, `length`, or `toolUse`; `cancelled` for `aborted`; `failed` for `error`; otherwise `unknown`. |
| `usage.state` | `final` for `stop`, `length`, or `toolUse` with a `usage` object; `provisional` for `aborted` or `error` with a `usage` object, where a `0` is not confirmed zero consumption; `unreported` without a `usage` object. |
| Counters | `input` → `input_tokens`, `output` → `output_tokens`, `cacheRead` → `cache_read_tokens`, `cacheWrite` → `cache_write_tokens`, `reasoning` → `reasoning_tokens`, `totalTokens` → `total_tokens`. An absent counter stays absent. |
| `response_id` | The assistant message `responseId`, when present. |
| `started_at_ms` | The assistant message `timestamp`. |
| `request_turn_linked` | One row per request, linked to its execution's turn, only when that turn is known. |
| `input_observed` | One row per new `user` or `custom_message` entry of the execution. |
| `session_consumption_observed` | One row per `compaction` entry with `usage`, with `kind: compaction` and the native compaction reason as `trigger`. It has no `model_id`, because the entry has no model. |
| Unobserved executions | An execution interrupted before its first `turn_end` has no anchor and writes no row. When the first `turn_end` cannot resolve the turn entry, its requests are stored without links, and no turn, input, or terminal row is written. |
| Fork copies | Copied history produces no `turn_end` in the fork process, so it writes no row. |

The rows in `pi.jsonl` cover the PI-E32 P1 steered execution, with two linked
requests, the initial input, and the steering input; the P1 aborted execution,
with a completed tool request, a `cancelled` request with `provisional` zero
counters, and `turn_ended{interrupted}`; the P6 CLI fork's single new request;
and the PI-E20 manual compaction consumption. The PI-E32 capture does not keep
`streamingBehavior`. The steering row's `delivery: steer` is the value that the
Pi `1.10.0` `InputEvent` type declares for the RPC `steer` command.

Pi `1.10.0` has no permission event, no working-directory event, no native
subagent, and no model or response ID on compaction. `session_before_compact`
and `session_compact_failed` write no execution row.

Control Plane ingestion that accepts Pi rows must be deployed before an SCE
release ships Pi capture. SCE exports every valid Pi row and does not gate it.

## OpenCode mapping

| Field | Rule |
|---|---|
| `kind` | `assistant_message`. This is an SCE label, because OpenCode has no native kind. |
| `model_id` | The native `providerID/id`, such as `opencode/big-pickle`. |
| `outcome` | `completed` for `session.step.ended`. For `session.step.failed`, `cancelled` when `error.type` is `aborted`, otherwise `failed`. |
| `error` | The native error `type` and `message`, as `type: message`. |
| `usage.state` | `final` when the event has `tokens`, otherwise `unreported`. OpenCode never emits `provisional`. |
| Counters | `input` → `input_tokens`, `output` → `output_tokens`, `reasoning` → `reasoning_tokens`, `cache.read` → `cache_read_tokens`, `cache.write` → `cache_write_tokens`. `total_tokens` is absent. OpenCode reports reasoning tokens separately from output tokens. |
| `started_at_ms` | The native `started` value of `session.step.started`. |
| `request_turn_linked` | A child session request links to the turn of the root session. The request key and the turn key then hold different session IDs. |
| `input_observed` | One row for each user message of the turn, including the first one. `delivery` is the native delivery mode, such as `steer`. |
| `session_consumption_observed` | One row for each compaction event with `tokens`, with `kind: compaction` and the native compaction `reason` as `trigger`. `outcome` is `completed` for `session.compaction.ended`. For `session.compaction.failed`, it is `cancelled` when `error.type` is `aborted`, otherwise `failed`. The export replaces the row of a manual compaction with `request_ended`, as the next section states. |
| `session_usage_reported` | One row for each `session.usage.updated` event. |

### OpenCode compactions

SCE stores every compaction as `session_consumption_observed`. The stored
payload of a manual compaction also has `input_id`, the native `inputID`. The
export then depends on this field:

| Stored row | Exported row |
|---|---|
| With `input_id` | One `request_ended` row with `kind: compaction`, `source: compaction_input`, and the `inputID` as `native_id`. It has no `request_started` or `request_turn_linked` row. |
| Without `input_id` | `session_consumption_observed`, unchanged. SCE derives no request identity, and `event_id` is never a `native_id`. |

- An automatic compaction has no native `inputID`. A manual one also stays
  consumption when SCE did not observe its start.
- The projection drops `trigger` and `event_id`. It keeps the `observation_id`,
  which the stored payload defines.
- One compaction request can total several model calls. A consumer must exclude
  `source: compaction_input` from ordinary model request counts.
- The Control Plane has no OpenCode consumption key. Its warehouse keeps only
  the type of an automatic compaction row. The tokens of that compaction reach
  the warehouse only inside the cumulative session totals.

The rows in `opencode.jsonl` cover the OC-E18 root turn with one of its requests
and one request of its background child; a root and a child snapshot; the OC-E20
manual compaction with the snapshot that includes it; the interrupted OC-E21
turn with its `cancelled` request; and the OC-E39 automatic compaction. The OC-E18 rows are a selection. They do not
hold every request of the turn, so the snapshots do not equal the sum of the
request rows.

Control Plane ingestion that accepts these OpenCode request keys and
`session_usage_reported` must be deployed before an SCE release ships OpenCode
capture. Consumers must exclude the cumulative totals from additive
consumption. SCE exports every valid OpenCode row and does not gate it.

## Projection rules

- `thread_id`, `request_id`, `turn_id`, Claude and OpenCode `native_id`, Claude `prompt_id`, Pi `session_id` and `entry_id`, each other identifier of an OpenCode key, the stored `input_id`, the `input_observed` `entry_id`, and `kind` must be non-empty and within the ID bound. Otherwise the row is withheld. SCE never truncates or rewrites an identifier.
- `response_id`, `model_id`, `api_request_id`, `provider_request_id`, `delivery`, and `trigger` are optional metadata. Each is omitted when it is empty or over the ID bound, and never causes the row to be withheld. `error` is omitted when it is over the Long bound.
- `started_at_ms` is omitted when it is not a non-negative safe integer.
- A counter that is not a non-negative safe integer is omitted. It is never replaced by `0`.
- A valid row of every execution type is exported. Rows are never withheld because the Control Plane does not support their type yet.
