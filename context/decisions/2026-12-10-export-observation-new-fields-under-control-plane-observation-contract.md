# Decision: Export new observation fields under the Control Plane observation contract

Date: 2026-12-10
Status: Accepted
Plan: `context/plans/claude-hook-capture-expansion.md`
Task: `T20`
Supersedes: `context/decisions/2026-12-10-fail-closed-local-only-export-boundary.md` (only its rule that the observation projection removes the new fields of the existing variants on export)

## Context

The Control Plane defines a remote observation contract. The source is PR #224, as amended by commit `56b057f`. The contract approves new fields on the existing Claude lifecycle observation types, in data classes M (metadata) and S (content). The Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` states that SCE uploads approved M and S fields automatically, with no setting. Before this decision, `AgentObservationPayload::to_remote()` removed every new field of the existing variants on export.

## Decision

SCE exports the approved new fields of the nine existing Claude lifecycle observation variants through a typed remote projection, `AgentObservationPayload::to_remote()`. The projection conforms to the Control Plane observation contract. The variants are `claude_session_start`, `claude_model_switch`, `claude_session_end`, `claude_pre_compact`, `claude_post_compact`, `claude_permission_request`, `claude_permission_denied`, `claude_subagent_start`, and `claude_subagent_stop`.

- Existing fields are copied unchanged, and no new bound applies to them. A payload without new fields exports byte-identical.
- A new string is omitted when it is empty or over its bound. The ID bound is 3,074 bytes and the Long bound is 16,384 bytes, both measured on the JSON encoding. `permission_mode` gets the ID bound only. The Control Plane transformer checks membership.
- An integer must be a non-negative JS-safe integer. A number must be finite and non-negative. An invalid value is omitted.
- A `tool_input` over the Long bound is sent as a prefix of its JSON text, in a string.
- Nested values (`mcp_server`, `background_tasks`, `session_crons`, and `permission_suggestions` with `rules` and `directories`) are rebuilt from typed remote structs. Each keeps only its allowlisted element fields. A nested value is omitted whole in these cases:
  - It has the wrong shape, or it holds a non-object or invalid element.
  - It has more than 64 elements.
  - Its encoding is over 16,384 bytes.
- The stored-form size counts `tool_input` as its JSON text string. When that size exceeds 65,536 bytes, SCE drops new S fields until the payload fits: the largest first, and then by name. Existing fields and M fields are never dropped.
- The nine new observation variants still have no remote form. Identities do not change.

## Rationale

The Control Plane contract is the single source of truth for remote shapes. A typed projection uploads only allowlisted fields and keeps each field within its contract bound, so the export boundary stays fail closed. The projection omits an over-bound new optional field because the contract says the transformer drops such a field. Unchanged existing fields keep older uploads in their current form.

## Alternatives considered

- **Keep removing the new fields** — the Control Plane would not receive the approved fields that its contract and decision define.
- **Truncate over-bound Long strings** — the contract says the transformer drops an over-bound new optional field. Truncation is defined only for `tool_input`.
- **Load the contract allowlist at runtime** — production projections stay typed Rust code. The vendored contract stays test-only.

## Compatibility and risks

- Exportable rows that a T05 to T16 binary captured, and that the server has not acknowledged, upload with their new fields.
- The release must wait until the Control Plane deploys migration `014` and the approving transformer. No code check enforces this order.
- The rest of the fail-closed boundary stays in force: the `local-` and `cc:local:` exclusion, the round-trip check, and withheld-row paging.

## Guardrails

- Only fields in the contract allowlist upload, including inside nested values.
- Local capture keeps its local shape and its limit.
- The payload bound never drops existing fields or M fields.

## Consequences

- The `agent_observations` stream now carries the approved new fields of the existing variants.
- A new observation field uploads only after both the contract and the projection change.

## Follow-up

- None.

## References

- Plan: [`claude-hook-capture-expansion`](../plans/claude-hook-capture-expansion.md)
- Task: `T20`
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md), [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Evidence: [`remote_observation.rs`](../../cli/src/services/agent_trace_db/remote_observation.rs)
  - `remote_observation`: 13 passed.
  - `local_only_export`: 12 passed, 1 ignored.
  - `agent_observation`: 25 passed.
  - Full suite: 1055 passed, 1 ignored.
- Related decision: [Fail closed at the Agent Trace export boundary](2026-12-10-fail-closed-local-only-export-boundary.md)
- Related decision: [Export tool parts under the Control Plane part contract](2026-12-10-export-tool-parts-under-control-plane-part-contract.md)
- Related decision: [Export prompt expansion and subagent response parts under the Control Plane part contract](2026-12-10-export-prompt-expansion-and-subagent-response-parts-under-control-plane-part-contract.md)
- Related decision: [Sync agent observations as a fourth remote stream](2026-12-07-sync-agent-observations-as-fourth-remote-stream.md)
