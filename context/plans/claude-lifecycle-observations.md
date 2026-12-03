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

- [ ] AC1: `sce hooks claude-observation` and `sce hooks claude-model-state` both parse to the same hook subcommand and run the same implementation, and both are accepted as Claude-only hook subcommands. Generated Claude settings register only `sce hooks claude-observation`, on `SessionStart`, `PostModelSwitch`, `SessionEnd`, `PreCompact`, `PostCompact`, `PermissionRequest`, `PermissionDenied`, `SubagentStart`, and `SubagentStop`, next to the existing mutation-scope, conversation-trace, diff-trace, and bash-policy entries. `sce setup` replaces a stale `sce hooks claude-model-state` entry in existing Claude settings and keeps user hooks.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml command_runtime`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge`; `rg -n 'claude-model-state' config .claude` returns no match; `rg -n 'claude-model-state' cli/src` matches only the alias declaration, the Claude-only subcommand list, and tests.
- [ ] AC2: Each recognized `SessionEnd`, `PreCompact`, `PostCompact`, `PermissionRequest`, `PermissionDenied`, `SubagentStart`, and `SubagentStop` event appends exactly one `agent_observations` row with `harness = 'claude'` and the `cc_<session_id>` session ID. The row's `agent_id` is the event's `agent_id`, or `NULL` when it is absent. The stored payload is exactly the tagged JSON of the variants listed under Assumptions; it holds no `tool_input`, `permission_suggestions`, `mcp_server`, `custom_instructions`, `compact_summary`, `last_assistant_message`, `agent_transcript_path`, `background_tasks`, or other raw hook fields. The existing `ClaudeSessionStart` and `ClaudeModelSwitch` payloads are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
- [ ] AC3: Model-state behavior is unchanged. `SessionStart` and `PostModelSwitch` produce the same `claude_model_state` rows as before, including bridge inheritance for a model-less `SessionStart`. The seven new events never read or write `claude_model_state`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model`
- [ ] AC4: The hook returns empty output for every event, including invalid payloads and failed database writes. It therefore never blocks `PreCompact` or `SubagentStop` and never decides a `PermissionRequest`. An unrecognized event does not open the database.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`
- [ ] AC5: The change adds no migration, dependency, export reader, or sync path.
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

- [ ] T01: `Record remaining Claude lifecycle events through sce hooks claude-observation` (status:todo)
  - Task ID: T01
  - Scope: In — rename the command, module, `HookSubcommand`/`HooksSubcommand`/`ClaudeHookCommand` variants, and the log event IDs; add the `claude-model-state` clap alias and keep both names in `CLAUDE_ONLY_HOOK_SUBCOMMANDS`; add the new payload variants; extend `parse_agent_observation` to recognize the seven events; keep `model_state_for` returning `None` for every new variant; register the command in `claude-content.pkl` and the tracked `.claude/settings.json`; update the `config_merge.rs` fixtures and the stale-entry test so it replaces `sce hooks claude-model-state`; extend the existing table-driven hook test with one case per new event, the existing command-parse test with the alias, and the payload round-trip test with the new variants; update the context files listed under Context sync. Out — a Claude Code version field, transcript reads, changes to the model-state upsert, bridge inheritance, the resolver, other hook intakes, migrations, and dependencies.
  - Dependencies: none
  - Done when: each new event appends one row with the exact expected payload JSON and no `claude_model_state` row; both command names parse to the same subcommand; the existing model-state, replay, bridge, ordering, and fail-independently tests pass under the renamed module; hook output is empty in every test; the generated settings register `sce hooks claude-observation` on all nine events and never the alias.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml command_runtime`; `nix run .#pkl-check-generated`
  - Context synchronization: pending

## Open questions

None. The revision removed the transcript-based version field, which was the only open doubt.
