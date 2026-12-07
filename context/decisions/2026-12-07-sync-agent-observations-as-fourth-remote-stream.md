# Decision: Sync agent_observations as a fourth remote stream

Date: 2026-12-07
Status: Accepted
Plan: `context/plans/agent-observations-sync.md`
Task: `T01, T02, T03`
Supersedes: `context/decisions/2026-10-01-retire-diff-traces-remote-sync-compatibility-gate.md` (only its statement that `sce sync` remotely synchronizes exactly three streams)

## Context

`sce hooks claude-observation` writes the local `agent_observations` table, which migration `009_agent_observations` creates. Before this decision, no code exported or uploaded those rows, and `sce sync` uploaded three remote streams: `messages`, `parts`, and `agent_traces`. The merged Control Plane contract defines an `agent_observations` ingestion stream and an `agentObservations` cursor in the `POST /agent-trace/ingestion/state` response. The [diff_traces retirement decision](2026-10-01-retire-diff-traces-remote-sync-compatibility-gate.md) states that `sce sync` remotely synchronizes exactly three streams.

## Decision

`sce sync` uploads `agent_observations` as a fourth remote Control Plane ingestion stream, alongside `messages`, `parts`, and `agent_traces`.

- The stream name is `agent_observations`, the `/state` cursor is `agentObservations`, and the Rust variant is `IngestionStream::AgentObservations`.
- Each batch row is an `AgentTraceAgentObservationExportRow` with exactly the keys `sourceRowId`, `observationId`, `sessionId`, `agentId`, `harness`, `observedAtMs`, and `payload`. `agentId` is always present and is `null` for main-agent rows.
- `payload` is the stored column string. SCE sends it unparsed, and its bytes equal the stored value.
- The control plane is the only cursor authority. The stream uses the existing batch size, `409` and ambiguous-batch reconciliation, `401` refresh, and terminal-failure semantics.
- `sce sync --format json` reports `streams.agentObservations`, and text mode shows an `agent_observations` progress row.
- `diff_traces` and `claude_model_state` stay local.
- Resolution of Claude usage snapshot conflicts happens downstream. SCE does not resolve them.

## Rationale

The Control Plane contract already defines the stream, so the client follows the same per-stream shape as the three existing streams. It adds no new mechanism. Sending `payload` as the raw stored string keeps SCE from parsing or canonicalizing payloads. This is the same rule that applies to `agent_traces.trace_json`. Server-side cursor authority keeps sync free of local cursor state.

## Alternatives considered

- **Embed `payload` as a parsed JSON value** — this requires parsing, and it can change the bytes of the stored observation.
- **Add a generic stream registry or table-driven stream loop** — this generalizes a fixed four-stream set without need. The explicit `join_four_to_completion` style was kept.
- **Resolve usage snapshot conflicts in SCE before upload** — this moves interpretation into the client. Content-addressed snapshots already deduplicate identical copies, so resolution stays downstream.

## Compatibility and risks

- The `sce sync --format json` shape gains `streams.agentObservations`. Consumers that assume exactly three stream entries see a new key.
- Text-mode progress shows four rows, and the stream-label width grows from 15 to 18 columns.
- The client requires `agentObservations` in `/state`. A Control Plane without the merged contract fails `/state` decoding with `ControlPlaneError::InvalidResponse`.
- Rows the server acknowledges are not re-sent. No backfill or cursor rewinding occurs.

## Guardrails

- Sync adds no local cursor, table, database, dependency, or background process.
- The observation capture path and writer do not change for sync.
- The `diff_traces` retirement gate is unchanged. `diff_traces` has no remote stream.

## Consequences

- Five local capture streams (`messages`, `parts`, `diff_traces`, `agent_traces`, `agent_observations`) map to four remote streams.
- A terminal failure in any of the four streams stops its siblings from starting further batches. The first observed error is returned after all four streams finish.

## Follow-up

- None.

## References

- Plan: [`agent-observations-sync`](../plans/agent-observations-sync.md)
- Task: `T01`, `T02`, `T03`
- Current-state context: [`agent-trace-sync-command.md`](../cli/agent-trace-sync-command.md)
- Current-state context: [`sync-command.md`](../cli/sync-command.md)
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Current-state context: [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Evidence: `cli/src/services/sync/sync.rs` (`services::sync` tests: 16 passed), `cli/src/services/agent_trace_sync/control_plane.rs` (`control_plane` tests: 21 passed), `cli/src/services/agent_trace_export/mod.rs` (`agent_trace_export` tests: 3 passed)
- Related decision: [Retire diff_traces from remote sync through a staged compatibility gate](2026-10-01-retire-diff-traces-remote-sync-compatibility-gate.md)
- Related decision: [Content-addressed Claude usage snapshots](2026-12-04-content-addressed-claude-usage-snapshots.md)
