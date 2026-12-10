# Plan: claude-hook-capture-expansion

## Change summary

This plan extends local Claude Code capture so that SCE stores most of the information that standard Claude Code hooks deliver. It builds on the existing intakes and changes none of their architecture:

- `sce hooks conversation-trace` stays the only writer of Claude `messages` and `parts`.
- `sce hooks claude-observation` stays the only writer of Claude `agent_observations`. It also writes the subagent final response.
- The plan adds no table, column, migration, database, background process, file watcher, transcript read, sync stream, Claude mod, or control-plane change. The database schema is unchanged.

The new capture covers:

- Successful executions of every tool.
- Attempted tool calls (`PreToolUse`).
- Model-visible tool results (`PostToolBatch`).
- Complete tool payloads, with the 16 KiB cut removed.
- Prompt expansions (`UserPromptExpansion`).
- Every subagent final response (`SubagentStop`).
- The SCE version, always, and the Claude Code version that `PATH` resolves.
- Additional fields on the existing lifecycle observations.
- New lifecycle observations for `Stop`, `UserPromptSubmit`, and the additional Claude lifecycle hooks that this plan validates at runtime.

Claude events on `conversation-trace` become silent on stdout, including the existing `UserPromptSubmit` capture. SCE diagnostics then no longer reach the model context.

All new capture is local-only. In current SCE binaries, the local-only boundary fails closed at two layers:

1. **Identity namespace.** Every new message and part uses a `message_id` that starts with `cc:local:`. Every new-variant observation uses an `observation_id` that starts with `local-`. `AgentTraceExportReader` excludes both prefixes in SQL. `read_parts_after` also exports only an explicit allowlist of existing part types.
2. **Typed projection.** Exported `mcp_tool` and `tool_failure` part text, and every exported observation payload, is re-serialized from a typed remote projection. Unknown fields and local-only fields are never copied. A row that does not deserialize, has an unknown variant, or cannot be projected is withheld. Its original bytes are never uploaded, and the reader pages past it so the stream keeps moving.

**Downgrade limitation.** SCE does not support a downgrade after expanded local capture is enabled. An SCE binary older than this plan does not know the `cc:local:` and `local-` namespaces. Its `sce sync` can upload local-only records. The user accepted this risk. The plan documents the limitation and adds no compatibility check, migration, or enforcement mechanism.

### Extension: remote export of the new capture (2026-12-10)

T01 to T16 kept all new capture local. This extension (T17 to T23) makes `sce sync` upload the new capture under the Control Plane remote payload contract of [control-plane PR #224](https://github.com/crocoder-dev/control-plane/pull/224) (merged 2026-12-10, head `b1501e95`), as amended by Control Plane commit `56b057f`. The current decision is `context/decisions/2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md`. The contract documents are `context/event-warehouse/sce-remote-payload-contract.md`, `sce-remote-part-contract.md`, and `sce-remote-observation-contract.md` in the Control Plane repository.

- **What uploads.** New captures upload through the existing four streams (`messages`, `parts`, `agent_observations`, and the unchanged `agent_traces`):
  - `tool_call` (`requested`), `tool_result` (`success` and `delivered`), and `prompt_expansion` parts, and subagent response `text` parts.
  - The approved new fields of the existing observation variants, and the approved metadata fields of `mcp_tool` and `tool_failure` parts.
  - The nine new observation types: `claude_stop`, `claude_user_prompt_submit`, `claude_config_change`, `claude_cwd_changed`, `claude_pre_skill_shell_command`, `claude_task_created`, `claude_task_completed`, `claude_notification`, and `claude_setup`.
- **Metadata and content.** SCE uploads approved metadata (class M) and approved sensitive content (class S) automatically, with no setting. The Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` (commit `56b057f`) defines this behavior. SCE never sets `content_omitted`.
- **Identities.** New captures are written with the remote identities of the contract: `cc:result:<tool_use_id>`, `cc:attempt:<tool_use_id>`, `cc:batch:<tool_use_id>`, `cc:expansion:<uuidv7>`, `cc:subagent:<agent_id>:<uuidv7>`, and a plain UUIDv7 `observation_id` for the nine new types. The writer stores the remote identity. The exporter maps no identity.
- **Historical local-only records.** Rows stored with a `cc:local:` message ID or a `local-` observation ID stay excluded by the unchanged SQL filters. They are never uploaded, promoted, copied, or backfilled.
- **Projection and bounds.** The export boundary stays fail closed. Each exported value is re-serialized from a typed remote projection that keeps only contract-allowlisted fields, including inside nested values, and that applies the contract's JSON-encoded UTF-8 byte bounds at export time. Local capture stays complete up to the 8 MiB local limit. A stored row that does not deserialize, does not round-trip, has an unknown variant or part type, or has a required field that the contract cannot accept is withheld.
- **Unchanged.** The plan adds no stream, endpoint, `/state` cursor, migration, table, column, local cursor, cursor reset, backfill, or Control Plane change. Batch size, cursor semantics, reconciliation, and the stream loop are unchanged.

The extension supersedes these earlier statements for rows that a current binary writes: "All new capture is local-only" in this summary, the AC5 and AC6 wording that exported payloads contain no local-only field, and the AC16 and Full validation wording that export output contains no new capture. AC18 to AC25 state the current behavior. The Validation Report at the end of this plan covers T01 to T16 only.

Durable capture uses synchronous hooks with explicit short timeouts. Unfinished async hooks can be terminated when a headless session exits. Runtime validation must use real Claude Code sessions, interactive and headless (`claude -p`), on the installed version and on a newer release. Validation covers completeness, ordering, DB contention, and latency. A hook that cannot be produced on a validated version is deferred and is not registered.

The plan reuses the existing types throughout:

- `ToolCallPart` and `ToolCallOutcome` (`cli/src/services/hooks/tool_call_part.rs`).
- `ConversationEvent` (`claude_transforms.rs`).
- `insert_conversation_event`, generalized to an ordered list in one transaction.
- `AgentObservationPayload`, which gains optional fields and typed variants with parser branches in `claude_observation.rs`.

### Verified hook contract (source: https://code.claude.com/docs/en/hooks, read 2026-12-09; local Claude Code 2.1.309)

This section records documentation only. It is not runtime evidence. T01 replaces each claim with a captured real payload, or defers the claim. Field names are verbatim.

- Common fields:
  - `session_id`.
  - `prompt_id`, absent before the first user input.
  - `transcript_path` and `cwd`.
  - `permission_mode`. "Not all events receive this field."
  - `effort.level`, on tool-context events.
  - `hook_event_name`.
  - `agent_id` and `agent_type`, inside a subagent.
  No field or environment variable exposes the Claude Code version.
- `PreToolUse`: `tool_name`, `tool_input`, `tool_use_id`, and optional `mcp_server` (v2.1.274+). Exit 0 with empty stdout gives no decision.
- `PostToolUse`: `tool_input`, `tool_response`, `tool_use_id`, and optional `duration_ms` and `mcp_server`. No `is_error` field exists.
- `PostToolUseFailure`: `error`, optional `is_interrupt`, optional `duration_ms`, `tool_use_id`, and `mcp_server`.
- `PostToolBatch`:
  - Shape: `tool_calls[]`, where each item has `tool_name`, `tool_input`, `tool_use_id`, and `tool_response`.
  - `tool_response` is the model-visible `tool_result` content.
  - Items have no per-item duration and no error flag.
  - Exit 2 stops the agentic loop.
- `UserPromptExpansion`: `expansion_type`, `command_name`, `command_args`, `command_source`, and `prompt`. No expansion ID exists. Plain stdout reaches the model context.
- `UserPromptSubmit`: `prompt` and optional `session_title`. Plain stdout reaches the model context.
- `Stop`: `stop_hook_active`, `last_assistant_message`, `background_tasks[]` (`id`, `type`, `status`, `description`, and optional `command`, `agent_type`, `server`, `tool`, `name`), and `session_crons[]` (`id`, `schedule`, `recurring`, `prompt`).
- `SubagentStart`: `agent_id` and `agent_type`. No parent-agent field exists.
- `SubagentStop`:
  - Fields: `stop_hook_active`, `agent_id`, `agent_type`, `agent_transcript_path`, `last_assistant_message`, `background_tasks`, and `session_crons`.
  - No completion ID is documented.
  - With SubagentHandback (v2.1.271+), `last_assistant_message` is the closing text.
- `SessionStart`: `source`, and optional `model`, `agent_type`, and `session_title`. On resume or fork it also has `seconds_since_last_response`, `context_tokens`, `prompt_cache_likely_expired`, and `estimated_cache_write_usd` (v2.1.251+).
- `SessionEnd`: `reason` only.
- `PreCompact`: `trigger` and `custom_instructions`. `PostCompact`: `trigger` and `compact_summary`.
- `PermissionRequest`: `tool_name`, `tool_input`, optional `permission_suggestions`, and `mcp_server`. No `tool_use_id` exists.
- `PermissionDenied`: `tool_name`, `tool_input`, `tool_use_id`, `reason`, and `mcp_server`. Only auto-mode classifier denials fire it.
- `PreModelSwitch` and `PostModelSwitch` (v2.1.251+): identical fields — `from_model`, `to_model`, `requested_model`, `source`, `context_tokens`, `prompt_cache_warm`, `cache_ttl`, `estimated_cache_write_usd`, and `pricing`. A `PreModelSwitch` timeout blocks the switch.
- `InstructionsLoaded`: `file_path`, `memory_type`, `load_reason`, and optional `globs`, `trigger_file_path`, and `parent_file_path`. Claude runs it asynchronously.
- `ConfigChange`: `source` and optional `file_path`.
- `CwdChanged`: `old_cwd` and `new_cwd`.
- `DirectoryAdded`: `directory` and `source`. Claude runs it in the background.
- `PreSkillShellCommand` (v2.1.332+, not available on 2.1.309): `tool_name`, `tool_input.command`, `tool_use_id`, `command_name`, `command_source`, and `invoked_by`. Async is not allowed.
- `TaskCreated` and `TaskCompleted`: `task_id`, `task_subject`, and optional `task_description`, `teammate_name`, `team_name`, and `agent_id` (v2.1.290+).
- `TeammateIdle`: `teammate_name`, `team_name`, and optional `agent_id`.
- `Elicitation`: `mcp_server_name`, `message`, and optional `mode`, `url`, `elicitation_id`, and `requested_schema`.
- `ElicitationResult`: `mcp_server_name`, `action`, and optional `mode`, `elicitation_id`, and `content`.
- `Notification`: `message`, optional `title`, and `notification_type`.
- `Setup`: `trigger`.
- `WorktreeRemove`: `worktree_path`. `claude-mutation-scope` already registers this event.
- `WorktreeCreate`: registration replaces default worktree creation. This plan must not register it.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [x] AC1: A successful `PostToolUse` for any tool name persists one `tool_result` part with message ID `cc:local:result:<tool_use_id>`. This includes `Bash`, `Read`, `Grep`, `Glob`, `Agent`, `Skill`, `WebSearch`, and the unknown name `FutureTool`.
  - The part holds `tool_name`, `tool_use_id`, the complete `input`, and the structured `response`.
  - It also holds `duration_ms`, `agent_id`, `agent_type`, `effort_level`, `mcp_server`, and `prompt_id` when Claude supplies them.
  - No code path keeps an allowlist of tool names.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transforms`
- [x] AC2: A successful `Write` or `Edit` persists two parts in one transaction: the existing `cc:patch:<tool_use_id>` patch part, with attribution unchanged, and a `cc:local:result:<tool_use_id>` part. The `cc:mcp:` and `cc:tool:` identities are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml conversation_trace`
- [x] AC3: Each tool call is classified by `tool_use_id` into one of these outcomes. No code path infers execution or denial heuristically.
  - Requested: a `cc:local:attempt:` `tool_call` part with status `requested`.
  - Succeeded: a `cc:local:result:` part, or a `cc:mcp:` part with status `success`.
  - Failed: a `cc:tool:` part, or a `cc:mcp:` part with status `error`.
  - Denied: a `ClaudePermissionDenied` observation that Claude reported.
  - No completion observed: an attempt part only.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_lifecycle`
- [x] AC4: Tool inputs, responses, and errors larger than 16 KiB are stored locally unchanged, with JSON types and nesting preserved.
  - Only a payload above `TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES` (8 MiB) is replaced.
  - A replaced payload sets the existing `input_truncated` or `truncated` flag and records the original byte count.
  - A replaced payload also logs `sce.hooks.conversation_trace.capture_truncated`.
  - Truncation that Claude performs never sets these flags.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_part`
- [x] AC5: The export boundary fails closed:
  - Exported `mcp_tool` and `tool_failure` text is re-serialized from the typed remote projection. It is bounded exactly as the former 16 KiB capture bounded it.
  - Exported observation payloads are re-serialized from the typed remote projection.
  - A row that does not deserialize, has an unknown variant or part type, carries an unknown field, or cannot be projected is withheld. Its stored bytes never appear in reader output, and later exportable rows are still returned.
  - Rows written by pre-plan binaries export byte-identical content.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
- [x] AC6: No local-only data reaches remote sync from a current SCE binary:
  - The readers never return a `cc:local:` message ID or a `local-` observation ID.
  - Exported payloads contain no local-only field.
  - A sync run over local-only rows, withheld rows, ID gaps, and trailing local-only rows uploads only exportable rows. Server cursors end at the last exported row.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`
- [x] AC17: Export memory does not grow with the remote batch size times the local capture limit:
  - Parts are read at most eight rows at a time, and each page is projected before the next is read.
  - The remote batch stays at 100 rows, with unchanged ordering, cursor semantics, local-only filtering, and fail-closed projection. A batch is short only at the table end.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
- [x] AC7: One `PostToolBatch` persists one `tool_result` part per `tool_calls` item, in one transaction.
  - Each part has ID `cc:local:batch:<tool_use_id>`, status `delivered`, and `batch_index` in input order.
  - Each part holds the model-visible `tool_response`.
  - The part never overwrites the `cc:local:result:` part for the same `tool_use_id`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml post_tool_batch`
- [x] AC8: Replaying an event with a stable identity writes no new rows. Stable identities: attempt, result, batch, patch, MCP, and failure. Events without a stable identity, including prompt expansions, are not deduplicated by content.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml replay`
- [x] AC9: A `UserPromptExpansion` persists a `prompt_expansion` part with `expansion_type`, `command_name`, `command_args`, `command_source`, `prompt`, and `prompt_id`. `prompt` is stored exactly as received. Each event gets a fresh `cc:local:expansion:<uuidv7>` message ID, so two expansions with one `prompt_id` both persist. An `/sce-plan` expansion is identifiable by `command_name`. The `UserPromptSubmit` text part stays separate.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml prompt_expansion`
- [x] AC10: Every `SubagentStop` completion with a non-empty `agent_type`, `agent_id`, and `last_assistant_message` persists that message under `cc_<session_id>`. The message ID is `cc:local:subagent:<agent_id>:<completion>`:
  - `<completion>` is a fresh UUIDv7, because T01 proved that no completion identifier exists.
  - Two completions of one resumed `agent_id` persist two messages. A replay can duplicate, and it never loses a completion.
  - A `SubagentStop` with an empty or missing `agent_type` (an internal agent) persists no response message. Its lifecycle observation and usage capture are unchanged.
  - No parent relationship is stored, and subagent usage capture is unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml subagent_response`
- [x] AC11: Every `ClaudeSessionStart` stores `sce_version` from `PACKAGE_VERSION`, whether or not Claude Code version discovery succeeds.
  - `claude_path_version` is stored only when one bounded `claude --version` call on `SessionStart` succeeds.
  - Its name and documentation state that it identifies the executable resolved through `PATH`, not necessarily the running Claude Code process.
  - No other hook runs version discovery.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml session_start_versions`
- [x] AC12: Existing lifecycle observations store the additional documented fields locally. This includes `effort_level`, `mcp_server`, `prompt_id`, and complete `background_tasks` and `session_crons` arrays where Claude provides them.
  - Every lifecycle variant (`ClaudeSessionStart`, `ClaudeModelSwitch`, `ClaudePreCompact`, `ClaudePostCompact`, `ClaudePermissionRequest`, `ClaudePermissionDenied`, `ClaudeSubagentStart`, `ClaudeSubagentStop`, and `ClaudeSessionEnd`) stores a supplied `prompt_id`. It is local-only correlation metadata and is never used for deduplication. A missing or invalid value is omitted.
  - New typed observations exist for `Stop`, `UserPromptSubmit`, and every additional lifecycle hook that T01 validates at runtime.
  - Missing optional fields never fail a hook.
  - Payloads stored before this plan still deserialize.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
- [x] AC13: Every Claude event on `conversation-trace` writes empty stdout, including `UserPromptSubmit`. Persistence outcomes go to the logger only.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml silent_claude_stdout`
- [x] AC14: Generated Claude settings register these handlers through the existing `sceHookCommand` helper:
  - `conversation-trace` on `PreToolUse`, `PostToolBatch`, and `UserPromptExpansion`.
  - `claude-observation` on each validated lifecycle event.
  Every new handler meets these conditions:
  - It is synchronous with an explicit `timeout`.
  - It exits 0 and writes no stdout.
  - It is not `async`.
  Existing handlers, user hooks, `sce policy bash`, and `claude-mutation-scope` are unchanged. `WorktreeCreate`, `PreModelSwitch`, and deferred hooks are not registered. Setup merges the handlers, and doctor reports them current.
  - Validate: `nix run .#pkl-check-generated`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml doctor`
- [x] AC15: New capture paths read no Claude JSONL transcript. Capture failures exit 0 with no blocking output on every new event. Failures include invalid payloads, DB failures, DB contention timeouts, and oversized payloads.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml fail_open`; inspect that `git diff main -- cli/src` adds no call to `read_claude_transcript_usage`, `claude_transcript`, or `claude_bridge_session`.
- [x] AC16: Runtime validation uses real Claude Code sessions only. Documentation and synthetic fixtures are not runtime evidence.
  - Committed fixtures come from real payloads captured on Claude Code 2.1.337 (user decision, 2026-12-10: 2.1.337 only, no 2.1.309 capture). The README names the version and records each deferred hook with its reason.
  - The smoke script runs headless sessions on 2.1.337 and passes for these properties:
    - Completeness: every observed `PreToolUse` has an attempt row, and every observed `PostToolUse` has a result row.
    - Ordering: batch order holds.
    - DB contention: parallel tool batches complete with no lost rows.
    - Latency: p95 synchronous hook wall time is at most 250 ms.
    - Export: the current binary's export output contains no local-only row.
  - The interactive results come from a recorded manual session.
  - Validate: `ls cli/src/services/hooks/fixtures/claude/`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_fixture`; `nix develop -c ./scripts/claude-hook-capture-smoke.sh --claude <2.1.337 path>`; inspect the interactive validation record in `cli/src/services/hooks/fixtures/claude/README.md`.
- [x] AC18: SCE carries a vendored copy of the Control Plane PR #224 contract, as amended by commit `56b057f`: the Control Plane fixture rows, and a machine-readable allowlist with field names, value kinds, requiredness, data classes, and byte bounds for every part and observation shape. A README records Control Plane commit `56b057f`, the source documents, and the decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md`. The test-only contract checker accepts every vendored Control Plane fixture row and rejects an unlisted field, a wrong value kind, and a value one byte over its bound.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane_contract`
- [x] AC19: Exported `tool_call`, `tool_result`, `mcp_tool`, and `tool_failure` part text conforms to the part contract:
  - It holds the approved metadata (`agent_id`, `agent_type`, `duration_ms`, `effort_level`, `mcp_server`, `prompt_id`, `batch_index`, `permission_mode`) and the content (`input`, `response`, `error`).
  - `mcp_server` holds only `name` and `source`.
  - `input`, `response`, and `error` are each at most 16,384 JSON-encoded bytes. The whole `text` is at most 40,960 UTF-8 bytes. SCE truncates content at a character boundary and sets `input_truncated` or `truncated`, and the original byte counts stay the stored counts.
  - An optional metadata string over 3,074 JSON-encoded bytes is omitted. A part whose `tool_use_id` or `tool_name` exceeds that bound is withheld.
  - `content_omitted` is never present.
  - `mcp_tool` and `tool_failure` rows that a pre-plan binary wrote, and that fit the bounds, still export byte-identical text.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_tool_part`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`
- [x] AC20: Exported `prompt_expansion` text conforms to the prompt expansion contract. `prompt` and `command_args` are each at most 16,384 JSON-encoded bytes, the whole `text` is at most 24,576 UTF-8 bytes, and an over-bound `command_name` withholds the part. An exported subagent response `text` part (message ID `cc:subagent:`) is at most 16,384 bytes as a JSON-encoded string. Other `text` parts export unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_prompt_expansion`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_subagent_response`
- [x] AC21: Exported payloads of the existing observation variants carry every approved new field of the observation contract, and nothing else:
  - Nested values (`background_tasks`, `session_crons`, `permission_suggestions`, `mcp_server`) keep only the allowlisted element fields.
  - Value kinds hold: an integer field is a non-negative safe integer, and a number field is finite and non-negative. An invalid optional value is omitted.
  - Bounds hold: ID 3,074 bytes, Long 16,384 bytes, Nested 16,384 bytes, 64 elements. A nested value over its bound is omitted whole. A `tool_input` over the Long bound is sent as a truncated JSON string.
  - A payload over 65,536 bytes drops new S fields, largest first and then by name, until it fits. Existing fields are never dropped or truncated.
  - A payload with no new field exports byte-identical to its pre-plan form.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
- [x] AC22: The nine new observation types have a remote form that conforms to the observation contract, with the same rules as AC21. A required field over its bound withholds the row.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation`
- [x] AC23: A current binary writes every new capture with its remote identity, and identities are stable:
  - Message IDs: `cc:result:<tool_use_id>`, `cc:attempt:<tool_use_id>`, `cc:batch:<tool_use_id>`, `cc:expansion:<uuidv7>`, and `cc:subagent:<agent_id>:<uuidv7>`. `cc:patch:`, `cc:mcp:`, and `cc:tool:` are unchanged.
  - The nine new observation types get a plain UUIDv7 `observation_id`. Content-addressed `claude-usage-` and `claude-invocation-time-` IDs are unchanged.
  - A replay of an event with a stable identity writes no new row. Two expansions or two subagent completions get two distinct IDs.
  - Each exported part has exactly one exported message with the same `sessionId`, `messageId`, and `generatedAtUnixMs`, and the contract `role`.
  - No current writer produces a `cc:local:` message ID or a `local-` observation ID.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_identity`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml replay`
- [x] AC24: Historical local-only rows stay excluded. In a database that holds `cc:local:` messages and parts and `local-` observations next to new remote-identity rows, the readers return only the remote-identity rows and exportable older rows. No backfill, copy, promotion, cursor reset, or migration exists.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`; inspect that `git diff main -- cli/src` adds no migration file and no promotion or ledger code.
- [x] AC25: The actual outbound `POST /agent-trace/ingestion/batch` bodies that `sce sync` sends to a scripted control plane conform to the vendored contract. They hold every new capture kind with its remote identity, hold no historical local-only row, respect every byte bound, and keep the existing stream names, batch size, row keys, and cursor semantics. The headless smoke script checks the same properties against real Claude Code 2.1.337 captures.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`; `nix develop -c ./scripts/claude-hook-capture-smoke.sh --claude <2.1.337 path>`

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of
which criterion they map to.

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix run .#pkl-check-generated`
- `nix flake check`
- `nix develop -c ./scripts/claude-hook-capture-smoke.sh` against Claude Code 2.1.337, headless.
- Interactive session on Claude Code 2.1.337:
  1. Run `sce setup --claude`.
  2. Trigger Bash and Read calls, a Write, a denied tool, a `/sce-plan` expansion, a subagent resumed twice, `/compact`, a model switch, and session end.
  3. Confirm that the expected `cc:local:` parts and `local-` observations exist.
  4. Confirm that `sce sync --format json` from the current binary uploads no local-only row.
- Extension (T17 to T23): `nix develop -c ./scripts/claude-hook-capture-smoke.sh` against Claude Code 2.1.337, headless, passes its remote export checks (AC25).

### Context sync

- `context/sce/agent-trace-hooks-command-routing.md`: document these changes:
  - The new Claude events on `conversation-trace` and `claude-observation`.
  - The `cc:local:` identities.
  - Silent stdout for every Claude `conversation-trace` event.
  - The synchronous registrations with timeouts.
  - The new observation variants.
  - The per-completion subagent response write.
  - The deferred hooks.
- `context/sce/agent-trace-db.md`: document these changes:
  - The new `PartType` variants.
  - `insert_conversation_events`.
  - The extended and new `AgentObservationPayload` variants.
  - The `local-` observation ID namespace.
  - The unchanged schema.
- `context/sce/agent-trace-export-readers.md`: document the SQL exclusion, the part-type allowlist, the typed fail-closed projections, and the withheld-row paging.
- `context/cli/agent-trace-sync-command.md` and `context/cli/sync-command.md`: document these points:
  - Local-only and withheld rows never upload from a current binary.
  - The downgrade limitation: older binaries can upload local-only records, and downgrade after expanded capture is unsupported.
- `context/glossary.md`: `local-only capture`, `withheld row`, the `tool_call` part, the `tool_result` part, and the `prompt_expansion` part.
- `context/context-map.md`: annotations for the files above.
- A decision record for the fail-closed local-only boundary and the accepted downgrade limitation. It partially supersedes `context/decisions/2026-12-07-sync-agent-observations-as-fourth-remote-stream.md`, which says the exported `payload` bytes always equal the stored column.
- Extension (T17 to T23):
  - `context/sce/agent-trace-export-readers.md`: the remote projections, the contract bounds, the part-type allowlist with `tool_call`, `tool_result`, and `prompt_expansion`, and the subagent response bound. Repair the existing drift: the file says that only `Stop` and `UserPromptSubmit` use the `local-` prefix and that no writer uses it, but nine variants used it in code before this extension. After T22 the prefixes mark only historical rows.
  - `context/sce/agent-trace-hooks-command-routing.md` and `context/sce/agent-trace-db.md`: the remote identities that writers use, and the `cc:local:` and `local-` prefixes as historical-only.
  - `context/cli/agent-trace-sync-command.md` and `context/cli/sync-command.md`: what the existing streams now carry, automatic content upload, and the release dependency: release only after the Control Plane deploys ClickHouse migration `014` and the approving transformer.
  - `context/glossary.md`: `remote identity`, `remote projection`, and the changed meaning of `local-only capture`.
  - A new decision record: SCE uploads approved metadata and content automatically, and new capture uses remote identities at write time. It partially supersedes `context/decisions/2026-12-10-fail-closed-local-only-export-boundary.md` for new capture and references the Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md`.
  - `context/context-map.md`: annotations for the files above.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:**
  - Hooks: `cli/src/services/hooks/claude_transforms.rs`, `tool_call_part.rs`, `conversation_trace.rs`, `claude_observation.rs`, and `claude_observation/tests.rs`.
  - Database: `cli/src/services/agent_trace_db/mod.rs`, `repository.rs`, and their tests.
  - `cli/src/services/db/mod.rs`, only to extend the transactional insert-pair helper.
  - `cli/src/services/agent_trace_export/mod.rs` and the sync tests in `cli/src/services/sync/sync.rs`.
  - Setup and doctor: `config/pkl/renderers/claude-content.pkl`, the repository `.claude/settings.json`, and the `cli/src/services/setup/config_merge.rs` and doctor tests.
  - New fixtures under `cli/src/services/hooks/fixtures/claude/`.
  - `scripts/claude-hook-capture-smoke.sh`.
- **Out of scope:**
  - `MessageDisplay` streaming and full reasoning capture.
  - Claude Code mods and JavaScript middleware.
  - Changes to transcript-based model attribution or usage capture.
  - Incremental JSONL reads.
  - New tables, columns, migrations, ledger markers, and databases.
  - Older-binary compatibility checks, older-binary builds, and downgrade validation.
  - Control-plane, ClickHouse, and dashboard changes.
  - `FileChanged`, `WorktreeCreate`, and `PreModelSwitch` registration.
  - General hook-execution refactoring.
- **Constraints:**
  - All writes are fail-open, exit 0, and never block Claude.
  - New capture is independent of `sce policy bash` and `claude-mutation-scope`. It uses separate registrations.
  - Existing remote payload shapes, sync cursors, and the stream loop must not change.
  - The database schema must not change. Existing local databases work without rerunning `sce setup`.
  - Rust follows the AGENTS.md conventions.
- **Non-goal:**
  - A generic event framework, a handler registry, a part-identity protocol, or an event ledger.
  - A `messages.agent_id` column.
  - A per-version capability gate for hook registration.
  - Compatibility, recovery, or enforcement mechanisms for older SCE binaries.
- **Extension (T17 to T23):**
  - **In scope:** `cli/src/services/agent_trace_export/` (projections, contract fixtures, and tests), `cli/src/services/hooks/tool_call_part.rs`, `claude_transforms.rs`, `claude_observation.rs`, `cli/src/services/agent_trace_db/mod.rs`, the sync tests in `cli/src/services/sync/sync.rs`, `scripts/claude-hook-capture-smoke.sh`, and `flake.nix` (`workspaceSrc` for the new fixtures).
  - **Out of scope:** an upload of `cc:local:` or `local-` rows, promotion, backfill, a promotion ledger, cursor resets, migrations, new tables or columns, new endpoints, new streams, a content upload setting, `content_omitted` output, Control Plane changes, and changes to `claude_model_state`, `diff_traces`, or the prompt `text` part upload.
  - **Constraints:**
    - The Control Plane PR #224 contract, as amended by commit `56b057f`, is the source of truth for shapes, identities, allowlists, kinds, and bounds. Where its documents and its TypeScript disagree, the plan follows the TypeScript in `apps/event-dwh-transformer/src/agent-observation-added-fields.ts` and records the difference.
    - The constraint "Existing remote payload shapes ... must not change" now applies only to row keys, stream names, and pre-plan rows. Part `text` and observation `payload` content gains the approved fields.
    - The local capture limit, local shapes, and the database schema do not change.
    - The export boundary stays fail closed, and withheld rows keep the existing paging and `sce.sync.export_row_withheld` logging.
  - **Non-goal:** a generic schema engine or a runtime-loaded allowlist in production code. Production projections are typed Rust; the vendored allowlist is test-only.

## Assumptions

- No `messages.agent_id` column is added. The subagent identity is carried by the `cc:local:subagent:<agent_id>:<completion>` message ID, the part JSON, and the `agent_observations.agent_id` column.
- The local-only boundary is the `cc:local:` prefix on message IDs and the `local-` prefix on observation IDs. The existing `claude-usage-` and `claude-invocation-time-` observation-ID prefixes set the precedent.
  - Sync tolerates ID gaps.
  - Sync stops on an empty read (`cli/src/services/agent_trace_sync/mod.rs` `sync_stream`).
  - For that reason, the reader keeps paging past withheld or filtered rows. It returns an empty result only when no exportable row remains.
- Exported observations are always re-serialized from `AgentObservationPayload::to_remote()`, and raw stored bytes are never passed through. Unknown fields are therefore dropped by construction. Re-serializing a row written by a pre-plan binary reproduces its stored bytes, because the serializer, the field order, and the sorted `serde_json::Map` key order are the same. Tests pin this for every existing variant.
- The 16 KiB budget moves from capture time to export time for `mcp_tool` and `tool_failure`. Local capture uses an 8 MiB limit per payload. A payload above the limit is flagged and logged, so it is never truncated silently. The existing `input_truncated` and `truncated` flags mean only "SCE replaced this payload".
- `ToolCallOutcome` gains two variants: `Requested { permission_mode? }`, serialized as status `requested`, and `Delivered { response }`, serialized as status `delivered`.
- `ToolCallPart` gains these optional local-only fields: `agent_id`, `agent_type`, `duration_ms`, `effort_level`, `mcp_server` (JSON value), `prompt_id`, and `batch_index`. MCP success stays an `mcp_tool` part.
- `PartType` gains `ToolCall` (`tool_call`), `ToolResult` (`tool_result`), and `PromptExpansion` (`prompt_expansion`). The normalized OpenCode and Pi path rejects these types.
- New registrations are synchronous, with `timeout: 5` (seconds). Async hooks are not used, because a headless exit can kill them.
  - `InstructionsLoaded` and `DirectoryAdded` run asynchronously by Claude's own design. Their capture is best effort, and the README documents this.
  - The synchronous DB path must finish inside the timeout. T14 measures this.
- `PreModelSwitch` is deferred (user decision). `PostModelSwitch` already captures completed switches, which is sufficient for now.
- Denials are recorded only when Claude reports them through `PermissionDenied` (user decision). Any other attempt stays "no completion observed". No heuristic infers a denial from `PermissionRequest`, timing, or missing completions.
- Downgrade after expanded local capture is unsupported (user decision). Older SCE binaries can upload local-only records. The plan documents the limitation and adds no compatibility check or enforcement.
- Unsupported events on older Claude Code versions are handled by unconditional registration. `context/decisions/2026-09-01-claude-post-model-switch-compatibility.md` records that Claude Code tolerates unknown events. T01 rechecks this on 2.1.309 against events that exist only in the newer release.
- `claude --version` runs at most once per `SessionStart`, with a 2-second timeout, and fails open. The field name `claude_path_version` states what it measures.
- JSON structure is preserved as `serde_json::Value` equality. `preserve_order` is not enabled, so object key order is normalized.
- Extension assumptions (T17 to T23):
  - Automatic upload of approved metadata and content, with no setting, follows the Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` (commit `56b057f`), which supersedes the earlier opt-in decision.
  - "Historical local-only records" means rows with a `cc:local:` message ID or a `local-` observation ID. A row with an exportable identity that the server has not yet acknowledged exports under the new projection, including approved fields that a T05 to T16 binary captured. Such a row uploads once, so no duplicate arises.
  - The writer stores the remote identity, because an exporter-side mapping could not tell historical `cc:local:` rows from new ones without a schema change.
  - The identity switch (T22) lands last. Earlier tasks add projections while every new-capture row still has a local-only identity, so no row is withheld and passed by the server cursor before its projection exists.
  - Remote types reuse `ToolCallPart`, `ToolCallOutcome`, `ToolCallMetadata`, `PromptExpansionPart`, and `AgentObservationPayload` with its `*Local` field structs, because their field names already match the contract. Dedicated remote types exist only for the nested values whose remote allowlist differs from the stored raw JSON: MCP server, background task, cron, and permission suggestion.
  - The JSON-encoded bounding reuses `json_string_prefix`, `capture_text`, and `capture_value` from `tool_call_part.rs`, moved to one crate-visible place with named constants for each contract bound. `TOOL_CALL_CAPTURE_BUDGET_BYTES` (16 KiB) equals the contract Long bound.
  - When a tool part exceeds 40,960 bytes or a prompt expansion exceeds 24,576 bytes after field bounds, SCE truncates the largest S field further until the part fits. Metadata alone always fits these bounds.
  - SCE applies the ID bound to permission-mode strings and leaves membership in the permission-mode set to the Control Plane transformer, which drops unknown values.
  - Existing (non-"New") observation fields keep their current form. SCE applies no new bound to them, which keeps pre-plan payloads byte-identical.
  - A message whose part is withheld still exports. This matches the current behavior for withheld `mcp_tool` and `tool_failure` parts.

## Task stack

- [x] T01: `Record real Claude Code hook payload fixtures on two versions` (status:done)
  - Task ID: T01
  - Scope: In —
    - Capture real stdin payloads with a temporary local `cat > file` hook, in interactive and headless sessions, on the installed Claude Code 2.1.309 and on one newer release of at least 2.1.332. Install the newer release in an isolated scratch prefix, not globally.
    - Capture every event that the plan names. Commit the redacted payloads as `cli/src/services/hooks/fixtures/claude/<version>/<Event>[-<variant>].json`.
    - Write a `README.md` that records the following:
      - Both versions.
      - Every hook that could not be produced on either version, marked deferred with its reason.
      - Whether `SubagentStop` carries a completion identifier, with a resumed subagent completing twice.
      - Whether `prompt_id` is present per event.
      - Whether Claude 2.1.309 tolerates unknown events.
      - Whether a second synchronous `WorktreeRemove` handler changes removal behavior.
      - An interactive validation record section that later tasks fill.
    - Add a `claude_fixture` test helper that loads the fixtures.
    Out — production code changes and permanent hook config.
  - Dependencies: none
  - Done when: Fixtures exist for both versions. The README marks each assumption confirmed or refuted from real payloads. The README marks each unproducible hook deferred. Refuted assumptions are copied into this plan's `Open questions`, and deferred hooks are removed from T13 scope, before T02 starts.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_fixture`; manual inspection of the README.
  - Completed: 2026-12-10
  - Deviation (user decision, 2026-12-10): The user upgraded the installed Claude Code to 2.1.337 and decided that only 2.1.337 is captured. No 2.1.309 fixtures are committed, and "both versions" in this task reads as "2.1.337". AC16, T14, and Full validation were narrowed to 2.1.337.
  - Files changed:
    - `cli/src/services/hooks/fixtures/claude/2.1.337/*.json` (56 redacted real payloads)
    - `cli/src/services/hooks/fixtures/claude/README.md`
    - `cli/src/services/hooks/claude_fixture.rs`
    - `cli/src/services/hooks/mod.rs` (test-only `mod claude_fixture`)
    - `flake.nix` (adds `cli/src/services/hooks/fixtures` to `workspaceSrc` so Nix test builds can load the fixtures)
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - Captured headless (`claude -p`) and interactive (pty-driven TUI) sessions on 2.1.337 with a temporary `cat > file` hook in a scratch repository. 23 events were produced and are committed as fixtures.
    - The README records each contract claim as confirmed or refuted, `prompt_id` presence per event, the absence of a `SubagentStop` completion identifier, unknown-event tolerance, the `WorktreeRemove` result, and the deferred hooks.
    - Deferred hooks: `WorktreeRemove`, `InstructionsLoaded`, `DirectoryAdded`, `PermissionDenied` (fixture only), `Elicitation`, `ElicitationResult`, and `TeammateIdle`. They were removed from T13 scope.
    - The `claude_fixture` helper exposes `claude_fixture(name)` and `claude_fixture_names()`. Its tests check:
      - Each event name matches its file name.
      - Every validated event is covered.
      - Paths are redacted.
      - The three resumed-subagent completions share an `agent_id` and have no completion-identifier field.
  - Verify results:
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_fixture`: passed (4 passed, 0 failed).
    - `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`: passed.
    - Manual README inspection: done.
  - Context impact: localized. The change adds test-only fixtures and a helper, with no production behavior change. The plan's Open questions and the T13, T14, and AC16 scope changed.
  - Context synchronization: synced

- [x] T02: `Make the export boundary fail closed` (status:done)
  - Task ID: T02
  - Scope: In — In `agent_trace_export/mod.rs`:
    - Add the SQL exclusions `substr(message_id, 1, 9) <> 'cc:local:'` (messages and parts) and `substr(observation_id, 1, 6) <> 'local-'` (observations), with the prefix constants defined next to the writers.
    - Add a `type IN (...)` allowlist of existing exportable part types to `read_parts_after`.
    - Add `AgentObservationPayload::to_remote() -> Option<AgentObservationPayload>`. It returns `None` for local-only variants.
    - Add a typed `ToolCallPart` remote projection that re-bounds to 16 KiB and drops local-only fields.
    - Export only re-serialized projections. Withhold rows that fail to parse or project, and log `sce.sync.export_row_withheld` with the row ID only.
    - Page internally until at least one exportable row is collected or the table end is reached.
    - Add sync tests covering local-only rows, withheld rows, gaps, and trailing local-only rows.
    Out — schema changes, capture changes, sync-loop changes, control-plane changes, and older-binary handling.
  - Dependencies: none
  - Done when: AC5 and AC6 tests pass. Byte-identity tests cover every existing observation variant and existing `mcp_tool`/`tool_failure` rows written by the current code.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/Cargo.toml` (enables `serde_json` `float_roundtrip`)
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/agent_trace_export/mod.rs`
    - `cli/src/services/hooks/mod.rs`
    - `cli/src/services/hooks/tool_call_part.rs`
    - `cli/src/services/sync/command.rs`
    - `cli/src/services/sync/sync.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - The export readers exclude `cc:local:` message IDs and `local-` observation IDs in SQL, and `read_parts_after` reads only allowlisted part types.
    - `mcp_tool` and `tool_failure` text is re-serialized through `remote_tool_call_part_text` with the 16 KiB bound. Observation payloads are re-serialized through `AgentObservationPayload::to_remote()`.
    - A row that fails to deserialize or does not round-trip (unknown field) is withheld and logged as `sce.sync.export_row_withheld` with its row ID. The reader pages past it.
  - Deviations:
    - `AgentTraceExportReader::new` takes a logger, so `sce sync` now passes its logger through `command.rs` and `sync.rs`. The sync loop is unchanged.
    - `serde_json` `float_roundtrip` is enabled so re-serialized floats in stored tool payloads stay byte-identical.
    - AC5 (withhold unknown fields) takes precedence over the Assumptions wording that unknown fields are dropped.
    - Existing test observation payloads without `source` do not deserialize and are now withheld, so those fixtures gained `source`.
  - Verify results:
    - `... test ... agent_trace_export`: passed (8 passed).
    - `... test ... local_only_export`: passed (6 passed).
    - `... test ... services::sync`: passed (17 passed).
    - Full `test`: passed. `clippy --all-targets -- -D warnings` and `fmt --check`: passed.
  - Context impact: cross-domain. Sync export behavior, the export reader contract, and the local-only ID namespaces changed. The database schema is unchanged.
  - Context synchronization: synced

- [x] T03: `Persist ordered Claude conversation events in one transaction` (status:done)
  - Task ID: T03
  - Scope: In —
    - Extend `TursoDb::execute_transactional_insert_pair_if_absent` to an ordered list of pairs. Each pair is checked for existence and inserted only when absent, in one `BEGIN IMMEDIATE` transaction with the existing retry policy.
    - Add `RepositoryAgentTraceDb::insert_conversation_events(...) -> Result<Vec<bool>>`, and keep `insert_conversation_event` as a wrapper.
    - Change `transform_claude_event` to return `Result<Vec<ConversationEvent>>`.
    Out — new captured events and behavior changes.
  - Dependencies: none
  - Done when: Existing Claude and Codex tests pass unchanged. A mid-list failure rolls back every row. A replayed list writes nothing.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml transaction_tests`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml conversation_trace`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml codex`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/db/mod.rs`
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/agent_trace_db/repository.rs`
    - `cli/src/services/agent_trace_db/transaction_tests.rs`
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `execute_transactional_insert_pairs_if_absent` replaces the single-pair helper. It applies an ordered list of `InsertPairIfAbsent` in one `BEGIN IMMEDIATE` transaction with the existing retry policy, and returns one inserted flag per pair.
    - `RepositoryAgentTraceDb::insert_conversation_events` was added, and `insert_conversation_event` wraps it. Every pair is checked for message/part agreement before any write.
    - `transform_claude_event` returns `Result<Vec<ConversationEvent>>`. An empty list means nothing is written.
  - Deviations:
    - The `claude_transforms` test helper and the injected-failure call in `transaction_tests` were adapted to the new signatures. Their assertions are unchanged.
  - Verify results:
    - `... test ... transaction_tests`: passed (7 passed).
    - `... test ... conversation_trace`: passed (11 passed).
    - `... test ... codex`: passed (41 passed).
    - Full `test`, `clippy --all-targets -- -D warnings`, and `fmt --check`: passed.
  - Context impact: localized. Internal persistence and transform signatures changed, with no change to captured events, behavior, or schema.
  - Context synchronization: synced

- [x] T04: `Make Claude conversation-trace capture silent on stdout` (status:done)
  - Task ID: T04
  - Scope: In — Make `persist_claude_conversation_event` and the Claude fail-open paths in `conversation_trace.rs` return empty stdout for every Claude event, including `UserPromptSubmit`. Move the persisted, replayed, and ignored outcome text to logger debug events. Update the tests that assert the old stdout. Out — the stdout of the OpenCode, Pi, and Codex paths.
  - Dependencies: T03
  - Done when: AC13 passes, and a real `UserPromptSubmit` no longer injects `conversation-trace hook persisted ...` into the model context.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml silent_claude_stdout`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml conversation_trace`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/hooks/conversation_trace.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - Claude events on `conversation-trace` return empty stdout for persisted, replayed, ignored, DB-open failure, and error outcomes.
    - Outcomes are debug events: `sce.hooks.conversation_trace.claude_event_persisted`, `claude_event_replayed` (both with `part_type`), and `claude_event_ignored`.
    - Normalized (OpenCode and Pi) output is unchanged.
  - Deviations:
    - When stdin cannot be read or is not a JSON object, the producer is unknown, so the existing fail-open text is kept.
  - Verify results:
    - `... test ... silent_claude_stdout`: passed (3 passed).
    - `... test ... conversation_trace`: passed (14 passed).
    - Full `test` (964 passed), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed.
    - Built binary with the 2.1.337 `UserPromptSubmit` fixture in a scratch repository: exit 0, 0 stdout bytes, event persisted. No live Claude Code session was run.
  - Context impact: localized. Claude `conversation-trace` stdout changed; captured rows and schema are unchanged.
  - Context synchronization: synced

- [x] T05: `Store complete tool payloads locally with an explicit resource limit` (status:done)
  - Task ID: T05
  - Scope: In — In `tool_call_part.rs`:
    - Capture with `TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES` (8 MiB). Keep the 16 KiB constant only for the T02 projection.
    - Add optional `agent_id`, `agent_type`, `duration_ms`, `effort_level`, `mcp_server`, and `prompt_id`.
    - Log `sce.hooks.conversation_trace.capture_truncated` with no payload content.
    Out — new part types and new events.
  - Dependencies: T02
  - Done when: AC4 passes, and the exported text of the same rows equals the 16 KiB-bounded remote form.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_part`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/hooks/tool_call_part.rs`
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `cli/src/services/agent_trace_export/mod.rs` (tests only)
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `mcp_tool` and `tool_failure` capture keeps each `input`, `response`, and `error` up to `TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES` (8 MiB). A larger payload is replaced by a prefix, flagged, and keeps its original byte count.
    - The part stores optional `agent_id`, `agent_type`, `duration_ms`, `effort_level` (from `effort.level`), `mcp_server`, and `prompt_id`.
    - `remote_tool_call_part_text` bounds each payload to 16 KiB and drops those fields.
    - A replaced payload logs the warning `sce.hooks.conversation_trace.capture_truncated` with the session ID and no payload content.
  - Deviations:
    - The `local_only_export` test that used `agent_id` as its unknown field now uses `future_field`, because `agent_id` is a known local-only field.
  - Verify results:
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_part`: passed (3 passed).
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`: passed (8 passed).
    - Full `test` (966 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed.
  - Context impact: localized. Local tool-call part content and size limit changed. Exported shape and schema are unchanged.
  - Context synchronization: synced

- [x] T06: `Capture every successful Claude tool execution` (status:done)
  - Task ID: T06
  - Scope: In —
    - Add `PartType::ToolResult` and `claude_tool_result_event` through the shared `tool_call_event`, with namespace `cc:local:result`.
    - Replace `("PostToolUse", _) => Ok(None)`.
    - `Write` and `Edit` yield the unchanged patch event plus a `tool_result` event, in one transaction.
    - Reject `tool_result` on the normalized path.
    - Add fixture-backed tests for Bash, Read, Grep, Glob, Agent, Skill, WebSearch, and `FutureTool`.
    Out — `PreToolUse`, `PostToolBatch`, and `diff-trace` or mutation-scope changes.
  - Dependencies: T03, T04, T05
  - Done when: AC1 and AC2 pass. The patch attribution, `diff-trace`, and mutation-scope tests pass unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transforms`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml diff_trace`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_mutation_scope`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `cli/src/services/hooks/tool_call_part.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - A successful non-MCP `PostToolUse` of any tool name persists a `tool_result` part with message ID `cc:local:result:<tool_use_id>`.
    - `Write` and `Edit` persist the unchanged patch part and the result part in one transaction.
    - The normalized OpenCode and Pi path rejects `tool_result`.
  - Deviations:
    - A `Write` or `Edit` without `tool_use_id` still persists its patch, with no result part. Any other successful tool without `tool_name` or `tool_use_id` is a fail-open validation error.
    - Existing tests that asserted one row per `Write`, or an ignored successful Bash call, were updated.
  - Verify results:
    - `... test ... claude_transforms`: passed (6 passed).
    - `... test ... diff_trace`: passed (6 passed).
    - `... test ... claude_mutation_scope`: passed (49 passed).
    - `... test ... conversation_trace` (AC2): passed (16 passed).
    - Full `test` (969 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed.
  - Context impact: localized. Claude successful tool executions are now captured locally. Exported data and schema are unchanged.
  - Context synchronization: synced

- [x] T15: `Bound export memory with a separate internal parts page size` (status:done)
  - Task ID: T15
  - Origin: User request during T06 (2026-12-10).
  - Scope: In — In `agent_trace_export/mod.rs`, read parts at most eight rows at a time, project each page before reading the next, and accumulate until the batch limit or the table end, through `read_projected_after`. Add tests, measure memory with a large-payload workload, and update the plan and context. Out — new dependencies, streaming abstractions, migrations, and changes to the sync loop or Control Plane.
  - Dependencies: T02, T05
  - Done when: AC17 passes, and a large-payload measurement shows lower peak memory.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_export/mod.rs`
    - `context/sce/agent-trace-export-readers.md`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `PARTS_READ_PAGE_SIZE` (8) is separate from `AGENT_TRACE_EXPORT_BATCH_SIZE` (100). `read_projected_after` fills a batch across pages and never requests more rows than the batch still needs.
    - Memory measurement (temporary debug-build test, not committed): one `read_parts_after(0, 100)` over 100 `mcp_tool` parts, each with an 8 MiB input and an 8 MiB response. Process peak RSS (`VmHWM`) was 1881 MiB before and 348 MiB after, from a 79 MiB start, with 100 rows and 3,294,700 exported text bytes in both runs.
  - Deviations:
    - Observations share the helper, so their batches also fill past withheld rows. Their page size stays equal to the limit.
    - Part types that are exported unbounded (`text`, `reasoning`, `patch`, `question`, `turn_failure`) still accumulate up to the batch size, as before.
  - Verify results:
    - `... test ... agent_trace_export`: passed (11 passed).
    - `... test ... local_only_export`: passed (9 passed).
    - `... test ... services::sync`: passed (17 passed).
    - Full `test` (972 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed.
  - Context impact: localized. Export reader memory use and batch filling changed. Exported content, batch size, cursors, and schema are unchanged.
  - Context synchronization: synced

- [x] T07: `Capture attempted Claude tool calls from PreToolUse` (status:done)
  - Task ID: T07
  - Scope: In —
    - Add `PartType::ToolCall` and `ToolCallOutcome::Requested { permission_mode }`.
    - Add the `PreToolUse` arm, which builds `cc:local:attempt:<tool_use_id>` with the complete input and the T05 metadata.
    - Add a separate synchronous `PreToolUse` registration in `claude-content.pkl` for `conversation-trace`, with no matcher and `timeout: 5`. Regenerate `.claude/settings.json`.
    - Add a `tool_call_lifecycle` test. Denial comes only from a reported `ClaudePermissionDenied` observation.
    Out — changes to the `sce policy bash` and `claude-mutation-scope` registrations, and any denial heuristic.
  - Dependencies: T06
  - Done when: AC3 passes. The existing `PreToolUse` entries are byte-identical next to the new entry.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_lifecycle`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge`; `nix run .#pkl-check-generated`
  - Completed: 2026-12-10
  - Files changed:
    - `.claude/settings.json`
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `cli/src/services/hooks/tool_call_part.rs`
    - `config/pkl/renderers/claude-content.pkl`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `PreToolUse` for any tool name, MCP included, persists a `tool_call` part with message ID `cc:local:attempt:<tool_use_id>`, status `requested`, the complete input, the T05 metadata, and `permission_mode` when supplied.
    - A requested part keeps the common shape with `truncated: false` and `original_bytes: 0`. It is not exportable, and the normalized OpenCode and Pi path rejects `tool_call`.
    - A separate synchronous `conversation-trace` registration on `PreToolUse` (no matcher, `timeout: 5`) was added. The existing entries are unchanged.
  - Deviations:
    - The `tool_call_lifecycle` tests live in `claude_observation/tests.rs`, so denial goes through the real `PermissionDenied` observation path.
  - Verify results:
    - `... test ... tool_call_lifecycle`: passed (2 passed).
    - `... test ... config_merge`: passed (22 passed).
    - `nix run .#pkl-check-generated`: passed, and the generated hooks equal the repository `.claude/settings.json` hooks.
    - Full `test` (974 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. Attempted Claude tool calls are now captured locally. Exported data and schema are unchanged.
  - Context synchronization: synced

- [x] T08: `Capture model-visible tool results from PostToolBatch` (status:done)
  - Task ID: T08
  - Scope: In —
    - Add `ToolCallOutcome::Delivered { response }` and `batch_index`.
    - Map each `tool_calls` item, in order, to a `tool_result` event with ID `cc:local:batch:<tool_use_id>`. An item without an ID is skipped with a diagnostic.
    - Persist all items through one `insert_conversation_events` call.
    - Add a synchronous `PostToolBatch` registration with `timeout: 5`.
    Out — merging batch results with `PostToolUse` results.
  - Dependencies: T06
  - Done when: AC7 passes, including replay and the coexistence of `cc:local:result:` and `cc:local:batch:` parts for one `tool_use_id`.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml post_tool_batch`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml replay`; `nix run .#pkl-check-generated`
  - Completed: 2026-12-10
  - Files changed:
    - `.claude/settings.json`
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `cli/src/services/hooks/tool_call_part.rs`
    - `config/pkl/renderers/claude-content.pkl`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - One `PostToolBatch` persists one `tool_result` part per identified item, in one transaction, with message ID `cc:local:batch:<tool_use_id>`, status `delivered`, the model-visible `response`, and the item's input position as `batch_index`.
    - Session, agent, effort, and prompt metadata come from the batch payload. `delivered` does not imply success.
    - A synchronous `conversation-trace` registration on `PostToolBatch` (`timeout: 5`) was added.
  - Deviations:
    - An item without `tool_name`, or one that is not an object, is skipped like an item without `tool_use_id`. Skips log `sce.hooks.conversation_trace.batch_item_skipped` with a count.
    - A skipped item leaves a gap in `batch_index`.
  - Verify results:
    - `... test ... post_tool_batch`: passed (4 passed).
    - `... test ... replay`: passed (14 passed).
    - `nix run .#pkl-check-generated`: passed, and the generated hooks equal the repository `.claude/settings.json` hooks.
    - Full `test` (978 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. Model-visible tool results are now captured locally. Exported data and schema are unchanged.
  - Context synchronization: synced

- [x] T09: `Capture Claude prompt expansions` (status:done)
  - Task ID: T09
  - Scope: In —
    - Add `PartType::PromptExpansion` and a `UserPromptExpansion` arm. The arm builds a `user` message and a `prompt_expansion` part with `{ expansion_type, command_name, command_args, command_source, prompt, prompt_id }`.
    - Always use the message ID `cc:local:expansion:<uuidv7>` with a fresh UUIDv7. `prompt_id` is correlation metadata only, because multiple expansions can share one `prompt_id`.
    - Store `prompt` exactly as received. In the real fixtures it is the original slash-command invocation (for example `/ping hello world`), not the expanded instructions.
    - Add a synchronous registration with `timeout: 5`.
    Out — reconstructing the expanded instructions, and reading skill files or transcripts.
  - Dependencies: T02, T04
  - Done when: AC9 passes. A test proves that two expansions with the same `prompt_id` both persist.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml prompt_expansion`; `nix run .#pkl-check-generated`
  - Completed: 2026-12-10
  - Files changed:
    - `.claude/settings.json`
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `config/pkl/renderers/claude-content.pkl`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `UserPromptExpansion` persists a `user` message and a `prompt_expansion` part with a fresh `cc:local:expansion:<uuidv7>` message ID. The part holds `expansion_type`, `command_name`, `command_args`, `command_source`, `prompt` as received, and `prompt_id`.
    - The part type is not exportable, and the normalized OpenCode and Pi path rejects it.
    - A synchronous `conversation-trace` registration on `UserPromptExpansion` (`timeout: 5`) was added.
  - Deviations:
    - `command_name` and `prompt` are required, so an event without either writes nothing and fails open. The other part fields are `null` when Claude omits them.
  - Verify results:
    - `... test ... prompt_expansion`: passed (3 passed).
    - `nix run .#pkl-check-generated`: passed, and the generated hooks equal the repository `.claude/settings.json` hooks.
    - Full `test` (981 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. Claude prompt expansions are now captured locally. Exported data and schema are unchanged.
  - Context synchronization: synced

- [x] T10: `Persist every subagent final response from SubagentStop` (status:done)
  - Task ID: T10
  - Scope: In — In `claude_observation.rs`, when `SubagentStop` has a non-empty `agent_type`, `agent_id`, and `last_assistant_message`:
    - Build an `assistant` `text` `ConversationEvent` with ID `cc:local:subagent:<agent_id>:<completion>`. `<completion>` is a fresh UUIDv7.
    - Persist it through `insert_conversation_events` on the already-open DB, after the lifecycle append and before usage capture. Each write fails open independently.
    Out — schema changes, parent inference, and usage changes.
  - Dependencies: T01, T02, T03
  - Done when: AC10 passes. Two completions under one `agent_id` persist two messages, internal agents persist none, and usage tests pass unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml subagent_response`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - An eligible `SubagentStop` persists an `assistant` message and a `text` part holding `last_assistant_message` as received, with message ID `cc:local:subagent:<agent_id>:<uuidv7>`, after the lifecycle append and before usage capture.
    - An empty or missing `agent_type` persists no response. Lifecycle observations and usage capture are unchanged.
    - A failed response write logs `sce.hooks.claude_observation.subagent_response_write_failed` and fails open.
  - Deviations:
    - The `agent_type` filter is a user decision of 2026-12-10 and narrows AC10.
    - A whitespace-only `last_assistant_message` counts as empty.
  - Verify results:
    - `... test ... subagent_response`: passed (4 passed, using the real 2.1.337 resumed and internal-agent fixtures).
    - `... test ... claude_observation`: passed (29 passed), with the existing usage tests unchanged.
    - Full `test` (985 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. Responses of typed Claude subagents are now captured locally. Exported data and schema are unchanged.
  - Context synchronization: synced

- [x] T11: `Extend existing Claude lifecycle observations and add versions` (status:done)
  - Task ID: T11
  - Scope: In — Add optional, local-only fields to these variants:
    - `ClaudeSessionStart`: `cwd`, `session_title`, `agent_type`, `permission_mode`, `prompt_id`, `seconds_since_last_response`, `context_tokens`, `prompt_cache_likely_expired`, `estimated_cache_write_usd`, `sce_version` (always set from `PACKAGE_VERSION`), and `claude_path_version`.
    - `ClaudeModelSwitch`: `requested_model`, `context_tokens`, `prompt_cache_warm`, `cache_ttl`, `estimated_cache_write_usd`, and `pricing`.
    - `ClaudePreCompact`: `custom_instructions`.
    - `ClaudePostCompact`: `compact_summary`.
    - `ClaudePermissionRequest`: `tool_input`, `permission_suggestions`, `mcp_server`, and `effort_level`.
    - `ClaudePermissionDenied`: `tool_input`, `mcp_server`, and `effort_level`.
    - `ClaudeSubagentStop`: `agent_transcript_path`, `stop_hook_active`, `effort_level`, complete `background_tasks`, and complete `session_crons`.
    Also:
    - `to_remote` clears these fields.
    - `claude --version` runs once on `SessionStart`, with a 2-second timeout. Code comments and context state the `PATH` limitation.
    Out — new variants and registrations.
  - Dependencies: T02
  - Done when: AC11 and AC12 pass for the existing variants. Pre-plan payloads deserialize. Exported payloads equal the pre-plan shape.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml session_start_versions`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/agent_trace_db/agent_observation_tests.rs`
    - `cli/src/services/agent_trace_export/mod.rs`
    - `cli/src/services/agent_trace_sync/control_plane.rs` (tests only)
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - The seven existing lifecycle variants store the listed fields. `to_remote` clears them, so exported payloads keep the pre-plan shape.
    - Every `ClaudeSessionStart` stores `sce_version`. `claude_path_version` comes from one `claude --version` call with a 2-second timeout, only on `SessionStart`, and fails open. It identifies the executable that `PATH` resolves.
  - Deviations:
    - A new optional field with an unexpected JSON type is omitted and does not drop the observation.
    - `claude_path_version` is the first token of the command output.
    - The new observation fields are stored complete, without the tool-payload capture limit.
    - Because observation rows can now be large, export reads them eight at a time, as it reads parts (`PAYLOAD_READ_PAGE_SIZE`). This changes the T15 note that observation page size equals the limit.
    - Existing tests that compare typed or raw observation rows now compare their remote form.
  - Verify results:
    - `... test ... agent_observation`: passed (24 passed).
    - `... test ... session_start_versions`: passed (3 passed).
    - `... test ... local_only_export`: passed (10 passed).
    - Full `test` (992 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. Claude lifecycle observations store more local-only fields, and export reads observations in smaller pages. Exported shape and schema are unchanged.
  - Context synchronization: synced

- [x] T16: `Capture prompt_id on every Claude lifecycle observation` (status:done)
  - Task ID: T16
  - Origin: User request after T11 (2026-12-10).
  - Scope: In — optional local-only `prompt_id` on the eight lifecycle variants that lacked it, cleared by `to_remote`, with capture and export tests. Out — migrations, transcript reads, new abstractions, deduplication changes, and Control Plane changes.
  - Dependencies: T11
  - Done when: AC12 `prompt_id` passes, and exported payload shapes are unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/agent_trace_db/agent_observation_tests.rs`
    - `cli/src/services/agent_trace_export/mod.rs` (tests only)
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `context/sce/agent-trace-db.md`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - Every lifecycle variant stores a supplied `prompt_id`. A missing, empty, or non-string value is omitted. Observation identities and exported payloads are unchanged.
    - `PermissionDenied` has no real fixture, so its tests use a synthetic payload.
  - Verify results:
    - `... test ... agent_observation`: passed (25 passed).
    - `... test ... local_only_export`: passed (10 passed).
    - Full `test` (993 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. Local lifecycle observations gain correlation metadata.
  - Context synchronization: synced

- [x] T12: `Add local Stop and UserPromptSubmit lifecycle observations` (status:done)
  - Task ID: T12
  - Scope: In —
    - Add `ClaudeStop { stop_hook_active?, background_tasks?, session_crons?, permission_mode?, effort_level?, prompt_id? }`, with the complete arrays as JSON values.
    - Add `ClaudeUserPromptSubmit { prompt_id?, session_title?, permission_mode? }`.
    - Add `AgentObservationPayload::is_local_only()`. `insert_agent_observation` uses it to write `local-<uuidv7>` IDs.
    - Append the new observations on the already-registered `Stop` and `UserPromptSubmit` handlers, next to the unchanged usage capture.
    Out — duplicating the prompt or response text.
  - Dependencies: T02
  - Done when: Each event appends one `local-` row that the reader excludes. Usage capture is unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/agent_trace_export/mod.rs` (tests only)
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `Stop` appends one `claude_stop` observation and `UserPromptSubmit` one `claude_user_prompt_submit` observation, on the already-registered handlers. Neither holds prompt or response text, except what `background_tasks` and `session_crons` carry.
    - Both variants are local-only: `is_local_only()` gives their rows `local-<uuidv7>` IDs, and `to_remote()` returns `None`.
    - Usage capture is unchanged.
  - Deviations:
    - Every optional field of these two variants, `agent_id` included, is parsed leniently, so an invalid value cannot abort usage capture.
    - Existing tests that expected no lifecycle row on `Stop` or `UserPromptSubmit` were updated.
  - Verify results:
    - `... test ... claude_observation`: passed (38 passed).
    - `... test ... local_only_export`: passed (10 passed).
    - Full `test` (995 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. `Stop` and `UserPromptSubmit` now append local-only observations. Exported data and schema are unchanged.
  - Context synchronization: synced

- [x] T13: `Register and capture additional validated Claude lifecycle hooks` (status:done)
  - Task ID: T13
  - Scope: In —
    - For each hook that T01 validated at runtime, add a local-only typed variant and a parser branch: `ConfigChange`, `CwdChanged`, `PreSkillShellCommand`, `TaskCreated`, `TaskCompleted`, `Notification`, and `Setup`. Use only the fields seen in real payloads and in the contract. T01 deferred `InstructionsLoaded`, `DirectoryAdded`, `TeammateIdle`, `Elicitation`, `ElicitationResult`, and `WorktreeRemove` (see the fixtures README).
    - Register `claude-observation` for each validated hook, synchronously with `timeout: 5`.
    - Regenerate `.claude/settings.json`, and update the `config_merge.rs` and doctor tests.
    Out — `PreModelSwitch`, `WorktreeCreate`, `FileChanged`, `MessageDisplay`, every hook that T01 deferred, decision output, and the existing `WorktreeRemove` mutation-scope handler.
  - Dependencies: T01, T12
  - Done when: AC12 and AC14 pass for the validated hooks. Each real fixture persists one `local-` row. Partial payloads exit 0 with no stdout. Doctor reports regenerated settings as current.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml fail_open`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml doctor`; `nix run .#pkl-check-generated`
  - Completed: 2026-12-10
  - Files changed:
    - `.claude/settings.json`
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `cli/src/services/setup/config_merge.rs`
    - `config/pkl/renderers/claude-content.pkl`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `ConfigChange`, `CwdChanged`, `PreSkillShellCommand`, `TaskCreated`, `TaskCompleted`, `Notification`, and `Setup` each append one local-only typed observation with a `local-` ID. None is exported.
    - Each has a synchronous `claude-observation` registration with `timeout: 5`. `.claude/settings.json` was regenerated.
  - Deviations:
    - Only identifying fields are required (`source`; `old_cwd` and `new_cwd`; `tool_name` and `tool_use_id`; `task_id`; `notification_type`; `trigger`). Other fields are omitted when absent or invalid, including `agent_id`.
    - `title`, `teammate_name`, and `team_name` come from the documented contract and appear in no real fixture. `scratchpad_dir` is not captured.
    - No doctor test was changed. Doctor currency uses `claude_settings_fragment_is_current`, which the new `config_merge` test checks against the embedded settings.
  - Verify results:
    - `... test ... claude_observation`: passed (41 passed).
    - `... test ... fail_open`: passed (2 passed).
    - `... test ... config_merge`: passed (23 passed).
    - `... test ... doctor`: passed (44 passed).
    - `nix run .#pkl-check-generated`: passed.
    - Full `test` (999 passed in the main binary), `clippy --all-targets -- -D warnings`, and `fmt --check`: passed. No live Claude Code session was run.
  - Context impact: localized. Seven more Claude lifecycle events are captured locally. Exported data and schema are unchanged.
  - Context synchronization: synced

- [x] T14: `Add a headless Claude hook capture smoke script` (status:done)
  - Task ID: T14
  - Scope: In — Add `scripts/claude-hook-capture-smoke.sh`. For each `--claude <path>` it does the following:
    1. Creates a scratch repository and runs `sce setup --claude`.
    2. Runs fixed `claude -p` scenarios: parallel Read and Grep batches, Bash, Write, a failing tool, a `/sce-plan` expansion, and a twice-resumed subagent.
    3. Queries the Agent Trace DB.
    4. Checks completeness against a hook-invocation log that the temporary wrapper writes.
    5. Checks batch order, the absence of lost rows under contention, and p95 hook wall time of at most 250 ms.
    6. Checks that the current binary's `AgentTraceExportReader` output contains no local-only row.
    7. Prints a pass/fail report.
    Also record the interactive session results in the fixtures README.
    Out — CI wiring, because the script needs Claude credentials, and older-binary or downgrade checks.
  - Dependencies: T07, T08, T09, T10, T11, T13
  - Done when: The script passes on Claude Code 2.1.337 (user decision, 2026-12-10: 2.1.337 only). The README contains the interactive validation record for 2.1.337.
  - Verify: `nix develop -c ./scripts/claude-hook-capture-smoke.sh --claude <2.1.337 path>`
  - Completed: 2026-12-10
  - Files changed:
    - `scripts/claude-hook-capture-smoke.sh`
    - `cli/src/services/agent_trace_export/mod.rs` (ignored test only)
    - `cli/src/services/hooks/fixtures/claude/README.md`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - The smoke script runs four headless scenarios in a scratch repository with a logging `sce` wrapper, and prints a pass/fail report. It builds a release `sce` unless `--sce-bin` is given, and takes `SCE_SMOKE_MODEL` (default `sonnet`).
    - The ignored test `claude_smoke_database_exports_no_local_only_row` runs `AgentTraceExportReader` over the smoke database and dumps the rows that the script checks.
    - The fixtures README records the interactive 2.1.337 session.
  - Deviations:
    - The script needs one test-only Rust entry point, because no CLI command exposes the export reader.
    - The error-log check counts, and does not fail on, `usage_capture_failed` for a transcript that does not exist yet. This happens on the first `UserPromptSubmit` of each session, and `main` registers the same usage capture.
    - Observation: in the interactive session, a Write rejected at the permission prompt produced an attempt part only, with no `PostToolBatch` item. This matches AC3 "no completion observed". The headless refusal fixture (`PostToolBatch-permission_declined`) did produce a batch item.
  - Verify results:
    - `nix develop -c ./scripts/claude-hook-capture-smoke.sh --claude /home/davidabram/.bun/bin/claude` (2.1.337): passed. 112 hook calls, p95 58 ms, max 66 ms.
    - `fmt --check`, `clippy --all-targets -- -D warnings`, and `test agent_trace_export` (12 passed, 1 ignored): passed.
  - Context impact: localized. The change adds a manual validation script, a test-only entry point, and a validation record. No production behavior changed.
  - Context synchronization: synced

- [x] T17: `Vendor the Control Plane remote contract as SCE test fixtures` (status:done)
  - Task ID: T17
  - Scope: In —
    - Copy the Control Plane PR #224 fixtures (`agent_observations_extended.jsonl`, `agent_observations_new_types.jsonl`, `sce_conversation_parts.jsonl`, `sce_conversation_messages.jsonl`) from commit `56b057f` (identical to `b1501e95`) into `cli/src/services/agent_trace_export/fixtures/control_plane/`.
    - Add `remote-contract.json`: the field allowlist, value kinds, requiredness, data class, and bound of every part shape, observation type, and nested value, and the identity table, transcribed from the three contract documents and `agent-observation-added-fields.ts`.
    - Add a `README.md` with Control Plane commit `56b057f`, the source files, the decision `context/decisions/2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md`, and the update procedure.
    - Add a test-only `control_plane_contract` module with checkers for a part row, an observation row, and an identity.
    - Add the fixture directory to `flake.nix` `workspaceSrc`.
    Out — production code changes.
  - Dependencies: none
  - Done when: AC18 passes. The checker accepts every vendored fixture row and rejects planted violations.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane_contract`; `nix flake check`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_export/fixtures/control_plane/` (`agent_observations_extended.jsonl`, `agent_observations_new_types.jsonl`, `sce_conversation_parts.jsonl`, `sce_conversation_messages.jsonl`, `remote-contract.json`, `README.md`)
    - `cli/src/services/agent_trace_export/control_plane_contract.rs`
    - `cli/src/services/agent_trace_export/control_plane_contract/tests.rs`
    - `cli/src/services/agent_trace_export/mod.rs` (`#[cfg(test)]` module declaration only)
    - `flake.nix`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - The four Control Plane fixtures are copied byte for byte from commit `56b057f` with `git show`.
    - `remote-contract.json` records, for every part shape, observation type, and nested value:
      - the field allowlist
      - value kinds
      - requiredness
      - data class
      - bounds and the "New" marker
    - It also records the outbound row keys and the identity templates.
    - The crate-visible, test-only `control_plane_contract` module provides `check_part_row`, `check_message_row`, `check_part`, `check_observation_row`, `check_observation_payload`, and `check_observation_identity`. Each returns typed `Violation` values.
    - 25 tests cover the following:
      - Every vendored part, message, and observation row is accepted.
      - The fixture metadata and content split agrees with the transcribed data classes.
      - The fixtures exercise every structured part field and every new observation field.
      - Planted violations are rejected: unlisted fields at the top level and nested, wrong kinds, status rules, and local-only or mismatched identities.
      - Bounds are checked at exactly the bound and one byte over, with JSON escapes and multi-byte characters: the ID, Long, Nested, and Elements bounds, the 40,960 and 24,576 part text bounds, the subagent response bound, and the existing 512 UTF-16 code unit rule.
  - Deviations and checker interpretations (recorded in the fixtures README):
    - Permission mode membership is not enforced, per the plan assumption. Membership is left to the transformer.
    - `Req*` fields are treated as required.
    - The 65,536-byte payload bound fails only a payload that holds a new S field. Reason: the transformer never drops existing fields, so an oversized `claude_model_usage` payload is valid. The payload bound is measured on the stored form, where the transformer replaces each `json` field (`tool_input`) with its JSON text string. The `tool_input` field bound still uses the submitted value. Fixed 2026-12-10 after T17 completed; regression tests cover nested JSON, escaped `"` and `\`, multibyte characters, and payloads that fit before the conversion but exceed the bound after it.
    - The checker accepts `content_omitted: true` as the contract allows. The T18 and T19 projection tests assert that SCE never sets it.
    - The new files had to be `git add -N` (intent-to-add) so that `nix flake check` sees them.
  - Verify results:
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane_contract`: 25 passed (re-run 2026-12-10 after the payload-bound fix).
    - `nix flake check`: all checks passed.
    - `fmt --check` and `clippy --all-targets -- -D warnings`: passed.
  - Context impact: localized. The change adds test-only fixtures, a test-only checker, and a flake source entry. No production behavior changed.
  - Context synchronization: synced

- [x] T18: `Project tool-call parts to the Control Plane remote shape` (status:done)
  - Task ID: T18
  - Scope: In —
    - Move the JSON-encoded bounding helpers to one crate-visible place with named contract bound constants.
    - Extend `remote_tool_call_part_text` to project all four outcomes (`requested`, `success`, `error`, `delivered`), keep the approved metadata, project `mcp_server` through a dedicated `{name, source}` type, and apply the ID, Long, and 40,960-byte part bounds.
    - Add `tool_call` and `tool_result` to the `read_parts_after` allowlist. Their rows stay excluded by the `cc:local:` filter until T22.
    - Add `remote_tool_part` tests: real 2.1.337 fixtures project to text that the T17 checker accepts; boundary values at exactly the bound and one byte over, with multi-byte characters at the cut; over-bound required IDs are withheld; pre-plan rows stay byte-identical; unknown fields and variants stay withheld.
    Out — identity changes and other part types.
  - Dependencies: T17
  - Done when: AC19 passes, and the existing `agent_trace_export` and `local_only_export` tests pass with updated expectations only where metadata is now exported.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_tool_part`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_export/remote_bounds.rs` (new)
    - `cli/src/services/agent_trace_export/mod.rs`
    - `cli/src/services/hooks/tool_call_part.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - The new crate-visible `agent_trace_export::remote_bounds` module holds the JSON-encoded bounding helpers. These are `capture_value`, `capture_text`, and `json_string_bytes`. The module also holds the contract constants `ID_BOUND_BYTES` (3,074), `LONG_BOUND_BYTES` (16,384), and `TOOL_PART_TEXT_MAX_BYTES` (40,960). `TOOL_CALL_CAPTURE_BUDGET_BYTES` is removed, and local capture uses the same helpers. The capture tests moved with the helpers.
    - `remote_tool_call_part_text(part_type, stored)` projects all four outcomes. It runs these steps in order:
      - It withholds a row that does not round-trip, or whose status the part type does not allow. Allowed pairs: `tool_call`/`requested`, `tool_result`/`success` and `delivered`, `mcp_tool`/`success` and `error`, and `tool_failure`/`error`.
      - It withholds a row whose `tool_use_id` or `tool_name` is empty or over the ID bound, or whose stored byte count is not a safe integer.
      - It keeps the approved metadata. An optional string that is empty or over the ID bound is omitted, as are a `duration_ms` that is not a safe integer and a `batch_index` outside `delivered`.
      - It projects `mcp_server` through the typed `RemoteMcpServer {name, source}`. Each field has the ID bound. The whole value is omitted when it is not an object or keeps no field.
      - It bounds `input`, `response`, and `error` to the Long bound.
      - It then shrinks the largest content field by the excess until the text fits 40,960 bytes, and sets `input_truncated` or `truncated`. The original byte counts keep their stored values.
    - `read_parts_after` allows `tool_call` and `tool_result`. Their current rows stay excluded by the `cc:local:` filter.
    - Tests:
      - 7 `remote_tool_part` tests:
        - Every real 2.1.337 tool fixture projects unchanged and passes the T17 checker.
        - MCP server projection.
        - Long bound at the bound and one byte over, with a multi-byte character and an escaped character at the cut.
        - ID bounds on required fields (the row is withheld) and on optional fields (the field is omitted).
        - Safe-integer and status-scoped metadata.
        - 40,960 bytes exactly, and one byte over.
        - Status and part-type mismatches, unknown fields, unknown statuses, `content_omitted`, and non-tool part types are withheld.
      - A new `local_only_export` test: `tool_call` and `tool_result` rows export only outside the `cc:local:` namespace.
  - Expectation updates:
    - `oversized_tool_parts_are_bounded_to_16_kib_on_export` now expects `agent_id` to be exported.
    - `local_text_keeps_nested_payloads_that_upload_bounds`, renamed from `local_text_keeps_nested_payloads_and_metadata_that_upload_drops_or_bounds`, now expects the metadata and the projected `mcp_server` in the remote text.
    - The `post_tool_batch` test now expects delivered parts to project unchanged instead of being withheld.
  - Verify results:
    - `remote_tool_part`: 7 passed.
    - `agent_trace_export`: 40 passed, 1 ignored (smoke).
    - `local_only_export`: 11 passed, 1 ignored (smoke).
    - Also run: `conversation_trace` 23 passed, `tool_call_part` 9 passed, `control_plane_contract` 25 passed, `services::sync` 17 passed, and the full suite (1033 passed, 1 ignored).
    - `fmt --check` passed. `clippy --all-targets -- -D warnings` passed.
  - Deviations:
    - The projection takes the part type, so it can withhold status and part-type mismatches.
    - `remote_bounds.rs` is `git add -N` so that `nix flake check` sees it.
  - Context impact: localized to the export boundary. Exported tool part text now carries approved metadata and is bounded by the contract. The reader allowlist gains `tool_call` and `tool_result`. Identities are unchanged. `context/sce/agent-trace-export-readers.md` and the glossary describe the projection and allowlist.
  - Context synchronization: synced

- [x] T19: `Project prompt expansion and subagent response parts` (status:done)
  - Task ID: T19
  - Scope: In —
    - Add a typed `prompt_expansion` projection that reuses `PromptExpansionPart`, with the Long bounds on `prompt` and `command_args`, the 24,576-byte part bound, and ID bounds on the metadata.
    - Add `prompt_expansion` to the `read_parts_after` allowlist.
    - Bound `text` parts under a `cc:subagent:` message ID to 16,384 bytes as a JSON-encoded string. Leave other `text` parts unchanged.
    - Add `remote_prompt_expansion` and `remote_subagent_response` tests against the T17 checker and real fixtures.
    Out — identity changes.
  - Dependencies: T17, T18
  - Done when: AC20 passes.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_prompt_expansion`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_subagent_response`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/mod.rs` (`claude_transforms` is now `pub(crate)`)
    - `cli/src/services/hooks/tool_call_part.rs`
    - `cli/src/services/agent_trace_export/mod.rs`
    - `cli/src/services/agent_trace_export/remote_bounds.rs`
    - `cli/src/services/agent_trace_db/mod.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `PromptExpansionPart` is now owned and deserializable. The stored local shape is unchanged: every key is present, absent optionals are `null`, and `prompt` is always a string.
    - `remote_prompt_expansion_part_text(stored)` does the following:
      - It withholds a row that does not round-trip, which covers unknown fields and `content_omitted`. It also withholds a row whose `command_name` is empty or over the ID bound.
      - It omits an optional ID field (`expansion_type`, `command_source`, `prompt_id`) that is empty or over the bound.
      - It cuts `prompt` and `command_args` to the Long bound at a character boundary.
      - It omits `null` keys and an empty `prompt`. `command_args: ""` is kept, as the contract allows.
      - It then shrinks the content until the text fits 24,576 bytes.
    - `read_parts_after` allows `prompt_expansion` and routes it through the projection. Current rows stay excluded by the `cc:local:` filter until T22.
    - A `text` part whose message ID starts with the new `SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX` (`cc:subagent:`) is cut to 16,384 JSON-encoded bytes. Other `text` parts and other part types under that prefix export unchanged.
    - `is_remote_id` and `EMPTY_JSON_STRING_BYTES` moved from `tool_call_part.rs` to `remote_bounds.rs`. `PROMPT_EXPANSION_TEXT_MAX_BYTES` (24,576) was added there.
    - Tests:
      - 6 `remote_prompt_expansion` tests:
        - The real 2.1.337 `skill` and `slash_command` fixtures project to their own fields and pass the T17 checker.
        - `null` and empty-prompt omission.
        - The Long bound at the bound and one byte over, with multi-byte and escaped characters at the cut.
        - The 24,576-byte bound: exactly at the bound, one byte over, and both content fields at the Long bound with ID-bound metadata.
        - ID bounds that withhold the part or omit the field.
        - Unprojectable rows are withheld.
      - 2 `remote_subagent_response` tests:
        - The real 2.1.337 `SubagentStop` responses export unchanged and conform.
        - At the bound, one byte over, and an escaped character at the cut. Other `text` parts, a `cc:subagentish` ID, and a `reasoning` part under the prefix export unchanged. `cc:local:subagent:` rows are excluded.
      - A new `local_only_export` test: `prompt_expansion` exports projected, and only outside `cc:local:`.
  - Deviation: when the text exceeds 24,576 bytes, SCE splits the remaining content budget between `prompt` and `command_args`. A field below half keeps its size, and otherwise each gets half. The plan assumed it would truncate only the largest field. That approach was rejected because, when both fields sit at the Long bound, it emptied `prompt` and dropped it. Tool parts keep the T18 largest-field approach.
  - Verify results:
    - `remote_prompt_expansion`: 6 passed.
    - `remote_subagent_response`: 2 passed.
    - `agent_trace_export`: 43 passed, 1 ignored (smoke).
    - Also run:
      - `local_only_export`: 12 passed, 1 ignored.
      - `remote_tool_part`: 7 passed.
      - `conversation_trace`: 23 passed.
      - `claude_transforms`: 12 passed.
      - `control_plane_contract`: 25 passed.
      - Full suite: 1042 passed, 1 ignored.
    - `fmt --check` passed. `clippy --all-targets -- -D warnings` passed. `nix flake check`: all checks passed.
  - Context impact: localized to the export boundary. The reader allowlist gains `prompt_expansion`. Exported prompt expansion text is projected and bounded, and `cc:subagent:` text is bounded. Identities are unchanged. `context/sce/agent-trace-export-readers.md` and the glossary should describe the projection, the bounds, and the allowlist.
  - Context synchronization: synced

- [x] T20: `Export approved new fields of existing observation variants` (status:done)
  - Task ID: T20
  - Scope: In —
    - Change `AgentObservationPayload::to_remote()` so that it projects, not clears, the approved new fields of the nine existing lifecycle variants.
    - Add dedicated remote types for background task, cron, permission suggestion, and MCP server.
    - Apply value kinds, the ID, Long, Nested, and Elements bounds, the `tool_input` truncated-string form, and the 65,536-byte payload rule.
    - Add `remote_observation` tests: the vendored Control Plane fixture payloads round-trip through the SCE types; real 2.1.337 fixtures project to payloads that the T17 checker accepts; bound and kind edge cases; pre-plan payloads stay byte-identical.
    Out — the nine new variants and identity changes.
  - Dependencies: T17, T18
  - Done when: AC21 passes.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_db/remote_observation.rs` (new)
    - `cli/src/services/agent_trace_db/remote_observation/tests.rs` (new)
    - `cli/src/services/agent_trace_db/mod.rs` (the clearing `to_remote()` is removed, and the module is declared)
    - `cli/src/services/agent_trace_export/remote_bounds.rs`
    - `cli/src/services/agent_trace_export/mod.rs` (test only)
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `AgentObservationPayload::to_remote()` moved to the new `agent_trace_db::remote_observation` module. It projects the approved new fields of the nine existing lifecycle variants and no longer clears them.
      - Existing fields are copied unchanged, and no new bound applies to them.
      - `claude_model_usage` and `claude_model_invocation_time` are returned unchanged.
      - The nine new variants still return `None`, as before (T21).
    - Each `*Local` struct has a `remote()` method that builds the struct field by field. A new field therefore cannot be added without a projection decision. The rules:
      - A new string is omitted when it is empty or over its ID or Long bound. `permission_mode` gets the ID bound only.
      - `context_tokens` is kept only as a non-negative safe integer. `seconds_since_last_response` and `estimated_cache_write_usd` are kept only as finite, non-negative numbers.
      - `tool_input`: a value over the Long bound becomes a JSON-string prefix through `remote_bounds::capture_value`.
    - New typed remote values: `RemoteMcpServer`, `RemoteBackgroundTask`, `RemoteCron`, `RemotePermissionSuggestion`, and `RemotePermissionRule` (camelCase `toolName` and `ruleContent`).
      - Each keeps only its allowlisted fields. An element field of the wrong kind, empty, or over its bound is dropped.
      - A nested value is omitted whole in these cases: it is not an array or object, an array has a non-object element or an invalid string element, it has more than 64 elements, or it exceeds 16,384 encoded bytes.
      - An `mcp_server` that keeps no field is omitted, as in T18.
    - Payload bound: the size is measured on the stored form, with `tool_input` counted as its JSON text string. While the size exceeds 65,536 bytes, SCE drops the new S field (the typed `NewContentField`) with the largest stored size, and breaks ties by name.
    - `remote_bounds` gained `NESTED_BOUND_BYTES`, `NESTED_ELEMENTS_MAX`, and `OBSERVATION_PAYLOAD_MAX_BYTES`.
    - Tests:
      - 12 `agent_trace_db::remote_observation` tests:
        - The vendored Control Plane payloads round-trip unchanged and conform.
        - Payloads without new fields stay byte-identical, even when existing fields exceed the new bounds.
        - The new types stay withheld.
        - ID and Long string bounds: exactly at the bound and one byte over, with multi-byte and escaped characters; empty strings.
        - Integer and number kinds: the safe-integer edge, negative values, and fractions.
        - `tool_input` at the Long bound and one byte over, as an object and as a string.
        - Nested allowlists, and nested values omitted whole.
        - The payload bound: an exact fit and one byte over; the stored-form measurement; largest first with a name tie-break; existing and M fields never dropped.
      - 1 `claude_observation` test, `remote_observation_real_fixtures_of_existing_variants_project_unchanged_and_conform`: every real 2.1.337 fixture of an existing variant projects unchanged and passes the T17 checker.
  - Expectation updates:
    - `observation_local_only_fields_are_never_exported` is replaced by `observation_new_fields_export_through_the_remote_projection`. The new test expects the projected new fields, with unlisted nested fields, an over-bound `prompt_id`, and a negative `context_tokens` removed, and runs the T17 checker on each payload.
    - `agent_observation_real_payloads_store_local_fields_and_keep_remote_shape` is renamed `..._and_export_them_unchanged`, and the subagent-stop and denial test now expects the exported new fields and a truncated `tool_input`.
    - The lifecycle tests that used `to_remote()` only to compare existing fields now use a test-only `existing_fields` helper. Their assertions are unchanged.
  - Deviations and interpretations:
    - A new Long string over its bound (for example `cwd`, `compact_summary`, or `agent_transcript_path`) is omitted, not truncated. The observation contract says the transformer drops an over-bound new optional field, and AC21 names only `tool_input` as truncated.
    - The vendored `claude_permission_denied` fixture has no `reason`, which the SCE type requires. The test supplies one, per the contract's "Sensitive Rust-required fields" table.
    - Inside a nested array, an invalid element field is dropped and the element is kept, possibly as `{}`. An invalid element invalidates the whole array.
  - Verify results:
    - `remote_observation`: 13 passed.
    - `local_only_export`: 12 passed, 1 ignored (smoke).
    - `agent_observation`: 25 passed.
    - Also run:
      - `control_plane_contract`: 25 passed.
      - `services::sync`: 17 passed.
      - Full suite: 1055 passed, 1 ignored.
    - `fmt --check` passed. `clippy --all-targets -- -D warnings` passed. `nix flake check`: all checks passed.
    - The new files are `git add -N` so that `nix flake check` sees them.
  - Follow-up fixes (2026-12-10, after review):
    - `project_new_fields()` now matches every `AgentObservationPayload` variant by name, with no wildcard arm. A new variant fails to compile until it has a projection decision. The behavior of every variant is unchanged.
    - Integer validation now matches the Control Plane's `Number.isSafeInteger()`. The new `remote_bounds::non_negative_safe_integer` check is shared by the projection and the test-only contract checker:
      - Accepted: non-negative integral JSON numbers up to 2^53 - 1, including `42.0`, `4.2e1`, and `-0.0`.
      - Rejected: fractional, negative, and out-of-range values.
      - The projection sends an accepted value as an integer (`42.0` becomes `42`). The float is converted only when it is integral and within 2^53 - 1, so the conversion loses nothing.
    - The code comments added by T20 were removed, per the user's request.
    - New tests:
      - `non_negative_safe_integer_matches_number_is_safe_integer` in `remote_bounds`.
      - `remote_observation_integral_floats_are_safe_integers_normalized_to_integers`.
      - `observation_integers_follow_number_is_safe_integer` in `control_plane_contract`.
    - Files changed:
      - `cli/src/services/agent_trace_db/remote_observation.rs`
      - `cli/src/services/agent_trace_db/remote_observation/tests.rs`
      - `cli/src/services/agent_trace_export/remote_bounds.rs`
      - `cli/src/services/agent_trace_export/control_plane_contract.rs`
      - `cli/src/services/agent_trace_export/control_plane_contract/tests.rs`
      - `cli/src/services/hooks/claude_observation/tests.rs` (one comment removed)
      - `context/sce/agent-trace-export-readers.md`
    - Verify results:
      - `remote_observation`: 14 passed.
      - `control_plane_contract`: 26 passed.
      - `local_only_export`: 12 passed, 1 ignored.
      - `agent_observation`: 25 passed.
      - `non_negative_safe_integer`: 1 passed.
      - Full suite: 1058 passed, 1 ignored.
      - `fmt --check` passed. `clippy --all-targets -- -D warnings` passed.
  - Context impact: localized to the export boundary. Exported payloads of the existing observation variants now carry the approved new fields, projected and bounded under the contract. Identities and the new variants are unchanged. `context/sce/agent-trace-export-readers.md`, `context/sce/agent-trace-db.md`, and the glossary describe `to_remote()` as clearing local fields, and need updating.
  - Context synchronization: synced

- [x] T21: `Give the nine new observation types a remote form` (status:done)
  - Task ID: T21
  - Scope: In — `to_remote()` returns a conforming projection for `claude_stop`, `claude_user_prompt_submit`, `claude_config_change`, `claude_cwd_changed`, `claude_pre_skill_shell_command`, `claude_task_created`, `claude_task_completed`, `claude_notification`, and `claude_setup`, reusing the T20 nested types and bounds. An over-bound required field withholds the row. Extend the `remote_observation` tests. Their rows stay excluded by the `local-` filter until T22. Out — identity changes.
  - Dependencies: T20
  - Done when: AC22 passes.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_db/remote_observation.rs`
    - `cli/src/services/agent_trace_db/remote_observation/tests.rs`
    - `cli/src/services/agent_trace_export/mod.rs` (test only)
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `to_remote()` no longer returns `None` for the nine new variants. The `is_local_only()` early return is removed from `to_remote()`. `is_local_only()` stays for the writer branch and the `agent_id` parser branch (T22).
    - The projection is split into `project_existing_variant()` (T20 rules, unchanged) and `project_new_variant()`. Both match every variant by name, with no wildcard arm.
    - Rules for the new variants:
      - Contract-required fields (`source`, `tool_name`, `tool_use_id`, `task_id`, `notification_type`, `trigger`) use the ID bound. An empty or over-bound required field withholds the row.
      - `old_cwd` and `new_cwd` stay required in the local type, but are independently optional remotely, as the contract states. `to_remote()` returns `RemoteAgentObservationPayload`: `Projected` wraps the typed payload, and `CwdChanged` holds the dedicated `RemoteCwdChanged` with optional paths. An empty path or one over the Long bound is omitted; the row, the other path, and `prompt_id` still export.
      - Optional strings use their ID or Long bound and are omitted when empty or over the bound. `permission_mode` gets the ID bound only, as in T20.
      - `claude_pre_skill_shell_command.tool_input` over the Long bound becomes a truncated JSON string.
      - `claude_stop.background_tasks` and `session_crons` reuse `RemoteBackgroundTask`, `RemoteCron`, and the Nested and Elements bounds.
      - `stop_hook_active` passes through.
    - Tests:
      - 7 new `agent_trace_db::remote_observation` tests: the vendored Control Plane new-type payloads round-trip unchanged and conform; payloads with only required fields export; every required field at its bound is kept, and one byte over or empty withholds the row (and the T17 checker rejects the over-bound row); every optional string at its bound is kept, and one byte over or empty is omitted; `tool_input` truncation; `claude_stop` nested allowlists and whole-value omission; each type at every bound conforms and stays within the payload bound.
      - 1 `claude_observation` test, `remote_observation_real_fixtures_of_new_variants_project_unchanged_and_conform`: real 2.1.337 fixtures of all nine new types project unchanged and pass the T17 checker.
  - Expectation updates:
    - `remote_observation_new_types_stay_withheld` is removed. The new tests above replace it.
    - `local_only_and_unprojectable_observations_are_withheld`: the plain-ID `claude_stop` row is now exportable, so the test uses a `claude_setup` row with an empty `trigger` as the unprojectable new-type row, and adds a `local-3` `claude_stop` row that the `local-` SQL filter still excludes.
  - Follow-up fix (2026-12-10, after review):
    - The first T21 version withheld a `claude_cwd_changed` row when `old_cwd` or `new_cwd` was empty or over the Long bound. The contract marks both paths optional, so the remote form now omits each invalid path independently. Local capture, the schema, configuration, and sync are unchanged.
    - New test `remote_observation_cwd_changed_paths_are_independently_optional_remotely`: valid paths and paths at the bound stay unchanged; either path over the bound, both over, either empty, both empty, and one over with one empty each omit only the invalid paths and keep `prompt_id`; an over-bound `prompt_id` is omitted. The `old_cwd`/`new_cwd` cases are removed from the required-field withhold test.
    - The session hook logs under `cli/src/**/context/tmp/` that earlier commits added by mistake are removed.
    - Verify results:
      - `remote_observation`: 22 passed.
      - `local_only_export`: 12 passed, 1 ignored.
      - `agent_observation`: 25 passed. `claude_observation`: 43 passed.
      - `control_plane_contract`: 26 passed. `services::sync`: 17 passed.
      - Full suite: 1066 passed, 1 ignored.
      - `fmt --check` passed. `clippy --all-targets -- -D warnings` passed.
  - Deviations and interpretations:
    - The 65,536-byte payload rule is not extended to the new variants. With every field at its bound, no new variant can exceed it (largest stored form is about 33 KiB, or about 49 KiB for `tool_input` counted as JSON text). A test proves this for every type. `fit_payload_bound()` still runs for every variant.
    - `project_new_variant()` carries `#[allow(clippy::too_many_lines)]`. It is a flat exhaustive match, as in `services/config`.
    - The contract's `permission_mode` membership list is not enforced, as in T20 and the T17 checker.
  - Verify results:
    - `remote_observation`: 21 passed.
    - `local_only_export`: 12 passed, 1 ignored (smoke).
    - Also run:
      - `agent_observation`: 25 passed.
      - `control_plane_contract`: 26 passed.
      - `services::sync`: 17 passed.
      - Full suite: 1065 passed, 1 ignored.
    - `fmt --check` passed. `clippy --all-targets -- -D warnings` passed.
  - Context impact: localized to the export boundary. The nine new observation types now have a remote projection, but their stored rows still carry `local-` IDs and stay excluded until T22. Context that says the new variants are withheld by `to_remote()` needs updating, for example `context/sce/agent-trace-export-readers.md` and `context/sce/agent-trace-db.md`.
  - Context synchronization: synced

- [x] T22: `Write new Claude captures with remote identities` (status:done)
  - Task ID: T22
  - Scope: In —
    - Switch the writers to `cc:result:`, `cc:attempt:`, `cc:batch:`, `cc:expansion:<uuidv7>`, and `cc:subagent:<agent_id>:<uuidv7>`.
    - Write a plain UUIDv7 `observation_id` for the nine new types, and remove the `is_local_only()` writer branch.
    - Keep `LOCAL_MESSAGE_ID_PREFIX`, `LOCAL_OBSERVATION_ID_PREFIX`, and the SQL filters for historical rows.
    - Update tests and the smoke script checks that assert `cc:local:` identities.
    - Add `remote_identity` tests for stability, replay, freshness, message and part pairing, and historical exclusion next to new rows.
    Out — backfill, promotion, and migrations.
  - Dependencies: T18, T19, T20, T21
  - Done when: AC23 and AC24 pass, and the existing capture tests pass with the new identities.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_identity`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml replay`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml conversation_trace`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `cli/src/services/hooks/claude_transforms.rs`
    - `cli/src/services/hooks/conversation_trace.rs`
    - `cli/src/services/hooks/tool_call_part.rs`
    - `scripts/claude-hook-capture-smoke.sh`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - Writers store remote identities: `cc:attempt:`, `cc:result:`, and `cc:batch:<tool_use_id>` (`tool_call_part.rs`), `cc:expansion:<uuidv7>` (`claude_transforms.rs`), and `cc:subagent:<agent_id>:<uuidv7>` built from `SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX` (`claude_observation.rs`).
    - `insert_agent_observation_with` writes a plain UUIDv7 `observation_id` for every variant. The `local-` writer branch is removed.
    - `AgentObservationPayload::is_local_only()` is renamed to `is_extended_lifecycle_event()`, and `parse_local_only_payload` to `parse_extended_lifecycle_payload`. The predicate now only selects the lenient `agent_id` parsing for the nine new types.
    - `LOCAL_MESSAGE_ID_PREFIX`, `LOCAL_OBSERVATION_ID_PREFIX`, and the SQL filters are unchanged and now match only historical rows. No migration, backfill, promotion, or cursor change.
    - Tests:
      - Hook tests that expected `cc:local:` or `local-` IDs for new captures now expect the remote IDs. Two observation tests now assert a plain UUIDv7 row that exports its stored payload, instead of asserting an empty export. The `remote_message_id` mapping helper in `tool_call_part.rs` tests is removed.
      - New `conversation_trace::tests::remote_identity` (3 tests): exact attempt, result, and batch IDs from real 2.1.337 fixtures, with replay adding no rows; two identical expansions get distinct UUIDv7 IDs; with historical `cc:local:` rows seeded in the same session, only the new rows export, and each exported part pairs with exactly one exported message and passes `check_part_row` and `check_message_row`.
      - New `claude_observation::tests::remote_identity` (2 tests): each of the nine new types, run twice next to a seeded `local-` row, stores 18 distinct plain UUIDv7 IDs that all export and pass `check_observation_row`, while the historical row stays excluded. Repeated and resumed `SubagentStop` completions get 3 distinct `cc:subagent:<agent_id>:<uuidv7>` IDs that pair and conform, while a seeded `cc:local:subagent:` row stays excluded.
    - Smoke script: the attempt, result, batch, and subagent coverage checks use the remote prefixes. The export check still rejects any `cc:local:` or `local-` row.
  - Verify results:
    - `remote_identity`: 5 passed.
    - `replay`: 15 passed.
    - `local_only_export`: 12 passed, 1 ignored (smoke).
    - `claude_observation`: 45 passed.
    - `conversation_trace`: 26 passed.
    - Also run: full suite 1071 passed, 1 ignored; `fmt --check` passed; `clippy --all-targets -- -D warnings` passed; `bash -n scripts/claude-hook-capture-smoke.sh` passed.
    - AC23 inspection: outside tests, `cc:local:` and `local-` appear only in the two prefix constants. AC24 inspection: `git diff main -- cli/src` adds no migration file.
    - The headless smoke script was not run in this task. T23 owns its run against 2.1.337.
  - Context impact: cross-domain. New capture now has remote identities and uploads through `sce sync`. The `cc:local:` and `local-` prefixes mark only historical rows. Affected areas: `context/sce/agent-trace-hooks-command-routing.md`, `context/sce/agent-trace-db.md`, `context/sce/agent-trace-export-readers.md`, `context/cli/agent-trace-sync-command.md`, `context/cli/sync-command.md`, `context/glossary.md`, `context/context-map.md`, and the extension decision record listed under Context sync.
  - Context synchronization: synced

- [x] T23: `Add outbound sync contract tests and smoke export checks` (status:done)
  - Task ID: T23
  - Scope: In —
    - Add `outbound_contract` tests in `services::sync`. Seed a database through the real hook capture paths from the 2.1.337 fixtures, plus historical `cc:local:` and `local-` rows and over-bound payloads. Run sync against the scripted control plane, and check every captured `/batch` body with the T17 checker: identities, pairing, bounds, row keys, stream names, batch size, and cursors.
    - Extend the smoke script and its ignored export test so that they check remote identities, contract conformance, and the absence of historical local-only rows against real 2.1.337 captures.
    Out — a live Control Plane upload, and CI wiring of the smoke script.
  - Dependencies: T22
  - Done when: AC25 passes.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`; `nix develop -c ./scripts/claude-hook-capture-smoke.sh --claude <2.1.337 path>`
  - Completed: 2026-12-10
  - Files changed:
    - `cli/src/services/sync/sync.rs`
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/agent_trace_export/mod.rs`
    - `scripts/claude-hook-capture-smoke.sh`
    - `context/plans/claude-hook-capture-expansion.md`
  - Result:
    - `contract_tests` in `sync.rs` gains a shared `inspect_outbound` checker over the captured requests. It checks:
      - only `/state` and `/batch` paths
      - batch keys `expectedCursor`, `repositoryId`, `rows`, `sourceInstanceId`, and `stream`
      - stream names among the existing four
      - between 1 and `AGENT_TRACE_EXPORT_BATCH_SIZE` rows per batch
      - `expectedCursor` chaining from 0 through each batch's last `sourceRowId`, with strictly increasing row IDs
      - `check_part_row`, `check_observation_row`, and `check_message_row` on every row, with each part paired to exactly one message
      - no `cc:local:` or `local-` row
    - New `contract_tests::outbound_contract` (2 tests). The tests seed a database through the production capture paths: `parse_conversation_trace_request` and `persist_conversation_trace_request`, and a new `#[cfg(test)]` `capture_claude_observation_at` wrapper over `run_claude_observation_from_payload_with`. The seed uses 2.1.337 fixtures: tool attempt, result, Write patch, failure, parallel batch, expansion, prompt submit, an MCP result renamed from `PostToolUse-Read`, SessionStart, the nine new types, SubagentStart, and two subagent completions. It also adds 110 paged results, historical `cc:local:` and `local-` rows at the start, middle, and end, a 20,000-byte response, a 3,106-byte `tool_use_id`, and a 4,000-byte `task_id`. Sync runs against the capturing control plane.
      - `captured_batch_bodies_conform_and_carry_every_new_capture_kind`: no violation; every identity kind (`<uuidv7>`, `cc:attempt:`, `cc:batch:`, `cc:expansion:`, `cc:mcp:`, `cc:patch:`, `cc:result:`, `cc:subagent:`, `cc:tool:`) and every new observation type is uploaded; the large response is uploaded with `truncated: true` within 40,960 bytes; no body holds historical text or the over-bound `task_id`.
      - `batches_page_past_withheld_and_historical_rows_and_cursors_end_on_the_last_upload`: uploaded part and observation row IDs equal the stored rows minus the local prefixes and the two over-bound rows. The first parts batch holds exactly 100 rows. Final cursors and `uploaded` counts match the last uploaded row. A second sync from the acknowledged cursors sends only `/state`.
    - The ignored smoke test moved from `agent_trace_export/mod.rs` to `contract_tests::claude_smoke_database_outbound_bodies_conform_to_the_contract`. It runs a real `run_sync_async` of the smoke database against the capturing control plane and dumps the outbound rows, batches, unpaired messages, and violations. The smoke script adds five checks: capture writes only remote identities, outbound bodies conform to the contract, the remote identities `cc:attempt:`, `cc:result:`, `cc:batch:`, `cc:expansion:`, and `cc:subagent:` are uploaded, every stored part is uploaded with its message, and every stored observation is uploaded, including `claude_stop` and `claude_user_prompt_submit`.
    - Deviation: when the parts reader withholds a part, the messages reader still uploads that part's message row, which then has no part. This reader behavior predates T23. The contract requires pairing only from part to message. The checker records such rows as `unpaired_messages` rather than as violations. The fixture test asserts that the only unpaired message is the withheld over-bound part's message, and the smoke check requires none.
  - Verify results:
    - `outbound_contract`: 2 passed.
    - `services::sync`: 19 passed, 1 ignored (smoke).
    - `claude-hook-capture-smoke.sh --claude <2.1.337>`: RESULT PASS. 110 hook calls; 50 messages, 50 parts, and 54 observations uploaded in 3 batches with 0 violations; 0 withheld; 0 unpaired; p95 50 ms.
    - Also run: full suite 1073 passed, 1 ignored; `fmt` applied; `clippy --all-targets -- -D warnings` passed; `bash -n` on the smoke script passed.
  - Context impact: localized. The change adds test-only verification and smoke checks, and production export and capture behavior is unchanged. Affected areas: the smoke script description and the outbound contract test coverage, referenced by `context/cli/agent-trace-sync-command.md` and `context/sce/agent-trace-export-readers.md` if they describe the smoke checks; and the pre-existing unpaired-message behavior for withheld parts.
  - Context synchronization: synced

## Open questions

The user decided these earlier questions:

- `PermissionDenied` limitations are accepted without heuristics.
- `PreModelSwitch` is deferred.
- Downgrade after expanded capture is unsupported, and the plan documents that limitation without enforcement.
- Runtime validation and fixtures use Claude Code 2.1.337 only (2026-12-10).

The Assumptions section records the first three decisions.

T01 refuted or refined these assumptions from real 2.1.337 payloads (`cli/src/services/hooks/fixtures/claude/README.md`). Each needs a decision in the task that owns it:

- **T10 (resolved, user decision 2026-12-10):** `SubagentStop` also fires for internal agents. These have `agent_type: ""` and no `SubagentStart`; their `last_assistant_message` is a compaction summary or repeats the main thread's closing text. T10 persists no response when `agent_type` is empty or missing, and leaves lifecycle observations and usage capture unchanged.
- **T10:** No completion identifier exists, so `<completion>` is a fresh UUIDv7. This confirms the plan's fallback.
- **T08 and AC3:** `PostToolBatch` items also cover failed calls and calls whose permission was not granted, where `tool_response` is the error or refusal text. A `cc:local:batch:` part with status `delivered` therefore does not mean success. AC3 classification must keep using only `cc:local:result:`, `cc:mcp:`, and `cc:tool:` parts for outcomes.
- **T11:** `SessionStart.model` is absent on headless `startup` and on `resume`. `SessionStart` has no `permission_mode`, and it has `prompt_id` only on `compact`. Those fields stay optional.
- **T11, T12, and T13:** Interactive sessions add an undocumented `scratchpad_dir` field to every event. It is not captured unless a task decides otherwise.
- **T13:** `Setup` has no `prompt_id` or `permission_mode`. `Notification` has no `title`.
- **T13 and AC14:** Interactive 2.1.337 shows a visible startup warning for an unknown hook event name, and it ignores that event. Registering only events that 2.1.337 knows avoids the warning.
- **T12:** Background subagent results reach the main thread as `UserPromptSubmit` with a `<task-notification>` prompt. The `ClaudeUserPromptSubmit` observation will record these too.

Extension (T17 to T23), non-blocking:

- Rows with an exportable identity that a T05 to T16 binary captured, and that the server has not acknowledged, will upload with their approved new fields and content. Is that acceptable, or must only rows written after T22 carry new fields? The alternative is a write-time marker in the stored payload, which changes the local shape but needs no migration.
- The Control Plane decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md` records that long sessions with content can exceed the 16 MiB snapshot limit (fewer than 200 maximum-size tool calls), and an `oversized` session has no transcript. Neither repository resolves this.
- The release must wait until the Control Plane deploys migration `014` and the approving transformer. An earlier release stores the new fields in the raw stores but loses them from the first warehouse transformation. No code check enforces this order.

## Validation Report

**Status:** validated  
**Date:** 2026-12-10

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (formatted)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (1073 passed, 1 ignored in the main binary; 2 and 1 passed in the other targets)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transforms` -> exit 0 (12 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml conversation_trace` -> exit 0 (26 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_lifecycle` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_part` -> exit 0 (9 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export` -> exit 0 (45 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml local_only_export` -> exit 0 (12 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync` -> exit 0 (19 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml post_tool_batch` -> exit 0 (4 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml replay` -> exit 0 (15 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml prompt_expansion` -> exit 0 (11 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml subagent_response` -> exit 0 (7 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml session_start_versions` -> exit 0 (3 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation` -> exit 0 (25 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml silent_claude_stdout` -> exit 0 (3 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml config_merge` -> exit 0 (23 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml doctor` -> exit 0 (44 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml fail_open` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_fixture` -> exit 0 (4 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane_contract` -> exit 0 (26 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_tool_part` -> exit 0 (7 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_prompt_expansion` -> exit 0 (6 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_subagent_response` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation` -> exit 0 (22 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_identity` -> exit 0 (5 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract` -> exit 0 (2 passed)
- `nix run .#pkl-check-generated` -> exit 0 (181 files)
- `nix flake check` -> exit 0 (all checks passed, x86_64-linux only)
- `nix develop -c ./scripts/claude-hook-capture-smoke.sh --claude /home/davidabram/.bun/bin/claude` -> exit 0 (Claude Code 2.1.337, all checks PASS: 110 hook calls, p95 58 ms, max 586 ms; 3 outbound batches, 0 contract violations; 50 parts and 54 observations stored with remote identities, 0 withheld)
- `git diff main -- cli/src` added lines searched for `read_claude_transcript_usage`, `claude_transcript`, `claude_bridge_session` -> no matches
- `git diff main --name-status -- cli/src` and added lines searched for migration files, backfill, promotion, ledger, and cursor reset -> no matches
- `ls cli/src/services/hooks/fixtures/claude/` -> exit 0 (`2.1.337/` and `README.md`)
- `cli/src/services/agent_trace_export/fixtures/control_plane/README.md` inspected -> records commit `56b057f` and decision `2026-12-10-sce-uploads-approved-metadata-and-content-automatically.md`
- Interactive 2.1.337 session -> not rerun; the earlier record from 2026-12-10 (user-run `sce sync --format json` uploaded no local-only row) stands

### Success-criteria verification

- [x] AC1: Successful tools persist result parts -> `claude_transforms` passed
- [x] AC2: `Write`/`Edit` persist patch and result parts -> `conversation_trace` passed
- [x] AC3: Tool calls classified without heuristics -> `tool_call_lifecycle` passed
- [x] AC4: Complete payloads stored up to 8 MiB -> `tool_call_part` passed
- [x] AC5: Export boundary fails closed -> `agent_trace_export` and `local_only_export` passed
- [x] AC6: No local-only data reaches sync -> `local_only_export` and `services::sync` passed; smoke export check passed
- [x] AC17: Export memory bounded by a separate page size -> `agent_trace_export` and `local_only_export` passed
- [x] AC7: `PostToolBatch` persists one part per item -> `post_tool_batch` passed; smoke batch order passed
- [x] AC8: Stable identities replay without new rows -> `replay` passed
- [x] AC9: Prompt expansions persist -> `prompt_expansion` passed; smoke `/sce-plan` check passed
- [x] AC10: Subagent final responses persist -> `subagent_response` passed; smoke stored 3 completions
- [x] AC11: SCE and `PATH` Claude versions stored -> `session_start_versions` passed
- [x] AC12: Lifecycle observations extended -> `agent_observation` passed
- [x] AC13: Claude `conversation-trace` stdout is empty -> `silent_claude_stdout` passed; smoke check passed (40 calls)
- [x] AC14: Handlers registered, merged, and current -> `pkl-check-generated`, `config_merge`, `doctor` passed
- [x] AC15: Fail-open, no new transcript reads -> `fail_open` passed; diff search had no matches
- [x] AC16: Runtime validation on real sessions -> fixtures listed, `claude_fixture` and smoke passed, interactive record inspected in the fixtures README
- [x] AC18: Vendored Control Plane contract and checker -> `control_plane_contract` passed; fixtures README records `56b057f` and the decision
- [x] AC19: Tool parts conform to the part contract -> `remote_tool_part` and `agent_trace_export` passed
- [x] AC20: Prompt expansion and subagent response parts bounded -> `remote_prompt_expansion` and `remote_subagent_response` passed
- [x] AC21: Existing observation variants export approved fields only -> `remote_observation` and `local_only_export` passed
- [x] AC22: Nine new observation types have a conforming remote form -> `remote_observation` passed
- [x] AC23: New captures use stable remote identities -> `remote_identity` and `replay` passed; smoke "capture writes only remote identities" passed
- [x] AC24: Historical local-only rows stay excluded -> `local_only_export` passed; diff has no migration, backfill, promotion, or ledger code
- [x] AC25: Outbound sync bodies conform to the contract -> `outbound_contract` and `services::sync` passed; smoke outbound checks passed (3 batches, 0 violations)

### Failed checks and follow-ups

- None.

### Residual risks

- The validated checkout has uncommitted changes in `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/hooks/claude_observation.rs`, `cli/src/services/sync/sync.rs`, `scripts/claude-hook-capture-smoke.sh`, and context files. The evidence applies to the working tree, not to a commit.
- The interactive session was not rerun after T17 to T23. Its step 3 expectation (`cc:local:` parts and `local-` observations) is superseded by AC23. The headless smoke run covers remote identities and the outbound export.
- `nix flake check` covered x86_64-linux only.
- The release depends on the Control Plane deploying migration `014` and the approving transformer. No code check enforces that order.
