# Decision: Do not persist intermediate direct-evidence projections

Date: 2026-12-03
Status: Accepted
Plan: `context/plans/remove-post-commit-patch-intersections.md`
Task: `T01, T02`

## Context

The post-commit hook calculated a direct-evidence intersection patch, serialized it, and persisted it to `post_commit_patch_intersections` in the repository-scoped Agent Trace DB. Final Agent Trace attribution never read that row. Final attribution is computed from the retained `diff_traces` evidence and the mutation lineage. Agent Trace synchronization exports only the `messages`, `parts`, and `agent_traces` streams. No Control Plane consumer reads the intersection table.

## Decision

SCE does not persist an intermediate direct-evidence projection when its source evidence and its final attribution result are already retained and no production consumer requires the projection. The post-commit hook does not compute, serialize, or persist a standalone intersection. Repository migration `008_remove_post_commit_patch_intersections` drops `post_commit_patch_intersections`.

## Rationale

The projection can be derived again from data that SCE already retains. The final decision is stored in `agent_traces`. Persisting the projection added a write path, a schema table, and a readiness requirement that served no consumer.

## Alternatives considered

- **Keep the table without a writer** — leaves an inactive schema object and a readiness requirement with no purpose.
- **Archive or export historical intersection rows before the drop** — no consumer requires them, so the rows are discarded.
- **Add a replacement observation or projection store** — out of scope. It would add persistence without a consumer.

## Compatibility and risks

- Existing repository databases must rerun `sce setup` to apply migration `008`. Hook runtimes never migrate and report `Run 'sce setup'.` until setup completes.
- Readiness requires exact migration-ledger parity. An older CLI binary rejects a database that contains `008`. No downgrade mechanism exists.
- Historical intersection rows are lost when the table is dropped.

## Guardrails

- The drop affects only `post_commit_patch_intersections`. All other tables, rows, identities, and migration records are preserved.
- The change does not alter evidence eligibility, mutation lineage precedence, the final Agent Trace representation, or synchronization contracts.

## Consequences

- Post-commit attribution persists only the final Agent Trace.
- A future projection must have a production consumer before SCE persists it.

## Follow-up

- None.

## References

- Plan: [`remove-post-commit-patch-intersections`](../plans/remove-post-commit-patch-intersections.md)
- Task: `T01`, `T02`
- Current-state context: [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Current-state context: [`agent-trace-db-schema.md`](../sce/agent-trace-db-schema.md)
- Current-state context: [`agent-trace-hooks-command-routing.md`](../sce/agent-trace-hooks-command-routing.md)
- Current-state context: [`agent-trace-storage.md`](../cli/agent-trace-storage.md)
- Evidence: [`008_remove_post_commit_patch_intersections.sql`](../../cli/migrations/agent-trace-repository/008_remove_post_commit_patch_intersections.sql)
- Historical plan: [`post_commit_patch_intersection_db`](../plans/post_commit_patch_intersection_db.md)
- Historical plan: [`post_commit_intersection_regression_and_context_drift`](../plans/post_commit_intersection_regression_and_context_drift.md)
