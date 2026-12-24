# Agent Trace Execution Observations

Execution observations record agent execution facts in the repository Agent
Trace DB `agent_observations` table. They cover turn start, turn end,
request-attempt start, request-attempt end, the link from a request attempt
to its turn, input entries that belong to a turn, token consumption that
has no request, and cumulative session token totals. Each native hook delivery is one independent fact. SCE does not
merge facts or keep a request lifecycle; the downstream consumer resolves facts
and computes aggregates. See the
[typed execution observations decision](../decisions/2026-12-15-typed-execution-observations-with-content-addressed-identity.md),
the
[input and session-consumption variants decision](../decisions/2026-12-22-input-and-session-consumption-execution-variants-with-pi-keys.md),
and the
[OpenCode keys and usage snapshots decision](../decisions/2026-12-23-opencode-keys-and-non-additive-session-usage-snapshots.md).

The types live in `cli/src/services/agent_trace_db/mod.rs`. The remote
projection lives in `cli/src/services/agent_trace_db/remote_observation.rs`.
Three hooks produce them: `sce hooks codex`, described in
[Codex execution observation capture](codex-execution-observations.md),
`sce hooks claude-observation`, described in
[Claude execution observation capture](claude-execution-observations.md), and
the hidden `sce hooks pi-observation`, described in
[Pi execution observation capture](pi-execution-observations.md). The
Claude capture also states how a consumer joins Claude requests with the legacy
`claude_model_usage` rows. `sce hooks conversation-trace` also accepts OpenCode
execution facts, described in
[OpenCode execution observation intake](opencode-execution-observations.md). The
[OpenCode agent-trace plugin](opencode-agent-trace-plugin-runtime.md#execution-facts)
sends them.

## Keys

| Key | Fields | Identifies |
|---|---|---|
| `RequestKey::Codex` | `harness`, `thread_id`, `request_id`, `attempt_number` | One request attempt. |
| `RequestKey::Claude` | `harness`, `source`, `native_id` | One Claude request. |
| `TurnKey::Codex` | `harness`, `thread_id`, `turn_id` | One turn. |
| `TurnKey::Claude` | `harness`, `prompt_id` | One Claude turn. |
| `RequestKey::Pi` | `harness`, `session_id`, `entry_id` | One Pi request. |
| `TurnKey::Pi` | `harness`, `session_id`, `entry_id` | One Pi execution. |
| `ConsumptionKey::Pi` | `harness`, `session_id`, `entry_id` | One Pi consumption without a request, such as a compaction. |
| `RequestKey::OpenCode` | `harness`, `session_id`, `source`, `native_id` | One OpenCode model step, or one exported manual compaction. |
| `TurnKey::OpenCode` | `harness`, `session_id`, `first_user_message_id` | One OpenCode turn, by the user message that opened it. |
| `ConsumptionKey::OpenCode` | `harness`, `session_id`, `event_id` | One OpenCode compaction event with usage. |
| `UsageSnapshotKey::OpenCode` | `harness`, `session_id`, `event_id` | One OpenCode `session.usage.updated` event. |

- The keys are serde enums tagged by `harness` (`codex`, `claude`, `pi`, or
  `opencode`).
- An OpenCode key holds the raw OpenCode session ID, without the `oc_` prefix.
  A child session request can link to a turn of its root session, so the two
  keys of one link can hold different session IDs.
- `RequestKey::OpenCode.source` is `OpenCodeRequestSource`: `assistant_message`,
  where `native_id` is the native `assistantMessageID` of the model step, or
  `compaction_input`, where `native_id` is the native `inputID` of a manual
  compaction. Only the [remote projection](#opencode-compactions) writes
  `compaction_input`. No stored row has it.
- A Pi key holds the raw Pi session ID, without the `pi_` prefix, and a native
  session entry ID. For `RequestKey::Pi`, the entry is `turn_end.messageEntryId`.
  For `TurnKey::Pi`, the entry is the first persisted `user` or
  `custom_message` entry of the execution. For `ConsumptionKey::Pi`, the entry
  is the compaction entry. Pi retries are invisible, so the request key has no
  attempt.
- An SCE turn for Pi is one Pi execution: from the first `input`, or the first
  `agent_start` when no `input` precedes it, to `agent_settled`.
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
| `input_observed` | `turn`, `entry_id`, `delivery?` |
| `session_consumption_observed` | `consumption` (`ConsumptionKey`), `kind`, `model_id?`, `trigger?`, `input_id?`, `outcome?` (`RequestOutcome`), `usage` |
| `session_usage_reported` | `snapshot` (`UsageSnapshotKey`), `source` (`UsageSnapshotSource`: `session.usage.updated`), `tokens` (`TokenCounters`) |

- The variant names are harness-neutral. The harness lives in the typed key.
- `input_observed` records one persisted input entry that belongs to a turn,
  including an input absorbed into a running turn. `delivery` is the native
  delivery mode, such as Pi `streamingBehavior` (`steer` or `followUp`). It is
  absent when the input has no delivery mode.
- `session_consumption_observed` records session consumption: token usage
  that no request key covers, such as a Pi compaction. `kind` is the native
  consumption kind, such as `compaction`, and `trigger` is the native trigger,
  such as `manual` or `threshold`. `usage` is `RequestUsage`. A consumer counts
  it once per `consumption` key and never attributes it to a request. Only
  OpenCode sets `input_id`, the native `inputID` of a manual compaction, and
  `outcome`. Both are omitted when absent, so Pi payloads and their IDs are
  unchanged.
- `session_usage_reported` records the cumulative token totals that a harness
  reports for one session at one time. The totals already include request and
  compaction usage. A consumer must not add these totals to the totals of another
  report, to `request_ended` usage, or to `session_consumption_observed` usage.
  SCE computes no difference between reports. Equal totals of two sessions, or of
  two events, are separate rows. The Control Plane warehouse keeps `tokens` and
  drops `snapshot` and `source` from the approved payload. Its raw payload keeps
  them.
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
  within the ID bound. Pi `session_id` and `entry_id`, each OpenCode key identifier, the
  consumption `input_id`, and the `input_observed` `entry_id` follow the same rule. Otherwise the export reader withholds
  the row through the logged withhold path. SCE never truncates or rewrites an
  identifier.
- Claude `native_id` and `prompt_id` follow the same rule.
- `response_id`, `model_id`, `api_request_id`, `provider_request_id`,
  `delivery`, and `trigger` are omitted when they are empty or over the ID
  bound; they never cause the row to
  be withheld. `started_at_ms` is omitted when it is not a non-negative safe
  integer. `error` is omitted when it
  is over the Long bound.
- A counter that is not a non-negative safe integer is omitted. It is never
  replaced by `0`.
- A valid execution row is always exported, even when the Control Plane does
  not support its type yet. SCE never uses withholding, a SQL filter, or a
  prefix to defer such a row, because the sync cursor would advance past it.
  Activation uses release coordination instead.

### OpenCode compactions

Every compaction is stored as `session_consumption_observed`. The projection
exports a row with `input_id` as one `request_ended` row with
`kind: compaction`, `source: compaction_input`, and the `input_id` as
`native_id`. It drops `trigger` and `event_id`, and it keeps the
`observation_id` of the stored payload. No `request_started` or
`request_turn_linked` row exists for it. A row without `input_id` is exported
unchanged. One compaction request can total several model calls, so a consumer
must exclude `source: compaction_input` from ordinary model request counts.

### Contract fixtures

The SCE-proposed remote contract lives in
`cli/src/services/agent_trace_export/fixtures/execution_observations/`. It holds
a README with the field tables and the Claude mapping. It also holds four files
of outbound rows: `codex.jsonl`, `claude.jsonl`, `pi.jsonl`, and `opencode.jsonl`. The `claude.jsonl` rows use
native values from the CL-E31 and CL-E36 fixtures for Claude Code 2.1.346, with
one exception. Rows 10 and 11 are a synthetic `provisional` and `final`
`request_ended` pair with one `request` key. They show the supersession rule
for consumer contract tests, and the fixture README marks their values as not
native. A consumer counts that pair as one request with the `final` usage. The
`pi.jsonl` rows use native values from the PI-E32, PI-E35, and PI-E20 runs on
Pi `1.10.0`: a steered execution, an aborted execution, a CLI fork request, and
a manual compaction consumption. The fixture README holds the Pi mapping, the
unsupported Pi events, and the release prerequisite: Control Plane ingestion
for Pi rows must be deployed before an SCE release ships Pi capture. The
`opencode.jsonl` rows use native values from the OC-E18, OC-E20, and OC-E21 runs
on OpenCode `2.5.1` and the OC-E39 run on `2.6.7`: a root turn with a linked
child request, a manual and an automatic compaction, cumulative usage reports,
and an interrupted turn. The accepted Control Plane contract and the release
dependency are in
[Agent Trace export readers](agent-trace-export-readers.md#remote-contract-conformance-checker-test-only).
The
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
- [OpenCode execution observation intake](opencode-execution-observations.md)
