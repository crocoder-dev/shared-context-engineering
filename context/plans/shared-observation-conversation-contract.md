# Plan: shared-observation-conversation-contract

## Change summary

This plan generalizes the Claude-specific observation and conversation contracts so that every harness adapter can persist and export equivalent evidence through shared types. Harness adapters interpret native events. Shared code owns representation, persistence, correlation, and export. The plan extends the existing architecture: `AgentObservationPayload`, the `agent_observations`/`messages`/`parts` tables, the `to_remote()` and part projections, and the `sce hooks codex` dispatcher. It adds one additive migration, because plain-text parts have no place to carry typed agent and tool metadata.

The plan reuses the SCE-208 execution contract (`TurnKey`, `RequestKey`, `ExecutionObservationInsert`, the five turn and request variants, and the `exec-<sha256>` identity) without change. Codex is the only harness whose producer changes, and only for events with verified native evidence in `context/reports/harness-capabilities/fixtures/codex/` (Codex `0.177.4`). Claude legacy variants and writers stay as they are, except that Claude tool and subagent response parts start to fill the new typed metadata columns. SCE-209 owns the Claude adapter migration. SCE-210 and SCE-211 own OpenCode and Pi. SCE-212 owns Control Plane ingestion; this plan only produces versioned contract fixtures for it.

## Proposed contract

This section is the reviewable contract. T01 to T05 implement it.

### Shared lifecycle variants (in `AgentObservationPayload`)

The row `harness`, `session_id`, and `agent_id` stay in the observation envelope. No payload repeats the harness. Every field except the ones marked required is `Option` with `#[serde(default, skip_serializing_if = "Option::is_none")]`.

| `type` | Fields | Required |
|---|---|---|
| `session_started` | `source?` (native string, for example `startup`, `resume`, `fork`, `compact`), `model_id?` | none |
| `session_ended` | `reason?` (native string) | none |
| `model_changed` | `from_model?`, `to_model?`, `source?` | none |
| `subagent_started` | `agent_type?`, `turn?` (`TurnKey` of the child turn) | row `agent_id` |
| `subagent_ended` | `agent_type?`, `turn?` (`TurnKey` of the child turn) | row `agent_id` |
| `compaction_started` | `trigger?` (native string), `turn?` (`TurnKey`) | none |
| `compaction_ended` | `trigger?`, `turn?` (`TurnKey`) | none |
| `permission_requested` | `tool_name`, `tool_call_id?`, `permission_mode?` | `tool_name` |
| `permission_denied` | `tool_name`, `tool_call_id?`, `reason?`, `permission_mode?` | `tool_name` |
| `working_directory_changed` | `old_cwd?`, `new_cwd?` | none |

- A shared variant stores only fields the native event delivered. An adapter must not fill an absent field from another event, from timestamps, from ordering, or from model names.
- `turn` reuses the SCE-208 `TurnKey`. No new turn, request, or attempt type exists.
- A subagent lifecycle fact requires valid native subagent identity: a non-empty, trimmed row `agent_id`. When `turn` is present, its `thread_id` must equal that `agent_id`. The insert rejects a subagent fact that fails either rule, and SCE writes no substitute identity.
- `subagent_started` and `subagent_ended` get the content-addressed identity `life-<sha256 of payload>` when `turn` is present, because a child `TurnKey` identifies one native fact. Every other shared lifecycle observation gets a UUIDv7 identity through the existing lifecycle insert, because no native per-delivery identity exists and equal payloads can be distinct legitimate events. A replayed delivery of such an observation stores a new row. SCE adds no other deduplication mechanism.
- `observed_at_ms` is SCE capture time. No shared lifecycle variant holds a native timestamp.
- The shared variants carry no tool input, no prompt text, and no free-form metadata bag.

### Shared conversation metadata (migration `010_part_metadata`)

| Column on `parts` | Type | Meaning |
|---|---|---|
| `tool_call_id` | `TEXT NULL` | Shared tool-call identity. Several parts with distinct `message_id` values may share one value. |
| `agent_id` | `TEXT NULL` | Native agent identity of the producing subagent. `NULL` for the main agent. |
| `agent_type` | `TEXT NULL` | Native agent type, when delivered. |

- The migration adds nullable columns only. It does not backfill, drop, or change an index, trigger, or uniqueness constraint.
- `message_id` and `session_id` stay opaque. New shared consumers must not parse a `cc:*` or `cx:*` prefix.
- Text stays plain text. No part gains a JSON envelope.
- Parent agent identity and parent tool-call identity get no column. No verified native evidence for either exists in Claude or Codex hook payloads. A later ticket adds them when an adapter has verified evidence.
- A typed `ToolCallId` newtype converts a native `tool_use_id` at the adapter boundary.

### Export and rollout

- The part export row gains `toolCallId`, `agentId`, and `agentType`. Each key is omitted when its value is `NULL`, empty, or over the existing ID bound (3,074 bytes). An omitted key never withholds the row. A historical row exports byte-identical.
- A `text` part counts as a subagent response when its `agent_id` is set, or when its message ID has the legacy `cc:subagent:` prefix. Both get the existing 16,384-byte cut.
- The shared observation variants export through `to_remote()` with the existing ID, Long, nested, and payload bounds. An empty or over-bound required `tool_name` withholds the row. An empty or over-bound optional string is omitted.
- `permission_denied.reason` is stored locally and is never exported. `to_remote()` drops it, which preserves the existing Control Plane privacy contract for denial reasons.
- Activation follows the existing execution-observation decision (`context/decisions/2026-12-15-typed-execution-observations-with-content-addressed-identity.md`): valid rows are never withheld, filtered, or prefixed to defer them, because the sync cursor would advance past them. No feature flag is added.
- The SCE release that contains this plan must not ship before SCE-212 is deployed to the Control Plane. This is a release prerequisite, not a runtime check.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the check that proves it. `/validate` runs these checks; no task in the stack performs final validation.

- [x] AC1: Each of the ten shared lifecycle variants serializes with its snake_case `type`, deserializes back to an equal value, and round-trips with every optional field absent.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml shared_lifecycle` passes, and the test is table-driven over all ten variants.
- [x] AC2: Every stored legacy Claude observation payload and every stored legacy part still deserializes, and its remote form is byte-identical to the form before this plan.
  - Validate: the existing `agent_observation_tests`, `remote_observation` tests, the vendored `control_plane` contract tests, and the `outbound_contract` sync tests pass without fixture edits.
- [x] AC3: A shared observation or part written through the repository DB and read through `AgentTraceExportReader` produces the expected outbound row, and local-only observations and messages stay excluded.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml shared_contract_export` passes.
- [x] AC4: A subagent text response with an arbitrary opaque message ID and `agent_id`/`agent_type` metadata persists, exports with `agentId`/`agentType`, and gets the subagent text cut.
  - Validate: the `opaque-subagent-response-1` subagent case in `shared_contract_export` passes with a message ID that has no `cc:` or `cx:` prefix and exports `agentId`/`agentType`, and the `agent_trace_export` test `text_with_agent_id_gets_the_subagent_cut_under_an_opaque_message_id` passes for the cut boundary.
- [x] AC5: A `tool_call/requested` part, a `tool_result/success` or `tool_failure/error` part, and a `tool_result/delivered` part for one tool call persist as distinct messages that share one `tool_call_id`, and their part text keeps the existing truncation, byte counts, and MCP metadata.
  - Validate: the multi-stage tool case in `shared_contract_export` passes, and the existing `tool_call_part` tests pass unchanged.
- [x] AC6: Replaying the Codex native fixtures twice through the production dispatcher writes each observation with a deterministic identity (`exec-<sha256>` execution observations and `life-<sha256>` subagent observations) once, and writes each subagent response message and its part once. A lifecycle observation without native event identity keeps its UUIDv7 identity, so each replayed delivery stores one new row. The replay writes no lifecycle observation for an event the fixtures do not contain.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml codex::lifecycle_replay` passes. It asserts equal counts of `exec-` and `life-` observations and of subagent response messages and parts after the first and the second replay. It asserts no count for UUIDv7 lifecycle observations.
- [x] AC7: Codex `SessionStart`, `SessionEnd`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, and `PermissionRequest` produce the mapped shared observations. `PermissionRequest` stores its native `permission_mode` when present. `SubagentStop.last_assistant_message` produces one subagent text part with `agent_id` and `agent_type` metadata and the deterministic message ID `cx:subagent:<agent_id>:<turn_id>` in session `cx_<session_id>`. A subagent hook without a valid `agent_id` stores no subagent observation and no response part.
  - Validate: `codex::lifecycle_replay` asserts stored rows from the CX-E18, CX-E20, CX-E23, and CX-E28 payloads, plus a CX-E18 `SubagentStop` variant with a blank `agent_id`.
- [x] AC8: `sce setup --codex` registers the seven lifecycle events for `sce hooks codex`, and `sce doctor` reports a hooks document without them as missing registrations.
  - Validate: the `codex_hook_config` tests and `nix run .#pkl-check-generated` pass.
- [x] AC9: Migration `010_part_metadata` applies on a database created at migration `009`, keeps existing rows unchanged, and leaves the new columns `NULL` for them.
  - Validate: the migration upgrade test in `agent_trace_db` passes.
- [x] AC10: Versioned SCE-proposed contract fixtures exist for SCE-212 and equal the export reader output for every listed case.
  - Validate: `shared_contract_export` compares reader output with `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/*.jsonl`, and the README lists session, model change, subagent, compaction, permission, working directory, subagent text, multi-stage tool, missing optional metadata, content omitted, and legacy Claude cases.
- [x] AC11: The remote form of `permission_denied` never contains `reason`. `toolCallId`, `agentId`, and `agentType` are omitted from an exported part when they are empty or over the ID bound, and the part still exports.
  - Validate: the table-driven `remote_observation` tests and the part export tests in `agent_trace_export` pass, including the over-bound metadata cases.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of which criterion they map to.

- `nix flake check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix run .#pkl-check-generated`

### Context sync

- T01 — `context/sce/agent-trace-db.md`: shared lifecycle variants, partial-evidence rules, identity rules (UUIDv7 versus `life-<sha256>`), and the legacy Claude variants that stay native.
- T01 — `context/sce/agent-trace-export-readers.md`: remote projection rules of the shared lifecycle variants, including the local-only `permission_denied.reason`.
- T02 — `context/sce/agent-trace-db-schema.md`: migration `010_part_metadata` and the three nullable `parts` columns.
- T02 — `context/sce/agent-trace-export-readers.md`: optional `toolCallId`/`agentId`/`agentType` part keys and the metadata-based subagent text rule.
- T03 — `context/sce/agent-trace-db.md`: shared conversation metadata, tool-call correlation across tool and patch stages, and the `ToolCallId` adapter conversion.
- T04 — `context/sce/codex-execution-observations.md` (or `codex-integration-runtime.md`): Codex lifecycle mapping table with native source, shared observation, identity source, metadata, timestamp semantics, and replay behavior; unsupported Codex events.
- T05 — `context/sce/codex-integration-runtime.md`: Codex subagent text response capture and its deterministic message identity.
- T06 — `context/sce/agent-trace-db.md`: concise harness mapping table for SCE-209, SCE-210, SCE-211, and SCE-212, and the export rollout dependency on SCE-212.

## Task context synchronization lifecycle

- **Task context synchronization:** every task carries `pending | synced | blocked`. A completed task must be `synced` before another task can start or the plan can finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition** beside the status. Never infer `synced` from conversation history; write every lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/` (`mod.rs`, `remote_observation.rs`, tests), `cli/migrations/agent-trace-repository/010_part_metadata.sql`, `cli/src/services/agent_trace_export/` (part row, subagent rule, `fixtures/shared_contract_v1/`), `cli/src/services/hooks/tool_call_part.rs`, the patch part writer in `hooks/claude_transforms.rs`, the subagent response writer in `hooks/claude_observation.rs`, `cli/src/services/hooks/codex/`, `cli/src/services/codex_hook_config.rs`, the Pkl source of the generated `.codex/hooks.json`, and the Codex hook fixtures under `cli/src/services/hooks/fixtures/codex/`.
- **Out of scope:** Claude event extraction and adapter migration (SCE-209); OpenCode (SCE-210) and Pi (SCE-211) adapters; Control Plane ingestion, validation, and ClickHouse schema (SCE-212); usage resolution and cost (SCE-213); session API and frontend (SCE-214); any change under `control-plane/`; any change to the vendored `fixtures/control_plane/` files; parent agent and parent tool-call columns (deferred to a later ticket); Codex tool-call capture (deferred to a later ticket).
- **Constraints:** Keep `ClaudeConfigChange`, `ClaudePreSkillShellCommand`, `ClaudeTaskCreated`, `ClaudeTaskCompleted`, `ClaudeNotification`, and `ClaudeSetup` native. Keep every existing Claude observation identity and historical row. Do not emit a legacy and a shared observation for one logical fact. Do not change message deduplication on `(session_id, message_id)`. Keep message and part writes atomic. Use typed errors, static dispatch, and exhaustive matches; no `dyn`, no new `anyhow` surface, no new dependency, no new abstraction beyond the `ToolCallId` newtype, and no Rust comments except useful rustdoc.
- **Release prerequisite:** The SCE release that contains this plan must not ship before SCE-212 is deployed to the Control Plane.
- **Non-goal:** A generic event bus, plugin registry, universal observation resolver, key-value metadata framework, or parallel persistence pipeline. A redesign of SCE-208 execution observations.

## Assumptions

- Plain-text parts cannot carry typed metadata without a JSON envelope, which the request forbids, so one additive migration is necessary. The columns go on `parts`, because the part export reader does not join `messages` and the subagent text rule is a part rule.
- Codex `SubagentStart` and `SubagentStop` carry the child `turn_id` and `agent_id` (CX-E18 fixture: the turn ID differs from the parent `UserPromptSubmit` turn and equals the child model-request turn). The child `TurnKey` therefore uses `thread_id = agent_id`, as in the SCE-208 turn-hook rule.
- Codex has no native event for model change (CX-E19), permission denial, or working-directory change. Those shared variants get no Codex producer.
- Codex `PermissionRequest` carries no `tool_use_id` (CX-E28), so `tool_call_id` stays absent. It carries `permission_mode`, which is stored when present. Its `tool_input` is not stored, because the shared variant carries no tool input.
- The Codex subagent response message ID is `cx:subagent:<agent_id>:<turn_id>`, written in session `cx_<session_id>`. The native session, agent, and child turn identity make it deterministic, so a replayed `SubagentStop` writes no second message or part under the existing `(session_id, message_id)` deduplication. A `SubagentStop` without a valid `agent_id` or a non-empty `turn_id` writes no response part. Consumers treat the ID as opaque.
- A Claude patch part with a native `tool_use_id` gets `tool_call_id`. A patch part whose message ID uses the UUID fallback has no native tool identity and gets no `tool_call_id`.
- The contract fixture directory is versioned by name (`shared_contract_v1/`), following the SCE-proposed `execution_observations/` pattern.

## Task stack

- [x] T01: `Add shared lifecycle observation variants with remote projection` (status:done)
  - Task ID: T01
  - Scope: In — the ten shared variants in `AgentObservationPayload`; the shared lifecycle insert that uses UUIDv7 identity, or `life-<sha256>` for `subagent_started`/`subagent_ended` with a `turn`, through the existing insert paths; rejection of a subagent fact without a valid native `agent_id`, or with a `turn` whose `thread_id` differs from it; `to_remote()` rules for the shared variants with existing bounds, including the removal of `permission_denied.reason`; table-driven serde, missing-field, and remote-projection tests. Out — any producer; part metadata; Claude writer changes.
  - Dependencies: none
  - Done when: all ten variants round-trip; a variant with every optional field absent round-trips and exports; an empty or over-bound `tool_name` withholds the row; the remote `permission_denied` form has no `reason`; a subagent fact with a blank `agent_id` or a mismatched `turn` is rejected before any write; existing Claude and execution variant tests pass unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db`.
  - Completed: 2026-12-16
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_db/remote_observation/tests.rs`, `cli/src/services/hooks/claude_observation.rs`
  - Result: Added the ten shared lifecycle variants to `AgentObservationPayload` (all optional fields except `tool_name`; `turn` reuses `TurnKey`). Added the typed `SubagentIdentityError` (`MissingAgentId`, `TurnThreadMismatch`) and `AgentObservationPayload::validate_subagent_identity`. `insert_agent_observation` validates subagent identity before any write, routes `subagent_started`/`subagent_ended` with a `turn` through the existing content-addressed insert with the `life-` prefix, and keeps UUIDv7 for every other shared lifecycle observation. `to_remote()` bounds ID-class optionals with the ID bound and cwd paths with the Long bound, withholds a row with an empty or over-bound `tool_name` or `turn` identifier, and drops `permission_denied.reason`. `claude_observation.rs` only gained exhaustive-match arms.
  - Verify outcome: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db` passed (62 passed, including 7 `shared_lifecycle` tests). Additional: full `cargo test` passed (1122 passed, 1 ignored); `clippy --all-targets -- -D warnings` passed.
  - Deviations/assumptions: The shared lifecycle insert is the existing `insert_agent_observation` path (no new public insert method). A subagent or compaction `turn` with an empty or over-bound identifier withholds the row from export, matching the execution-key rule. A blank agent ID is one that is empty after trimming. New remote tests assert expected JSON directly, because the vendored Control Plane checker does not know the new types until SCE-212.
  - Context impact: localized — `context/sce/agent-trace-db.md` (shared variants, partial-evidence and identity rules, subagent identity rejection) and `context/sce/agent-trace-export-readers.md` (remote projection rules, local-only `permission_denied.reason`).
  - Context synchronization: synced

- [x] T02: `Add nullable part metadata columns and export them` (status:done)
  - Task ID: T02
  - Scope: In — migration `010_part_metadata`; `tool_call_id`, `agent_id`, and `agent_type` on `InsertPartInsert` and the atomic conversation-event insert; the `ToolCallId` newtype; optional part export keys with the existing remote ID bound; the metadata-based subagent text cut; a migration upgrade test from a `009` database. Out — any writer that fills the columns.
  - Dependencies: none
  - Done when: an upgraded database keeps existing rows with `NULL` metadata; a part written with metadata exports the three keys; a key that is empty or over the ID bound is omitted and the part still exports; a part without metadata exports byte-identical; a `text` part with `agent_id` and an opaque message ID gets the subagent cut.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`.
  - Completed: 2026-12-16
  - Files changed: `cli/migrations/agent-trace-repository/010_part_metadata.sql`, `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/part_metadata_tests.rs`, `cli/src/services/agent_trace_db/transaction_tests.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/hooks/claude_transforms.rs`, `cli/src/services/hooks/codex/stop.rs`, `cli/src/services/hooks/codex/user_prompt_submit.rs`, `cli/src/services/hooks/conversation_trace.rs`
  - Result: Migration `010_part_metadata` adds nullable `tool_call_id`, `agent_id`, and `agent_type` columns to `parts`, with no backfill and no index or trigger change. `InsertPartInsert` gained `tool_call_id: Option<ToolCallId>`, `agent_id`, and `agent_type`. Both `INSERT_PART_SQL` (atomic conversation event) and the batch `insert_parts_with` bind them. `ToolCallId` is a `String` newtype with `new` and `into_inner`. `AgentTracePartExportRow` gained `toolCallId`, `agentId`, and `agentType`, each omitted when `NULL`, empty, or over the remote ID bound, and the row still exports. A `text` part counts as a subagent response when its stored `agent_id` is non-empty or its message ID has the `cc:subagent:` prefix. Existing writers pass `None`.
  - Verify outcome: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db` passed (62 passed). `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export` passed (49 passed). Additional checks: full `cargo test` passed (1122 passed, 1 ignored); `clippy --all-targets -- -D warnings` passed; `cargo fmt --check` passed.
  - Deviations/assumptions: `ToolCallId::new` carries `#[allow(dead_code)]` with a reason that names T03, because no production writer constructs it before T03. An over-bound stored `agent_id` still triggers the subagent text cut, and its key is omitted from export. The migration upgrade test is in `agent_trace_db/part_metadata_tests.rs`. It builds a database from every embedded migration before `010_part_metadata`.
  - Context impact: localized — `context/sce/agent-trace-db-schema.md` (migration `010_part_metadata`, three nullable `parts` columns), `context/sce/agent-trace-export-readers.md` (optional part metadata keys, metadata-based subagent text rule), `context/sce/agent-trace-db.md` (`ToolCallId` and `InsertPartInsert` metadata fields).
  - Context synchronization: synced

- [x] T03: `Fill shared tool and agent metadata in Claude conversation parts` (status:done)
  - Task ID: T03
  - Scope: In — `tool_call_part.rs` sets `tool_call_id` from the native `tool_use_id` through `ToolCallId`, and sets `agent_id`/`agent_type` from the parsed metadata, for every tool stage; the patch part writer in `claude_transforms.rs` sets `tool_call_id` from the native `tool_use_id` through `ToolCallId`, and sets `agent_id`/`agent_type` when the payload carries them; the Claude subagent response writer sets `agent_id`/`agent_type`. Out — part text shape, message IDs, Claude observation extraction, usage resolution.
  - Dependencies: T02
  - Done when: requested, success, error, delivered, MCP, and patch parts of one tool call store distinct messages that share one `tool_call_id`; a patch part with the UUID fallback message ID has no `tool_call_id`; part text, truncation flags, byte counts, and MCP metadata are unchanged; the vendored contract and `outbound_contract` tests pass without fixture edits.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract`.
  - Completed: 2026-12-16
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_export/control_plane_contract.rs`, `cli/src/services/hooks/claude_observation.rs`, `cli/src/services/hooks/claude_observation/tests.rs`, `cli/src/services/hooks/claude_transforms.rs`, `cli/src/services/hooks/conversation_trace.rs`, `cli/src/services/hooks/tool_call_part.rs`, `cli/src/services/sync/sync.rs`
  - Result: `ConversationEvent::with_part_metadata` sets the three part metadata fields. `build_tool_call_event` sets `tool_call_id` from the call's native `tool_use_id` through `ToolCallId` for the attempt, result, failure, MCP, and batch stages (each batch item uses its own ID), and sets `agent_id`/`agent_type` from the parsed `ToolCallMetadata`. The patch writer sets `tool_call_id` only on the native `tool_use_id` branch (the UUID fallback gets none) and sets `agent_id`/`agent_type` from non-empty payload fields. The Claude subagent response writer sets `agent_id` from the observation row and `agent_type` from `ClaudeSubagentStop`. Message IDs and part text are unchanged. The T02 `dead_code` allowance on `ToolCallId::new` is removed.
  - Verify outcome: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks` passed (287 passed). `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract` passed (2 passed). Additional: full `cargo test` passed (1122 passed, 1 ignored); `clippy --all-targets -- -D warnings` passed; `cargo fmt --check` passed.
  - Deviations/assumptions: Approved by the user. Four existing conformance tests (`conversation_trace` `remote_identity::exported_new_rows_pair_and_conform_while_historical_rows_stay_excluded`, `claude_observation` `remote_identity::subagent_completions_get_fresh_remote_ids_that_pair_and_export_without_history`, and the two `outbound_contract` tests) failed after the writers filled the metadata, because the vendored Control Plane contract does not list `toolCallId`, `agentId`, or `agentType` until SCE-212. These tests now remove the three keys through the test-only helper `take_proposed_part_metadata` in `control_plane_contract.rs`, assert their values separately, and check the remaining row against the unchanged vendored contract. Every existing contract assertion is kept. The vendored fixtures, production serialization, and export behavior are unchanged. T06 validates the complete new wire contract against the versioned `shared_contract_v1` fixtures.
  - Context impact: localized — `context/sce/agent-trace-db.md` (Claude part metadata filling, tool-call correlation across tool and patch stages, `ToolCallId` adapter conversion); the test-only split of SCE-proposed part keys before vendored conformance checks.
  - Context synchronization: synced

- [x] T04: `Map Codex lifecycle hooks to shared observations` (status:done)
  - Task ID: T04
  - Scope: In — `CodexHookEvent` fields `source`, `reason`, `agent_type`, `trigger`, and `permission_mode`; dispatch arms for `SessionStart`, `SessionEnd`, `SubagentStart`, `SubagentStop`, `PreCompact`, `PostCompact`, and `PermissionRequest`, with `permission_mode` mapped into `permission_requested` when present; subagent arms that write nothing and return an error before the database opens when `agent_id` is missing or blank; the required registrations in `codex_hook_config.rs` and the Pkl source of `.codex/hooks.json`, with timeouts that respect the 3 s Codex clamp on `SessionEnd`; sanitized CX-E18, CX-E20, CX-E23, and CX-E28 payloads in `hooks/fixtures/codex/`; a `lifecycle_replay` test through the production dispatcher. Out — model change, permission denial, and working-directory producers; rollout reading; Codex tool-call capture.
  - Dependencies: T01
  - Done when: each mapped hook stores the shared observation with `harness = codex`, `session_id = cx_<session_id>`, and the native `agent_id` for child events; the CX-E28 `PermissionRequest` rows store their native `permission_mode`; a replay stores `subagent_started`/`subagent_ended` once; a subagent hook with a blank `agent_id` stores no observation; a missing optional field stays absent; a failed insert is logged and fails open; `sce doctor` and `sce setup --codex` agree on the new registrations.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::codex`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::codex_hook_config`; `nix run .#pkl-check-generated`.
  - Completed: 2026-12-16
  - Files changed: `.codex/hooks.json`, `cli/src/services/codex_hook_config.rs`, `cli/src/services/hooks/codex/mod.rs`, `cli/src/services/hooks/codex/lifecycle.rs`, `cli/src/services/hooks/codex/lifecycle_replay_tests.rs`, `cli/src/services/hooks/codex/execution_replay_tests.rs`, `cli/src/services/hooks/codex/tests.rs`, `cli/src/services/hooks/fixtures/codex/cx-e18.jsonl`, `cli/src/services/hooks/fixtures/codex/cx-e20.jsonl`, `cli/src/services/hooks/fixtures/codex/cx-e23.jsonl`, `cli/src/services/hooks/fixtures/codex/cx-e28.jsonl`, `config/pkl/renderers/codex-content.pkl`, `config/pkl/renderers/generation-contract-check.pkl`
  - Result: `CodexHookEvent` gained `source`, `reason`, `agent_type`, `trigger`, and `permission_mode`. A new `lifecycle` module maps `SessionStart` to `session_started{source, model_id}`, `SessionEnd` to `session_ended{reason}`, `SubagentStart`/`SubagentStop` to `subagent_started`/`subagent_ended{agent_type, turn}` with the child `TurnKey` (`thread_id = agent_id`), `PreCompact`/`PostCompact` to `compaction_started`/`compaction_ended{trigger, turn}` (turn thread is `agent_id`, else `session_id`), and `PermissionRequest` to `permission_requested{tool_name, permission_mode}` with no `tool_call_id` and no tool input. Each observation has `harness = codex`, `session_id = cx_<session_id>`, and the native non-blank `agent_id`. Optional fields hold only the delivered native value; `turn` is absent when `turn_id` is blank. The typed `MissingIdentifier` error rejects a hook without `session_id`, a subagent hook without a non-blank `agent_id`, and a `PermissionRequest` without `tool_name` before the database opens. A failed insert logs `sce.hooks.codex.observation_write_failed` and the hook returns empty output. `REQUIRED_EVENTS` has seven new `sce hooks codex` registrations (13 to 20), and the Pkl source registers them with a 5 s timeout, or 3 s for `SessionEnd`. The repository `.codex/hooks.json` was regenerated with the built `sce setup --hooks --codex` merge.
  - Verify outcome: `services::hooks::codex` passed (23 passed, including 9 `codex::lifecycle_replay` tests). `services::codex_hook_config` passed (2 passed). `nix run .#pkl-check-generated` passed. Additional: full `cargo test` passed (1122 passed, 1 ignored); `clippy --all-targets -- -D warnings` passed; `cargo fmt --check` passed. In a scratch repository, `sce setup --hooks --codex` followed by `sce doctor` reported all 20 registrations present; the only warning was Codex trust, which a scratch home does not have.
  - Deviations/assumptions: The CX-E34 replay tests `x7b_retries_...` and `x3_child_requests_...` now filter to the five execution observation types, because the X3 and X7b fixture runs contain `SessionStart`, `SessionEnd`, and subagent hooks that now store lifecycle rows (UUIDv7 session rows add a row on each replay). Their execution assertions are unchanged. The fixtures are the `codex-hook` lines of the already-sanitized harness-capability fixtures, one file per experiment, following `cx-e34.jsonl`. The generation contract check in `generation-contract-check.pkl` now counts the fourteen `sce hooks codex` registrations and the bounded timeouts. `PermissionRequest` returns empty output, so SCE makes no approval decision. A child `PreCompact`/`PostCompact` with an `agent_id` stores the row `agent_id` and keys the turn on it, by the same rule as turn hooks.
  - Context impact: localized — `context/sce/codex-execution-observations.md` or `context/sce/codex-integration-runtime.md` (Codex lifecycle mapping table: native source, shared observation, identity source, metadata, timestamp semantics, replay behavior; unsupported Codex events: model change, permission denial, working-directory change); Codex hook registration set (20 required registrations, lifecycle timeouts) where hook setup and doctor are documented.
  - Context synchronization: synced

- [x] T05: `Capture Codex subagent text responses with agent metadata` (status:done)
  - Task ID: T05
  - Scope: In — the `SubagentStop` arm writes one assistant `text` part from a non-blank `last_assistant_message`, with the deterministic message ID `cx:subagent:<agent_id>:<turn_id>` in session `cx_<session_id>` and `agent_id`/`agent_type` metadata, after the `subagent_ended` observation; extension of the `lifecycle_replay` test to replay the fixtures twice and compare the counts of `exec-` and `life-` observations and of subagent response messages and parts. The test uses the existing content addressing and `(session_id, message_id)` deduplication only, and adds no deduplication mechanism. Out — the child rollout; parent tool-call linking.
  - Dependencies: T02, T04
  - Done when: the CX-E18 `SubagentStop` payload stores one subagent text part with metadata; a second replay stores no additional `exec-` or `life-` observation and no additional subagent response message or part; a blank or null message stores no part and still stores the observation; a blank `agent_id` or `turn_id` stores no part.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::codex`.
  - Completed: 2026-12-16
  - Files changed: `cli/src/services/hooks/codex/lifecycle.rs`, `cli/src/services/hooks/codex/mod.rs`, `cli/src/services/hooks/codex/lifecycle_replay_tests.rs`, `cli/src/services/hooks/codex/tests.rs`
  - Result: `lifecycle::subagent_response` builds one assistant `text` message and part for a `SubagentStop` with non-blank `session_id`, `agent_id`, and `turn_id` and a non-blank `last_assistant_message`. The message ID is `cx:subagent:<agent_id>:<turn_id>`, the session is `cx_<session_id>`, the part text is the native message unchanged, `agent_id` is the native agent ID, and `agent_type` is the native type when it is non-blank. The lifecycle dispatch arm records the `subagent_ended` observation first and then inserts the response through `insert_conversation_event` on the same DB handle. A failed response insert logs `sce.hooks.codex.subagent_response_write_failed`, and the hook returns empty output. Replay relies only on the existing `(session_id, message_id)` deduplication.
  - Verify outcome: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::codex` passed (23 passed). The new `lifecycle_replay` tests check the CX-E18 response row with metadata and equal subagent message and part counts (1, 1) after the first and the second replay; this sits next to the existing `exec-`/`life-` replay count test. They also check that a missing, null, empty, or whitespace message and a missing or blank `turn_id` store `subagent_ended` and no part, that a blank `agent_id` stores no message, that an absent `agent_type` stores no `agent_type` metadata, and that a failed insert is logged and keeps the observation. Additional: full `cargo test` passed (1122 passed, 1 ignored); `clippy --all-targets -- -D warnings` passed; `cargo fmt --check` passed.
  - Deviations/assumptions: The `exec-`/`life-` replay count assertions stay in the existing T04 test `cx_e18_replay_stores_each_subagent_fact_and_execution_observation_once`. A new sibling test adds the subagent message and part counts instead of merging them into it. At the user's request, the new code carries no comments or rustdoc.
  - Context impact: localized — `context/sce/codex-integration-runtime.md` (Codex subagent text response capture, its deterministic message identity `cx:subagent:<agent_id>:<turn_id>`, its skip conditions, and the fail-open write event).
  - Context synchronization: synced

- [x] T06: `Publish versioned shared contract fixtures for SCE-212` (status:done)
  - Task ID: T06
  - Scope: In — `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/` with a README (field tables, identity rules, the SCE-212 release prerequisite, unsupported native evidence) and `observations.jsonl`, `messages.jsonl`, and `parts.jsonl`; a `shared_contract_export` test that seeds the repository DB through production write paths and compares reader output with the fixtures; local-only exclusion, content-omitted, and denial-reason exclusion cases. Out — the vendored `control_plane/` fixtures and any Control Plane change.
  - Dependencies: T01, T03, T05
  - Done when: the fixtures cover every case listed in AC10; reader output equals the fixtures; `cc:local:` and `local-` rows are absent from the output; no fixture row contains a permission denial `reason`.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml shared_contract_export`.
  - Completed: 2026-12-16
  - Files changed: `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/README.md`, `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/observations.jsonl`, `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/messages.jsonl`, `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/parts.jsonl`, `cli/src/services/hooks/codex/shared_contract_export_tests.rs`, `cli/src/services/hooks/codex/mod.rs`, `cli/src/services/hooks/codex/tests.rs`
  - Result: `shared_contract_v1/` holds 22 observation, 11 message, and 10 part rows and a README with the case table, observation and part key rules, identity rules (UUIDv7 versus `life-<sha256>`), projection rules, the SCE-212 release prerequisite, and unsupported native evidence. The `shared_contract_export` test module seeds a repository DB through production write paths: the Codex dispatcher replays the CX-E18 and CX-E20 lifecycle hooks and the first CX-E28 `PermissionRequest` (session, subagent with `life-` IDs, compaction, permission, Codex subagent text); the Claude conversation transform writes the Read requested/success/delivered parts that share one `toolCallId`, a `tool_failure/error` part, and a subagent Bash call with `agentId`/`agentType`; `capture_claude_observation_at` writes the legacy `claude_subagent_stop` observation and its `cc:subagent:` text; `insert_agent_observation` writes `model_changed`, `permission_denied` with a `reason`, `working_directory_changed`, and an all-optional-absent row of each of the ten shared types. A `local-` observation, a `cc:local:` message and part, and a stored part with `content_omitted` are also seeded. `insert_conversation_event` writes the `opaque-subagent-response-1` subagent text, whose message ID has no `cc:` or `cx:` prefix, with explicit `agentId`/`agentType`. The test compares `AgentTraceExportReader` output with the three files and asserts that local-only rows, the content-omitted part, and the denial `reason` are absent, that the Read stages share one `toolCallId`, and that every shared type has a populated and an all-optional-absent row.
  - Verify outcome: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml shared_contract_export` passed (2 passed), twice in a row. Additional: full `cargo test` passed (1122 passed, 1 ignored); `clippy --all-targets -- -D warnings` passed; `cargo fmt --check` passed.
  - Deviations/assumptions: The test module lives in `hooks/codex/` because the Codex dispatcher is private to that module; `Fixture::db_path` in the Codex test module became `pub(super)`. The Claude tool parts go through `transform_claude_event` and `insert_conversation_events` with fixed timestamps, because `persist_conversation_trace_request` stamps wall-clock time; these events need no patch enrichment. UUIDv7 observation IDs and the UUIDv7 suffix of the legacy `cc:subagent:` message ID are not deterministic: the test checks that each is version 7 and replaces it with a documented example value. `model_changed`, `permission_denied`, and `working_directory_changed` have no current producer and use harness `claude` as shape examples. Local-only rows have no current production writer, so they are seeded with the existing raw insert pattern. The content-omitted case withholds the part, while its message row still exports under the existing message contract.
  - Context impact: localized — `context/sce/agent-trace-db.md` (harness mapping table for SCE-209, SCE-210, SCE-211, and SCE-212; export rollout dependency on SCE-212); `context/sce/agent-trace-export-readers.md` (the `shared_contract_v1` fixture directory and its test).
  - Context synchronization: synced

## Open questions

None. The revision resolved all three earlier questions: parent relationship columns and Codex tool-call capture are deferred, and SCE-212 deployment is a release prerequisite.

## Validation Report

**Status:** validated  
**Date:** 2026-12-16

### Commands run

- `nix flake check` -> exit 0 (all flake checks passed, including `codex-hook-command`)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix run .#pkl-check-generated` -> exit 0 (181 files; generation passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml shared_lifecycle` -> exit 0 (7 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml shared_contract_export` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml codex::lifecycle_replay` -> exit 0 (9 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation_tests` -> exit 0 (19 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation` -> exit 0 (25 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane` -> exit 0 (38 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml tool_call_part` -> exit 0 (9 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml codex_hook_config` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db` -> exit 0 (62 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export` -> exit 0 (49 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml text_with_agent_id_gets_the_subagent_cut_under_an_opaque_message_id` -> exit 0 (1 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml part_metadata_migration` -> exit 0 (1 passed)

### Success-criteria verification

- [x] AC1: The ten shared lifecycle variants round-trip with snake_case `type` and with every optional field absent -> `shared_lifecycle_variants_round_trip_with_snake_case_type` iterates over ten populated and ten minimal payloads; passed.
- [x] AC2: Legacy observations and parts deserialize and export byte-identical -> `agent_observation_tests`, `remote_observation`, `control_plane`, and `outbound_contract` passed; `git diff e838f05e0` shows no change to the vendored `control_plane` or `execution_observations` fixtures.
- [x] AC3: Shared rows written through the repository DB export through `AgentTraceExportReader`, and local-only rows stay excluded -> `reader_output_equals_the_fixtures_and_withholds_private_rows` passed.
- [x] AC4: Subagent text with an arbitrary opaque message ID exports `agentId`/`agentType` and gets the subagent cut -> `shared_contract_export` writes `opaque-subagent-response-1` (no `cc:` or `cx:` prefix) and asserts `agentId` `opaque-agent-1` and `agentType` `reviewer` in reader output; `text_with_agent_id_gets_the_subagent_cut_under_an_opaque_message_id` passed for the cut boundary.
- [x] AC5: The requested, success, and delivered parts of one tool call share one `tool_call_id`, and their text is unchanged -> `fixtures_cover_every_shared_type_tool_call_correlation_and_agent_metadata` asserts that the Read attempt, result, and batch parts share one `toolCallId`; the `tool_call_part` tests passed (9).
- [x] AC6: A double replay writes the `exec-`/`life-` observations and the subagent response message and part once -> `cx_e18_replays_store_subagent_lifecycle_and_response_once_with_native_identity` asserts equal `exec-` and `life-` counts and 1 message and 1 part after both replays. It asserts no UUIDv7 count.
- [x] AC7: The Codex lifecycle hooks map to shared observations; `permission_mode` is stored; the subagent text part carries metadata; a blank `agent_id` stores nothing -> `fixture_lifecycle_hooks_store_mapped_rows_and_return_no_output` (CX-E20, CX-E23, CX-E28), the CX-E18 replay test, and `lifecycle_hook_without_required_identity_fails_before_the_database_opens` (missing, empty, and blank `agent_id`) passed.
- [x] AC8: `sce setup --codex` registers the seven lifecycle events, and `sce doctor` reports missing ones -> the `codex_hook_config` tests and `nix run .#pkl-check-generated` passed; the `codex-hook-command` flake check verifies all 14 events and the lifecycle timeouts.
- [x] AC9: Migration `010_part_metadata` upgrades a `009` database without changing rows -> `part_metadata_migration_upgrades_a_009_database_without_touching_rows` passed.
- [x] AC10: The versioned `shared_contract_v1` fixtures equal reader output, and the README lists every case -> the reader-equality test passed. The README case table lists session, model change, subagent, compaction, permission, working directory, missing optional metadata, subagent text, opaque subagent text, multi-stage tool, legacy Claude, content omitted, local-only, and denial reason.
- [x] AC11: Remote `permission_denied` has no `reason`, and over-bound part metadata keys are omitted while the part still exports -> the `remote_observation` tests (25) and the `agent_trace_export` part export tests passed, including the over-bound cases.

### Failed checks and follow-ups

- None.

### Residual risks

- The release prerequisite (SCE-212 deployed before an SCE release that contains this plan) is a process constraint that this run did not check.
