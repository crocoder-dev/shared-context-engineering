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

## Row columns

| Column | Rule |
|---|---|
| `observationId` | `exec-<sha256>`: lowercase hex SHA-256 of the stored `payload` string. A replayed native event produces the same ID and writes no new row. |
| `sessionId` | `cx_<session_id>`. |
| `agentId` | The native `agent_id` for child execution, otherwise `null`. |
| `harness` | `codex`. |
| `observedAtMs` | SCE capture time of the first insert. It is never native execution time. |

## Keys

| Key | Fields | Identity |
|---|---|---|
| `RequestKey` | `harness`, `thread_id`, `request_id`, `attempt_number` | One request attempt. The logical request is the key without `attempt_number`. |
| `TurnKey` | `harness`, `thread_id`, `turn_id` | One turn. |

## Payload types

| `type` | Fields |
|---|---|
| `turn_started` | `turn` |
| `turn_ended` | `turn`, `outcome` (`completed` or `interrupted`) |
| `request_started` | `request`, `kind`, `model_id?` |
| `request_ended` | `request`, `kind`, `model_id?`, `outcome` (`completed`, `failed`, `cancelled`, or `unknown`), `response_id?`, `error?`, `usage` |
| `request_turn_linked` | `request`, `turn` |

`kind` is the native request kind string, such as `sampling` or
`foreground_compaction`, stored unchanged.

`usage` has a `state` tag:

| `state` | Fields |
|---|---|
| `final` | Token counters reported when the attempt ended. |
| `provisional` | Token counters that a later report may replace. Codex never emits this state. |
| `unreported` | No counters. This makes no claim that the attempt was free. |

The token counters are `input_tokens`, `output_tokens`, `cache_read_tokens`,
`cache_write_tokens`, `reasoning_tokens`, and `total_tokens`. Each one is
optional. An absent counter stays absent, and a reported `0` stays `0`.

## Projection rules

- `thread_id`, `request_id`, `turn_id`, and `kind` must be non-empty and within the ID bound. Otherwise the row is withheld. SCE never truncates or rewrites an identifier.
- `response_id` and `model_id` are optional metadata. Each is omitted when it is empty or over the ID bound, and never causes the row to be withheld. `error` is omitted when it is over the Long bound.
- A counter that is not a non-negative safe integer is omitted. It is never replaced by `0`.
- A valid row of every execution type is exported. Rows are never withheld because the Control Plane does not support their type yet.
