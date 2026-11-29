# SCE doctor operator environment contract

## Scope

Task `sce-doctor-operator-environment` `T01` defines the approved contract for broadening `sce doctor` from hook-readiness validation into the canonical installed-CLI operator health and repair entrypoint for SCE.
This document is the implementation target for `T02` through `T07` in that plan.

In scope for this contract task:

- operator-environment readiness semantics for installed CLI, global SCE state, and repo-scoped rollout state
- deterministic problem taxonomy, severity/fixability classes, and remediation metadata
- stable text/JSON output additions for diagnosis and `--fix` reporting
- the standing maintenance rule that every new SCE-managed setup/install surface must extend `sce doctor` coverage in the same change stream

Out of scope for this contract task: Rust implementation changes, parser/help
wiring beyond the contract needed for downstream tasks, and broad machine
diagnostics unrelated to SCE-owned operator readiness.

## Current implementation baseline

The runtime in `cli/src/services/doctor/mod.rs` exposes the approved doctor command surface and stable output-shape scaffolding, with focused `doctor/{inspect,render,fixes,types}.rs` submodules separating diagnosis, rendering, fix execution, and doctor-owned domain types. The `doctor` command now aggregates `ServiceLifecycle::diagnose` and `ServiceLifecycle::fix` calls across registered service providers (`config`, `local_db`, `auth_db`, `agent_trace_db`, `hooks`). Together they cover the global-readiness slice plus the current repo-integrity, database-inventory, and repair slices:

- explicit mode selection through `sce doctor` (`diagnose`) and `sce doctor --fix` (`fix`)
- command/help wiring for `--fix` plus stable text/JSON mode reporting
- compact human text rendering with `SCE doctor` / `SCE doctor fix` header + ordered `Environment`, `Repository`, and `Integrations` domains; Environment contains State, Configuration, and Repository identity, while Repository contains Git repository, post-commit Agent Trace auto-sync readiness, and Git hooks
- human text status vocabulary `[PASS]`, `[WARN]`, `[FAIL]`, and `[MISS]`, with healthy rows collapsed to status plus display label
- text summary footer with blocking-problem and warning counts
- local DB reporting in default doctor output
- stable problem records with category, severity, fixability, and remediation metadata
- deterministic fix-result records in fix mode with `fixed`, `skipped`, `manual`, and `failed` outcomes
- healthy human rows suppress path, identity, and implementation metadata; JSON retains the complete path/identity detail
- default global/local config-file location reporting, plus validation of existing global and repo-local `sce/config.json` readability and schema compliance (delegated to `ConfigLifecycle::diagnose`)
- startup config resolution no longer blocks doctor on invalid default-discovered config files; doctor reaches its own config-validation path, reports those files as problems, and keeps invalid-config remediation manual-only
- local DB location reporting, DB parent-directory readiness checks, and existing-DB health validation (delegated to `LocalDbLifecycle::diagnose`)
- local DB reporting plus repository-scoped Agent Trace DB diagnostics; healthy identity and path metadata stay in JSON while human text summarizes them under `Environment` → `Repository identity`
- explicit git-unavailable, outside-repo, and bare-repo repository-targeting failures
- effective hook-path source (`default`, local `core.hooksPath`, global `core.hooksPath`)
- repository root and hooks directory resolution when a repository target is detected
- Git hook health is summarized beneath the Repository domain; individual healthy hook paths are not rendered in compact text
- required hook presence and executable permissions for `pre-commit`, `commit-msg`, and `post-commit` when repo-scoped checks apply (delegated to `HooksLifecycle::diagnose`)
- post-commit automatic-sync readiness from the installed canonical managed block and resolved `agent_trace.auto_sync` setting; enabled/current reports ready, explicit `false` reports a healthy disabled opt-out, and enabled-but-missing, stale, unreadable, or non-executable post-commit state reports not ready without launching sync
- managed-block currency checks for required hook payloads against canonical embedded SCE hook assets (delegated to `HooksLifecycle::diagnose` and reused by doctor inspection); `post_commit_auto_sync` is an explanatory capability fact rather than a new problem category, with JSON `state`, `enabled`, `source`, and `config_source` fields, while existing hook problem records, remediation, and overall readiness remain authoritative; doctor never launches `sce sync` or another background process, and runtime launcher failures remain fail-open to a successful post-commit operation
- integration target resolution that reads `integrations.target` from repo-local `.sce/config.json` when present, or falls back to detecting repo-root `.opencode/`, `.claude/`, `.pi/`, and `.codex/` directories when config has no `integrations` or `integrations.target`; only the resolved targets are inspected
- repo-root installed OpenCode integration inventory for typed `Plugins`, `Agents`, `Commands`, and `Skills` areas, Claude inventory for generated `Plugins`, `Commands`, and `Skills` areas with no `Agents` expectation, Pi inventory for `Extensions`, `Prompts`, and `Skills`, plus Codex inventory for `Skills` and `Hooks`, all scoped to the resolved targets; Claude settings inventory includes the SCE `SessionStart` and `PostModelSwitch` model-state registrations, so either missing or stale lifecycle registration is reported as settings drift and repaired through the existing `sce setup` merge path
- integration groups are rendered beneath typed, target-scoped `Claude Code`, `OpenCode`, `Pi`, and `Codex` nodes in deterministic target-specific area order; healthy groups render one concise status row without listing installed files
- OpenCode plugin inventory includes the installed manifest file plus plugin/preset artifacts as required presence-only files; Claude groups are derived from embedded `.claude` assets (`settings.json` and `hooks/**` under `ClaudeCode plugins`, including `.claude/hooks/run-sce-or-show-install-guidance.sh`, then `commands/**` and `skills/**`); Pi groups are derived from embedded `.pi` assets (`prompts/**` under `Pi prompts`, `skills/**` under `Pi skills`); Codex groups are derived from the embedded Codex catalog (`.agents/skills/**` under `Codex skills`, one row per required `.codex/hooks.json` registration plus `.codex/hooks/**` under `Codex hooks`, the former also gated on Codex's own read-only hook-trust state — see `context/sce/doctor-human-text-contract.md`); generated `config/.opencode/**`, `config/.claude/**`, `config/.pi/**`, and `config/.agents/**`/`config/.codex/**` trees are not inspected by doctor
- repair-mode delegation to `ServiceLifecycle::fix` implementations: `HooksLifecycle::fix` reuses `install_required_git_hooks` for missing hooks directories plus missing, stale, or non-executable required hooks, so repair restores the canonical all-hook non-blocking missing-`sce` guidance, available-CLI argument/failure propagation, and post-commit-only remote forwarding contract; `LocalDbLifecycle::fix`, `AuthDbLifecycle::fix`, and `AgentTraceDbLifecycle::fix` handle bootstrap of missing canonical SCE-owned DB parent directories
- mutation-scope runtime health reporting: for every resolved integration target, doctor consumes that adapter's own `healthy | recovering | blocked | invalid` classifier (never inspecting persisted recovery state itself) and reports it in both output modes; `invalid` is always a `manual_only` problem, `blocked` is `auto_fixable` or `manual_only` depending on the owning adapter's own `assess_repairability` (Claude and OpenCode only — Codex and Pi never classify `blocked`), and `recovering` is a `Warning`-severity, `no_action_required` diagnostic that keeps readiness `ready` and produces no `--fix` result at all — see [mutation-scope-health-status.md](mutation-scope-health-status.md)
- legacy native Claude telemetry readiness (`cli/src/services/doctor/legacy_claude_telemetry.rs`): doctor runs the shared read-only legacy-settings preflight over user and managed Claude settings. Visible SCE helper or collector-endpoint leftovers are an auto-fixable `legacy_claude_telemetry_settings` error; unreadable, malformed, oversized, or unresolvable settings are manual-only. `doctor --fix` runs the exact-value removal, reports Fixed, Manual, or Failed, and always adds the restart prerequisite (close every Claude process sharing the settings before resuming). Managed settings are never modified.

## Approved human text-mode contract

The implemented human-facing `sce doctor` text contract is split into `context/sce/doctor-human-text-contract.md`, which is the single source of truth for section order, healthy-row suppression, status aggregation, and unhealthy-branch expansion.

## Command surface contract

- Canonical operator command: `sce doctor`
- Canonical explicit repair mode: `sce doctor --fix`
- Stable output modes: text (default) and `--format json`

Default `sce doctor` behavior remains diagnosis-only and read-only.
`sce doctor --fix` is the only canonical repair path and may perform only safe, idempotent repairs bounded to SCE-owned paths/files or explicit permission normalization on those paths.

`sce doctor --fix` must not:

- delete unrelated files
- overwrite unknown config without explicit SCE ownership rules
- mutate git config unexpectedly
- repair non-owned or ambiguous targets without deterministic refusal guidance

## Readiness model

`sce doctor` reports one top-level readiness verdict for the inspected operator environment:

- `ready`: no blocking SCE operator issues were detected
- `not_ready`: one or more blocking issues were detected

The readiness verdict covers three check domains:

1. installed CLI/runtime identity
2. global SCE state/config/DB readiness
3. repository and hook rollout readiness when repo-scoped checks are applicable

Repo-scoped issues make readiness `not_ready` only when a repository target is required for the inspected surface. Non-repo global checks must still run and report deterministically when `sce doctor` is executed outside a git repository.

## Problem taxonomy

Every detected issue must map to exactly one stable problem category:

- `runtime_identity`: installed binary/runtime metadata or command-surface problems
- `global_state`: global state-root, config-path, config-contents, or local DB readiness problems
- `repository_targeting`: repository resolution, git availability, bare-repo, or hooks-path discovery problems
- `hook_rollout`: missing, partial, stale, non-executable, or otherwise unhealthy required SCE-managed hooks
- `repo_assets`: missing or stale repo-local SCE-managed assets outside the hook files themselves
- `filesystem_permissions`: missing parent directories, unwritable owned paths, rename/temp barriers, or permission failures blocking safe repair
- `remediation_coverage`: gaps where doctor can diagnose an issue but does not yet own a canonical repair path
- `mutation_scope_health`: a non-`healthy` adapter mutation-scope runtime status (`recovering`/`blocked`/`invalid`) — see [mutation-scope-health-status.md](mutation-scope-health-status.md)

Each problem record must also include stable severity and fixability classes.

JSON problem records also carry `kind` (a stable snake_case problem identifier such as `claude_integration_files_missing` or `required_hook_missing`) and `target` (`claude`, `opencode`, `pi`, or `codex` when the problem is scoped to one integration or adapter mutation-scope runtime; `null` for repository-wide problems such as git hooks or login). Consumers filter on these fields rather than parsing `summary` text.

### Severity classes

- `error`: blocks readiness and requires repair or explicit manual action
- `warning`: non-blocking but operator-visible risk, drift, or partial-state concern that must still surface in output
- `info`: non-failure contextual guidance that helps explain status or next actions

### Fixability classes

- `auto_fixable`: safe for `sce doctor --fix` to repair idempotently
- `manual_only`: not safe for automatic repair; output must include deterministic manual remediation
- `not_yet_implemented`: intended to become auto-fixable, but current doctor repair coverage is incomplete and must report the gap explicitly
- `no_action_required`: diagnostic-only; no repair exists or is needed because the underlying condition is expected to resolve through ordinary future activity rather than through any doctor or operator action — distinct from `not_yet_implemented`, which marks a repair gap rather than an absence of remediation need. `sce doctor --fix` must not render a manual-repair result for a `no_action_required` problem (see `mutation_scope_health`'s `recovering` status)

## Required check inventory

The broadened contract for `sce doctor` must cover the following problem inventory.

### Installed CLI/runtime identity

- binary/runtime metadata is incomplete or inconsistent
- installed build does not expose the expected SCE command surface
- required runtime directories cannot be resolved on the current platform

### Global SCE state/config readiness
 
- global SCE state root cannot be resolved
- expected global config path cannot be resolved
- global config file exists but is unreadable, invalid JSON, or fails schema validation
- invalid default-discovered config must not prevent `sce doctor` from starting; doctor still reports invalid global or repo-local config as a problem once command dispatch begins
- local DB or repository-scoped Agent Trace DB path cannot be resolved
- local DB and repository-scoped Agent Trace DB parent directories are missing or not writable
- local DB and repository-scoped Agent Trace DB bootstrap or health is broken
- Agent Trace DB file exists but cannot be opened (connection failure) or has incomplete schema (missing/unapplied migrations) — reported as `AgentTraceDbConnectionFailed` / `AgentTraceDbSchemaNotReady` with manual-only remediation directing to `sce setup`
- Repository-scoped DB path/health remains in the complete report and JSON; human text summarizes it under `Environment` → `Repository identity` without exposing healthy identity metadata. Repository DB records include repository ID, identity source, safe canonical identity, configured remote name, and never raw remote URLs. Checkout identity was removed by the `remove-checkout-id` plan and is no longer reported (see `context/cli/checkout-identity.md`)

### Snapshot-ref reconciliation

- `sce doctor --fix` always runs one explicit snapshot-ref reconciliation pass and reports its true typed result; plain `sce doctor` stays read-only (no ref or maintenance-state write) and reports a recommendation only when one is due. Details in [../cli/doctor-ref-reconciliation.md](../cli/doctor-ref-reconciliation.md). Reconciliation is never automatic.

### Repository targeting and git readiness

- repo-scoped checks are required but `sce doctor` is run outside a git repository
- `git` is unavailable or repository inspection commands fail
- repository root resolution fails or resolves unexpectedly
- repository is bare or unsupported for local hook rollout
- effective hooks directory cannot be resolved
- local or global `core.hooksPath` points to a missing or unexpected location

### Hook rollout integrity

- effective hooks directory is missing
- required SCE hooks are missing
- required hooks exist but are not executable
- required hook payloads differ from the canonical embedded SCE-managed content
- only some required hooks are current, producing a partial rollout
- hook files have launcher, shebang, or path issues that prevent reliable execution
- adjacent rewrite/runtime guidance required for healthy rollout is missing from operator output

### Repo-installed SCE assets

- expected repo-local `.sce/` state/config directories are missing when the repair path needs them
- installed repo-facing SCE assets are missing or stale relative to canonical embedded assets
- prior setup was only partially applied

### Filesystem and permission barriers

- effective hooks directory is not writable for repair
- repo-local `.sce/` directory is not writable for repair
- global state/config/DB parent directories are not writable
- remove-and-replace safety cannot proceed because temp, rename, or write permissions fail

### Remediation coverage gaps

- doctor detects an issue but does not map it to one canonical SCE repair action
- an issue is safely auto-fixable but no internal `doctor --fix` repair path exists yet
- an issue is not auto-fixable and needs deterministic manual remediation guidance in text/JSON output

## Remediation contract

Every reported problem must include deterministic remediation metadata:

- whether the issue is `auto_fixable`, `manual_only`, or `not_yet_implemented`
- one canonical next action (`doctor_fix`, `setup_hooks`, `manual_steps`, `no_action_required`, or another stable action label introduced by downstream tasks)
- concise human-readable remediation text in text mode
- stable machine-readable remediation fields in JSON mode

When an issue is `manual_only`, `sce doctor` must return explicit manual steps instead of vague diagnostics.
When an issue is `not_yet_implemented`, output must say that doctor recognizes the issue but does not yet own an automatic repair path.

## `--fix` execution contract

`sce doctor --fix` must report deterministic per-problem repair results using this outcome vocabulary:

- `fixed`: doctor repaired the issue successfully
- `skipped`: doctor intentionally left the issue unchanged because it was already healthy or did not require action
- `manual`: doctor identified the issue but it requires manual remediation
- `failed`: doctor attempted an allowed repair but the repair did not complete successfully

Repair behavior must:

- delegate to `ServiceLifecycle::fix` implementations for service-owned repairs (`ConfigLifecycle`, `LocalDbLifecycle`, `AuthDbLifecycle`, `AgentTraceDbLifecycle`, `HooksLifecycle`)
- reuse existing canonical SCE repair flows when ownership already exists, especially `sce setup --hooks` semantics and shared setup/security helpers
- add new internal doctor-owned repair routines only for safe gaps with no existing canonical repair command
- stay idempotent across repeated `--fix` runs
- remain bounded to SCE-owned paths/files and explicit permission normalization on those paths
- for a `blocked` mutation-scope Agent-tracing row, delegate to that adapter's own proven repair (see [mutation-scope-health-status.md](mutation-scope-health-status.md))

## ServiceLifecycle trait

The `ServiceLifecycle` trait in `cli/src/services/lifecycle.rs` provides a unified interface for service health checks, repairs, and setup through generic methods over the narrow repo-root accessor:

- `diagnose<C: HasRepoRoot>(&self, ctx: &C) -> Vec<HealthProblem>`: returns health problems detected by the service
- `fix<C: HasRepoRoot>(&self, ctx: &C, problems: &[HealthProblem]) -> Vec<FixResultRecord>`: attempts to repair issues detected by the service
- `setup<C: HasRepoRoot>(&self, ctx: &C) -> anyhow::Result<SetupOutcome>`: performs service-specific setup steps

Default implementations are no-ops, allowing services to opt-in to lifecycle ownership incrementally.

Services implementing `ServiceLifecycle`:
- `ConfigLifecycle` in `cli/src/services/config/lifecycle.rs`: validates global/local config readability and schema compliance
- `HooksLifecycle` in `cli/src/services/hooks/lifecycle.rs`: checks hook rollout integrity, required-hook presence/executability/content
- `LocalDbLifecycle` in `cli/src/services/local_db/lifecycle.rs`: validates DB path/health, bootstraps DB parent directory
- `AuthDbLifecycle` in `cli/src/services/auth_db/lifecycle.rs`: validates encrypted auth DB path/health, bootstraps DB parent directory
- `AgentTraceDbLifecycle` in `cli/src/services/agent_trace_db/lifecycle.rs`: validates repository-scoped Agent Trace DB path/health from resolved repository identity, and bootstraps the resolved DB parent directory

The `doctor` command aggregates `diagnose` and `fix` across all registered providers.
The `setup` command aggregates `setup` across all registered providers in order (config → local_db → auth_db → agent_trace_db → hooks).

## Output shape contract

Text and JSON output must both expose:

- command identity and inspection mode (`diagnose` or `fix`)
- readiness verdict
- inspected environment summary across runtime/global/repo domains
- stable problem records with category, severity, fixability, and remediation guidance
- `--fix` result reporting when repair mode is used

The JSON contract must remain stable enough for downstream automation and include machine-readable problem and fix-result records rather than free-form diagnostics only.

## Setup and doctor alignment rule

Doctor/setup alignment is a standing repository contract, not a one-off for hook rollout.

Every newly added SCE-managed setup/install surface must define, in the same change stream:

- what `sce doctor` checks for that surface
- how readiness changes when that surface is missing, stale, partial, or misconfigured
- whether each new issue class is `auto_fixable`, `manual_only`, or `not_yet_implemented`
- which canonical repair action owns remediation
- which durable context files describe the resulting current-state contract

No new SCE setup/install capability is considered complete until matching `sce doctor` readiness and remediation coverage is defined and synchronized in context.

## Downstream verification targets

The implemented doctor command is verified through parser/help tests, doctor-focused service tests, and final repository verification.
The current validation baseline proves deterministic coverage for output shape, readiness transitions, diagnosis-only safety, supported `--fix` repairs, refusal paths for unsafe repairs, and setup-to-doctor alignment for newly managed surfaces.
