# Decision: Export tool parts under the Control Plane part contract

Date: 2026-12-10
Status: Accepted
Plan: `context/plans/claude-hook-capture-expansion.md`
Task: `T18`
Supersedes: `context/decisions/2026-12-10-fail-closed-local-only-export-boundary.md` (only its statement that tool payloads are bounded to 16 KiB, and the removal of tool part metadata on export)

## Context

The Control Plane defines a remote part contract for Claude tool parts. The source is PR #224, as amended by commit `56b057f`. That contract accepts approved metadata (class M) and approved content (class S). The Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` states that SCE uploads both automatically, with no setting. Before this decision, the export removed all tool part metadata and bounded each payload to 16 KiB.

## Decision

SCE exports `tool_call`, `tool_result`, `mcp_tool`, and `tool_failure` part text through a typed projection that conforms to the Control Plane part contract.

- The projection uploads approved metadata automatically: `agent_id`, `agent_type`, `duration_ms`, `effort_level`, `mcp_server` (only `name` and `source`), `prompt_id`, `permission_mode` (status `requested` only), and `batch_index` (status `delivered` only).
- The projection uploads approved content automatically: `input`, `response`, and `error`.
- Bounds apply to the JSON-encoded UTF-8 form:
  - Each ID field is at most 3,074 bytes.
  - Each content field is at most 16,384 bytes.
  - The whole part text is at most 40,960 bytes. When the text is over this bound, SCE cuts the largest content field further until the text fits.
- An optional field that is over its bound is omitted.
- The row is withheld when any of these is true:
  - `tool_use_id` or `tool_name` is empty or over the ID bound.
  - The status is not allowed for the part type.
  - The stored row does not round-trip.
- SCE never sets `content_omitted`.

## Rationale

The Control Plane contract is the single source of truth for remote shapes. With a typed projection, only allowlisted fields upload, and each field keeps its contract bound. The export boundary stays fail closed. Rows without metadata that fit the bounds export byte-identical, so older uploads keep their form.

## Alternatives considered

- **Keep removing metadata and keep the 16 KiB bound** — the Control Plane would not receive the approved fields that its contract and decision define.
- **Add a content upload setting** — the Control Plane decision states automatic upload with no setting.
- **Load the contract allowlist at runtime** — production projections stay typed Rust code. The vendored contract stays test-only.

## Compatibility and risks

- Exportable `mcp_tool` and `tool_failure` rows that a T05 to T16 binary captured, and that the server has not acknowledged, upload with their approved metadata.
- The release must wait until the Control Plane deploys the transformer that accepts the new fields. No code check enforces this order.
- This decision does not change the identity namespaces. Rows with a `cc:local:` message ID or a `local-` observation ID stay excluded.

## Guardrails

- Only fields in the contract allowlist upload. Nested `mcp_server` keeps only `name` and `source`.
- Local capture keeps its 8 MiB limit and its local shape.
- The fail-closed export boundary and withheld-row paging stay in force.

## Consequences

- The `parts` stream now carries tool part metadata and bounded content.
- Every new tool part field needs a contract change and a projection change before it uploads.

## Follow-up

- None.

## References

- Plan: [`claude-hook-capture-expansion`](../plans/claude-hook-capture-expansion.md)
- Task: `T18`
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md), [`agent-trace-hooks-command-routing.md`](../sce/agent-trace-hooks-command-routing.md)
- Evidence: [`tool_call_part.rs`](../../cli/src/services/hooks/tool_call_part.rs) and [`remote_bounds.rs`](../../cli/src/services/agent_trace_export/remote_bounds.rs) (`remote_tool_part`: 7 passed; `agent_trace_export`: 40 passed; `local_only_export`: 11 passed)
- Related decision: [Fail closed at the Agent Trace export boundary](2026-12-10-fail-closed-local-only-export-boundary.md)
