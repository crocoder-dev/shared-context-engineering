# Agent Trace Execution Observations

Execution observations record agent execution facts in the repository Agent
Trace DB `agent_observations` table. They cover turn start, turn end,
request-attempt start, request-attempt end, and the link from a request attempt
to its turn. Each native hook delivery is one independent fact. SCE does not
merge facts or keep a request lifecycle; the downstream consumer resolves facts
and computes aggregates. See the
[typed execution observations decision](../decisions/2026-12-15-typed-execution-observations-with-content-addressed-identity.md).

The types live in `cli/src/services/agent_trace_db/mod.rs`. The remote
projection lives in `cli/src/services/agent_trace_db/remote_observation.rs`.
`sce hooks codex` is the only producer; see
[Codex execution observation capture](codex-execution-observations.md).

## Keys

| Key | Fields | Identifies |
|---|---|---|
| `RequestKey` | `harness`, `thread_id`, `request_id`, `attempt_number` | One request attempt. |
| `TurnKey` | `harness`, `thread_id`, `turn_id` | One turn. |

- Both keys are serde enums tagged by `harness`. `Codex` is the only variant.
- The logical request is a `RequestKey` without `attempt_number`. No separate
  type exists. A consumer groups attempts by `(harness, thread_id, request_id)`.
- Key equality and hashing cover only the native identifiers. `response_id`,
  `model_id`, `kind`, usage, and timestamps are observation fields, not key
  fields.

## Payload variants

| `type` | Fields |
|---|---|
| `turn_started` | `turn` |
| `turn_ended` | `turn`, `outcome` (`TurnOutcome`: `completed` or `interrupted`) |
| `request_started` | `request`, `kind`, `model_id?` |
| `request_ended` | `request`, `kind`, `model_id?`, `outcome` (`RequestOutcome`: `completed`, `failed`, `cancelled`, or `unknown`), `response_id?`, `error?`, `usage` |
| `request_turn_linked` | `request`, `turn` |

- The variant names are harness-neutral. The harness lives in the typed key.
- `kind` is the native request kind string, such as `sampling` or
  `foreground_compaction`. SCE stores it unchanged and does not enumerate kinds.
- `usage` is `RequestUsage`, tagged by `state`: `final` and `provisional` hold
  `TokenCounters`; `unreported` holds nothing and makes no claim that the
  attempt was free.
- `TokenCounters` has the optional fields `input_tokens`, `output_tokens`,
  `cache_read_tokens`, `cache_write_tokens`, `reasoning_tokens`, and
  `total_tokens`. Counters are stored as reported. An absent counter stays
  absent, and a reported `0` stays `Some(0)`. SCE does not normalize or correct
  a counter.
- A `request_started` without a matching `request_ended` means the end is
  unknown. SCE never writes a synthetic end fact.

## Storage and identity

`RepositoryAgentTraceDb::insert_execution_observations(Vec<ExecutionObservationInsert>)`
is the only write path. `ExecutionObservationInsert` holds `session_id`,
nullable `agent_id`, `observed_at_ms`, and the payload.

- The insert derives the row `harness` from the payload's key.
- It rejects the whole batch, before writing, when a payload is not an execution
  variant or when a required native identifier or `kind` is empty.
  `response_id` is optional metadata and never rejects an observation. SCE
  does not generate a substitute identifier.
- Each row gets `observation_id` `exec-` plus the lowercase SHA-256 hex digest
  of the serialized payload. The insert uses
  `ON CONFLICT (observation_id) DO NOTHING`.
- The payload holds no capture time. A replayed fact therefore writes no row,
  and the first insert keeps its `observed_at_ms`. `observed_at_ms` is SCE
  capture time, never native execution time.
- Facts about one attempt share one `RequestKey` but are different
  observations. Enrichment, such as a later `response_id` or `model_id`,
  produces a new `observation_id` with an equal key. Two identical link facts
  store one row.

The insert shares the batched content-addressed path with the Claude usage and
invocation-time observations. That path takes the harness per row; Claude rows
keep `harness = claude` and their existing IDs.

## Remote projection

`AgentObservationPayload::to_remote()` handles the execution variants as
follows:

- `thread_id`, `request_id`, `turn_id`, and `kind` must be non-empty and
  within the ID bound. Otherwise the export reader withholds
  the row through the logged withhold path. SCE never truncates or rewrites an
  identifier.
- `response_id` and `model_id` are omitted when they are empty or over the ID
  bound; they never cause the row to be withheld. `error` is omitted when it
  is over the Long bound.
- A counter that is not a non-negative safe integer is omitted. It is never
  replaced by `0`.
- A valid execution row is always exported, even when the Control Plane does
  not support its type yet. SCE never uses withholding, a SQL filter, or a
  prefix to defer such a row, because the sync cursor would advance past it.
  Activation uses release coordination instead.

The SCE-proposed remote contract lives in
`cli/src/services/agent_trace_export/fixtures/execution_observations/`: a README
with the field tables and `codex.jsonl` with outbound rows. The vendored Control
Plane contract in `fixtures/control_plane/` is separate and accepts only
`harness = claude`. The `execution_observation_export` tests in
`cli/src/services/agent_trace_export/mod.rs` check that the export reader output
equals `codex.jsonl`.

## Related context

- [Agent Trace DB adapter](agent-trace-db.md)
- [Agent Trace export readers](agent-trace-export-readers.md)
- [Codex execution observation capture](codex-execution-observations.md)
