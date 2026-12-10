# Decision: Fail closed at the Agent Trace export boundary

Date: 2026-12-10
Status: Accepted
Plan: `context/plans/claude-hook-capture-expansion.md`
Task: `T02`
Supersedes: `context/decisions/2026-12-07-sync-agent-observations-as-fourth-remote-stream.md` (only its statement that the exported `payload` is the stored column string, sent unparsed)

## Context

Expanded Claude hook capture stores data that must stay on the local machine, such as complete tool payloads. The export readers uploaded every row, and they sent stored observation payloads and tool-call part text unchanged. A new capture field or record type would then reach remote sync by default.

## Decision

The export readers upload only data that they can identify as exportable.

- A `message_id` with the `cc:local:` prefix and an `observation_id` with the `local-` prefix never leave the machine.
- The parts reader reads only an allowlist of part types.
- `mcp_tool` and `tool_failure` text and every observation payload are re-serialized from a typed remote projection. Tool payloads are bounded to 16 KiB.
- A row that does not deserialize, has an unknown variant or field, or cannot be projected is withheld. The reader logs `sce.sync.export_row_withheld` with the row ID only and continues past the row.
- SCE does not support a downgrade after expanded local capture is enabled.

## Rationale

An upload is difficult to reverse. With this boundary, an unrecognized record stays local until a developer adds it to a projection. Two layers (identity namespace and typed projection) protect local-only data.

## Alternatives considered

- **Pass stored bytes through and filter only by ID prefix** — a new field on an exportable record would upload without a decision.
- **Drop unknown fields and upload the rest** — the row would upload although SCE does not fully understand it.
- **Add a compatibility check or enforcement against older binaries** — the user accepted the downgrade risk instead.

## Compatibility and risks

- An SCE binary without this boundary does not know the `cc:local:` and `local-` namespaces. Its `sce sync` can upload local-only records.
- The server cursor can pass a withheld row. A later binary that can project the row does not upload it again.
- A stored payload that is not exactly a known shape, including one with an explicit `null` for an omitted field, is withheld.
- `serde_json` `float_roundtrip` is enabled so that re-serialized floating-point values keep their stored form.

## Guardrails

- The decision adds no table, column, migration, or local sync cursor.
- The sync stream loop and the Control Plane row shapes do not change.

## Consequences

- Every new observation variant, tool-call field, or part type needs an explicit remote projection decision.
- Exported observation payload bytes can differ from stored bytes in formatting and key order.

## Follow-up

- None.

## References

- Plan: [`claude-hook-capture-expansion`](../plans/claude-hook-capture-expansion.md)
- Task: `T02`
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Evidence: [`agent_trace_export/mod.rs`](../../cli/src/services/agent_trace_export/mod.rs) (`agent_trace_export`: 8 passed; `local_only_export`: 6 passed; `services::sync`: 17 passed)
- Related decision: [Sync agent_observations as a fourth remote stream](2026-12-07-sync-agent-observations-as-fourth-remote-stream.md)
