# Decision: OpenCode keys and non-additive session usage snapshots

Date: 2026-12-23
Status: Accepted
Plan: `context/plans/opencode-turn-request-capture.md`
Task: `T01`
Updated: 2026-12-24, before the first release of OpenCode capture, by
`context/plans/opencode-control-plane-contract-alignment.md`, to match the merged
Control Plane contract

## Context

OpenCode is the fourth harness of the typed execution-observation contract. It
identifies turns and requests with native message IDs. It reports compaction
usage on a compaction event, outside any request. A manual compaction has a
native `inputID`. An automatic compaction has none.

The Control Plane contract at commit `23b8c06b` accepts an OpenCode request key
with `source` and `native_id`. It has no OpenCode consumption key, so it keeps
only the type of an OpenCode `session_consumption_observed` row.

OpenCode also publishes `session.usage.updated`, which holds the cumulative
token totals of one session. The totals already include request and compaction
usage. The usage of title generation appears only in these totals. No existing
variant represents a cumulative total.

## Decision

The execution-observation contract gets OpenCode keys and one non-additive
variant for cumulative session totals.

- `RequestKey::OpenCode { session_id, source, native_id }` identifies one
  request. For a model step, `source` is `assistant_message` and `native_id` is
  the native `assistantMessageID`.
- `TurnKey::OpenCode { session_id, first_user_message_id }` identifies one turn
  by the user message that opened it.
- `ConsumptionKey::OpenCode { session_id, event_id }` identifies one compaction
  event with usage. Every compaction with usage is stored locally as
  `session_consumption_observed`.
- The remote export projects a stored compaction with a native `inputID` to one
  `request_ended` row. Its key has `source: compaction_input` and the `inputID`
  as `native_id`. The projection drops `trigger` and `event_id`. The local
  payload defines the `observation_id`, which the projection keeps.
- A compaction without a native `inputID` is exported as
  `session_consumption_observed`. SCE derives no identity for it.
- `session_usage_reported { snapshot, source, tokens }` records one report of
  cumulative totals. `snapshot` is the new
  `UsageSnapshotKey::OpenCode { session_id, event_id }`. `source` is
  `session.usage.updated`. `tokens` is `TokenCounters`, without a `RequestUsage`
  state.
- The key harness tag and the row `harness` are `opencode`. Keys hold the raw
  native session ID. The row session ID is `oc_<session_id>`.
- The variant uses the existing content-addressed `exec-<sha256>` identity and
  the existing rejection of empty identifiers.

## Rationale

A separate key type and the absent `RequestUsage` state prevent a cumulative
total from passing as request usage or as consumption. The native event ID keeps
equal totals of different sessions or events as separate rows, and a replay
writes no second row.

The compaction projection gives the warehouse the usage of a manual compaction
under a native identity. The local row keeps the event identity, which every
compaction has.

SCE-210 requires a separate label for consumption that has no step record, and it
forbids requests that are synthesized from differences between totals. The
projection meets both rules. `kind` and `source` label the row, the `inputID` is
native, and the tokens come from the compaction event. In OC-E20, these tokens
equal the increase of the cumulative totals, so they overlap no model step.
SCE-210 does not name this request form. The Control Plane contract defines it.

## Alternatives considered

- **Store the totals as `session_consumption_observed`** — A consumer adds
  consumption, so request and compaction usage would count twice.
- **Store differences between totals** — A difference has no native identity and
  would attribute usage that OpenCode does not attribute.
- **Do not store the totals** — Title usage would then be lost, because it
  appears only there.
- **Store a manual compaction as a local request** — Local compactions would then
  have two row types, and the trigger and the event ID would be lost.
- **Use the event ID as the `native_id` of an automatic compaction** — The event
  ID identifies the report of the compaction and not its input.

## Compatibility and risks

- Existing Codex, Claude, and Pi payloads, stored JSON, and observation IDs are
  unchanged.
- SCE exports every valid row, and the sync cursor moves past it. The Control
  Plane contract at commit `23b8c06b` must therefore be deployed before an SCE
  release ships OpenCode capture.
- The warehouse keeps only the type of an automatic compaction row. The tokens of
  that compaction reach it only inside the cumulative session totals.
- In OpenCode `v2.6.7`, a cancelled manual compaction reports no tokens, so it has
  no row. Its billed model calls appear only in the cumulative session totals.
- The serialized payload is hashed into `observation_id`. A change to field
  names, field order, or tagging changes identity and needs a new decision.

## Guardrails

- A consumer must not add a snapshot to another snapshot, to `request_ended`
  usage, or to `session_consumption_observed` usage.
- SCE computes no difference between snapshots.
- A compaction never becomes a request in local storage. Only the remote export
  represents a compaction with a native `inputID` as a request.
- A compaction request has no `request_started` or `request_turn_linked` row.
- One compaction request can total several model calls. A consumer must exclude
  `source: compaction_input` from ordinary model request counts.
- A missing or empty native identifier rejects the observation.

## Consequences

- The contract has eight execution variants and four key families.
- Downstream storage must exclude snapshots from additive consumption. The
  Control Plane warehouse keeps `tokens` and drops `snapshot` and `source`. Its
  raw payload keeps them.

## Follow-up

- The OpenCode intake and plugin that write these rows are later tasks of the
  plan.
- SCE-213 owns the request counts, the token normalization, and the accounting of
  session consumption. It must apply the guardrails of this record.
- The warehouse can keep the tokens of an automatic compaction only after the
  Control Plane ingestion accepts an OpenCode consumption key. That is ingestion
  work, not accounting, and no task owns it yet.

## References

- Plan: [`opencode-turn-request-capture`](../plans/opencode-turn-request-capture.md)
- Task: `T01`
- Plan of the update: [`opencode-control-plane-contract-alignment`](../plans/opencode-control-plane-contract-alignment.md)
- Current-state context: [`agent-trace-execution-observations.md`](../sce/agent-trace-execution-observations.md)
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Evidence: [`execution_observations/opencode.jsonl`](../../cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl)
- Evidence: [`execution_observations/README.md`](../../cli/src/services/agent_trace_export/fixtures/execution_observations/README.md)
- Related decision: [`Typed execution observations with content-addressed identity`](2026-12-15-typed-execution-observations-with-content-addressed-identity.md)
- Related decision: [`Input and session-consumption execution variants with Pi keys`](2026-12-22-input-and-session-consumption-execution-variants-with-pi-keys.md)
