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
Two hooks produce them: `sce hooks codex`, described in
[Codex execution observation capture](codex-execution-observations.md), and
`sce hooks claude-observation`, described in
[Claude execution observation capture](claude-execution-observations.md). The
Claude capture also states how a consumer joins Claude requests with the legacy
`claude_model_usage` rows.

## Keys

| Key | Fields | Identifies |
|---|---|---|
| `RequestKey::Codex` | `harness`, `thread_id`, `request_id`, `attempt_number` | One request attempt. |
| `RequestKey::Claude` | `harness`, `source`, `native_id` | One Claude request. |
| `TurnKey::Codex` | `harness`, `thread_id`, `turn_id` | One turn. |
| `TurnKey::Claude` | `harness`, `prompt_id` | One Claude turn. |

- Both keys are serde enums tagged by `harness` (`codex` or `claude`).
- The logical Codex request is a `RequestKey::Codex` without `attempt_number`.
  No separate type exists. A consumer groups attempts by
  `(harness, thread_id, request_id)`.
- `RequestKey::Claude.source` is `ClaudeRequestSource`: `api_message`, where
  `native_id` is the API `message.id` (`msg_…`), or `model_call`, where
  `native_id` is the model-call side file's `came.requestId` (`req_…`). Claude
  retries are invisible, so the key has no attempt.
- `TurnKey::Claude.prompt_id` is the hook `prompt_id`, which equals the
  transcript `turnPromptId` of the prompt record. It is a UUID, so the key holds
  no session or thread. A Claude turn key has no thread, so the subagent
  lifecycle check that compares a turn thread with `agent_id` does not apply.
- Key equality and hashing cover only the native identifiers. `response_id`,
  `model_id`, `kind`, usage, and timestamps are observation fields, not key
  fields.

## Payload variants

| `type` | Fields |
|---|---|
| `turn_started` | `turn` |
| `turn_ended` | `turn`, `outcome` (`TurnOutcome`: `completed` or `interrupted`) |
| `request_started` | `request`, `kind`, `model_id?` |
| `request_ended` | `request`, `kind`, `model_id?`, `outcome` (`RequestOutcome`: `completed`, `failed`, `cancelled`, or `unknown`), `response_id?`, `api_request_id?`, `provider_request_id?`, `started_at_ms?`, `error?`, `usage` |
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
- `api_request_id`, `provider_request_id`, and `started_at_ms` are optional and
  omitted when absent, so Codex payloads and their IDs are unchanged. Only Claude
  sets them: `api_request_id` is the transcript `requestRef` (`api-request.id`),
  `provider_request_id` is the record `requestId` (`req_…`), and `started_at_ms`
  is the native `api-request.timestamp`. `started_at_ms` is native execution
  time; `observed_at_ms` stays capture time.

### `request_ended` rows per request key

One `request` key can have several `request_ended` rows, because each distinct
payload is a separate row. A consumer resolves them with these rules:

- A consumer counts one request and one usage per `request` key.
- A `final` row supersedes every `provisional` row with the same key.
- When a key has `provisional` rows and no `final` row, no order among those
  rows is guaranteed. `observed_at_ms` is capture time, and one capture can
  write several snapshots. The consumer counts one request, and its usage is
  an estimate.
- These rules do not choose between several `final` rows with one key, and
  they make no claim about `unreported` rows.

The
[supersession decision](../decisions/2026-12-17-request-ended-final-supersedes-provisional-per-request-key.md)
records this rule.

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
- Claude `native_id` and `prompt_id` follow the same rule.
- `response_id`, `model_id`, `api_request_id`, and `provider_request_id` are
  omitted when they are empty or over the ID bound; they never cause the row to
  be withheld. `started_at_ms` is omitted when it is not a non-negative safe
  integer. `error` is omitted when it
  is over the Long bound.
- A counter that is not a non-negative safe integer is omitted. It is never
  replaced by `0`.
- A valid execution row is always exported, even when the Control Plane does
  not support its type yet. SCE never uses withholding, a SQL filter, or a
  prefix to defer such a row, because the sync cursor would advance past it.
  Activation uses release coordination instead.

The SCE-proposed remote contract lives in
`cli/src/services/agent_trace_export/fixtures/execution_observations/`. It holds
a README with the field tables and the Claude mapping. It also holds two files
of outbound rows: `codex.jsonl` and `claude.jsonl`. The `claude.jsonl` rows use
native values from the CL-E31 and CL-E36 fixtures for Claude Code 2.1.346, with
one exception. Rows 10 and 11 are a synthetic `provisional` and `final`
`request_ended` pair with one `request` key. They show the supersession rule
for consumer contract tests, and the fixture README marks their values as not
native. A consumer counts that pair as one request with the `final` usage. The
vendored Control Plane contract in `fixtures/control_plane/` is separate and
accepts only `harness = claude`. The `execution_observation_export` tests in
`cli/src/services/agent_trace_export/mod.rs` check that the export reader output
equals each file. The `outbound_contract` sync tests also check every execution
row against the vendored Control Plane contract. They accept only the named
gaps listed in
[Agent Trace export readers](agent-trace-export-readers.md#remote-contract-conformance-checker-test-only).

## Related context

- [Agent Trace DB adapter](agent-trace-db.md)
- [Agent Trace export readers](agent-trace-export-readers.md)
- [Codex execution observation capture](codex-execution-observations.md)
- [Claude execution observation capture](claude-execution-observations.md)
