# CLI Config Precedence Contract

## Scope

This contract documents the implemented `sce config` command behavior, runtime resolver, renderer, and canonical Pkl-authored `sce/config.json` schema. The schema is emitted to payload-relative `config/schema/sce-config.schema.json` under Cargo `OUT_DIR` or packaging fallbacks and embedded by `cli/src/services/config/schema.rs` as `SCE_CONFIG_SCHEMA_JSON`; no generated schema is committed.

The current implementation resolves flat logging keys and Agent Trace runtime keys with deterministic precedence and source metadata, exposes resolved-value inspection through `sce config show`, and keeps `sce config validate` focused on validation status plus errors/warnings. File logging is explicitly controlled by the config-file/default `log_to_file` boolean, which defaults to `true`; `log_to_file` and `log_dir` resolve independently, with omitted `log_dir` falling back to the default location. Threshold, format, directory, and `log_file_retention_limit` values are consumed by runtime logging; the concrete logger uses the retention value for primary and v2 creation-triggered cleanup. The config-file-only `agent_trace.auto_sync` value is consumed by the post-commit trigger boundary and by doctor readiness reporting: omitted values resolve to `false`, while `sce setup` writes explicit behavior values for interactive selections and explicit `true` bootstrap defaults for a newly created repo-local config; non-interactive setup does not add omitted behavior keys to an existing config and explicit `false` remains the opt-out.

## Command surface

- `sce config show [--config <path>] [--log-level <error|warn|info|debug>] [--format <text|json>]`
- `sce config validate [--config <path>] [--log-level <error|warn|info|debug>] [--format <text|json>]`
- bare `sce config` returns the same help payload as `sce config --help`
- `sce config --help`
- Help text for `sce config`, `sce config show`, and `sce config validate` frames the command family as the operator entrypoint for config inspection and validation; `show` covers resolved runtime values with provenance, `validate` covers pass/fail plus validation issues and warnings, and bare `sce config` is help-first rather than defaulting to `show`.

## Resolution precedence

Resolved runtime values follow this deterministic order:

1. flag values (`--log-level`)
2. environment values (`SCE_LOG_LEVEL`)
3. config file values (`log_level`)
4. defaults (`log_level=error`)

Repo-configured bash-tool policy values are config-file only in this task slice: they load from `policies.bash` in the selected config files, merge `global -> local` alongside the rest of the config object, and currently have no flag or environment override layer.

Agent Trace repository identity keys are also config-file only with per-key `global -> local` merge and no flag or environment layer:

- `agent_trace.repository_id` — optional explicit repository identity; resolves as an optional value with no default.
- `agent_trace.repository_remote` — Git remote name used to derive repository identity; defaults to `origin` (`DEFAULT_AGENT_TRACE_REPOSITORY_REMOTE` in `cli/src/services/config/resolver.rs`) when no config file sets it.
- `agent_trace.auto_sync` — boolean for the post-commit Agent Trace synchronization trigger; config-file only, with no flag or environment layer. Omitted values resolve to `false`; a newly created repo-local config from `sce setup` explicitly writes `true`, an interactive setup answer can write either value, and `false` remains the opt-out.

Resolved observability values that currently have no CLI flag layer follow the same lower-precedence chain without a flag step:

1. environment values (`SCE_LOG_FORMAT`, `SCE_LOG_DIR`)
2. config file values (`log_format`, `log_to_file`, `log_dir`)
3. defaults (`log_format=text`, `log_to_file=true`; `log_dir=<state_root>/sce/logs` through `default_paths::observability_log_dir()`, resolving on Linux to `$XDG_STATE_HOME/sce/logs` or `~/.local/state/sce/logs` when `XDG_STATE_HOME` is unset)

`log_to_file` is config-file/default only; unlike `log_dir`, it has no environment variable or CLI flag. Omitting either property does not produce a cross-property validation error: `log_to_file` defaults to `true`, and omitted `log_dir` resolves to the default location. At runtime, enabled file logging suppresses normal logger records on `stderr`; disabled file logging routes only error-level logger records to `stderr`. An explicit empty config value for `log_dir` is rejected by the generated schema.

`log_file_retention_limit` intentionally has no environment or CLI-flag layer:

1. config file value (`log_file_retention_limit`)
2. default (`10`)

Supported auth-adjacent runtime keys can participate in one shared key-declared precedence path without defining CLI flags. Each key declares its config-file name, environment variable name, and whether a baked default is allowed. The shared resolver supports keys that allow a baked default and keys that intentionally omit one. Two keys are migrated onto this shared path:

- `workos_client_id`, which resolves as:
  1. environment value (`WORKOS_CLIENT_ID`)
  2. config file value (`workos_client_id`)
  3. baked default (`client_01KZE4DDA8HM1JHZGF2QCF49RP`)
- `control_plane_base_url`, the base URL of the control-plane Agent Trace ingestion API, which resolves as:
  1. environment value (`SCE_CONTROL_PLANE_BASE_URL`)
  2. config file value (`control_plane_base_url`)
  3. baked default (`https://sce.crocoderlab.dev`)

The control-plane default is separate from the config schema declaration (`https://sce.crocoder.dev/v<version>/config.json`) and from the SCE web URL owner used for Agent Trace links.

When a supported auth-adjacent key omits a baked default, the same resolver still reports `value: null` / `(unset)` with no resolved source when both env and config inputs are absent.

Config files are selected and loaded in this deterministic order:

1. discovered defaults, always:
   - global: `${config_root}/sce/config.json`, where `config_root` comes from the shared default-path policy seam in `cli/src/services/default_paths.rs` and resolves to `dirs::config_dir()` on supported platforms (Linux fallback: `~/.config` when `XDG_CONFIG_HOME` is unset)
   - local: `.sce/config.json` at the enclosing Git worktree root, the nearest ancestor of the current working directory (inclusive) that contains a `.git` directory or file (`default_paths::enclosing_repository_root_with`). This covers ordinary repositories, linked worktrees, submodules, and nested repositories (the innermost root wins). Outside a Git repository, it is `.sce/config.json` under the current working directory. Discovery probes only the filesystem; it runs no Git subprocess and does not consult `GIT_DIR` / `GIT_WORK_TREE`.
2. one explicit file, when selected: `--config <path>`, otherwise `SCE_CONFIG_FILE`.

Without an explicit file, the discovered defaults are merged in memory in deterministic order `global -> local`, and local values override global values per key.

With an explicit file, ordinary keys keep their existing behavior: they come only from the explicit file, and the discovered files contribute nothing to them. The discovered files are still read for the access-policy keys `auth.mode` and `telemetry.enabled`, which resolve across all three layers with restriction- and consent-gated precedence (see [effective access policy](access-policy.md#explicit-config-files)). An explicit file can override ordinary configuration but cannot lift a global or repository restriction or opt-out.

When a default-discovered global or repo-local config file exists but fails JSON parsing, top-level-object validation, or schema validation, runtime resolution now skips that file, collects the failure text in `validation_errors`, and continues with remaining discovered layers plus defaults. Explicit `--config <path>` and `SCE_CONFIG_FILE` selections remain fatal on those errors. This means normal command startup still reaches dispatch for commands such as `sce version`, `sce doctor`, and `sce hooks commit-msg` even when discovered config is invalid. Setup and Agent Trace storage consume the same degraded result: setup continues after Git-root and remote preflight, preserves an invalid local file, and skips local target/optional-workflow persistence for that run, while storage uses remaining identity values or the default remote. See [the degraded discovered-config boundary decision](../decisions/2026-09-04-setup-storage-degrade-invalid-discovered-config.md).

## Validation contract

- The canonical JSON Schema for both global and repo-local `sce/config.json` files is authored in `config/pkl/base/sce-config-schema.pkl` and generated beneath `OUT_DIR/pkl-generated/config/schema/sce-config.schema.json` for repository builds.
- `cli/src/services/config/schema.rs` embeds that `OUT_DIR` artifact at compile time as `SCE_CONFIG_SCHEMA_JSON`; packaged builds receive the same path from their validated fallback.
- `sce config validate` and `sce doctor` both validate config-file structure against that shared generated schema before applying Rust-owned semantic checks such as duplicate custom `argv_prefix` detection and redundancy warnings.
- Each reported schema-validation error is prefixed with the failing value's JSON-pointer location when it has one (for example `/integrations/optional_workflows/0: "nonesuch" is not one of "brownfield"`), so a rejected value names the key it came from; root-level errors keep their unprefixed text. Errors remain sorted and joined with ` | `.
- After schema validation, `cli/src/services/config/schema.rs` deserializes top-level and nested config structure (`policies`, `policies.bash`, `policies.attribution_hooks`) into typed serde DTOs and applies focused Rust-owned mapping helpers for enum conversion and source attribution; policy-specific semantic checks are owned by `cli/src/services/config/policy.rs`.
- The canonical top-level schema declaration `"$schema": "https://sce.crocoder.dev/v<version>/config.json"` is accepted for any `<version>` in the CLI's `major.minor` release series ([series-acceptance decision](../decisions/2026-11-10-config-schema-accepts-release-series-declarations.md)). It is a supported config key for both explicit and discovered `sce/config.json` files, including command-startup paths like `sce version` and other config-loading commands that parse config before normal command dispatch.
- A rejected `$schema` value is reported as one classified `/$schema` issue, sorted and joined with any other field errors. `cli/src/services/config/schema_declaration.rs` classifies the declaration against the CLI series as absent, current series, older series, newer series, or unrecognized, with the same semantic-version grammar as the Pkl series pattern; parity tests keep it aligned with the embedded schema. Versions in these messages are printed as `major.minor.patch`:
  - Older series: `declares SCE config schema version 0.3.3; this CLI uses 0.4.0 and accepts 0.4.x; run 'sce setup' to upgrade the repository and global config, or set `$schema` to <current url>`.
  - Newer series: `declares SCE config schema version <v>, which was written by a newer SCE release; …; upgrade the SCE CLI`.
  - Malformed, foreign, or non-string: `is not a canonical SCE schema URL; use <current url>`.
- When every collected discovered-config validation error is only an older-series `$schema` issue, the startup diagnostic says the local or discovered config "declares an older config schema series" and tells the user to run `sce setup`; any other failure keeps the generic "is invalid … run `sce config validate`" guidance. Validation itself never rewrites the file. `sce config validate`, `sce doctor` (including `--fix`), and command startup leave older, newer, and foreign declarations byte-identical. Only `sce setup` upgrades an older-series declaration, and it changes only `$schema` in the canonical repository and global files ([setup schema upgrade decision](../decisions/2026-11-10-setup-upgrades-config-schema-declarations.md)).
- Startup/runtime config resolution degrades gracefully for default-discovered files across ordinary startup, setup, and Agent Trace storage: invalid discovered files are skipped and reported via collected `validation_errors`, while explicit `--config` / `SCE_CONFIG_FILE` targets still fail immediately on the same parse or validation errors.

- Config file content must be valid JSON with a top-level object.
- Allowed keys: `$schema`, `log_level`, `log_format`, `log_to_file`, `log_dir`, `log_file_retention_limit`, `workos_client_id`, `control_plane_base_url`, `agent_trace`, `auth`, `telemetry`, `otel`, `policies`, `integrations`.
- Unknown keys fail validation.
- `log_to_file` must be a boolean when present and defaults to `true`; it is independent of `log_dir`.
- `log_level` must be one of `error|warn|info|debug`.
- `log_format` must be `text` or `json` when present.
- `log_dir` must be a non-empty string when present.
- `log_file_retention_limit` must be an integer with minimum `1`; zero, negative, fractional, string, and object values fail schema validation.
- `workos_client_id` must be a string when present.
- `control_plane_base_url` must be a non-empty string when present.

- `agent_trace` must be an object when present and currently allows `repository_id`, `repository_remote`, and `auto_sync`.
- `agent_trace.repository_id` must be a non-empty string when present.
- `agent_trace.repository_remote` must be a non-empty string when present; omitted values resolve to `origin`.
- `agent_trace.auto_sync` must be a boolean when present; omitted values resolve to `false`. A newly created repo-local config from `sce setup` contains an explicit `true` value.

- `auth` must be an object when present and allows only `mode`, one of `disabled|optional|mandatory` (schema default `optional`); `AuthMode` in `cli/src/services/config/types.rs` owns parsing.
- `telemetry` must be an object when present and allows only `enabled`, a boolean (schema default `false`). It is consent for SCE-managed export and is independent of the `otel` destination block.
- Interactive `sce setup` writes `auth.mode` and `telemetry.enabled` to the repository `.sce/config.json` only, and only for answers given in that run. It never adds `auth` or `telemetry` to the global or explicit files. See [setup local bootstrap: repository access preferences](../sce/setup-repo-local-config-bootstrap.md#repository-access-preferences).
- Both sections are accepted in global, repo-local, and explicit config files and parse per layer with their `ConfigPathSource` (`FileConfig.auth_mode` / `FileConfig.telemetry_enabled`). Invalid modes, non-boolean `enabled` (including the string `"true"`), unknown sub-keys, and non-object sections fail generated-schema validation with `/auth...` or `/telemetry...` pointers. The resolver captures both values per layer (user = global; repository = repo-local; explicit = `--config` / `SCE_CONFIG_FILE`) and resolves them into the effective access policy with consent-gated precedence and fixed contradiction warnings; see [effective access policy](access-policy.md). `sce config show` reports both values plus the effective telemetry state, and the consumers listed in the access-policy contract enforce them.

- `otel` must be an object when present and allows optional `endpoint`, `protocol`, `traces_endpoint`, and `logs_endpoint`; `protocol` accepts only `http/protobuf` and the endpoint fields are non-empty strings. The block and each field are config-file only (global-before-local per-key merge) and omission never removes the code-owned managed OTLP defaults in `cli/src/services/managed_telemetry.rs` (`https://otel.crocoderlab.dev`, `http/protobuf`, and `/v1/traces`, `/v1/logs` paths); `show` reports each as `otel.<field>` with `source: default` when unset. The block is declarative: managed export always uses the pinned code-owned endpoints, and no value here redirects exported logs or traces. `otel.metrics_endpoint` was removed because nothing consumed it; a config file that still sets it fails schema validation as an unknown `otel` key (a default-discovered file is skipped with a validation error, so its other settings fall back to lower layers or defaults and the effective telemetry policy becomes `disabled (reason: invalid_config)` with background cloud operations disabled; an explicit `--config` / `SCE_CONFIG_FILE` file is fatal). Setup never wrote this key; delete it from hand-edited configs.
- `integrations` must be an object when present and currently allows `target` and `optional_workflows`; either key alone yields a parsed `IntegrationsConfig` with the other defaulting to empty.
- `integrations.target` must be an array of unique canonical target IDs when present.
- Supported target ID values: `opencode`, `claude`, `pi`, `codex`.
- Unknown target IDs fail schema validation.
- `integrations.optional_workflows` must be an array of unique optional-workflow IDs when present; it records which optional workflows a repository has opted into. Its enum is derived in `config/pkl/base/sce-config-schema.pkl` from the workflow catalog's `optional` records rather than hand-listed, so marking a workflow optional in Pkl extends the accepted values with no Rust or schema edit. Currently the only accepted value is `brownfield`.
- Unknown optional-workflow IDs and duplicate entries fail schema validation. Rust-side mapping validates each ID a second time against the embedded optional-workflow catalog (`parse_optional_workflow_id` in `cli/src/services/config/types.rs`), reporting the catalog's available IDs.
- `sce setup` writes this key: it records the selection resolved for the run and reads the stored value back when `--workflow` is absent, which is the only consumer of the key today. See [setup local bootstrap](../sce/setup-repo-local-config-bootstrap.md).

- `policies` must be an object when present and currently allows `attribution_hooks`, `database_retry`, and `bash`.
- `policies.database_retry` must be an object when present and allows `local_db`, `agent_trace_db`, and `auth_db`. `local_db` and `auth_db` allow only `connection_open` and `query`; `agent_trace_db` additionally allows the Agent Trace-only `busy_timeout_ms` and `contention_deadline_ms` keys.
- `policies.database_retry.agent_trace_db.busy_timeout_ms` must be an integer in `0..=10000`; omitted values resolve to `1000`, and `0` disables the Turso busy handler on Agent Trace DB connections.
- `policies.database_retry.agent_trace_db.contention_deadline_ms` must be an integer in `0..=30000`; omitted values resolve to `2250`, and `0` means no outer write-contention retry is started. It bounds when another retry may start, not how long a running operation takes.
- `busy_timeout_ms` or `contention_deadline_ms` under `local_db`/`auth_db` fails generated-schema validation (`Config file '<path>' failed schema validation against generated schema '<schema>': …`, naming the key); the Rust per-DB key check (`contains unknown key`, allowed keys `connection_open, query`) remains as a backstop. `query.timeout_ms` keeps its existing meaning for every database.
- `policies.attribution_hooks` must be an object when present and currently allows `enabled`; explicit `enabled: false` remains a valid opt-out alongside the runtime `SCE_ATTRIBUTION_HOOKS_DISABLED` environment opt-out.
- `policies.bash` must be an object when present and currently allows only `presets` and `custom`.
- `policies.bash.presets` must be an array of unique built-in preset IDs: `forbid-git-all`, `forbid-git-commit`, `use-pnpm-over-npm`, `use-bun-over-npm`, `use-nix-flake-over-cargo`.
- `use-pnpm-over-npm` and `use-bun-over-npm` are mutually exclusive and fail validation when both are present.
- `policies.bash.custom` must be an array of objects containing exactly `id`, `match`, and `message`.
- `match` currently allows only `argv_prefix`, which must be a non-empty array of non-empty strings.
- Custom policy IDs must be unique, must not collide with built-in preset IDs, and exact duplicate custom `argv_prefix` values fail validation.
- `forbid-git-all` plus `forbid-git-commit` remains valid but is reported as a deterministic redundancy warning.

## Output contract

- `show` and `validate` support deterministic `text` and `json` outputs.
- JSON responses include a top-level `status` and nested `result` object.
- `show` text output includes the canonical precedence string: `flags > env > config file > defaults`.
- `show` reports loaded config files as `config_paths` (JSON) / `Config files:` (text), in load order: discovered global, discovered local, then the explicit file. With an explicit file, discovered files are listed too because they feed the access policy; each resolved value's `config_source` shows which file supplied it.
- Resolved values in `show` continue to report `source`; when source is `config_file`, output also reports a deterministic `config_source` value (`flag`, `env`, `default_discovered_global`, `default_discovered_local`).
- `show` includes migrated supported auth keys in `result.resolved`.
- `show` includes resolved observability values directly in `result.resolved`, preserving flat logging keys (`log_level`, `log_format`, `log_to_file`, `log_dir`, `log_file_retention_limit`) and their source metadata.
- `validate` text output is limited to `SCE config validation`, `Validation issues`, and `Validation warnings` lines.
- `validate` JSON output is limited to `result.command`, `result.valid`, `result.issues`, and `result.warnings`.
- `show` includes resolved Agent Trace configuration under `result.resolved.agent_trace` (JSON: `repository_id` optional-value shape, `repository_remote` and `auto_sync` resolved-value shapes) and as per-key text lines, reporting `(unset)` for a missing `repository_id`, `source: default` for the `origin` remote fallback, and `source: default` for omitted `auto_sync`.
- `show` includes the effective access policy after the Agent Trace keys and before `otel.*`: JSON `result.resolved.auth` (`mode`) and `result.resolved.telemetry` (`enabled`, `effective` `{state, reason}`, `note`), and the matching `auth.mode`, `telemetry.enabled`, `telemetry.effective`, and conditional `telemetry.note` text lines. The [effective access policy](access-policy.md#reporting) file owns the exact shape.
- `show` includes `policies.database_retry` overrides with provenance; for `agent_trace_db` it also renders configured `busy_timeout_ms` and `contention_deadline_ms` (JSON integers under `agent_trace_db`, text lines suffixed `(busy_timeout_ms)` / `(contention_deadline_ms)`). Unset keys are omitted; their defaults apply at resolution.
- Doctor consumes the same resolved `agent_trace.auto_sync` value and source metadata; its separate `post_commit_auto_sync` report fact documents hook readiness without launching synchronization.
- `show` includes resolved bash-tool policies under `result.resolved.policies.bash`.
- Bash-policy output includes resolved preset IDs, expanded custom entries (`id`, `match.argv_prefix`, `message`), and config-file source metadata when present.
- `show` text output renders `policies.bash` as a single deterministic line and reports `(unset)` when no policy config resolves.
- `show` text output renders observability values as deterministic per-key lines, reporting the default `log_dir` with `source: default` when no env/config value resolves.
- `show` reports `log_file_retention_limit=10` with `source: default` when omitted; configured values report `source: config_file` and the winning global/local `config_source`.
- `show` and `validate` both include `warnings`; this list is empty for normal valid config and carries deterministic redundancy messaging for valid-but-overlapping preset combinations such as `forbid-git-all` plus `forbid-git-commit`.
- `validate` reports skipped invalid discovered config files through `result.valid = false` plus `result.issues`, using the collected `validation_errors` verbatim in both text and JSON output rather than hard-failing before render.
- `validate` reaches its normal renderer for invalid discovered config; invalid discovered config is reported as a validation result rather than causing a pre-render startup failure.
- `show` continues to report resolved values from the remaining discovered layers plus defaults when discovered config is invalid, and surfaces each skipped discovered-file failure in `warnings` with the prefix `Skipped invalid config: ...`.
- Runtime config resolution also carries `validation_errors` for skipped invalid discovered config files; `show` maps them into user-facing warnings, while `validate` maps them into validation issues.
- Auth-key JSON output in `show` includes `value`, text-oriented `display_value`, `source`, optional `config_source`, and a key-specific `precedence` string describing the allowed resolution chain.
- Auth-key text output in `show` includes `auth_precedence` and abbreviates full values when they look credential-like; fully secret-bearing key classes remain redacted.
- For the migrated keys `workos_client_id` and `control_plane_base_url`, `show` reports the baked default with `source: default` when env/config inputs are absent.

## Auth diagnostics contract

- Auth failure guidance for migrated auth keys no longer assumes env-only configuration.
- Missing-client-id guidance for `workos_client_id` describes the full allowed chain for this key: `WORKOS_CLIENT_ID`, config-file key `workos_client_id`, or fallback to the baked default when no higher-precedence invalid override blocks it.
- Auth login runtime guidance refers to the resolved source chain generically (`WORKOS_CLIENT_ID`, config file, or baked default for `workos_client_id`) instead of env-only wording.
- `control_plane_base_url` resolves through the same shared auth-adjacent key path but has no dedicated auth failure guidance of its own; it is consumed by the Agent Trace control-plane client (`sce sync`).

## Setup-written behavior values

Interactive setup is the only selection path for these two behavior values. After target selection, it persists the independent confirmation results at `agent_trace.auto_sync` and `policies.attribution_hooks.enabled`; Enter accepts each Yes default, and `n` changes only that key. A non-interactive target run supplies no values, so it preserves both keys when present and preserves their omission when absent. Creating a missing repo-local config is the exception: setup bootstraps both values as explicit `true`. A persisted value skips its prompt on later interactive runs; `sce setup --reconfigure` asks again with the persisted value as the default, and does the same for the setup-written global `auth.mode` and `telemetry.enabled`.

These setup writes do not add a resolver layer. `agent_trace.auto_sync` remains config-file-only with global-before-local merge and omitted fallback `false`; attribution remains enabled by default, with `SCE_ATTRIBUTION_HOOKS_DISABLED` overriding `policies.attribution_hooks.enabled`. `SCE_DISABLED`, staged-diff AI-overlap evidence, and all other hook semantics remain owned by the hook runtime.

## Related files

- `config/pkl/base/sce-config-schema.pkl`
- `config/pkl/generate.pkl`
- `cli/src/app.rs`
- `cli/src/command_surface.rs`
- `cli/src/services/config/mod.rs`
- `cli/src/services/config/resolver.rs`
- `cli/src/services/config/render.rs`
- `cli/src/services/config/schema.rs`
- `cli/src/services/config/policy.rs`
- `context/cli/agent-trace-auto-sync.md`
- [Decision: Remove the unused top-level config timeout surface](../decisions/2026-09-01-remove-top-level-config-timeout.md)
