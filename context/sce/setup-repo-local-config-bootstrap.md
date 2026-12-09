# SCE setup local bootstrap

## Scope

Task `setup-repo-gate-and-local-config-bootstrap` T02, `turso-local-db-sync` T04, and `setup-bootstrap-context` T01 define the local bootstrap behavior for `sce setup`.

## Behavior

- Any successful `sce setup` run in a git-backed repository creates `.sce/config.json` when the file is absent.
- Interactive setup asks two independent post-selection confirmations. The first displays:
  ```
  Automatically sync Agent Traces?
  (Requires an SCE account. Sends Agent Traces from supported AI coding tools
  to SCE servers so they can be stored and viewed in your account.)
  ```
  The second displays:
  ```
  Record SCE involvement in Git commits?
  (Adds SCE metadata to commits created or assisted by SCE.)
  ```
  Both default to Yes, and the prompt seam carries each answer separately through setup dispatch so declining one does not change the other. Each is skipped when the repository config already holds its value (`agent_trace.auto_sync`, `policies.attribution_hooks.enabled`), unless [`--reconfigure`](#reconfigure) is passed.
- Interactive setup then resolves SCE access choices in dispatch, after those two confirmations and before any file write:
  - `SCE account mode for this repository` (`Select`; cursor on `optional`). It is skipped when the repository `.sce/config.json` already holds `auth.mode` (unless `--reconfigure`), or when that file is invalid.
  - `Log in to SCE now?` (`Confirm`; default Yes). It is offered only when the prospective mode is `optional`, no global or explicit layer enforces `mandatory`, and either the account-mode prompt was asked in this run or no `auth.db` file exists.
  - A global or explicit (`--config` / `SCE_CONFIG_FILE`) `auth.mode: disabled` skips both prompts. Repository values are setup's saved answers, not locks: a repository `disabled` or `mandatory` only suppresses or defaults its own prompt. A global value no longer suppresses a prompt. Cancelling any prompt is the standard setup cancellation.
  - Inputs are read without credential access: the resolved access policy, the repository `.sce/config.json`, and the presence of the `auth.db` file.
  - The answers are carried on the dispatch result (`auth_mode` and a `SetupLoginIntent` of `NotOffered | Declined | Requested`). Only answers given in this run are carried; a prompt suppressed by a persisted value carries `None`. The login intent feeds the [setup login step](#setup-login).
  - The answers are saved to the repository `.sce/config.json` before any other setup write (see [Repository access preferences](#repository-access-preferences)).
  - Non-interactive, hooks-only, and context-only setup never read these inputs or prompt.
- Setup never asks about telemetry, including under `--reconfigure`, and never reads or writes the legacy `telemetry` config key. Setup writes preserve a `telemetry` section already present in a config file; SCE ignores its value (see [config precedence contract](../cli/config-precedence-contract.md)).

### Reconfigure

`sce setup --reconfigure` is interactive setup that asks every persisted answer again: auto-sync, attribution, and account mode. Each prompt's default is the repository file's saved value (falling back to the first-run default), so a saved repository `disabled` puts the account-mode cursor on `disabled`. The global/explicit `disabled` lock and the invalid-repository-file gate still skip the access prompts. New answers go through the same writers as a first run.

- It must be used alone (apart from `--workflow`). Combining it with a target flag, `--non-interactive`, `--hooks`, `--repo`, or `--bootstrap-context` fails request validation with `Option '--reconfigure' cannot be used with '<flag>'. Try: run 'sce setup --reconfigure' alone to change saved setup answers interactively.`
- A repository `mandatory` that `--reconfigure` changes to `optional` gets the login offer, because only a global or explicit `mandatory` suppresses it.
- A plain interactive run where a saved answer skipped a prompt adds `- Run 'sce setup --reconfigure' to change saved setup answers.` to the `SCE access` section.
- The bootstrap writes the canonical JSON payload with the versioned schema declaration and explicit opt-ins for both setup-controlled behaviors: `{"$schema": "https://sce.crocoder.dev/v<version>/config.json", "agent_trace": {"auto_sync": true}, "policies": {"attribution_hooks": {"enabled": true}}}` (where `<version>` is the CLI release version, with a trailing newline).
- If `.sce/config.json` already exists, the bootstrap step returns `Ok(())` immediately and leaves the file untouched — no merge, no reformat, no overwrite. A later interactive target-install write may merge the two answered behavior values, while non-interactive setup leaves existing behavior keys and omissions unchanged.
- The parent `.sce/` directory is created via `fs::create_dir_all` if missing.
- The setup flow also bootstraps the canonical local DB through `LocalDbLifecycle::setup` and the Agent Trace DB through `AgentTraceDbLifecycle::setup`; both use the shared `TursoDb<M: DbSpec>` adapter.
- After both repository preflights (`ensure_git_repository` and the effective named-remote URL check), setup consumes the shared resolver's degraded result for an invalid default-discovered repo-local `.sce/config.json`; the file remains untouched and the run continues through prompts, context baseline bootstrap, lifecycle providers, hooks, and target assets. An absent config continues through the normal bootstrap path, while explicit config selections remain fatal.
- Between the Git-repo gate and the named-remote check, normal setup modes (not context-only) plan a `$schema`-only upgrade of the canonical repository `.sce/config.json` and, when its path resolves, the default global config (`cli/src/services/setup/schema_upgrade.rs`). An explicit `--config` / `SCE_CONFIG_FILE` file is never planned, and a missing file is never created. The named-remote check resolves `agent_trace.repository_remote` through a read overlay that serves each validated older-series candidate, so a stale but otherwise valid local file selects its configured remote. The planned upgrades are committed only after that check passes, so a failed Git or remote preflight writes nothing. Dispatch, access prompts and the access gate, the access writer, lifecycle bootstrap, and target persistence all read the committed files. Each file is upgraded or skipped independently: an invalid candidate leaves its file byte-identical and degraded as before, without blocking the other file. See [the setup schema upgrade decision](../decisions/2026-11-10-setup-upgrades-config-schema-declarations.md).
- Setup reports these outcomes in a `Config schema:` section, which is the first section of the setup output and also comes before the cancellation text when a prompt is cancelled. It lists one line for each upgraded or skipped canonical file and is omitted when every file is missing, has no declaration, or already declares the current series. An upgrade prints `upgraded '<path>' from v<from> to v<current>`. A skipped file prints `left '<path>' unchanged; <reason>`, where the reason is one of: a newer series (upgrade the SCE CLI); a non-canonical `$schema` (set it to the current URL); an invalid candidate (the validation errors, then fix the fields and rerun `sce setup`); a symlink-managed file (update the file's source directly); a concurrent modification (rerun `sce setup`); or an I/O failure. Skips never fail setup; the exit code stays successful.
- `scripts/test-setup-schema-upgrade.sh` (root flake check `setup-schema-upgrade`) proves this contract end to end against a built `sce` with isolated `HOME`/XDG directories. It checks that `version`, `config validate`, `config show`, `doctor`, and `doctor --fix` leave older, newer, and foreign declarations byte-identical. It also covers setup's `$schema`-only upgrade of both canonical files, idempotency, an invalid local file next to an upgradable global file, the no-downgrade rule for newer declarations, and refusal of a symlinked global file.
- Config/DB bootstrap runs after those preflights and after context baseline bootstrap, before config/hooks dispatch, so it applies to all normal setup modes: config-only, hooks-only, combined, and interactive. If the repo-local config is invalid, target and optional-workflow persistence is skipped rather than rewriting it.

## Repository access preferences

Setup saves `auth.mode` only to the repository's committed `<repository root>/.sce/config.json`, so the answer applies only to that repository ([ADR](../decisions/2026-10-22-setup-writes-access-answers-to-repository-config.md)). It never writes it to the global user config or an explicit config file, never writes the legacy `telemetry` key to any layer, and it does not migrate access values that earlier setup runs left in the global config; those stay in effect. This applies to interactive runs only; non-interactive, hooks-only, and context-only runs never write access keys and print no `SCE access` section.

- **Order:** the write runs right after dispatch and before `bootstrap_context_baseline`, so it is setup's first write after any `$schema` upgrade. Cancelling a prompt writes nothing beyond the `$schema` upgrades already committed after the preflights.
- **Writer:** `persist_repository_access_preferences` (`cli/src/services/setup/access_preferences.rs`). It writes the explicit `auth.mode` answer only, preserves unrelated keys (including any `telemetry` section), validates the result with `parse_file_config`, and skips the write when the value is already current or no account mode was answered. A missing file starts from the repo-local bootstrap payload. The write is a sibling temp file plus a rename, keeping the existing mode. It is refused when the file's bytes changed after the first read. When a write is needed and the path is a symlink (valid or dangling, detected with `fs::symlink_metadata`), the writer refuses with `SymlinkManaged` and leaves the link and its target unchanged, because a rename would replace the link. A symlinked file whose values are already current is still a no-op. Setup's only global write is the `$schema` upgrade in [Behavior](#behavior).
- **Invalid repository config:** when the file is already invalid at read time, the access prompts are skipped and nothing is written; the file stays byte-identical.
- **Write failure** (unwritable, became invalid, or concurrently modified): setup exits with a runtime error (`SCE-ERR-RUNTIME`) before the target install, with no other repository file changed. The error is three fixed lines: `Failed to save SCE access preferences to the repository SCE config '<path>'.`, then the writer's `Repository SCE config '<path>' ...` error, then `No repository files were changed. Run 'sce config validate' to check the file, then rerun 'sce setup'.` For a symlink-managed file, the writer's error says SCE cannot modify it and to update its source directly, and the last line is `No repository files were changed. Rerun 'sce setup' after updating the config source.`
- **Report:** after the target install, setup re-resolves the policy for the repository root and prints an `SCE access:` section after the install section and the [retired native Claude telemetry](#retired-native-claude-telemetry) reconciliation line, when one is printed:
  ```
  SCE access:
  - auth.mode: <mode> (saved to repository SCE config '<path>'; applies only to this repository)
  - effective auth.mode: <mode> (source: <source>[, config_source: <config_source>])
  ```
  - When nothing was written, the saved line is replaced by `- saved access preferences: unchanged (repository SCE config '<path>')`.
  - The source wording matches `sce config show`, and the effective line comes from re-resolution.
  - When a global or explicit file locks auth to `disabled`, the section adds the first line of the matching `auth.disabled_by_config` message, which names that file.
  - When the effective mode is `disabled` and an `auth.db` file exists, it adds `- SCE login: stored SCE credentials remain on this machine; run 'sce auth logout' to remove them.`
  - When a saved answer suppressed a prompt in this run, it ends with the [`--reconfigure`](#reconfigure) hint line.

## Setup login

Interactive setup runs login after the `SCE access` section. Every accepted setup run reconciles [retired native Claude telemetry settings](#retired-native-claude-telemetry) before the `SCE access` section and login, whatever the target, so a failed mandatory login cannot skip it. Login never runs for non-interactive, hooks-only, or context-only setup; non-interactive and target-flag runs print a [login reminder](#non-interactive-login-reminder) instead. The login action is decided by `setup_login_action` (`cli/src/services/setup/command.rs`) from the same re-resolved effective policy the `SCE access` section reports, plus the dispatch's `SetupLoginIntent`, not from the prompt answer alone:

| Effective `auth.mode` | Login intent | Action |
|---|---|---|
| `disabled` | any | Skipped. No `auth.db` or credential-store access. |
| `mandatory` | any | Login is required. |
| `optional` | `Requested` | Login runs. |
| `optional` | `Declined` / `NotOffered` | Skipped. |

- **Login path:** the step calls `auth_command::run_login_in(<repository root>, text)`, the same flow as `sce auth login` from that directory. Stored credentials are renewed when possible, with the device flow as the fallback. Login manages WorkOS credentials only.
- **Output:** a section after `SCE access:` with one fixed outcome. No token or credential value is printed.
  - effective `disabled`: `SCE login: skipped; SCE authentication is disabled by config.`
  - declined: `SCE login: skipped; run 'sce auth login' to log in.`
  - not offered (an existing `auth.db` and no account-mode prompt asked this run): `SCE login: not requested; run 'sce auth login' to log in or refresh credentials.`
  - success: the `sce auth login` text report.
  - optional failure: `SCE login: failed: <fixed UserError message>`, then `Run 'sce auth login' to retry.` Setup still succeeds. An uncatalogued login failure renders the `UnexpectedFailure` message.
- **Mandatory failure:** setup exits with `UserError::SetupLoginRequired` (`auth.setup_login_required`, `SCE-ERR-RUNTIME`, exit code 4) and keeps the login error as the source. The fixed message says local setup completed and tells the user to run `sce auth login`, then rerun `sce setup`. Installed assets and saved answers are not rolled back.

### Non-interactive login reminder

Non-interactive and target-flag setup (`sce setup --opencode|--claude|--pi|--codex|--all`, with or without `--non-interactive`) resolves the effective access policy for the setup repository root after the target install. When the effective `auth.mode` is `mandatory`, from any layer, it adds the fixed section `SCE login: required by auth.mode: mandatory for this repository; run 'sce auth login' if you are not logged in.` after the target install and native Claude telemetry reconciliation. The reminder only reads config. It never opens `auth.db` or the OS credential store and never checks for a stored login, so it prints whenever the mode is `mandatory`. It never changes the exit code, and a failed policy resolution prints nothing. Other modes, interactive runs (which use the login step above), and hooks-only and context-only runs print no reminder.

## Retired native Claude telemetry

SCE does not configure Claude Code's native OpenTelemetry export. `sce setup` never installs native telemetry settings ([ADR](../decisions/2026-12-02-retire-native-claude-telemetry-setup.md)). Earlier SCE versions wrote `otelHeadersHelper` set to `sce auth telemetry-headers` and an `env` block of `OTEL_*` / `CLAUDE_CODE_*` entries into Claude's user-level `settings.json` (`$CLAUDE_CONFIG_DIR/settings.json`, else `~/.claude/settings.json`). Setup keeps a cleanup step for those settings so that upgraded machines lose them.

- **Reconciliation:** every accepted setup invocation runs `reconcile_retired_claude_telemetry` (`cli/src/services/setup/claude_telemetry.rs`). An accepted invocation is a non-cancelled, target-configuring run (`SetupDispatch::Proceed`), interactive or non-interactive, for any target. It runs after the target install and before the `SCE access` section and the setup login step, so a failed login cannot skip it. `--hooks`-only, `--bootstrap-context`, and cancelled runs do not reconcile.
- **Ownership:** exact-value matching anchored on `otelHeadersHelper == "sce auth telemetry-headers"`. Setup removes entries only when every native telemetry key present equals the value SCE wrote. The endpoint and protocol it compares against are frozen historical constants in `cli/src/services/setup/config_merge.rs` (`LEGACY_CLAUDE_OTLP_ENDPOINT`, `LEGACY_CLAUDE_OTLP_PROTOCOL`). Setup then removes the helper and the matching `env` entries, and drops `env` only when this removal emptied it. Unrelated keys and the file mode are kept.
- **Preservation:** a modified SCE value, an added endpoint, header, or per-signal key beside the anchor, the SCE endpoint without the helper, malformed JSON, a symlink, a read-only file, or a concurrent change leaves the file byte-identical. Setup prints a `Claude telemetry:` line that names the path, asks for manual removal, and states that SCE no longer configures native Claude telemetry. Cleanup failure does not fail setup.
- **No-op cases:** a missing file is never created. Files with no SCE-owned entries, user-owned helpers, and already-clean files are not rewritten, and setup prints no Claude telemetry line for them. Repeated setup is byte-idempotent.
- **Isolation:** reconciliation never opens `auth.db` or the credential store, never runs login, and makes no network request. Managed Claude settings are never written; when they also configure telemetry, a note line says so. Setup never changes native telemetry settings that SCE did not write.
- **Stale helper calls:** settings that still call `sce auth telemetry-headers` receive a parse failure. The call exits `2` with an `SCE-ERR-PARSE` stderr diagnostic that asks the user to remove the `otelHeadersHelper` setting, and stdout stays empty. Unlike other unknown `auth` subcommands, it does not fall back to help text with exit `0`. The rejection lives in `cli/src/services/parse/command_runtime.rs`. The call never opens `auth.db` or touches the credential store.

## Context baseline bootstrap

- `sce setup --bootstrap-context` is a non-interactive context-only mode and must be used alone (no target, hooks, non-interactive, or `--repo` flags).
- Context-only setup ensures both repository preflights, then creates the baseline durable-context tree and exits without lifecycle providers, integration installs, or prompts; invalid default-discovered repo-local config remains untouched.
- Every normal successful setup path also calls the same additive context bootstrap after both repository preflights, before lifecycle/config install work.
- Baseline paths: `context/overview.md`, `context/architecture.md`, `context/patterns.md`, `context/glossary.md`, `context/context-map.md`, `context/plans/`, `context/handovers/`, `context/decisions/`, `context/tmp/`, and `context/tmp/.gitignore`.
- Create-if-missing only: existing files and directory contents are left untouched; missing individual paths are restored even when `context/` already exists.
- New Markdown files use neutral headings/placeholders; `context-map.md` links baseline entry points without inventing repository details; `context/tmp/.gitignore` ignores scratch content while retaining itself (`*\n!.gitignore\n`).
- Deterministic success messaging includes `Context baseline ensured.`

## Post-install integration target persistence

After config asset installation succeeds for a non-interactive target (`--opencode`, `--claude`, `--pi`, `--codex`, or `--all`), setup persists the selected target(s) into `.sce/config.json` under `integrations.target`:

- `--opencode` records `["opencode"]`.
- `--claude` adds `"claude"` to an existing array (e.g. `["opencode"]` → `["opencode", "claude"]`).
- `--pi` adds `"pi"` the same way.
- `--codex` adds `"codex"` the same way.
- `--all` records `["opencode", "claude", "pi", "codex"]` atomically. (`--both` was removed when `--all` was introduced.)
- Repeated runs are idempotent — existing targets are deduplicated; previously unrelated config keys (`$schema`, `log_level`, etc.) are preserved.
- If the config file does not exist, it is bootstrapped first, then the targets are written.
- `--hooks` only setup does not modify `integrations.target`.

## Optional-workflow selection persistence

The same write also records the run's resolved optional-workflow selection under `integrations.optional_workflows`:

- Precedence: an interactively answered multi-select is the exact selection for the run; otherwise a supplied `--workflow <slug>` list (repeatable) is; when neither is present the persisted `integrations.optional_workflows` is read back and reused, so a repeat `sce setup --claude --non-interactive` never silently uninstalls a previously selected optional workflow. The prompt's pre-checked rows come from the same persisted value (or from `--workflow` when it was supplied), so accepting the prompt unchanged records what a rerun would have kept.
- The resolved selection filters what is installed, and catalog-derived pruning (see [setup-no-backup-policy-seam.md](setup-no-backup-policy-seam.md)) removes an unselected optional workflow's command file and skill directory left behind by an earlier run, so deselection is effective on both a first-time install and a later reinstall.
- A run that resolves to an empty selection records `[]`. Deselecting is therefore expressed by installing without that slug, not by a separate uninstall step.
- The persisted set is repository-wide, not per target: a `--all` run records one selection covering `.opencode/`, `.claude/`, and `.pi/`.
- Unknown slugs are rejected during request resolution, before any file or config write.

## Interactive behavior persistence

- The two interactive confirmations are persisted with the successful target-install write at `agent_trace.auto_sync` and `policies.attribution_hooks.enabled`. Enter accepts each Yes default; an explicit No changes only its corresponding value.
- Non-interactive setup supplies no behavior selections. A newly created config therefore retains both explicit `true` bootstrap values, while an existing config's explicit values and omitted keys remain untouched.
- The write preserves unrelated top-level and nested behavior keys, existing integration merge behavior, pretty JSON formatting, and the trailing newline. Invalid default-discovered repo-local config remains byte-preserved and skips this persistence, as it does for integration selections.
- These setup values only configure the existing runtime gates: auto-sync remains a config-file-only post-commit launch choice, and attribution retains its environment/config precedence, `SCE_DISABLED` handling, overlap evidence requirement, and canonical trailer behavior.

## Implementation

- `cli/src/services/setup/mod.rs` exports `bootstrap_repo_local_config(repository_root: &Path) -> Result<()>`, `bootstrap_context_baseline(repository_root: &Path) -> Result<String>`, and `persist_integration_targets(...) -> Result<()>`, which writes integration selections and, when supplied by interactive setup, the two behavior values. `run_setup_for_mode` resolves the selection (the selection handed to it, else the persisted value read through the exported `persisted_optional_workflows`, which parses the repo-local file via `parse_file_config`) before installing and persisting it. `cli/src/services/setup/command.rs` resolves the repository root before any prompt so it can seed the interactive prompt from that persisted value, and passes the prompted selection and behavior values — when the run was interactive — to `run_setup_for_mode` ahead of the request's `--workflow` list.
- `cli/src/services/local_db/lifecycle.rs` implements `LocalDbLifecycle::setup()` for local DB initialization.
- `cli/src/services/agent_trace_db/lifecycle.rs` implements `AgentTraceDbLifecycle::setup()` for Agent Trace DB initialization.
- Repo-local config bootstrap uses `RepoPaths::sce_config_file()` and `RepoPaths::sce_dir()`; context baseline bootstrap uses the shared context accessors including `RepoPaths::context_tmp_gitignore_file()`.
- The canonical payload constant is `REPO_LOCAL_CONFIG_BOOTSTRAP_PAYLOAD`.
- `cli/src/services/setup/command.rs` resolves the effective `agent_trace.repository_remote` and runs both repository preflights before `bootstrap_context_baseline`; `resolve_setup_repository_with` plans canonical `$schema` upgrades after the Git-repo gate, serves their candidates to the named-remote resolution, and commits them after the remote check; default-discovered invalid config is handled by the shared resolver and is not rewritten. Context-only requests return after the baseline. Normal modes then derive a repo-root-scoped `AppContext` and aggregate lifecycle providers in config → local_db → auth_db → agent_trace_db → hooks order; `ConfigLifecycle::setup()` calls `bootstrap_repo_local_config(...)`, `LocalDbLifecycle::setup()` initializes the local DB, `AuthDbLifecycle::setup()` initializes the auth DB, and `AgentTraceDbLifecycle::setup()` initializes the Agent Trace DB.

## Relationship to other setup contracts

- The Git-repo gate (`ensure_git_repository`) and effective named-remote URL preflight remain the preconditions for every setup write path, including context-only bootstrap. The gate classifies only an explicit Git `not a git repository` result and an actually missing/empty named-remote URL as typed user errors; Git/process/configuration and remote-lookup execution failures remain runtime errors with technical sources preserved.
- Default-discovered invalid repo-local config is degradable and never rewritten; explicit `--config` / `SCE_CONFIG_FILE` selections remain fatal, while absent local config remains create-if-missing.
- Context baseline bootstrap is independent of config/DB/hooks install and runs before those steps on normal setup paths.
- Local bootstrap (repo config + local DB init) is independent of config install and hook install; it runs before both after context baseline bootstrap.
- The bootstrap payload matches the `$schema` declaration accepted by startup config loading and the Pkl-authored JSON Schema embedded from Cargo `OUT_DIR`; its explicit `agent_trace.auto_sync: true` and `policies.attribution_hooks.enabled: true` values are distinct from the runtime resolver fallbacks for omitted values.

See also [the degraded discovered-config boundary decision](../decisions/2026-09-04-setup-storage-degrade-invalid-discovered-config.md) and the superseded [fail-closed boundary decision](../decisions/2026-08-26-setup-storage-fail-closed-on-invalid-config.md).
