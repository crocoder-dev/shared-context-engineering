# Decision: Content-addressed Claude usage snapshots with dominance selection

Date: 2026-12-04
Status: Accepted
Plan: `context/plans/claude-model-usage-observations.md`
Task: `T01`

## Context

Claude token usage is recorded per model invocation in the local append-only
`agent_observations` table. One invocation is one Anthropic API call, identified
by the transcript `message.id`. Hooks rescan whole transcripts, replay, run
concurrently, and can see the same invocation in more than one transcript
(forked subagents and copied session history). The plan forbids transcript
cursors, state files, locks, new tables, and migrations. The table already has a
`UNIQUE` constraint on `observation_id`.

## Decision

A Claude usage snapshot row uses the `observation_id` `claude-usage-` followed by
the lowercase SHA-256 hex digest of the exact serialized
`AgentObservationPayload::ClaudeModelUsage` JSON. The payload holds no session,
agent, transcript timestamp, or hook time. Inserts use multi-row
`INSERT ... ON CONFLICT (observation_id) DO NOTHING`, so every copy of one
snapshot is stored once and no row is updated or deleted. Consumers select one
authoritative snapshot per `message_id` by finality and measurement dominance.
They never select by timestamp, row order, or `observation_id`. An invocation
with no dominating candidate, or with candidates whose present `request_id`,
`model_id`, or `stop_reason` values disagree, is conflicted and contributes no
measurements. Lifecycle observations keep UUID v7 IDs.

## Rationale

The content hash makes insertion idempotent through the existing `UNIQUE`
constraint, without cursors or extra state. Excluding session, agent, and time
from the payload gives every copy of a snapshot the same ID and byte-identical
stored content, whichever copy is inserted first. Within one invocation, a later
streamed record never drops a usage field and never lowers a counter, so
finality and dominance order the snapshots without timestamps. Snapshots that
break this pattern cannot be ordered from stored data, so they are reported as
conflicts instead of being resolved silently.

## Alternatives considered

- **UUID v7 IDs with per-transcript cursors or state** — the plan forbids new
  state, cursors, and locks; replay and concurrent hooks would still need
  coordination.
- **Selecting the latest snapshot by timestamp or row order** — copies keep or
  change timestamps independently of the invocation, and row order depends on
  which hook ran first.
- **Summing snapshots or iterations** — streamed records repeat the same usage,
  so sums double-count.

## Compatibility and risks

- The serialized payload is part of the identity contract. A change to field
  order, field names, or the omission of absent measurements changes IDs, and a
  rescan would then store duplicate rows for snapshots already stored.
- A copied session that is not recognized as a copy owns its snapshots when the
  original session was never captured in the repository database.

## Guardrails

- Absent measurements are omitted from the payload and are never stored as `0`.
- No code path updates or deletes an `agent_observations` row.
- The selection rule never invents, estimates, or sums counters.

## Consequences

- Replays, rescans, copied history, and concurrent writers add no duplicate rows.
- A new snapshot of a stored invocation adds one row.
- Every consumer of usage rows must apply the authoritative-snapshot and conflict
  rule.

## Follow-up

- None.

## References

- Plan: [`claude-model-usage-observations`](../plans/claude-model-usage-observations.md)
- Task: `T01`
- Current-state context: [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Current-state context: [`agent-trace-db-schema.md`](../sce/agent-trace-db-schema.md)
- Current-state context: [`glossary.md`](../glossary.md)
- Evidence: [`mod.rs`](../../cli/src/services/agent_trace_db/mod.rs)
- Evidence: [`agent_observation_tests.rs`](../../cli/src/services/agent_trace_db/agent_observation_tests.rs)
