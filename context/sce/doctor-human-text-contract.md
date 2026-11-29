# SCE doctor human text contract

The default human-readable `sce doctor` report is a compact, domain-oriented
health summary. Diagnosis remains complete and read-only; JSON remains the
full-detail machine-readable route.

## Text-mode section order

Human text output renders these sections in this exact order:

1. `Environment`
2. `Repository`
3. `Integrations`

The `Environment` domain contains `State`, `Configuration`, `Repository
identity`, `SCE login` (see [SCE login row](#sce-login-row)), and `Managed
telemetry` (read-only credential health plus the repository's effective
telemetry state; rows, JSON, and remediation in
[telemetry-credential.md](telemetry-credential.md#doctor-health-check)).
A warning row expands into `Reason: <reason>`, the summary, the hook-impact line,
and a `To fix:` step list. The `Repository` domain contains `Git repository`, `Post-commit Agent
Trace auto-sync`, and `Git hooks`.

When snapshot-ref reconciliation is recommended (or its maintenance state is
unusable), plain `sce doctor` additionally renders an additive `Snapshot ref
reconciliation` section; it is omitted otherwise. `sce doctor --fix` appends one
`mutation_scope_health` fix-result row for its reconciliation pass. Details in
[../cli/doctor-ref-reconciliation.md](../cli/doctor-ref-reconciliation.md).

## SCE login row

The row makes a missing login under `auth.mode: mandatory` visible without
blocking local SCE features.

- Effective mode not `mandatory`: `[PASS] SCE login (not required)`. No
  credential lookup runs.
- `mandatory` with a confirmed WorkOS session: `[PASS] SCE login`. A current
  stored access token counts as confirmed without a network request. An expired
  one is refreshed against WorkOS, and the refreshed tokens are saved
  (non-interactively, into the existing current `auth.db`). Refresh and save run
  as one unit under `CREDENTIAL_LOOKUP_DEADLINE`, because WorkOS rotates the
  refresh token. The refresh also counts as WorkOS session activity. The stored
  access-token lifetime (about 1h) therefore bounds how often doctor contacts
  WorkOS. Server-side revocation surfaces at the next refresh.
- WorkOS reachable but the refresh rejected (for example, a session ended for
  inactivity): doctor re-reads the stored session. If another SCE process has
  already rotated the refresh token, the row passes. Otherwise it fails as
  below.
- WorkOS unreachable (transport error, invalid response, or deadline): the row
  passes while the session was last confirmed (`stored_at_unix_seconds`) under
  24h ago, so transient network failures do not change the status. After that it
  reports `unavailable` with reason `session_unreachable`.
- `mandatory` without a stored session, an expired access token without a
  refresh token, or a rejected refresh: `[FAIL] SCE login`, expanded into
  `Problem: auth.mode: mandatory is set in the <config file>, but no saved SCE
  session is available.` and `Remediation: Run 'sce auth login'.`. For a
  rejected refresh the problem names the WorkOS reason instead: `... but WorkOS
  rejected the saved SCE session: <reason>.`, where `<reason>` is the
  `AuthError::Unauthorized` message without its trailing `Try: ...` advice (for
  example `Stored WorkOS refresh token is no longer valid (Session ended due to
  inactivity.)`). It never contains token values. JSON `problems` carries the
  same summary, and `sce_login.state` stays `not_logged_in`. The config file is
  the layer that decided the mode (repository `.sce/config.json`, global SCE
  config, `--config` file, or `SCE_CONFIG_FILE` file). The problem is
  `global_state`, severity `error` (blocking), `manual_only`, next action
  `auth_login`, so `--fix` reports it as a `manual` fix result and never logs in.
- Login uses only the WorkOS `auth_credentials` row, read non-interactively
  under `CREDENTIAL_LOOKUP_DEADLINE`. The WorkOS client ID comes from the auth
  runtime config of the inspected repository. Telemetry credential expiry,
  provisioning, and repository enrollment do not determine login status. Hook
  telemetry export keeps its repository-bound credential
  checks. Doctor contacts WorkOS only under effective `mandatory`.
- Unreadable credential storage, database contention, outdated schema, timeout,
  an invalid system clock, a failed save of refreshed tokens, a missing WorkOS
  client ID, or WorkOS unreachable past the 24h grace produce `[WARN] SCE login
  status unavailable`, with a `sce_login_unavailable` warning and
  cause-specific remediation. They never imply logout. Doctor never creates
  `auth.db` or a credential-store key, and never migrates the schema.
- JSON adds a top-level `sce_login` object: `state` (`not_required`,
  `logged_in`, `not_logged_in`, `unavailable`), `auth_mode`, `source`, and
  `config_source`. Only `unavailable` adds `reason`: `credential_inaccessible`,
  `database_locked`, `database_error`, `path_resolution_error`,
  `schema_not_current`, `lookup_timeout`, `clock_error`,
  `session_unreachable`, or `auth_config_unavailable`.
- The Claude status bar renders `unavailable` as yellow
  `login status unavailable, run sce doctor`, without a login-required notice.
- Code: `cli/src/services/doctor/access.rs`.

## Header and status vocabulary

- Diagnose mode renders `SCE doctor`.
- Fix mode renders `SCE doctor fix` and appends the existing `Fix results`
  section.
- `[PASS]` means the node is healthy.
- `[WARN]` means a non-blocking warning exists below the node.
- `[FAIL]` means a blocking failure exists below the node.
- `[MISS]` is reserved for a missing required leaf; parent aggregation may
  promote that condition to `[FAIL]`.

When shared CLI color output is enabled, pass is green, warning is yellow, and
fail/miss are red. Non-TTY and `NO_COLOR` output contains the exact bracketed
tokens without ANSI sequences.

Healthy rows contain only their status and display label. They do not expose
absolute paths, UUIDs, repository IDs, hashes, canonical identities, configured
remote names, or individual integration asset paths.

This redaction is presentation-only: diagnosis still performs the complete
read-only inspection, and `--format json` remains the full-detail route for
paths, identities, problem records, and fix results.

The post-commit Agent Trace auto-sync row uses these stable labels and states:

- `[PASS] Post-commit Agent Trace auto-sync` means the canonical post-commit
  managed block is current and the resolved setting is enabled.
- `[PASS] Post-commit Agent Trace auto-sync (disabled by config)` means the
  explicit `agent_trace.auto_sync: false` opt-out is active, or the effective
  access policy disallows background cloud operations (`auth.mode: disabled`
  or a skipped invalid config file); it does not make overall doctor readiness
  fail.
- `[FAIL] Post-commit Agent Trace auto-sync` means the enabled capability is not
  ready because the post-commit managed block is missing, stale, unreadable, or
  otherwise not current.
- Outside an applicable repository scope, the row is `[MISS] ... (not
  applicable)` and does not launch or inspect a synchronization process.

JSON exposes the same fact as `post_commit_auto_sync` with stable `state`,
`enabled`, `source`, and `config_source` fields. Existing hook problem records,
remediation, and overall readiness semantics remain the source of blocking
diagnostics.

The resolved `enabled` value defaults to `false` when `agent_trace.auto_sync` is
omitted; a newly created setup config contains an explicit `true`, and an
explicit `false` remains disabled. `source` reports `default` or `config_file`
for resolved values, or `unresolved` when config resolution fails;
`config_source` identifies the discovered global or local config layer when
applicable and is otherwise `null`. Doctor only reports this fact: it never
launches `sce sync` or a background process. The post-commit runtime still
launches one detached `sync --format json` child only after
successful Agent Trace persistence when enabled, and launcher failures remain
fail-open.

## Integration hierarchy

Integration checks remain target-scoped. The doctor resolves targets using this
priority:

1. A non-empty `.sce/config.json` `integrations.target` array selects only the
   listed targets (`opencode`, `claude`, `pi`, `codex`).
2. An explicitly empty target array selects no targets and renders the no-target
   guidance row.
3. Without a configured target property, repo-root `.opencode/`, `.claude/`,
   `.pi/`, and `.codex/` directories are detected.

Only resolved targets render. Display labels are normalized as `Claude Code`,
`OpenCode`, `Pi`, and `Codex`; typed target/area keys, not display-label parsing,
own the hierarchy. Areas render in deterministic order:

- Claude Code: `Plugins`, `Commands`, `Skills`
- OpenCode: `Plugins`, `Agents`, `Commands`, `Skills`
- Pi: `Extensions`, `Prompts`, `Skills`
- Codex: `Skills`, `Hooks`

Beneath its areas, every resolved target renders one further row, labeled
`Agent tracing` (the human display name for the internal mutation-scope
health concept): the runtime status that target's own mutation-scope adapter
classifier reports (`healthy | recovering | blocked | invalid`, see
[mutation-scope-health-status.md](mutation-scope-health-status.md)), using
the same compact/expand convention as any other row — `[PASS]` (`healthy`)
collapses with no reason shown, `[WARN]` (`recovering`) and `[FAIL]`
(`blocked`/`invalid`) expand with a short `Reason:` line, an optional
`Detail:` line, and — whenever the underlying `DoctorProblem` carries
remediation text — a `Remediation:` line: for a `blocked` row this is
`Run 'sce doctor --fix' to recover ...` when the owning adapter proves the
state `auto_fixable`, or text naming the exact persisted state-file path
(never suggesting deletion) when it remains `manual_only`; see
[mutation-scope-health-status.md](mutation-scope-health-status.md). This row
is independent of that target's asset-content checks above it: a target can
show `[PASS]` for every asset area while its `Agent tracing` row is
`[WARN]`/`[FAIL]`, or vice versa.

Codex's `Hooks` area covers `.codex/hooks/run-sce-or-show-install-guidance.sh`
plus one row per required `.codex/hooks.json` registration instead of one
whole-file row: the four `sce hooks codex` registrations (`UserPromptSubmit`,
`Stop`, `PreToolUse(Bash)`, `PostToolUse(apply_patch)`) and, under distinct
`(mutation-scope)` rows, the six `sce hooks codex-mutation-scope` registrations
(`PreToolUse`, `PostToolUse`, `Stop`, `Interrupt`, `SubagentStop`,
`SessionEnd`). Doctor classifies each registration
structurally — `[PASS]` when present and canonical, `[MISS]` when absent,
`[FAIL]` when stale (an SCE-owned handler exists but does not match the
canonical one) or when the whole document cannot be structurally validated —
so unrelated user handlers never make a structurally valid document look
mismatched. `sce doctor --fix` repairs a structurally unhealthy
`.codex/hooks.json` through the same merge service used by `sce setup`.

A structurally current registration is further gated on Codex's effective
hook-discovery *policy* before trust is ever consulted. Doctor probes the
installed `codex` binary's own composed `allow_managed_hooks_only`
requirement once per invocation (`codex app-server --stdio`'s read-only
`configRequirements/read`, bounded by a strict timeout) and reuses that one
result for every required registration: `[FAIL]` when the effective policy
excludes project hooks (`allow_managed_hooks_only = true` — this is an
Error-severity, administrative-only problem, since SCE cannot change Codex's
managed/enterprise policy), `[WARN]` when the policy could not be determined
(no `codex` executable, probe failure, timeout, malformed response). Only
once policy allows project hooks is the registration further gated on
whether Codex has actually marked it trusted, by reading (never writing)
Codex's own durable `$CODEX_HOME/config.toml` hook-trust state: `[PASS]` only
when trusted; `[WARN]` when enabled but never yet trusted, trusted against
different content, or explicitly disabled by the user's Codex config, or when
trust state could not be determined. This is the first `Integrations`-hierarchy
use of `[WARN]`, since both Codex hook trust and Codex hook-discovery policy
are outside anything `sce doctor --fix` can perform and it never attempts
either.

Healthy areas render one concise `[PASS]` row and never list installed files.
The report and JSON payload still retain the complete inspected asset facts for
diagnostics and later unhealthy-branch rendering.

When no integration target is resolved, the `Integrations` section renders:

`[FAIL] No integrations installed; run 'sce setup'`

The existing optional-workflow selection remains the source of truth for which
assets inspection expects. An unselected optional workflow produces no required
child fact or missing-file problem.

## Compatibility boundary

The compact text layout is intentionally a human-facing contract change. JSON
field names, identity/path/problem detail, readiness classification, exit-code
semantics, and stream ownership remain unchanged by the text-layout redesign.
Diagnosis stays read-only, and fix behavior only ever repairs SCE-owned
structural content it can safely reinstall — it never writes trust or consent
state, on Codex or any other target. Scripts should use `--format json` rather
than parse compact text.

See also [doctor operator contract](agent-trace-hook-doctor.md) and [CLI command
surface](../cli/cli-command-surface.md).

## Legacy Claude telemetry row

- A visible legacy SCE native Claude telemetry setting (helper or collector endpoint) renders as a blocking `legacy_claude_telemetry_settings` problem in the `global_state` category: `Claude telemetry is not ready: <cause>. Reconstructed Claude telemetry stays off until the legacy settings are gone.` Its remediation names `sce setup` or `sce doctor --fix` and the restart prerequisite (close every Claude process sharing the settings before resuming). Visible helper or endpoint leftovers are `auto_fixable`; unreadable, malformed, oversized, or unresolvable settings are `manual_only`.
- `--fix` runs the exact-value removal and reports a `global_state` fix result: `fixed` (with the restart prerequisite), `manual`, or `failed`. A hook refresh or CLI upgrade alone never clears the row.
