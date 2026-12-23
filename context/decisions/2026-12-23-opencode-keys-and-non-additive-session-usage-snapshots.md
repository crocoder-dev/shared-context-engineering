# Decision: OpenCode keys and non-additive session usage snapshots

Date: 2026-12-23
Status: Accepted
Plan: `context/plans/opencode-turn-request-capture.md`
Task: `T01`

## Context

OpenCode is the fourth harness of the typed execution-observation contract. It
identifies turns and requests with native message IDs. It reports compaction
usage on a compaction event, outside any request.

OpenCode also publishes `session.usage.updated`, which holds the cumulative
token totals of one session. The totals already include request and compaction
usage. The usage of title generation appears only in these totals. No existing
variant represents a cumulative total.

## Decision

The execution-observation contract gets OpenCode keys and one non-additive
variant for cumulative session totals.

- `RequestKey::OpenCode { session_id, assistant_message_id }` identifies one
  model step.
- `TurnKey::OpenCode { session_id, first_user_message_id }` identifies one turn
  by the user message that opened it.
- `ConsumptionKey::OpenCode { session_id, event_id }` identifies one compaction
  event with usage.
- `session_usage_snapshot { snapshot, source, tokens }` records one report of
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

## Alternatives considered

- **Store the totals as `session_consumption_observed`** — A consumer adds
  consumption, so request and compaction usage would count twice.
- **Store differences between totals** — A difference has no native identity and
  would attribute usage that OpenCode does not attribute.
- **Do not store the totals** — Title usage would then be lost, because it
  appears only there.

## Compatibility and risks

- Existing Codex, Claude, and Pi payloads, stored JSON, and observation IDs are
  unchanged.
- The vendored Control Plane contract does not list `harness = opencode` or
  `session_usage_snapshot`. SCE exports every valid row, and the sync cursor
  moves past it. SCE-212 must therefore be deployed with support for these items
  before an SCE release ships OpenCode capture.
- The serialized payload is hashed into `observation_id`. A change to field
  names, field order, or tagging changes identity and needs a new decision.

## Guardrails

- A consumer must not add a snapshot to another snapshot, to `request_ended`
  usage, or to `session_consumption_observed` usage.
- SCE computes no difference between snapshots.
- A compaction never becomes a request.
- A missing or empty native identifier rejects the observation.

## Consequences

- The contract has eight execution variants and four key families.
- Downstream storage must keep the snapshot key and `source`, and must exclude
  snapshots from additive consumption.

## Follow-up

- The OpenCode intake and plugin that write these rows are later tasks of the
  plan.
- SCE-212 adds the Control Plane support.

## References

- Plan: [`opencode-turn-request-capture`](../plans/opencode-turn-request-capture.md)
- Task: `T01`
- Current-state context: [`agent-trace-execution-observations.md`](../sce/agent-trace-execution-observations.md)
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Evidence: [`execution_observations/opencode.jsonl`](../../cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl)
- Evidence: [`execution_observations/README.md`](../../cli/src/services/agent_trace_export/fixtures/execution_observations/README.md)
- Related decision: [`Typed execution observations with content-addressed identity`](2026-12-15-typed-execution-observations-with-content-addressed-identity.md)
- Related decision: [`Input and session-consumption execution variants with Pi keys`](2026-12-22-input-and-session-consumption-execution-variants-with-pi-keys.md)
