# Claude execution observation capture

`sce hooks claude-observation` produces the typed
[execution observations](agent-trace-execution-observations.md) for Claude. It
is the second producer, next to [Codex](codex-execution-observations.md). The
mapping functions live in `cli/src/services/hooks/claude_observation/execution.rs`.
The hook wiring lives in `cli/src/services/hooks/claude_observation.rs`. The
mapping rests on CL-E31, CL-E35, and CL-E36 evidence for Claude Code 2.1.346
(`context/reports/harness-capabilities/execution-contract-validation.md`).

Claude hooks carry no `msg_…` id and no usage. Turn facts therefore come from
hook payloads, and request and link facts come from the transcript reads that
the usage capture already performs.

## Hook-to-observation mapping

| Claude hook | Observations written |
|---|---|
| `UserPromptSubmit` | `turn_started`; API-message requests and links; `model_call` requests |
| `Stop` | `turn_ended{completed}`; API-message requests and links; `model_call` requests |
| `Interrupt` | `turn_ended{interrupted}` |
| `StopFailure` | API-message requests and links; `model_call` requests |
| `SubagentStop` | API-message requests and links from the subagent transcript |
| `SessionEnd` | API-message requests and links from the main and every subagent transcript; `model_call` requests |
| `PostCompact` | `model_call` requests |

- A turn fact uses `TurnKey::Claude { prompt_id }` with the hook `prompt_id`.
  A hook without a non-blank `prompt_id` writes no turn fact.
- `StopFailure` writes no `turn_ended`, because `TurnOutcome` has no failed
  outcome. A failed turn therefore has no end fact.
- `SubagentStop` writes no turn fact. Its `prompt_id` names the parent turn.
- A turn without a delivered `Stop` or `Interrupt` has no `turn_ended`.
- `Interrupt` has no legacy `claude_*` observation. It writes only its turn
  fact.

## API-message requests

Each capture reads the whole transcript with the
[transcript usage reader](claude-transcript-readers.md#transcript-usage-reader).

- Each distinct native usage snapshot writes one `request_ended` with
  `RequestKey::Claude { source: api_message, native_id: message.id }`. A
  provisional snapshot and its final snapshot are two facts with one key. A
  consumer resolves them with the
  [rows-per-key rule](agent-trace-execution-observations.md#request_ended-rows-per-request-key):
  the `final` row supersedes the `provisional` rows. The
  parallel-block records of one message share one snapshot and write one fact.
- `kind` is `assistant_message`. This is an SCE label, because Claude has no
  native request kind.
- `model_id` is the normalized `claude/<model>`.
- `usage` is `final` when the snapshot has a `stop_reason`, otherwise
  `provisional`. `outcome` is `completed` with a `stop_reason`, otherwise
  `unknown`.
- Counters map `input_tokens` and `output_tokens` unchanged,
  `cache_read_input_tokens` to `cache_read_tokens`, and
  `cache_creation_input_tokens` to `cache_write_tokens`. `reasoning_tokens` and
  `total_tokens` stay absent.
- `api_request_id`, `provider_request_id`, and `started_at_ms` come from the
  message's request entry: `requestRef`, `requestId`, and the referenced
  `api-request.timestamp`. All snapshots of one message share them.
- `response_id` and `error` stay absent.

Each prompt of an attributed request writes one `request_turn_linked`. When the
records of one message resolve to different prompts, each link is written. An
unattributed request writes no link. The walk rule is in
[claude-transcript-readers.md](claude-transcript-readers.md#request-to-turn-attribution).

A fork copy (`requestSessionId != sessionId`) writes no request fact and no
link fact.

## Model-call requests

Each `model_call` capture lists `<session>/subagents/model-calls/*.record` and
reads each file with the
[model-call record reader](claude-transcript-readers.md#model-call-record-reader).

- Each fact with a `came.requestId` writes one `request_ended` with
  `RequestKey::Claude { source: model_call, native_id: came.requestId }`. A
  fact without `came.requestId` writes nothing. SCE never generates an ID.
- `kind` is the native `source` string, such as `compact`. When `source` is
  absent, `kind` is `model_call`.
- `model_id` is the linked `sent` model.
- `isAborted: true` gives `provisional` usage and `cancelled` outcome.
  Otherwise the `stop_reason` rule of API messages applies.
- A `model_call` request has no link fact and no request-entry fields.

## Rows and replay

- Every row has `harness = claude`, the hook `cc_<session_id>`, and hook time
  as `observed_at_ms`.
- Turn and `model_call` rows have `agent_id = NULL`. An API-message row has the
  snapshot owner: `NULL` for the main transcript and the record `agentId` for
  a subagent transcript.
- IDs hash only the payload, so a replayed hook, a rescanned transcript, or a
  repeated `UserPromptSubmit` with the same `prompt_id` adds no row.
- Writes are fail-open. A failed turn write logs
  `sce.hooks.claude_observation.execution_observation_write_failed`. A failed
  request read or write logs `sce.hooks.claude_observation.usage_capture_failed`
  and does not discard the legacy usage rows of the same transcript.

## Overlap with legacy usage rows

`claude_model_usage` and `request_ended` with
`RequestKey::Claude { source: api_message }` describe the same API message. The
join key is `message_id` = `native_id`. A consumer must count usage once per
message. `request_ended` carries the usage state and the normalized counters.
The legacy row carries the raw 5m/1h cache split and `iterations`. A
compaction request has only its `model_call` `request_ended` and no legacy
row.

## Hook registration

Generated Claude settings register `sce hooks claude-observation` for
`Interrupt` with `"timeout": 5`, next to the other Claude registrations. The
`embedded_settings_register_additional_lifecycle_hooks_and_merge_as_current`
test in `cli/src/services/setup/config_merge.rs` checks it. Claude Code 2.1.337
shows a startup warning in the interactive TUI for this unknown event; 2.1.346
and 2.1.351 deliver it.

## Replay evidence

The `claude_execution_*` tests in
`cli/src/services/hooks/claude_observation/execution_tests.rs` replay hooks
over the rebuilt 2.1.346 transcript fixtures into a scratch repository
database. They compare stored requests and links with the research correlation
matrix (`CORRELATION_MATRIX` in the transcript reader tests). They also check
replay idempotence, subagent ownership, the field mapping, turn facts,
the CL-E36 compaction call, `model_call` source and abort handling, and the
CL-E36 fork capture.

## Related context

- [Agent Trace execution observations](agent-trace-execution-observations.md)
- [Claude transcript readers](claude-transcript-readers.md)
- [Hooks command routing](agent-trace-hooks-command-routing.md)
- [Claude hook payload fixtures](claude-hook-payload-fixtures.md)
