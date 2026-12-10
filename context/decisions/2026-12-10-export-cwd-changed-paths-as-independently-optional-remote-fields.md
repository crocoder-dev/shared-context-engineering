# Decision: Export `claude_cwd_changed` paths as independently optional remote fields

Date: 2026-12-10
Status: Accepted
Plan: `context/plans/claude-hook-capture-expansion.md`
Task: `T21`
Supersedes: `context/decisions/2026-12-10-export-new-observation-variants-under-control-plane-observation-contract.md` (only its rule that an empty or over-bound `old_cwd` or `new_cwd` withholds the row)

## Context

The Control Plane observation contract (PR #224, as amended by commit `56b057f`) marks `old_cwd` and `new_cwd` of `claude_cwd_changed` as optional S fields with the Long bound (16,384 bytes). The SCE type `AgentObservationPayload::ClaudeCwdChanged` requires both paths for local capture. The first T21 projection treated them as required remotely, so one empty or over-bound path withheld the whole observation, including its valid path and `prompt_id`.

## Decision

The remote form of `claude_cwd_changed` treats `old_cwd` and `new_cwd` as independently optional.

- `to_remote()` returns `RemoteAgentObservationPayload`. `Projected` wraps the typed payload for every other variant. `CwdChanged` holds the dedicated `RemoteCwdChanged` representation, whose paths are optional.
- An empty path, or one over the Long bound, is omitted. The row, the other path, and `prompt_id` still export.
- `prompt_id` keeps the ID bound (3,074 bytes) and is omitted when empty or over it.
- Local capture keeps both paths required. The stored shape does not change.

## Rationale

The contract is the single source of truth for remote requiredness. Omitting an invalid optional field matches how the projection treats every other optional field, and it keeps approved metadata that a withheld row would lose. A dedicated remote type is needed only where local and remote requiredness differ.

## Alternatives considered

- **Withhold the row when a path is invalid** — this drops a valid path and `prompt_id`, although the contract accepts the row without the invalid path.
- **Make both paths optional in the local type** — this changes local capture for a remote-only concern.
- **Truncate an over-bound path** — a truncated path would misrepresent the directory.

## Compatibility and risks

- A row with both paths invalid exports with only `type` and, when valid, `prompt_id`.
- Rows with `local-` observation IDs stay excluded by the SQL filter.

## Guardrails

- Only `old_cwd`, `new_cwd`, and `prompt_id` upload for this type.
- Local capture, the database schema, configuration, and sync behavior are unchanged.

## Consequences

- `to_remote()` returns a remote payload type, not `AgentObservationPayload`.
- Another variant whose local and remote requiredness differ needs its own remote representation.

## Follow-up

- None.

## References

- Plan: [`claude-hook-capture-expansion`](../plans/claude-hook-capture-expansion.md)
- Task: `T21`
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Evidence: [`remote_observation.rs`](../../cli/src/services/agent_trace_db/remote_observation.rs)
  - `remote_observation_cwd_changed_paths_are_independently_optional_remotely`
  - `remote_observation`: 22 passed.
  - Full suite: 1066 passed, 1 ignored.
- Related decision: [Export the nine new observation variants under the Control Plane observation contract](2026-12-10-export-new-observation-variants-under-control-plane-observation-contract.md)
