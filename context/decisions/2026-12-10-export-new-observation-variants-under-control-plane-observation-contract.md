# Decision: Export the nine new observation variants under the Control Plane observation contract

Date: 2026-12-10
Status: Accepted
Plan: `context/plans/claude-hook-capture-expansion.md`
Task: `T21`
Supersedes: `context/decisions/2026-12-10-export-observation-new-fields-under-control-plane-observation-contract.md` (only its statement that the nine new observation variants have no remote form)

## Context

The Control Plane observation contract (PR #224, as amended by commit `56b057f`) defines a remote form for nine new Claude observation types. Before this decision, `AgentObservationPayload::to_remote()` returned `None` for these variants, so no row of these types could upload. The SCE writer still gives these variants a `local-` observation ID, and the export reader excludes that prefix in SQL.

## Decision

SCE exports the nine new Claude observation variants through the typed `AgentObservationPayload::to_remote()` projection, under the Control Plane observation contract. The variants are `claude_stop`, `claude_user_prompt_submit`, `claude_config_change`, `claude_cwd_changed`, `claude_pre_skill_shell_command`, `claude_task_created`, `claude_task_completed`, `claude_notification`, and `claude_setup`.

- The contract-required fields `source`, `tool_name`, `tool_use_id`, `task_id`, `notification_type`, and `trigger` use the ID bound (3,074 bytes).
- `old_cwd` and `new_cwd` are required by the SCE type, although the contract marks them optional. They use the Long bound (16,384 bytes).
- An empty or over-bound required field withholds the row.
- An optional string uses its ID or Long bound, and is omitted when it is empty or over the bound. `permission_mode` gets the ID bound only.
- A `claude_pre_skill_shell_command.tool_input` over the Long bound is sent as a prefix of its JSON text, in a string.
- `claude_stop.background_tasks` and `session_crons` reuse the typed background task and cron projections, with the Nested and Elements bounds.
- `to_remote()` no longer withholds a row by its variant. The `local-` SQL filter still excludes rows that carry a `local-` observation ID.

## Rationale

The Control Plane contract is the single source of truth for remote shapes. The same typed projection rules as the existing variants keep the export boundary fail closed. A row without its required field cannot satisfy the contract, so SCE withholds it. The SCE type cannot omit `old_cwd` or `new_cwd`, so their bound is a withhold rule, not an omit rule.

## Alternatives considered

- **Keep the new variants without a remote form** — the Control Plane would not receive the observation types that its contract defines.
- **Make `old_cwd` and `new_cwd` optional in the SCE type** — this changes the stored local shape for no contract benefit. Real payloads always carry both fields.
- **Truncate an over-bound required field** — a truncated identifier or path would misrepresent the event.

## Compatibility and risks

- Rows of these types that carry a `local-` observation ID stay excluded. They upload only after the writers use remote identities.
- With every field at its bound, no new variant exceeds the 65,536-byte payload bound.

## Guardrails

- Only fields in the contract allowlist upload, including inside nested values.
- The identity filters and the round-trip check stay in force.

## Consequences

- Each of the nine new variants has one tested remote form.
- A new observation type uploads only after both the contract and the projection change.

## Follow-up

- T22 switches the writers to plain UUIDv7 observation IDs for these variants.

## References

- Plan: [`claude-hook-capture-expansion`](../plans/claude-hook-capture-expansion.md)
- Task: `T21`
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md), [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Evidence: [`remote_observation.rs`](../../cli/src/services/agent_trace_db/remote_observation.rs)
  - `remote_observation`: 21 passed.
  - `local_only_export`: 12 passed, 1 ignored.
  - Full suite: 1065 passed, 1 ignored.
- Related decision: [Export new observation fields under the Control Plane observation contract](2026-12-10-export-observation-new-fields-under-control-plane-observation-contract.md)
- Related decision: [Fail closed at the Agent Trace export boundary](2026-12-10-fail-closed-local-only-export-boundary.md)
