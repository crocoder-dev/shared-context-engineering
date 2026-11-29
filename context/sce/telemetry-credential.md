# Telemetry credential

The CLI holds one telemetry-only OpenBao credential, issued by the Control Plane and cached in the encrypted auth DB. `sce auth login` provisions it best-effort, and managed OTLP trace and log export reads it at startup as the bearer source. There is no user-facing provisioning command or refresh loop. `sce doctor` reports read-only credential health ([Doctor health check](#doctor-health-check)).

## Components

- Client: `AuthenticatedControlPlaneClient::issue_telemetry_credential` in `cli/src/services/agent_trace_sync/control_plane.rs` posts to `/auth/telemetry/credential` with the WorkOS bearer and no body, and validates `{ token, accessor, expiresAt }` (non-empty token and accessor, future RFC3339 `expiresAt`).
- Identity: the credential is bound to the `(sub, workspace_id)` claims of the exact WorkOS access token sent with the issuance request, the same verified claims Control Plane reads into `CurrentUser` to mint the token. If that bearer has no complete identity (no `workspace_id`, or an undecodable token), issuance fails with the fixed invalid-response error and nothing is saved.
- Save-on-issue: `issue_and_save_telemetry_credential` persists only after successful issuance, so any failure leaves previously stored state intact.
- Storage: `cli/src/services/telemetry_credential_storage.rs` (`save_telemetry_credential`, `load_telemetry_credential`, `delete_telemetry_credential`) over the shared `AuthDb`; schema in [auth-db.md](auth-db.md).
- Auth login provisioning: when the effective access policy enables telemetry, every successful `sce auth login` path — fresh device authorization, valid stored credentials, and renewed stored credentials — invokes `AuthenticatedControlPlaneClient::issue_and_save_telemetry_credential` after WorkOS persistence. The deterministic `telemetry_provisioning` result reports `issued`, `unavailable`, or `disabled`; unavailable provisioning preserves WorkOS authentication success and gives text callers a fixed secret-free retry warning. When telemetry is not enabled the result is `disabled` with a fixed note naming `telemetry.enabled`, and login issues no credential and enrolls no repository (see [effective access policy](../cli/access-policy.md#enforcement)).

## Lifecycle

```mermaid
flowchart LR
    Issue[issue_telemetry_credential] --> Save[save: INSERT OR REPLACE row 1]
    Save --> Load[load: classify row 1]
    Load --> Lookup[Missing / Expired / Unusable / Valid, never mints]
    Logout[sce auth logout] --> Delete[delete row]
```

- Lookup never mints or refreshes. `load_telemetry_credential` returns a `TelemetryCredentialLookup`:
  - `Missing`: no `auth.db`, or no telemetry row.
  - `Unusable`: an empty token or accessor, a negative expiry, an identity-less (pre-`004` legacy) row, no WorkOS session, or a session identity that differs from the stored one. Legacy rows therefore require one `sce auth login`.
  - `Expired`: an owned, complete row whose expiry is not after now.
  - `Valid`: anything else.
  - The runtime and doctor map `Missing` to `not_configured`, `Expired` to `credential_expired`, and `Unusable` to `credential_unavailable`. Repository lookups and enrollment accept only `Valid`.
- Ownership: every lookup decodes the stored WorkOS session's access-token claims and returns the credential only when `(sub, workspace_id)` equals the identity stored with it. Switching user or workspace therefore makes an older credential unusable even if it was never deleted. A new device-authorization login also deletes the stored telemetry credential before saving the new WorkOS session (`replace_session_with`), so a failed re-issuance leaves no credential; if that delete fails, the new session is not saved. Renewal of the same session keeps the credential.
- Repository bindings: `telemetry_repository_bindings` maps a repository ID (the canonical `repository_identity` hash, from `agent_trace.repository_id` or the configured remote) to the `(user_id, workspace_id)` it was enrolled under. Enrollment requires a valid, session-owned credential and records that credential's identity. `sce setup`'s own install steps never enroll repositories, because they must not open the encrypted auth DB or touch the OS credential store; only its interactive login step, which is `sce auth login`, can enroll. The explicit rebinding mode (`Enroll`) currently has no production caller. A successful `sce auth login` enrolls the working-directory repository only if it is unbound (`EnrollIfUnbound`), so a login never silently moves a repository to another workspace. Bindings survive logout and rotation; they authorize nothing without a matching credential.
- Readiness source: `auth.db` is the only source of truth for whether a usable telemetry credential exists. Provisioning reports `issued` exactly when the credential was issued and persisted, then enrolls the working-directory repository; issuance or persistence failure reports `unavailable` and writes nothing. No separate readiness file exists; a legacy readiness file left in the state root by an older binary is never read, written, or removed.
- Concurrent saves are single-statement atomic replacements of one fixed row; the last complete writer wins.
- `sce auth logout` deletes the WorkOS credential and the telemetry credential, attempting both even when one fails and surfacing the first storage error. `credentials_removed` is true when either record was deleted; output fields are otherwise unchanged.
- Telemetry save/delete never touches the WorkOS `auth_credentials` row.

## Runtime use

- `managed_telemetry::RuntimeTelemetry::resolve` first checks the effective access policy ([access-policy.md](../cli/access-policy.md)). When telemetry is not `Enabled`, the result is Noop with reason `disabled_by_config` (logged at `debug`), and neither `auth.db` nor the credential store is touched. Otherwise it runs the typed lookup through the non-interactive credential-store path at CLI startup (never issuing one). A missing `auth.db` is `Missing`, so the result is Noop with reason `not_configured` (logged at `debug`) without resolving a key; an existing `auth.db` resolves its key non-interactively and is opened without migrating ([auth-db.md](auth-db.md)). If the store refuses silent access, the reason is `credential_inaccessible` (logged at `debug`, so a denied Keychain does not flood the log). `sce setup` is excluded from managed telemetry so that it never reaches the credential store. a valid unexpired `token` is used only as the `Authorization: Bearer` credential for managed OTLP trace and log export; the `accessor` is never transmitted. Absent, expired, malformed, or unavailable rows select `NoopTelemetry`. Every Noop fallback is classified (`disabled_by_config`, `not_configured`, `credential_inaccessible`, `credential_unavailable`, `credential_expired`, `lookup_timeout`, `database_error`, `path_resolution_error`, `exporter_init_failed`) and logged locally as `sce.telemetry.fallback`; failures log at `warn` (forced, so they reach the log file at the default `error` level, never stderr while `log_to_file=true`), with the redacted `TokenStorageError` text for database and path errors, and policy-disabled telemetry, a missing `auth.db` or telemetry row, an inaccessible credential store, or missing or expired credentials log at `debug`. Concurrent lookups from many hook processes are supported by the auth DB's multiprocess WAL and migration-free current-schema open ([auth-db.md](auth-db.md)). Both this lookup and the header helper's repository lookup are existing-DB reads: a missing `auth.db` yields no credential and creates no DB file or encryption key. Claude-invoked SCE hooks are admitted to this lookup and export one `sce.hook` span. Every other hook and this hidden header helper skip the lookup and stay Noop. See [cli-observability-contract.md](cli-observability-contract.md).

## Doctor health check

`sce doctor` reports managed telemetry as the last `Environment` row and as a top-level JSON `managed_telemetry` object. `managed_telemetry::inspect_health` computes it once per invocation, and it is read-only. The row and the JSON also report the effective policy for the inspected repository (see [Policy state](#policy-state)):

- It never issues a credential, contacts the Control Plane, or starts an OTLP exporter.
- It checks the effective access policy for the inspected repository root first; an unresolvable config counts as not enabled. When telemetry is not `Enabled`, it returns `DisabledByConfig { auth_db_present }` without opening `auth.db` or touching the credential store. It only checks whether `auth.db` exists (a stat), to decide on the opt-in line.
- Otherwise it runs the runtime lookup: `load_telemetry_credential` (existing DB only, `CredentialAccess::NonInteractive`) under `CREDENTIAL_LOOKUP_DEADLINE`. Errors and lookup outcomes are classified by the same `TelemetryFallbackReason` mapping the runtime uses. A missing `auth.db` returns `not_configured` before any key resolution, so a fresh install never reaches the Keychain.
- `--fix` adds no repair for it. The problem is `manual_only`, so fix mode reports one `manual` fix result. Doctor never runs `sce auth login`, changes Keychain ACLs, or recreates a key.

| Health | Text row | JSON `state` / `reason` | Problem `kind` | `next_action` |
| --- | --- | --- | --- | --- |
| Telemetry not `Enabled` by policy | `[PASS] Managed telemetry: disabled (reason: <reason>)` | `disabled_by_config` / `disabled_by_config` | none | none |
| No `auth.db`, or no telemetry row | `[PASS] Managed telemetry: enabled for this repository (not configured)` | `not_configured` / `not_configured` | none | none |
| Credential valid | `[PASS] Managed telemetry: enabled for this repository` | `healthy` / `null` | none | none |
| Store refuses silent access | `[WARN]` | `disabled` / `credential_inaccessible` | `managed_telemetry_credential_inaccessible` | `auth_login` |
| Unusable row (no WorkOS session, identity mismatch, legacy or malformed) or schema not current | `[WARN]` | `disabled` / `credential_unavailable` | `managed_telemetry_credential_unavailable` | `auth_login` |
| Credential expired | `[WARN]` | `disabled` / `credential_expired` | `managed_telemetry_credential_expired` | `auth_login` |
| Lookup deadline exceeded | `[WARN]` | `disabled` / `lookup_timeout` | `managed_telemetry_lookup_timeout` | `manual_steps` |
| Auth DB open/read failure | `[WARN]` | `disabled` / `database_error` | `managed_telemetry_database_error` | `manual_steps` |
| State path unresolvable | `[WARN]` | `disabled` / `path_resolution_error` | `managed_telemetry_path_resolution_error` | `manual_steps` |

- The JSON object has `state`, `reason`, `kind`, `severity` (`warning` or `null`), and `next_action`. A warning also appears in `problems` (category `global_state`, severity `warning`, fixability `manual_only`) with the same `next_action`. It never makes doctor `not_ready`.
- Every warning says that Claude Code hooks continue working and only telemetry export is disabled.
- When the disabled reason is `not_enabled` and `auth.db` exists (an earlier login stored credentials), the row adds one fixed line: `Managed telemetry export is off because telemetry.enabled is not true; set telemetry.enabled: true in the repository SCE config to enable it for this repository.` Other disabled reasons (an opt-out, `auth_disabled`, `invalid_config`) never show it.
- Only macOS `credential_inaccessible` recommends choosing "Always Allow" in the Keychain dialog shown by `sce auth login`. Other platforms name their store (Secret Service, Windows Credential Manager) instead. Expiry, missing credentials, timeouts, and DB or path errors never mention it.
- Output uses fixed text only. It never includes `TokenStorageError` details, Keychain error codes, keys, WorkOS tokens, or OpenBao tokens. The detailed reason stays in the local `sce.telemetry.fallback` log event that the same doctor invocation's startup lookup writes.
- Code: `cli/src/services/doctor/managed_telemetry.rs` (classification text and JSON), `cli/src/services/doctor/access.rs` (policy state and source), and `cli/src/services/managed_telemetry.rs` (`inspect_health`, `inspect_health_with`).

### Policy state

- The row label carries the effective telemetry state for the inspected repository: `Managed telemetry: enabled for this repository` or `Managed telemetry: disabled (reason: <reason>)`, with the reasons from [access-policy.md](../cli/access-policy.md). A warning row keeps the enabled label.
- Every row, healthy rows included, adds `Source: <layer>` naming the deciding layer: `repository SCE config (`.sce/config.json`)`, `global SCE config`, the `--config` or `SCE_CONFIG_FILE` file, or `default`. The deciding layer is the `telemetry.enabled` layer for an opt-out, consent, or `not_enabled`, and the `auth.mode` layer for `auth_disabled`. `invalid_config` has no source line.
- JSON adds `managed_telemetry.policy` with `state` (`enabled` / `disabled`), `reason` (or `null`), `source` (`config_file` / `default`), and `config_source` (the config layer, or `null`). The health keys above keep their meaning.

## Claude hook export

Claude telemetry is collected and exported by the SCE CLI, not by Claude Code. `sce setup` installs no native OpenTelemetry settings and no `otelHeadersHelper`, and `sce auth telemetry-headers` no longer exists (an unknown `auth` subcommand fails with empty stdout).

- The generated Claude mutation-scope hook commands carry `SCE_CLAUDE_TELEMETRY_HOOK=1`. After the unchanged mutation-scope decision is fixed, `claude_telemetry::production::production_runtime` builds a runtime for the pinned managed endpoints and the observation runs fail open.
- The credential is the repository-bound telemetry credential resolved through `auth_command::authorized_repository_credential_with` within `CREDENTIAL_LOOKUP_DEADLINE`, and it is re-resolved immediately before send. The bearer goes only on the pinned client (redirects disabled) and never into settings, state, or logs.
- Consent, authorization fingerprint, legacy-settings preflight, accounting, and failure semantics: [claude-telemetry.md](../cli/claude-telemetry.md).

## Security boundaries

- Enforced: the hook sends only for a repository enrolled under the identity that owns both the stored credential and the current WorkOS session. Telemetry from a repository enrolled under workspace B cannot be authorized with workspace A's credential.
- Endpoint pinning: the export endpoints are the pinned managed constants. No environment variable or config can redirect them, and ambient `OTEL_*` variables are ignored for export. The bearer never reaches Claude Code or any Claude setting.
- Trust boundary: the local OS account. Any process running as the user can read the auth DB key and obtain the token. The token's scope stays telemetry-only, non-renewable, 90-day; local deletion does not revoke it.
- Token and accessor never appear in errors, logs, or `Debug` output; `TelemetryCredential` and the issuance response redact them, client and storage errors use fixed messages, and auth login's best-effort provisioning warning contains no credential or raw server-response data. The bearer is never written to Claude settings or state.
- Encryption reuses the auth DB key handling described in [auth-db.md](auth-db.md).

## Legacy native Claude telemetry removal

Earlier setups wrote Claude's native OpenTelemetry `env` block and `otelHeadersHelper = "sce auth telemetry-headers"` into user-level Claude settings. Every Claude-target setup (`--claude`, `--all`, interactive Claude/All) and `sce doctor --fix` now removes those SCE-owned entries regardless of consent.

- Ownership is exact-value matching anchored on `otelHeadersHelper == "sce auth telemetry-headers"`: entries are removed only when every telemetry key present equals the value SCE wrote. The `env` block is dropped only when this removal emptied it.
- A modified SCE value, an added endpoint, header, or per-signal key beside the anchor, malformed JSON, a symlink, or a read-only file leaves the file byte-identical with a fixed line naming the path and a manual remediation. Files with no SCE entries are never rewritten. Managed settings are never written. Cleanup failure is reported as not ready and does not fail setup.
- Setup and doctor share the read-only legacy-settings preflight with the runtime gate, and both report the restart prerequisite: close every Claude process that shares the settings before resuming, because a running Claude keeps its native exporter and any token it already holds. A hook refresh or CLI upgrade alone is not a safe migration.
- Supersedes the global-withdrawal-only removal in [the earlier ADR](../decisions/2026-10-21-claude-telemetry-removal-on-global-withdrawal.md); see [the superseding ADR](../decisions/2026-11-29-claude-telemetry-sce-owned-export.md).

See also: [auth-db.md](auth-db.md), [cli-observability-contract.md](cli-observability-contract.md), [../context-map.md](../context-map.md)
