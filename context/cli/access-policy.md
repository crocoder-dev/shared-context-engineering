# Effective Access Policy

## Scope

This file describes how the CLI turns the per-layer `auth.mode` config values into one effective access policy (`ResolvedAccessPolicy`). Key syntax and schema validation are in [config precedence contract](config-precedence-contract.md). The precedence model is recorded in [ADR: consent-gated access policy precedence](../decisions/2026-10-20-consent-gated-access-policy-precedence.md); its telemetry rules are superseded by [ADR: remove CLI managed telemetry](../decisions/2026-12-09-remove-cli-managed-telemetry.md). The legacy `telemetry` config key is accepted and ignored; it does not take part in the access policy.

Status: the resolver computes and exposes the policy, and `sce config show` / `validate` report it (see [Reporting](#reporting)). `sce doctor`'s login and auto-sync health, `sce auth login` / `whoami`, `sce sync`, post-commit auto-sync, and the Claude `SessionStart` login notice enforce the policy (see [Enforcement](#enforcement)). Interactive `sce setup` is the writer for the repository layer's `auth.mode` (see [Setup](#setup)).

## Terms

- **Auth mode** (`AuthMode`): `disabled | optional | mandatory`. Omitted means `optional`.
- **Policy layer** (`PolicyLayer`): how a config file is classified for access policy.
  - **User layer:** the `DefaultDiscoveredGlobal` file.
  - **Repository layer:** the `DefaultDiscoveredLocal` file, `.sce/config.json` at the enclosing Git worktree root (see [Repository discovery](#repository-discovery)).
  - **Explicit layer:** the single file selected with `--config` (`Flag`) or `SCE_CONFIG_FILE` (`Env`). It is loaded in addition to the discovered files, never instead of them.
  - `auth.mode` has no environment-variable or CLI-flag layer of its own.
- **Effective access policy** (`ResolvedAccessPolicy`), with these fields:
  - `auth_mode`: the effective mode, with the deciding layer as its source.
  - `background_cloud_allowed`.
- **Degraded:** at least one default-discovered file was skipped as invalid.
- **Setup repository access preferences** (`AccessPreferences`, read by `read_repository_access_preferences`): the `auth.mode` value in the repository `.sce/config.json` that interactive setup reads to suppress its account-mode prompt and writes from a new answer. Read as `Missing`, `Valid { auth_mode }` (an absent key means not asked yet), or `Invalid`. Setup does not read or write the legacy `telemetry` key. See [Setup](#setup).

## Repository discovery

`resolve_config_paths` locates the repository layer at `enclosing_repository_root_with(cwd, path_exists)` (`cli/src/services/default_paths.rs`): the nearest ancestor of the working directory, inclusive, that contains a `.git` entry (directory or file). That is the worktree root for ordinary repositories, linked worktrees, and submodules; in a nested repository it is the innermost repository. Outside a Git repository it falls back to the working directory. The walk only probes the filesystem, so no Git subprocess runs on hook paths. `GIT_DIR` / `GIT_WORK_TREE` are not consulted.

Every consumer goes through this one resolver, so running from the repository root or any subdirectory yields the same effective policy: startup, `sce auth login` / `whoami`, `sce sync`, post-commit auto-sync, `sce doctor`, and `sce config show` / `validate`.

## Explicit config files

`--config` / `SCE_CONFIG_FILE` select one explicit file. The loaded paths are, in order: the global file (if present), the repository file (if present), then the explicit file.

- **Ordinary keys** (logging, Agent Trace, `policies`, `integrations`, `workos_client_id`, `control_plane_base_url`) come only from the explicit file, as before. The discovered files contribute nothing to them.
- **Access-policy key** (`auth.mode`) is read from every loaded layer. The explicit layer can add a restriction, but cannot lift a global or repository restriction.
- An invalid explicit file stays fatal. An invalid discovered file is skipped and degrades the policy exactly as without an explicit file, so an unreadable global restriction can never be bypassed by `--config`.

## Resolution

`resolve_runtime_config_with` records each parsed layer's `auth_mode` into a user, repository, or explicit `AccessPolicyLayer` during the merge loop. It then calls the pure `resolve_access_policy(user, repository, explicit, degraded)` (`cli/src/services/config/resolver.rs`).

- **Auth mode:** the most restrictive layer wins (`disabled > mandatory > optional`).
  - The source is the deciding layer. Layers are compared in the order user, repository, explicit; on a tie the later layer is the source.
  - When no layer sets it, the result is `optional` with `source: default`.
- **`background_cloud_allowed`:** `!auth_disabled && !degraded`.
- **Helpers:**
  - `auth_allowed()` is true when the mode is not `disabled`.
  - `auto_sync_allowed(configured)` is `configured && background_cloud_allowed`.
  - `auth_disabled_config_file()` returns the `AuthPolicyConfigFile` of the deciding layer when the mode is `disabled`, otherwise `None`. Every `auth.disabled_by_config` rejection uses it.
- **Explicit config files:** an invalid explicit config file stays fatal, so it never produces a degraded policy.

### Precedence examples

| Global | Repository | Explicit | Effective |
|---|---|---|---|
| `auth.mode: disabled` | absent | `auth.mode: optional` | auth `disabled` (source global), no background cloud |
| `auth.mode: optional` | `auth.mode: disabled` | `auth.mode: mandatory` | auth `disabled` (source repository) |
| absent | absent | `auth.mode: mandatory` | auth `mandatory` (source explicit) |
| absent | `auth.mode: mandatory` | absent | auth `mandatory` (source repository) |
| invalid | absent | `auth.mode: optional` | auth `optional`, no background cloud |

## Contradiction warnings

The resolver appends these fixed strings to `validation_warnings`, after the bash-policy redundancy warnings, in this order:

1. `agent_trace.auto_sync` resolves `true` while the effective auth is `disabled`:
   `agent_trace.auto_sync is true but auth.mode resolves to disabled; post-commit auto-sync is skipped.`
2. Repository `mandatory` while the user or explicit layer is `disabled`:
   `auth.mode is mandatory in the repository config but disabled in the user config; auth.mode resolves to disabled.`
3. Explicit `auth.mode` less restrictive than the effective mode:
   `auth.mode in the explicitly selected config is less restrictive than the global or repository config; the most restrictive auth.mode applies.`
4. Degraded:
   `A discovered config file was skipped as invalid; background cloud operations are disabled.`

Each string is a `WARNING_*` constant in `resolver.rs`. The skipped file's own error still appears in `validation_errors`. A legacy `telemetry` value never produces a warning.

## Reporting

`sce config show` reports the policy (`cli/src/services/config/render.rs`).

- **Text:** one line directly after `agent_trace.auto_sync` and before `policies.*`: `- auth.mode: <mode> (source: …[, config_source: …])` (the effective mode and its deciding layer).
- **JSON:** `result.resolved.auth.mode` uses the usual `{value, source, config_source}` shape.
- **Warnings:** the contradiction warnings appear in `show` warnings after any `Skipped invalid config: …` entries. In `validate` they appear in `warnings` / `Validation warnings`. `validate` adds no policy fields.

## Setup

Interactive `sce setup` saves its account-mode answer only to the repository `.sce/config.json` (the repository layer), before the target install, so it applies only to that repository. It never writes it to the user or explicit layers ([ADR](../decisions/2026-10-22-setup-writes-access-answers-to-repository-config.md)). Setup never asks about or writes the legacy `telemetry` key in any layer, including under `--reconfigure`, and preserves an existing value. Setup does not change this resolver's precedence: after the install it re-resolves the policy and reports the effective state, so a leftover global `mandatory` still applies. Repository values are setup's saved answers, not locks: a saved repository value suppresses its prompt on reruns and changes through `sce setup --reconfigure`, which shows it as the default. Only a global or explicit `auth.mode: disabled` skips the access prompts, and only a global or explicit `mandatory` suppresses the login offer. The write, its failure handling, and the `SCE access` report are described in [setup local bootstrap: repository access preferences](../sce/setup-repo-local-config-bootstrap.md#repository-access-preferences).

Setup then enforces the re-resolved mode with a login step: it never logs in under effective `disabled`, logs in under `optional` only when the user accepted the login offer, and always logs in under `mandatory`. A failed mandatory login exits with `auth.setup_login_required`. See [setup login](../sce/setup-repo-local-config-bootstrap.md#setup-login). Non-interactive and target-flag setup never log in. Under effective `mandatory` they print a fixed `SCE login: required by auth.mode: mandatory ...` reminder without touching `auth.db` or the credential store, and still exit 0. See [non-interactive login reminder](../sce/setup-repo-local-config-bootstrap.md#non-interactive-login-reminder).

## Exposure

`ResolvedAuthRuntimeConfig`, `ResolvedHookRuntimeConfig`, and `ResolvedObservabilityRuntimeConfig` each carry `access_policy`, cloned from the same resolution that produced the rest of the projection. No consumer resolves config a second time to get the policy.

## Enforcement

- **`sce doctor` SCE login row:** under effective `mandatory`, doctor confirms the saved WorkOS session non-interactively with a deadline and without creating or migrating `auth.db`. A current access token counts as logged in. An expired one is refreshed against WorkOS (the only case where doctor makes a network request) and the refreshed tokens are saved. A rejected refresh fails, and its problem summary names the WorkOS reason. WorkOS unreachable keeps the session logged in for 24h after its last confirmation. Unreadable storage, outdated schema, lookup failures, and WorkOS unreachable past the grace report `unavailable` with a warning and a reason instead of claiming logout. A missing login is a blocking `[FAIL] SCE login` that names the deciding config file, with the fix `Run 'sce auth login'.`. Other modes skip the lookup. Local SCE features are never blocked. See [doctor human text: SCE login row](../sce/doctor-human-text-contract.md#sce-login-row).
- **Claude session login notice:** the Claude-only `sce-info` hooks module (`config/lib/sce-info/hooks/register.ts`) owns it. On an interactive `session.start`, after Claude's own start step, it first probes `sce --version` (5 s timeout); when that cannot start, it logs the install guidance described in [patterns](../patterns.md) and skips doctor. Otherwise it runs `sce doctor --format json` in the session's working directory. When `sce_login.state` is `not_logged_in` (effective `mandatory` without a saved usable or renewable WorkOS session), it writes the single transcript line `Login required for this repository. Run 'sce auth login'.` through `$.ui.log`. A doctor command that cannot run, unparseable output, any other login state, or a non-interactive session shows nothing. The notice never fails or blocks the session. `sce hooks claude-observation` emits no notice. OpenCode, Pi, and Codex sessions get no notice.
- **Retired `sce auth telemetry-headers`:** the former `otelHeadersHelper` command does not exist and resolves no policy. A stale call fails at argument parsing with no credential lookup. See [setup: retired native Claude telemetry](../sce/setup-repo-local-config-bootstrap.md#retired-native-claude-telemetry).
- **`sce setup` native Claude telemetry:** setup never installs native Claude telemetry, so the effective policy does not gate any Claude settings write. Every accepted setup run reconciles SCE-owned legacy Claude settings without resolving the policy ([ADR](../decisions/2026-12-02-retire-native-claude-telemetry-setup.md)). See [setup: retired native Claude telemetry](../sce/setup-repo-local-config-bootstrap.md#retired-native-claude-telemetry).
- **`sce auth login` / `sce auth whoami`:** both resolve the policy from the working directory through `resolve_auth_runtime_config` and check `auth_allowed()` before any `token_storage` call. A resolution failure is a command error.
  - Under `disabled`, both fail with `UserError::AuthDisabledByConfig` (key `auth.disabled_by_config`, runtime class, exit code 4) before `auth.db` or the credential store is touched. The fixed message names `auth.mode: disabled` and the config file of the deciding layer: the global SCE config, the repository `.sce/config.json`, the `--config` file, or the `SCE_CONFIG_FILE` file (`AuthPolicyConfigFile`). It tells the user to set `auth.mode` to `optional` or `mandatory` there.
  - Under `mandatory`, `whoami` without stored credentials fails with `auth.not_authenticated`. Under `optional`, it renders the unauthenticated success report as before.
- **`sce auth logout`:** performs no policy check in any mode, so it still deletes the stored WorkOS credentials under `disabled`.
- **`sce sync`:** resolves the policy from the repository root before it resolves Agent Trace storage or builds the control-plane client. Under `disabled` it fails with `auth.disabled_by_config` (same message and deciding-file naming as login), so `auth.db` and the credential store are never reached. `optional` and `mandatory` keep the existing behavior. See [sync command: error classification](sync-command.md#error-classification).
- **Post-commit auto-sync:** the hook launches `sce sync` only when `auto_sync_allowed(agent_trace.auto_sync)` holds, so auth `disabled` or a degraded config suppresses the launch. A suppressed launch is silent apart from a `debug` log, and the hook still succeeds. See [automatic Agent Trace synchronization](agent-trace-auto-sync.md#trigger-boundary).
- **`sce doctor` auto-sync row:** `post_commit_auto_sync.enabled` is the effective value (`auto_sync_allowed` of the configured value). When the policy suppresses auto-sync, the row reports state `disabled`. `source` / `config_source` still describe `agent_trace.auto_sync`.
