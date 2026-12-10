# Decision: Export prompt expansion and subagent response parts under the Control Plane part contract

Date: 2026-12-10
Status: Accepted
Plan: `context/plans/claude-hook-capture-expansion.md`
Task: `T19`

## Context

The Control Plane remote part contract (PR #224, as amended by commit `56b057f`) defines two more Claude part shapes:

- The `prompt_expansion` part.
- The subagent response `text` part, whose message ID starts with `cc:subagent:`.

The Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` states that SCE uploads approved metadata (class M) and approved content (class S) automatically, with no setting. Before this decision, the export reader did not read `prompt_expansion` parts, and it applied no bound to subagent response text.

## Decision

SCE exports `prompt_expansion` part text and subagent response `text` parts through typed projections that conform to the Control Plane part contract.

- `read_parts_after` allows `prompt_expansion`. The typed projection reuses `PromptExpansionPart`.
- The projection uploads approved metadata automatically: `expansion_type`, `command_name`, `command_source`, and `prompt_id`. Each is bounded to 3,074 JSON-encoded bytes.
- The projection uploads approved content automatically: `prompt` and `command_args`. Each is cut at a character boundary to 16,384 JSON-encoded bytes. The contract defines no truncation flag for this shape, so a cut is not marked.
- An optional field that is `null`, empty, or over its bound is omitted. An empty `command_args` is kept, because the contract allows it.
- The whole `prompt_expansion` text is at most 24,576 UTF-8 bytes. When the text is over this bound, SCE splits the remaining content budget between `prompt` and `command_args`. A field smaller than half of the budget keeps its size, and the other field takes the rest. Otherwise each field gets half.
- The row is withheld when any of these is true:
  - `command_name` is empty or over the ID bound.
  - The stored row does not round-trip, for example because it has an unknown field or `content_omitted`.
- A `text` part whose message ID starts with `cc:subagent:` is cut to 16,384 bytes as a JSON-encoded string. Other `text` parts export unchanged.
- SCE never sets `content_omitted`.

## Rationale

The Control Plane contract is the single source of truth for remote shapes. A typed projection uploads only allowlisted fields within their contract bounds, and the export boundary stays fail closed. Truncating only the largest content field can empty `prompt` while `command_args` keeps most of its bytes. Splitting the budget keeps part of both fields.

## Alternatives considered

- **Cut only the largest content field, as tool parts do** — when both fields are at the Long bound, `prompt` becomes empty and is dropped.
- **Keep `prompt_expansion` off the reader allowlist** — the Control Plane would not receive the prompt expansion shape that its contract defines.
- **Add a content upload setting** — the Control Plane decision states automatic upload with no setting.

## Compatibility and risks

- Current writers still store `cc:local:expansion:` and `cc:local:subagent:` message IDs. The unchanged identity filter excludes these rows, so they do not upload. Uploads begin only after the writers switch to remote identities.
- The stored local `prompt_expansion` shape is unchanged.
- The release must wait until the Control Plane deploys the transformer that accepts these shapes. No code check enforces this order.

## Guardrails

- Only fields in the contract allowlist upload.
- Local capture keeps its local shape and limits.
- The fail-closed export boundary and withheld-row paging stay in force.
- Other `text` parts, and other part types under a `cc:subagent:` message ID, keep their current export form.

## Consequences

- The `parts` stream can carry prompt expansion metadata, bounded prompt expansion content, and bounded subagent response text.
- Every new prompt expansion field needs a contract change and a projection change before it uploads.

## Follow-up

- None.

## References

- Plan: [`claude-hook-capture-expansion`](../plans/claude-hook-capture-expansion.md)
- Task: `T19`
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Evidence: [`claude_transforms.rs`](../../cli/src/services/hooks/claude_transforms.rs) and [`agent_trace_export/mod.rs`](../../cli/src/services/agent_trace_export/mod.rs) (`remote_prompt_expansion`: 6 passed; `remote_subagent_response`: 2 passed; `agent_trace_export`: 43 passed; `local_only_export`: 12 passed)
- Related decision: [Export tool parts under the Control Plane part contract](2026-12-10-export-tool-parts-under-control-plane-part-contract.md)
- Related decision: [Fail closed at the Agent Trace export boundary](2026-12-10-fail-closed-local-only-export-boundary.md)
