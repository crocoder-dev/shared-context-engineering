# Decision: Remove the CLI managed OpenTelemetry subsystem

Date: 2026-12-09
Status: Accepted
Plan: None documented.
Supersedes: `context/decisions/2026-10-17-claude-hook-managed-trace-admission.md`; `context/decisions/2026-10-22-repository-telemetry-enabled-grants-consent.md`
Partially supersedes: `context/decisions/2026-10-20-consent-gated-access-policy-precedence.md` (only its `telemetry.enabled` rules; layer discovery, `auth.mode` precedence, degraded handling, and explicit-layer semantics stay current); `context/decisions/2026-12-02-setup-does-not-configure-diagnostic-telemetry.md` (only its statement that existing `telemetry.enabled` values keep their effect; setup still never asks about or writes the key)

## Context

The `sce` CLI exported its own OpenTelemetry traces and logs over OTLP/HTTP to a pinned managed collector. Export needed a telemetry-only credential that `sce auth login` requested from the Control Plane and stored in `auth.db`, a consent setting (`telemetry.enabled`) resolved across config layers, span instrumentation in hooks and mutation tracing, Claude hook admission and trace-context propagation, a doctor health row, and several direct dependencies (`opentelemetry*`, `tracing-opentelemetry`, `tracing-subscriber`). Agent observations, conversation tracing, and attribution now capture agent activity in the repository Agent Trace database, and `sce sync` uploads it to the control plane. The managed exporter therefore duplicated a need that Agent Trace data already covers, while it added credential handling, consent rules, hook latency, and build weight.

## Decision

The SCE CLI has no managed telemetry. It exports no traces, logs, or metrics; it requests, stores, and reads no telemetry credential; and it resolves no telemetry consent. `sce auth login` manages WorkOS credentials only, and `sce auth logout` deletes only WorkOS credentials. The effective access policy is `auth.mode` plus `background_cloud_allowed`. `sce config show` and `sce doctor` report no telemetry state. No replacement abstraction, no-op telemetry trait, or feature flag remains.

## Rationale

- Agent observations and Agent Trace sync already deliver remote agent activity through one authenticated, repository-scoped path.
- Removing the exporter removes a second credential, a consent model, and per-hook credential lookups, so hooks never wait on an exporter or keychain for telemetry.
- Developer diagnostics for the CLI itself, if needed later, should be designed for that purpose and implemented separately. A placeholder abstraction would only preserve dead structure.

## Alternatives considered

- **Keep the exporter behind its consent setting, off by default** — keeps the credential, consent, and instrumentation code with no consumer that needs it.
- **Keep a `Telemetry` trait with only a no-op implementation** — keeps a generic parameter and dispatch seam with no behavior.
- **Drop auth migrations `003` and `004` or add a migration that drops their tables** — changes the schema of existing databases for no functional gain and risks mixed-version failures.

## Compatibility and risks

- The legacy top-level `telemetry` key stays an allowed config key. SCE accepts any value and does not parse, validate, or read it. The config schema marks it `deprecated` with no type constraint. Existing config files stay valid, and no contradiction warning refers to it.
- Auth migrations `003_create_telemetry_credentials.sql` and `004_bind_telemetry_credentials.sql` stay in the migration history. Their tables stay in every `auth.db` and are never read or written. Rows from earlier versions stay in place; logout does not delete them.
- `sce setup` keeps reconciling SCE-owned legacy native Claude telemetry settings on every accepted run ([ADR](2026-12-02-retire-native-claude-telemetry-setup.md)).
- `sce auth telemetry-headers` stays a parse-time rejection with exit `2` and empty stdout, so stale Claude `otelHeadersHelper` settings fail clearly.
- Consumers of the removed login JSON field `telemetry_provisioning`, the `sce config show` `telemetry` fields, or the doctor `managed_telemetry` JSON field no longer receive them.
- Control-plane-side telemetry infrastructure is outside this decision.

## Guardrails

- Do not reintroduce a telemetry credential, consent key, or exporter as a side path of `sce auth login`, setup, or hooks.
- Do not give the legacy `telemetry` key meaning again; a new capability needs a new key and its own decision.
- Do not remove the native Claude telemetry cleanup or the `telemetry-headers` rejection while released versions may have written the settings.

## Consequences

- `AppContext` is generic over logger, filesystem, and git only, and command dispatch runs without a subscriber scope.
- `Logger` records go only to the local stderr and file sinks; they are not mirrored into `tracing`.
- The doctor WorkOS session lookup keeps its own 2s deadline in `cli/src/services/doctor/access.rs`.

## Follow-up

- None.

## References

- Current-state context: [`access-policy.md`](../cli/access-policy.md)
- Current-state context: [`config-precedence-contract.md`](../cli/config-precedence-contract.md)
- Current-state context: [`cli-observability-contract.md`](../sce/cli-observability-contract.md)
- Current-state context: [`auth-db.md`](../sce/auth-db.md)
- Current-state context: [`setup-repo-local-config-bootstrap.md`](../sce/setup-repo-local-config-bootstrap.md#retired-native-claude-telemetry)
- Related decision: [`Retire SCE-managed native Claude telemetry`](2026-12-02-retire-native-claude-telemetry-setup.md)
- Related decision: [`Sync agent observations as a fourth remote stream`](2026-12-07-sync-agent-observations-as-fourth-remote-stream.md)
