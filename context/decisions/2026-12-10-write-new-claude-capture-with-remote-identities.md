# Decision: Write new Claude capture with remote identities and upload approved content automatically

Date: 2026-12-10
Status: Accepted
Plan: `context/plans/claude-hook-capture-expansion.md`
Task: `T22`
Supersedes: `context/decisions/2026-12-10-fail-closed-local-only-export-boundary.md` (only for rows that a current binary writes: the statement that new capture uses the `cc:local:` and `local-` namespaces and never leaves the machine)

## Context

Expanded Claude capture was written with `cc:local:` message IDs and `local-` observation IDs. The export readers exclude both prefixes in SQL. The Control Plane remote payload contract (PR #224, as amended by commit `56b057f`) now defines remote identities and shapes for this capture. The Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` approves the automatic upload of approved metadata and content. Typed remote projections for every new part and observation shape already exist. The database schema has no column that tells historical rows from new rows.

## Decision

SCE writes new Claude capture with its Control Plane remote identity at write time. SCE uploads the approved metadata and content of that capture automatically through the existing streams.

- Message IDs are `cc:result:<tool_use_id>`, `cc:attempt:<tool_use_id>`, `cc:batch:<tool_use_id>`, `cc:expansion:<uuidv7>`, and `cc:subagent:<agent_id>:<uuidv7>`.
- The nine new observation types (`claude_stop`, `claude_user_prompt_submit`, `claude_config_change`, `claude_cwd_changed`, `claude_pre_skill_shell_command`, `claude_task_created`, `claude_task_completed`, `claude_notification`, and `claude_setup`) get a plain UUIDv7 `observation_id`.
- The exporter maps no identity.
- The `cc:local:` and `local-` prefixes, their constants, and the SQL filters stay. They mark only historical rows. Historical rows are never uploaded, promoted, copied, or backfilled.
- No content upload setting exists.

## Rationale

An exporter-side identity mapping cannot tell a historical `cc:local:` row from a new row without a schema change. A remote identity stored at write time keeps the historical exclusion exact and needs no migration. The typed fail-closed projections still decide what each exported row contains.

## Alternatives considered

- **Map `cc:local:` identities to remote identities in the exporter** — historical local-only rows would upload, because the exporter cannot tell them from new rows.
- **Promote or backfill historical rows** — out of scope. It needs a ledger or a migration, and historical rows were captured under a local-only promise.
- **Add a content upload setting** — the Control Plane decision approves automatic upload with no setting.

## Compatibility and risks

- The release must wait until the Control Plane deploys ClickHouse migration `014` and the approving transformer. An earlier release loses the new fields at the first warehouse transformation. No code check enforces this order.
- A row with an exportable identity that an earlier binary of this plan captured, and that the server has not acknowledged, uploads with its approved new fields.
- An SCE binary older than the fail-closed boundary can still upload historical local-only records. Downgrade stays unsupported.

## Guardrails

- The decision adds no table, column, migration, stream, endpoint, local cursor, or cursor reset.
- The typed projection, the part-type allowlist, and withheld-row paging stay in force for every exported row.
- Content-addressed `claude-usage-` and `claude-invocation-time-` observation IDs and the `cc:patch:`, `cc:mcp:`, and `cc:tool:` namespaces are unchanged.

## Consequences

- New capture reaches the Control Plane on the next `sce sync`.
- Replay safety is unchanged: stable identities write no new row on replay, and every expansion and subagent completion gets a fresh ID.
- A local database can hold a historical `cc:local:` row and a new remote-identity row for the same `tool_use_id`. Only the new row exports.

## Follow-up

- T23 adds outbound sync contract tests and smoke export checks.

## References

- Plan: [`claude-hook-capture-expansion`](../plans/claude-hook-capture-expansion.md)
- Task: `T22`
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md), [`agent-trace-db.md`](../sce/agent-trace-db.md), [`agent-trace-hooks-command-routing.md`](../sce/agent-trace-hooks-command-routing.md), [`agent-trace-sync-command.md`](../cli/agent-trace-sync-command.md)
- Evidence: [`conversation_trace.rs`](../../cli/src/services/hooks/conversation_trace.rs) and [`claude_observation/tests.rs`](../../cli/src/services/hooks/claude_observation/tests.rs) (`remote_identity`: 5 passed; `replay`: 15 passed; `local_only_export`: 12 passed; full suite: 1071 passed)
- Related decision: [Fail closed at the Agent Trace export boundary](2026-12-10-fail-closed-local-only-export-boundary.md)
- Related decision: [Export tool parts under the Control Plane part contract](2026-12-10-export-tool-parts-under-control-plane-part-contract.md)
- Related decision: [Export prompt expansion and subagent response parts](2026-12-10-export-prompt-expansion-and-subagent-response-parts-under-control-plane-part-contract.md)
- Related decision: [Export observation new fields](2026-12-10-export-observation-new-fields-under-control-plane-observation-contract.md)
- Related decision: [Export the nine new observation variants](2026-12-10-export-new-observation-variants-under-control-plane-observation-contract.md)
- External decision: Control Plane `context/decisions/2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` (commit `56b057f`)
