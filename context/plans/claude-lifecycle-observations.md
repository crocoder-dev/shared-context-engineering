# Plan: claude-lifecycle-observations

## Change summary

Extend the local `agent_observations` table to record the remaining useful
Claude lifecycle events: `SessionEnd`, `PreCompact`, `PostCompact`,
`PermissionRequest`, `PermissionDenied`, `SubagentStart`, and `SubagentStop`.
Each new event is one new variant of `AgentObservationPayload`, appended through
the existing `insert_agent_observation` path. Each variant stores only typed
operational fields that Claude sends and that `messages` and `parts` do not
already hold.

The hidden hook command `sce hooks claude-model-state` is renamed to
`sce hooks claude-observation`, and its module
`cli/src/services/hooks/claude_model_state.rs` becomes
`cli/src/services/hooks/claude_observation.rs`. The command now owns all Claude
lifecycle observations, not only model state. `claude-model-state` stays as an
alias of the same subcommand, so existing installations keep working until they
rerun `sce setup`. Generated Claude settings register the new name on
`SessionStart` and `PostModelSwitch` and on the seven new events. This extends
existing behavior. The `claude_model_state` register, its guarded upsert, the
bridge-inheritance path, and the Claude model resolver stay as they are. The
table stays local only: no migration, export reader, `sce sync` stream, or
backend change.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [x] AC1: `sce hooks claude-observation` and `sce hooks claude-model-state` both parse to the same hook subcommand and run the same implementation, and both are accepted as Claude-only hook subcommands. Generated Claude settings register only `sce hooks claude-observation`, on `SessionStart`, `PostModelSwitch`, `SessionEnd`, `PreCompact`, `PostCompact`, `PermissionRequest`, `PermissionDenied`, `SubagentStart`, and `SubagentStop`, next to the existing mutation-scope, conversation-trace, diff-trace, and bash-policy entries. `sce setup` replaces a stale `sce hooks claude-model-state` entry in existing Claude settings and keeps user hooks.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml command_runtime`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge`; `rg -n 'claude-model-state' config .claude` returns no match; `rg -n 'claude-model-state' cli/src` matches only the alias declaration, the Claude-only subcommand list, and tests.
- [x] AC2: Each recognized `SessionEnd`, `PreCompact`, `PostCompact`, `PermissionRequest`, `PermissionDenied`, `SubagentStart`, and `SubagentStop` event appends exactly one `agent_observations` row with `harness = 'claude'` and the `cc_<session_id>` session ID. The row's `agent_id` is the event's `agent_id`, or `NULL` when it is absent. The stored payload is exactly the tagged JSON of the variants listed under Assumptions; it holds no `tool_input`, `permission_suggestions`, `mcp_server`, `custom_instructions`, `compact_summary`, `last_assistant_message`, `agent_transcript_path`, `background_tasks`, or other raw hook fields. The existing `ClaudeSessionStart` and `ClaudeModelSwitch` payloads are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
- [x] AC3: Model-state behavior is unchanged. `SessionStart` and `PostModelSwitch` produce the same `claude_model_state` rows as before, including bridge inheritance for a model-less `SessionStart`. The seven new events never read or write `claude_model_state`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model`
- [x] AC4: The hook returns empty output for every event, including invalid payloads and failed database writes. It therefore never blocks `PreCompact` or `SubagentStop` and never decides a `PermissionRequest`. An unrecognized event does not open the database.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`
- [x] AC5: The change adds no migration, dependency, export reader, or sync path.
  - Validate: `git diff --stat e9ee08a6 -- cli/migrations cli/Cargo.toml cli/Cargo.lock` is empty (`e9ee08a6` is the commit before this change on the stacked branch); `rg -n 'agent_observations' cli/src/services/agent_trace_export cli/src/services/sync cli/src/services/agent_trace_sync` returns no match.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of
which criterion they map to.

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- `context/sce/agent-trace-db.md`: the new `AgentObservationPayload` variants; the renamed command in the retired-session-model note.
- `context/sce/agent-trace-hooks-command-routing.md`: rename the command, record the `claude-model-state` alias, list the recognized events, and state that the new events append observations only.
- `context/sce/claude-raw-hook-capture.md`: the current Claude settings registrations.
- `context/sce/cli-observability-contract.md`: the renamed `sce.hooks.claude_observation.*` event IDs and the `claude-observation` hook command name.
- `context/glossary.md`: replace the `sce hooks claude-model-state` entry with `sce hooks claude-observation` (noting the alias) and update `agent observation`.
- `context/architecture.md`, `context/overview.md`, `context/patterns.md`, `context/context-map.md`, `context/cli/access-policy.md`, `context/cli/claude-mutation-scope-integration.md`, `context/cli/mutation-scope-hook-ingress.md`, `context/sce/claude-hook-trace-propagation.md`: replace current-state references to `claude-model-state` with `claude-observation`. Decision records and completed plans keep their historical wording.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/mod.rs` (new payload variants); `cli/src/services/agent_trace_db/agent_observation_tests.rs`; `cli/src/services/hooks/claude_model_state.rs` renamed to `claude_observation.rs` (parse the new events, log event IDs); `cli/src/services/hooks/mod.rs`, `claude_model_resolver.rs`, `cli/src/cli_schema.rs` (rename plus the `claude-model-state` alias), `cli/src/services/parse/command_runtime.rs`, `cli/src/app.rs`, `cli/src/services/managed_telemetry/trace_export.rs` (rename); `config/pkl/renderers/claude-content.pkl` and the tracked `.claude/settings.json` (registrations); `cli/src/services/setup/config_merge.rs` tests; the context files listed under Context sync.
- **Out of scope:** a Claude Code version field until a reliable source exists; changes to `claude_model_state`, its upsert, the bridge-inheritance logic, or the Claude model resolver chain; the `claude-mutation-scope`, `conversation-trace`, and `diff-trace` intakes; read APIs for production callers; export, sync, and backend changes; token or cost accounting; observations from Codex, OpenCode, or Pi.
- **Constraints:** No migration, no new dependency, and no new table. Hooks never run migrations. The hook stays silent and fail-open: it prints nothing and never exits with a blocking status, because exit code 2 blocks `PreCompact` and `SubagentStop`, and stdout feeds `PreCompact` instructions and `PermissionRequest` decisions. The model-state upsert still runs before the observation append when it applies, and each write is attempted independently. `SessionEnd` has a 1.5 s default hook timeout, so the path must not add work beyond the existing DB open and one insert. The alias must not duplicate the implementation: both names map to one subcommand variant. Follow the repository Rust conventions: concrete types, no `dyn Trait`.
- **Non-goal:** a generic event framework, an observation trait, a per-event writer, storage of raw hook payloads or user-provided text, transcript reads for observation fields, or synchronization between observations and `messages`/`parts`.

## Assumptions

- The payload enum gains these variants, all in the existing internally tagged snake_case form. Optional fields are omitted from the stored JSON when absent:
  - `ClaudeSessionEnd { reason }`
  - `ClaudePreCompact { trigger }`
  - `ClaudePostCompact { trigger }`
  - `ClaudePermissionRequest { tool_name, permission_mode? }`
  - `ClaudePermissionDenied { tool_name, tool_use_id, reason, permission_mode? }`
  - `ClaudeSubagentStart { agent_type? }`
  - `ClaudeSubagentStop { agent_type? }`
- The fields come from the documented Claude hook inputs and the recorded payloads in `cli/src/services/hooks/claude_mutation_scope/fixtures/` (`probe07` `PermissionDenied`, `probe10` `SubagentStart`/`SubagentStop`). `PermissionRequest` has no `tool_use_id`, so it cannot link to a part; `PermissionDenied` keeps `tool_use_id` for that link.
- Omitted fields: `tool_input` duplicates the tool data that `parts` stores for executed tools and can be large; `custom_instructions` is user-provided text; `permission_suggestions` and `mcp_server` are nested raw structures; `compact_summary` and `last_assistant_message` are model-generated conversation text; `agent_transcript_path`, `background_tasks`, `session_crons`, and `stop_hook_active` are local runtime state.
- Subagent events require a non-empty `agent_id`, which fills the row's `agent_id` column. `agent_type` is optional because Claude sends an empty string for internal agents. Every other event keeps the existing optional `agent_id` handling.
- Required string fields (`reason`, `trigger`, `tool_name`, `tool_use_id`) follow the existing parser rule: a missing or empty value logs `sce.hooks.claude_observation.error` and appends no row.
- The alias is a clap `alias = "claude-model-state"` on the renamed `HooksSubcommand` variant. Log event IDs change from `sce.hooks.claude_model_state.*` to `sce.hooks.claude_observation.*`, and the managed-telemetry hook command name is `claude-observation` for both names, because both run the same code.
- New registrations use no matcher, like the existing lifecycle entries.

## Task stack

- [x] T01: `Record remaining Claude lifecycle events through sce hooks claude-observation` (status:done)
  - Task ID: T01
  - Scope: In — rename the command, module, `HookSubcommand`/`HooksSubcommand`/`ClaudeHookCommand` variants, and the log event IDs; add the `claude-model-state` clap alias and keep both names in `CLAUDE_ONLY_HOOK_SUBCOMMANDS`; add the new payload variants; extend `parse_agent_observation` to recognize the seven events; keep `model_state_for` returning `None` for every new variant; register the command in `claude-content.pkl` and the tracked `.claude/settings.json`; update the `config_merge.rs` fixtures and the stale-entry test so it replaces `sce hooks claude-model-state`; extend the existing table-driven hook test with one case per new event, the existing command-parse test with the alias, and the payload round-trip test with the new variants; update the context files listed under Context sync. Out — a Claude Code version field, transcript reads, changes to the model-state upsert, bridge inheritance, the resolver, other hook intakes, migrations, and dependencies.
  - Dependencies: none
  - Done when: each new event appends one row with the exact expected payload JSON and no `claude_model_state` row; both command names parse to the same subcommand; the existing model-state, replay, bridge, ordering, and fail-independently tests pass under the renamed module; hook output is empty in every test; the generated settings register `sce hooks claude-observation` on all nine events and never the alias.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml command_runtime`; `nix run .#pkl-check-generated`
  - Completed: 2026-12-03
  - Files changed: `.claude/settings.json`; `cli/src/app.rs`; `cli/src/cli_schema.rs`; `cli/src/services/agent_trace_db/agent_observation_tests.rs`; `cli/src/services/agent_trace_db/mod.rs`; `cli/src/services/hooks/claude_model_resolver.rs`; `cli/src/services/hooks/claude_model_state.rs` → `cli/src/services/hooks/claude_observation.rs`; `cli/src/services/hooks/commit_hooks.rs`; `cli/src/services/hooks/mod.rs`; `cli/src/services/managed_telemetry/trace_export.rs`; `cli/src/services/parse/command_runtime.rs`; `cli/src/services/setup/config_merge.rs`; `config/pkl/renderers/claude-content.pkl`; plus the context files written by context synchronization.
  - Result: Renamed the hook to `sce hooks claude-observation`. `claude-model-state` remains a clap alias on the same `ClaudeObservation` variant and is listed in `CLAUDE_ONLY_HOOK_SUBCOMMANDS`. Added seven `AgentObservationPayload` variants, and `parse_agent_observation` now recognizes the seven events. Subagent events require `agent_id`. Optional `permission_mode` and `agent_type` are dropped when empty. For the new variants, `model_state_for` returns `None`. Log event IDs are now `sce.hooks.claude_observation.*`, and the managed-telemetry command name is `claude-observation`. The pkl renderer registers the command on all nine events; the new events with existing entries (`PermissionDenied`, `SubagentStop`, `SessionEnd`) get a second hook group. `.claude/settings.json` was regenerated with `jq -S` from the rendered output. Deviation: clippy required `#[allow(clippy::enum_variant_names)]` on `AgentObservationPayload` because the `claude_*` serde tags fix the variant names, and `#[allow(clippy::too_many_lines)]` on two table-driven tests.
  - Verify: `test claude_observation` passed (8); `test agent_observation` passed (2); `test config_merge` passed (22); `test claude_model` passed (12); `test command_runtime` passed (24); `nix run .#pkl-check-generated` passed (181 files). Also passed: `clippy --all-targets -D warnings` and `fmt --check`.
  - Context impact: important. The command name, the event list, the payload variants and the log event IDs change, so these context files are affected: agent-trace-db, hook routing, raw-hook capture, observability contract, glossary, and the current-state references in the root and CLI context files.
  - Context synchronization: synced

## Open questions

None. The revision removed the transcript-based version field, which was the only open doubt.

## Validation Report

**Status:** validated  
**Date:** 2026-12-03

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (no formatting differences)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (938 + 2 + 1 tests passed, 0 failed)
- `nix run .#pkl-check-generated` -> exit 0 (181 generated files match)
- `nix flake check` -> exit 0 (all checks passed on x86_64-linux)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation` -> exit 0 (8 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml command_runtime` -> exit 0 (24 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge` -> exit 0 (22 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model` -> exit 0 (12 passed)
- `nix run nixpkgs#ripgrep -- -n 'claude-model-state' config .claude` -> exit 1 (no match)
- `nix run nixpkgs#ripgrep -- -n 'claude-model-state' cli/src` -> exit 0 (matches only `cli_schema.rs:352` alias, `app.rs:22` Claude-only list, and test modules in `config_merge.rs` and `command_runtime.rs`)
- `git diff --stat e9ee08a6 -- cli/migrations cli/Cargo.toml cli/Cargo.lock` -> exit 0 (empty)
- `nix run nixpkgs#ripgrep -- -n 'agent_observations' cli/src/services/agent_trace_export cli/src/services/sync cli/src/services/agent_trace_sync` -> exit 1 (no match)

### Success-criteria verification

- [x] AC1: Both command names map to one subcommand; settings register only `claude-observation` on nine events; setup replaces stale entries -> `claude_observation`, `command_runtime`, `config_merge` tests passed; ripgrep checks matched the expected locations only
- [x] AC2: Each new event appends one row with the exact typed payload and no raw fields -> `claude_observation` and `agent_observation` tests passed
- [x] AC3: Model-state behavior unchanged; new events never touch `claude_model_state` -> `claude_observation` and `claude_model` tests passed
- [x] AC4: Hook output is empty for every event, invalid payload, and DB failure; unrecognized events do not open the DB -> `claude_observation` tests passed
- [x] AC5: No migration, dependency, export reader, or sync path -> `git diff --stat e9ee08a6` empty; ripgrep found no `agent_observations` in export/sync modules

### Failed checks and follow-ups

- None.

### Residual risks

- `nix flake check` ran only for x86_64-linux; darwin and aarch64-linux systems were omitted.
