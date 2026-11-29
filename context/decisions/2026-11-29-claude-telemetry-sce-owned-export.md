# ADR: SCE owns Claude telemetry export; native OpenTelemetry install is retired

Date: 2026-11-29
Status: Accepted
Plan: `context/plans/claude-sce-owned-telemetry.md`
Task: `T05`
Supersedes: [2026-10-21-claude-telemetry-removal-on-global-withdrawal](2026-10-21-claude-telemetry-removal-on-global-withdrawal.md)

## Decision

- `sce setup` no longer writes Claude's native OpenTelemetry `env` block or `otelHeadersHelper`, and `sce auth telemetry-headers` is removed. The SCE CLI reconstructs Claude telemetry from hook payloads and transcripts and exports it through the pinned, bearer-authenticated managed OTLP path.
- Every Claude-target setup and `sce doctor --fix` removes SCE-owned native entries by exact-value ownership regardless of consent. This replaces removal only on global withdrawal. Consent now gates the SCE-owned export through the access policy and the authorization fingerprint, not the contents of Claude settings.
- Migration is a stopped-process cutover. A running Claude keeps its native exporter and any token it holds, so users close every Claude process before upgrading or changing settings, then run setup or `doctor --fix`, then resume. A shared read-only legacy-settings preflight blocks reconstructed export while visible legacy settings remain.
- Generated hook commands carry `SCE_CLAUDE_TELEMETRY_HOOK=1`; unmarked commands keep the original mutation-scope behavior and never export.

## Why

The native path could not pin its destination, depended on a helper subprocess that cannot see Claude's effective exporter configuration, and left a live exporter running after settings edits. Hook-driven export keeps one executable, one pinned endpoint, and one credential path.

## Consequences

- Delivery is at most once and best effort; measurements can be lost but are never duplicated.
- Warehouse migration and production release coordination are separate from this decision.
- Details: [Claude telemetry](../cli/claude-telemetry.md).
