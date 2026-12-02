# Decision: Setup does not configure SCE diagnostic telemetry

Date: 2026-12-02
Status: Accepted
Plan: `context/plans/remove-native-harness-otel.md`
Task: `T06`
Partially supersedes: `context/decisions/2026-10-22-setup-writes-access-answers-to-repository-config.md` (only its `telemetry.enabled` prompt and write; the `auth.mode` rules stay current)

## Context

Interactive `sce setup` asked `Share SCE diagnostic telemetry?` and saved the answer as `telemetry.enabled` in the repository `.sce/config.json`. SCE operational OpenTelemetry (the CLI's own traces and logs) is an internal diagnostic capability, not a user-facing integration, so it does not belong in the setup flow.

## Decision

Interactive setup, including `sce setup --reconfigure`, never asks about diagnostic telemetry and never reads or writes `telemetry.enabled`. `telemetry.enabled` stays an explicit config setting, `false` by default. Values already present in any config layer are preserved and keep their effect through the unchanged access-policy resolver. The setup `SCE access` report shows only the account mode.

## Rationale

Removing the question shortens setup to its integration and account choices without changing what operational telemetry does or who controls it. Not writing the key at all is the only way to guarantee setup never overrides an existing opt-in or opt-out.

## Alternatives considered

- **Keep the prompt only under `--reconfigure`** — still presents an internal capability as a setup choice.
- **Default telemetry on when the question is removed** — would silently enable telemetry and change the consent policy.

## Consequences

- New repositories have operational telemetry off unless someone sets `telemetry.enabled: true` in a config layer.
- With a saved `auth.mode` and an existing `auth.db`, setup no longer offers login just because the telemetry prompt was unanswered; the login offer depends only on the account-mode prompt or a missing `auth.db`.
- Operational export, consent and access-policy resolution, credential provisioning, health checks, legacy Claude settings cleanup, and Agent Trace are unchanged.

## References

- Plan: [`remove-native-harness-otel`](../plans/remove-native-harness-otel.md)
- Current-state context: [`setup-repo-local-config-bootstrap.md`](../sce/setup-repo-local-config-bootstrap.md)
- Current-state context: [`access-policy.md`](../cli/access-policy.md)
