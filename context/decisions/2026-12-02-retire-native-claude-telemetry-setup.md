# Decision: Retire SCE-managed native Claude telemetry and always reconcile legacy settings in setup

Date: 2026-12-02
Status: Accepted
Plan: `context/plans/remove-native-harness-otel.md`
Task: `T01`
Supersedes: `context/decisions/2026-10-21-claude-telemetry-removal-on-global-withdrawal.md`

## Context

Earlier `sce setup` runs installed Claude Code's native OpenTelemetry settings into user-level Claude settings. Those settings were `otelHeadersHelper` set to `sce auth telemetry-headers` and a block of `OTEL_*` / `CLAUDE_CODE_*` `env` entries. Setup removed them only when the global user config withdrew consent. SCE will collect native harness observations into the repository Agent Trace database in a later change, and SCE no longer manages a native harness exporter. Machines upgraded from earlier versions can still hold the SCE-owned settings.

## Decision

`sce setup` never installs SCE-managed native Claude telemetry settings, whatever the access policy or consent. Every accepted setup invocation reconciles previously written SCE-owned entries in user-level Claude settings. An accepted invocation is a non-cancelled, target-configuring setup run in interactive or non-interactive mode, for any target. Reconciliation runs after target installation and before the access report and login step. It uses the existing exact-value ownership rule anchored on `otelHeadersHelper == "sce auth telemetry-headers"`.

## Rationale

With no installer, the only SCE responsibility left is to remove what earlier versions wrote. When reconciliation does not depend on consent, target, or mode, an upgrade cleans every machine on its next setup run. The existing exact-value ownership rule identifies SCE writes without new durable state, and it already preserves user-owned and ambiguous configuration.

## Alternatives considered

- **Keep consent-gated install and removal** — keeps an exporter configuration producer that the plan retires.
- **Reconcile only when the Claude target is selected** — leaves stale settings on machines whose setup runs target other integrations.
- **Broaden ownership to the SCE endpoint or all `OTEL_*` keys** — would remove user or third-party telemetry configuration.

## Compatibility and risks

- Remote native Claude execution telemetry stops after upgrade until a replacement collection path ships. Remote usage metrics can be incomplete in that period.
- An older SCE binary can reinstall the settings when it runs setup with consent enabled.
- Modified or ambiguous SCE-owned settings stay in place and need manual remediation.

## Guardrails

- Reconciliation must not open `auth.db`, look up credentials, or make network requests.
- Reconciliation must not create a missing settings file and must not rewrite absent, unowned, or already-clean files.
- Modified, ambiguous, malformed, symlinked, read-only, or concurrently changed files must stay byte-identical, and setup reports manual remediation.
- Managed (enterprise) Claude settings must never be written.
- SCE's own managed OTLP traces and logs and the `telemetry.enabled` consent remain supported.

## Consequences

- `sce setup` has no native telemetry install path and no consent-dependent action selection.
- Cleanup messages describe permanent native integration retirement instead of consent withdrawal.
- Repository and explicit opt-outs no longer influence Claude settings handling.

## Follow-up

- Remove the hidden `sce auth telemetry-headers` credential handoff (plan task `T02`).
- Collect native harness observations into the Agent Trace database in a separate change.

## References

- Plan: [`remove-native-harness-otel`](../plans/remove-native-harness-otel.md)
- Task: `T01`
- Current-state context: [`telemetry-credential.md`](../sce/telemetry-credential.md)
- Current-state context: [`access-policy.md`](../cli/access-policy.md)
- Current-state context: [`setup-repo-local-config-bootstrap.md`](../sce/setup-repo-local-config-bootstrap.md)
- Current-state context: [`cli-observability-contract.md`](../sce/cli-observability-contract.md)
- Evidence: [`claude_telemetry.rs`](../../cli/src/services/setup/claude_telemetry.rs)
- Evidence: [`command.rs`](../../cli/src/services/setup/command.rs)
- Related decision: [Remove SCE-owned Claude telemetry settings only on global consent withdrawal](2026-10-21-claude-telemetry-removal-on-global-withdrawal.md)
