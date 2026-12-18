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

In both files, `observedAtMs` values are illustrative capture times.

## Row columns

| Column | Rule |
|---|---|
| `observationId` | `exec-<sha256>`: lowercase hex SHA-256 of the stored `payload` string. A replayed native event produces the same ID and writes no new row. |
| `sessionId` | Codex: `cx_<session_id>`. Claude: the hook `session_id`, unchanged. |
| `agentId` | The native `agent_id` for child execution, otherwise `null`. For Claude, this is the subagent `agentId`. |
| `harness` | `codex` or `claude`, taken from the payload key. |
| `observedAtMs` | SCE capture time of the first insert. It is never native execution time. |

## Keys

| Key | Fields | Identity |
|---|---|---|
| `RequestKey` (`codex`) | `harness`, `thread_id`, `request_id`, `attempt_number` | One request attempt. The logical request is the key without `attempt_number`. |
| `RequestKey` (`claude`) | `harness`, `source`, `native_id` | One Claude request. Claude retries are invisible, so the key has no attempt. |
| `TurnKey` (`codex`) | `harness`, `thread_id`, `turn_id` | One turn. |
| `TurnKey` (`claude`) | `harness`, `prompt_id` | One Claude turn. `prompt_id` is the hook `prompt_id`, which equals the transcript `turnPromptId`. |

The Claude `source` is one of these values:

| `source` | `native_id` |
|---|---|
| `api_message` | The API `message.id` (`msg_…`). Parallel-block records of one message share it and give one request. |
| `model_call` | The model-call record's `came.requestId` (`req_…`). SCE never generates a `msg_` ID for it. |

## Payload types

| `type` | Fields |
|---|---|
| `turn_started` | `turn` |
| `turn_ended` | `turn`, `outcome` (`completed` or `interrupted`) |
| `request_started` | `request`, `kind`, `model_id?` |
| `request_ended` | `request`, `kind`, `model_id?`, `outcome` (`completed`, `failed`, `cancelled`, or `unknown`), `response_id?`, `api_request_id?`, `provider_request_id?`, `started_at_ms?`, `error?`, `usage` |
| `request_turn_linked` | `request`, `turn` |

`kind` is the native request kind string, such as `sampling` or
`foreground_compaction`, stored unchanged.

`api_request_id`, `provider_request_id`, and `started_at_ms` are set only by
Claude. Each one is omitted when absent, so Codex payloads and their IDs are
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
| `provisional` | Token counters that a later report may replace. A `final` row with the same `request` key supersedes every `provisional` row. When a key has only `provisional` rows, their order is not guaranteed, and the consumer counts one request whose usage is an estimate. Codex never emits this state. Claude emits it for a snapshot without `stop_reason`. |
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

## Projection rules

- `thread_id`, `request_id`, `turn_id`, Claude `native_id` and `prompt_id`, and `kind` must be non-empty and within the ID bound. Otherwise the row is withheld. SCE never truncates or rewrites an identifier.
- `response_id`, `model_id`, `api_request_id`, and `provider_request_id` are optional metadata. Each is omitted when it is empty or over the ID bound, and never causes the row to be withheld. `error` is omitted when it is over the Long bound.
- `started_at_ms` is omitted when it is not a non-negative safe integer.
- A counter that is not a non-negative safe integer is omitted. It is never replaced by `0`.
- A valid row of every execution type is exported. Rows are never withheld because the Control Plane does not support their type yet.
