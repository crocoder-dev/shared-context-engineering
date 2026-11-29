# ADR: The SCE CLI collects raw Claude observations; the backend interprets them

Date: 2026-11-29
Status: Accepted
Plan: `context/plans/claude-sce-owned-telemetry.md`
Supersedes: [2026-10-21-claude-telemetry-removal-on-global-withdrawal](2026-10-21-claude-telemetry-removal-on-global-withdrawal.md)

## Decision

- SCE no longer configures Claude Code's native OpenTelemetry export. `sce setup` writes no `env` OTEL block and no `otelHeadersHelper`, and `sce auth telemetry-headers` is removed. Nothing migrates, cleans up, checks, or repairs settings written by earlier versions. SCE is in beta, so users start from clean Claude settings and rerun `sce setup`.
- The `claude-mutation-scope` hook collects observations: one lifecycle record per observed hook, and one model usage record per transcript record that carries usage. It exports them as OTLP log records through the existing pinned managed logs exporter.
- The CLI does no pricing, cost estimation, token aggregation, deduplication, turn, tool, or subagent reconstruction, trace building, or active-time calculation. The backend derives those values.
- Local state is limited to the authorization binding, a not-before timestamp, and per-transcript byte offsets. Offsets advance only after the collector accepts the request. Usage records carry stable identities, so the backend can deduplicate retransmissions.

## Why

Reconstructing Claude's execution model in the CLI cost about 3,000 lines of production code. That covered price tables, span trees, interval merging, semantic deduplication, migration, and preflight machinery, and every Claude behavior change would have needed a CLI release. Raw observations keep the client small and auditable for privacy, and they let the backend change its interpretation without touching installed clients.

## Consequences

- Delivery is at least once for usage records and at most once for lifecycle records. Records flushed after a session's last hook are not collected.
- The backend has to ingest, deduplicate, and derive totals before any Claude usage reaches the warehouse. See [Claude telemetry backend requirements](../cli/claude-telemetry-backend-requirements.md).
- Details: [Claude telemetry collection](../cli/claude-telemetry.md).
