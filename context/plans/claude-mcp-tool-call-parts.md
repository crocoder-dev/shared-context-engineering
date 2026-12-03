# Plan: claude-mcp-tool-call-parts

## Change summary

`sce hooks conversation-trace` drops every Claude Code `PostToolUse` event whose `tool_name` is not `Write` or `Edit`. The drop happens in `transform_claude_post_tool_use_with` (`cli/src/services/hooks/claude_transforms.rs`), so MCP tool calls (`tool_name` starting with `mcp__`) leave no conversation part. In session `cc_674ba6d8-486a-4ac9-8f97-ad291197c0fb`, about 20 `mcp__dash0__*` calls produced no `parts` rows between the prompt and the `Stop`.

This plan extends existing behavior. It adds an `mcp_tool` conversation part type with a typed JSON text contract. Each Claude MCP completion, successful (`PostToolUse`) or failed (`PostToolUseFailure`), is one conversation event: one assistant message plus one `mcp_tool` part, persisted atomically through the existing `RepositoryAgentTraceDb::insert_conversation_event` primitive (renamed from `insert_conversation_text_event`, shared with Codex) under the deterministic message ID `cc:mcp:<tool_use_id>`, so replays write nothing. The input and the response or error are each captured within a fixed byte budget, with truncation recorded. The control-plane session detail page in crocoder/control-plane can then render these parts as cards in later work. Today control-plane ignores part types it does not know (`RENDERABLE_SESSION_PART_TYPES` = `text|question|patch`), so syncing the new type is safe before control-plane adds support. The existing `Write`/`Edit` patch path and all other non-MCP tools are unchanged.

## Acceptance criteria

- [x] AC1: A raw Claude `PostToolUse` event with `tool_name: "mcp__dash0__getSpans"` persists exactly one `assistant` message and one `mcp_tool` part, with a `cc_`-prefixed session ID. The part text is JSON carrying `tool_use_id`, `tool_name`, `status: "success"`, the unchanged `tool_input` as `input`, and the `tool_response` as `response`. The message ID is `cc:mcp:<tool_use_id>`.
  - Validate: `nix flake check` (`checks.cli-tests` runs the `services::hooks` conversation-trace tests for the successful MCP transform and persistence)
- [x] AC2: A raw Claude `PostToolUseFailure` event for an `mcp__` tool persists one `assistant` message and one `mcp_tool` part with `status: "error"`, the unchanged input, and the event's error text. A `PostToolUseFailure` event for a non-MCP tool persists nothing and still returns hook success.
  - Validate: `nix flake check` (`checks.cli-tests` covering MCP and non-MCP `PostToolUseFailure` intake)
- [x] AC3: The input and the response (or error text) are each captured independently: a payload whose serialized JSON exceeds 16 KiB is replaced by a string prefix cut at a UTF-8 boundary whose own JSON encoding fits 16 KiB, with `input_truncated`/`truncated: true` and the original serialized byte size in `input_original_bytes`/`original_bytes`. A payload within the budget is stored unchanged as its JSON value.
  - Validate: `nix flake check` (`checks.cli-tests` boundary tests: under budget, exactly at budget, over budget, and multibyte content at the cut point)
- [x] AC4: Non-MCP `PostToolUse` events behave as before: `Write`/`Edit` still produce `patch` parts, and `Read`, `Bash`, and other built-in tools still produce zero items.
  - Validate: `nix flake check` (existing and added `checks.cli-tests` conversation-trace tests)
- [x] AC5 (revised by T05): The normalized OpenCode/Pi `message.part` parser rejects `part_type: "mcp_tool"` through the existing per-item validation path, and valid sibling items still persist. `mcp_tool` parts are written only by the Claude typed event path.
  - Validate: `nix flake check` (`conversation_trace::tests::normalized_batches_still_persist_and_reject_mcp_tool_parts`)
- [x] AC6: Generated Claude settings register `sce hooks conversation-trace` on `PostToolUseFailure`, alongside the existing `claude-mutation-scope` registration.
  - Validate: `nix run .#pkl-check-generated`, then inspect the generated Claude `settings.json` `PostToolUseFailure` entry
- [x] AC7: Running a real Claude Code session that makes at least one MCP call writes `mcp_tool` rows to the repository Agent Trace DB for that session.
  - Validate: after a rebuilt `sce` and regenerated settings, run `turso --experimental-multiprocess-wal --readonly ~/.local/state/sce/repos/<hash>/agent-trace.db "SELECT type, count(*) FROM parts WHERE session_id = 'cc_<session>' GROUP BY type;"` and confirm the `mcp_tool` count is greater than 0. Read the Agent Trace DB only with `turso` 0.8.x in multiprocess WAL mode (matching `sce`), never `sqlite3`, which breaks SCE hook access to the live database
- [x] AC8: Each MCP completion is persisted atomically through `insert_conversation_event`; replaying it, or delivering the other outcome for the same `tool_use_id`, writes no rows; distinct `tool_use_id`s and the same `tool_use_id` in different sessions are separate events; a failure before the part insert rolls back the message.
  - Validate: `nix flake check` (`conversation_trace` entry-point tests and `agent_trace_db::transaction_tests`), plus end-to-end hook replay against a repository-scoped Agent Trace DB
- [x] AC9 (revised by T05): The `mcp_tool` contract makes invalid outcome combinations unrepresentable (`McpToolOutcome` tagged by `status`) and persists a JSON `null` success response. With no ingest path left for `mcp_tool` text, the contract is serialize-only.
  - Validate: `nix flake check` (`conversation_trace::tests::claude_mcp_completion_persists_the_structured_part`)
- [x] AC10: Every captured Claude conversation event (`UserPromptSubmit`, `Stop`, `PostToolUse` Write/Edit, MCP `PostToolUse`/`PostToolUseFailure`) is transformed into one typed `ConversationEvent` and persisted through `insert_conversation_event`. Claude builds no intermediate JSON message envelopes and never uses `insert_messages`/`insert_parts`.
  - Validate: `nix flake check` (`claude_transforms::tests`, `conversation_trace::tests::claude_text_events_persist_one_message_and_text_part_each`, patch attribution tests), plus end-to-end hook runs
- [x] AC11: Write/Edit patch events with a `tool_use_id` use message ID `cc:patch:<tool_use_id>` and are replay-safe. Without one, they fall back to UUIDv7. Distinct tool calls and the same `tool_use_id` in different sessions stay distinct.
  - Validate: `nix flake check` (`claude_tool_event_replays_write_nothing`, `claude_tool_event_identity_is_scoped_by_tool_use_id_and_session`, `patch_message_id_derives_from_tool_use_id_with_uuid_fallback`)
- [x] AC13: Every Claude `PostToolUseFailure` is recorded. MCP tools keep the `mcp_tool` part. Every other tool produces one `assistant` message plus one `tool_failure` part (same `ToolCallPart` contract, `status: "error"`, `is_interrupt` when set), with replay-safe message ID `cc:tool:<tool_use_id>`.
  - Validate: `nix flake check` (`failures_build_tool_failure_and_turn_failure_parts`, `claude_failures_persist_tool_failure_and_turn_failure_rows`, the tool-failure rows of the replay and scope tables), plus end-to-end hook runs
- [x] AC14: Generated Claude settings route `StopFailure` to `sce hooks conversation-trace`. Each `StopFailure` persists one `assistant` message plus one `turn_failure` part `{ error, error_details, message }`.
  - Validate: `nix run .#pkl-check-generated`; setup-generated `.claude/settings.json`; the same tests and end-to-end run
- [x] AC12: OpenCode/Pi batch persistence, Codex behavior, and the database schema are unchanged.
  - Validate: `nix flake check`; `git diff` touches no migration, `agent_trace_db`, `db`, or Codex file

### Full validation

- `nix flake check`
- `nix run .#pkl-check-generated`

### Context sync

- `context/sce/agent-trace-hooks-command-routing.md`: Claude `PostToolUse` MCP branch, new `PostToolUseFailure` branch, the updated supported-event error message, and `mcp_tool` in the `part_type` set with its text contract and truncation rule.
- `context/sce/agent-trace-db.md`: `PartType` gains `mcp_tool`.
- `context/glossary.md`: `mcp_tool` part, if the glossary lists part types.
- `context/cli/cli-command-surface.md` / Claude generated-settings context: `PostToolUseFailure` now also routes to `conversation-trace`.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/mod.rs` (`PartType`), `cli/src/services/hooks/conversation_trace.rs` (part-type parsing and validation, raw Claude event dispatch), `cli/src/services/hooks/claude_transforms.rs` (MCP transform), a new hooks-side module for the `mcp_tool` payload type and truncation if that reads cleaner, `config/pkl/renderers/claude-content.pkl`, and the context files listed under Context sync.
- **Out of scope:** control-plane rendering and API changes (crocoder/control-plane); recording non-MCP built-in tools (`Read`, `Bash`, `Grep`, …); MCP calls from OpenCode, Pi, or Codex; changes to the OpenCode/Pi TypeScript `part_type` unions; any DB migration (`parts.type` is unconstrained `TEXT`); `sce sync` byte-based batching.
- **Constraints:** The hook stays fail-open: no new failure mode may return a non-zero exit or app-level error to Claude Code. Model the `mcp_tool` payload as a typed serde struct rather than ad-hoc `json!` maps, following the AGENTS.md preference for typed structures and errors. Keep the `diff-trace` and `claude-mutation-scope` behavior on these events unchanged.
- **Non-goal:** A generic `tool` part type for all tools, or a configurable truncation budget.

## Assumptions

- Part type name is `mcp_tool`. Text is the JSON object `{ tool_use_id, tool_name, input, input_truncated, input_original_bytes, status, response | error, truncated, original_bytes }`, the serde form of `McpToolPart` with a flattened `McpToolOutcome` tagged by `status` (`success` carries `response`, `error` carries `error`). `server` and `tool` are not stored. They derive from `tool_name` (strip `mcp__`, split at the first `__`), and both must be non-empty. A malformed MCP name is an invalid event that fails open.
- The budget is 16 KiB (16384 bytes), a fixed crate constant, applied independently to `input` and to the response or error. Within budget a payload keeps its JSON value. Over budget it becomes a string prefix whose own JSON encoding fits the budget, so a part's text stays at most about 32 KiB plus identifiers regardless of JSON escaping.
- `tool_use_id` is required, because it is both the event identity (`cc:mcp:<tool_use_id>`, scoped by the canonical `cc_` session) and the control-plane join key for Claude Code's OTel `tool_result` logs. Claude tool-use IDs are API-generated per call, including subagent calls under the parent session, so no other identity field is needed. A missing `session_id` or `tool_use_id` is an invalid event that fails open with a diagnostic. A missing `tool_input` or `tool_response` is stored as `null`.
- `PostToolUseFailure` error text comes from the event's `error` field. A missing or non-string `error` is stored as an empty string and does not drop the call.
- `generated_at_unix_ms` is hook time and is not part of the identity. The first persisted completion for a `tool_use_id` wins, and later deliveries, including the other outcome, write nothing.
- MCP inputs and responses are recorded without redaction. No capture or redaction policy exists for conversation parts (prompt and assistant text are recorded verbatim too). Whether MCP payloads need redaction or opt-out before sync is an open policy decision.

## Task stack

- [x] T01: `Add the mcp_tool conversation part type and its validated payload contract` (status:done)
  - Task ID: T01
  - Scope: In — `PartType::McpTool` (`Display` → `mcp_tool`) in `agent_trace_db`; a typed `mcp_tool` payload struct with serde, the `mcp__<server>__<tool>` name split, and the 16 KiB truncation helper; `parse_part_type` accepting `mcp_tool`; a `validate_mcp_tool_part_text` validator in the shared `message.part` parser, with unit tests for all of these. Out — producing parts from Claude events (T02/T03), generated settings.
  - Dependencies: none
  - Done when: a mixed-batch `message.part` item with valid `mcp_tool` text persists unchanged; malformed `mcp_tool` text is skipped with a per-item diagnostic while siblings persist; the truncation helper passes boundary tests (under, at, over budget, multibyte cut); the name-split helper handles normal, multi-`__`, and no-tool cases.
  - Verify: `nix flake check` (`checks.cli-tests`, `checks.cli-clippy`)
  - Completed: 2026-12-02
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/hooks/mcp_tool_part.rs` (new), `cli/src/services/hooks/mod.rs`, `cli/src/services/hooks/conversation_trace.rs`
  - Result: Added `PartType::McpTool` (`mcp_tool`). New `hooks::mcp_tool_part` module defines `McpToolPart` (serde, `deny_unknown_fields`), `McpToolStatus` (`success|error`), the typed `McpToolPartError`, `McpToolPart::{success, failure, parse, to_part_text}`, `split_mcp_tool_name`, and `bound_mcp_tool_response` / `bound_mcp_tool_error` with `MCP_TOOL_PAYLOAD_BYTE_BUDGET = 16384`. Validation requires a non-empty `tool_use_id`, an `mcp__` `tool_name` whose split matches `server`/`tool`, `response` only for `success`, `error` only for `error`, and a string `response` when `truncated`. `parse_part_type` accepts `mcp_tool`; `validate_mcp_tool_part_text` keeps valid text unchanged and turns contract failures into per-item skip diagnostics.
  - Verify: `nix flake check` passed (all 5 checks, including `cli-tests` 953 passed and `cli-clippy`); 15 new `mcp_tool_part` unit tests and 2 new conversation-trace mixed-batch/persistence tests ran and passed.
  - Context impact: localized to hooks conversation-trace part contract and `agent_trace_db` `PartType`; affects `context/sce/agent-trace-hooks-command-routing.md` (`mcp_tool` in the `part_type` set, text contract, truncation rule) and `context/sce/agent-trace-db.md` (`PartType` gains `mcp_tool`).
  - Deviations: Producer-facing items (`success`, `failure`, `to_part_text`) carry `#[cfg_attr(not(test), expect(dead_code))]` until T02/T03 call them; T02/T03 must remove the expectation as they become used. The new module was registered with `git add -N` so the flake source includes it.
  - Context synchronization: synced

- [x] T02: `Persist successful Claude MCP PostToolUse calls as mcp_tool parts` (status:done)
  - Task ID: T02
  - Scope: In — the `mcp__` branch in `transform_claude_post_tool_use_with` that builds the `success` payload from `tool_use_id`, `tool_name`, `tool_input`, and `tool_response`, and emits one assistant `message` plus one `mcp_tool` part; transform and intake tests, including that Write/Edit and other built-in tools are unchanged. Out — `PostToolUseFailure`, model attribution for MCP parts.
  - Dependencies: T01
  - Done when: AC1 and AC4 hold in tests; an oversized `tool_response` is stored truncated per AC3; an MCP event with no `tool_use_id` produces zero items without failing the hook.
  - Verify: `nix flake check` (`checks.cli-tests`, `checks.cli-clippy`)
  - Completed: 2026-12-02
  - Files changed: `cli/src/services/hooks/claude_transforms.rs`, `cli/src/services/hooks/mcp_tool_part.rs`, `cli/src/services/hooks/conversation_trace.rs`
  - Result: `transform_claude_post_tool_use_with` now routes `mcp__`-prefixed `tool_name`s to a private `claude_mcp_tool_success_items` builder before the unchanged `Write`/`Edit` filter. The builder requires a trimmed non-empty `session_id` and `tool_use_id`. If either is missing it returns zero items, which keeps the hook fail-open. Otherwise it builds `McpToolPart::success` from `tool_input`/`tool_response` (each `null` when absent; the response is bounded to 16 KiB) and emits one assistant `message` plus one `mcp_tool` `message.part` with a UUIDv7 ID and hook-time timestamp. `claude_patch_evidence` stays Write/Edit-only, so MCP parts carry no model enrichment. Removed the `expect(dead_code)` on `McpToolPart::success` and `to_part_text`. The one on `failure` remains for T03.
  - Verify: `nix flake check` passed (all checks, including `cli-tests` 961 passed and `cli-clippy`, after a rustfmt and a clippy `needless_pass_by_value` fix in the new test helper). Seven new `claude_transforms::tests` cover the exact MCP part JSON (AC1), truncation of an oversized multibyte response (AC3), `null` input/response, missing/empty/whitespace `tool_use_id` and missing `session_id` giving zero items, `Read`/`Bash`/`Grep` giving zero items, and `Write`/`Edit` fixtures still giving `patch` parts (AC4). A new conversation-trace intake test checks a raw MCP `PostToolUse` through `conversation_trace_payload_with_db` and DB persistence: a `cc_` session, the `mcp_tool` part type, and `persisted_messages=1, persisted_parts=1, skipped=0`.
  - Context impact: localized to Claude `PostToolUse` handling in hooks conversation-trace; affects `context/sce/agent-trace-hooks-command-routing.md` (Claude `PostToolUse` MCP branch, zero-item rule for missing `tool_use_id`/`session_id`, no model enrichment for MCP parts).
  - Deviations: none.
  - Context synchronization: synced

- [x] T03: `Route Claude PostToolUseFailure MCP calls into conversation-trace` (status:done)
  - Task ID: T03
  - Scope: In — a `PostToolUseFailure` arm in the raw Claude dispatch in `conversation_trace.rs` with a transform that emits an `error` `mcp_tool` part for `mcp__` tools and zero items otherwise; the updated unsupported-event error message naming four supported events; the `conversation-trace` registration under `PostToolUseFailure` in `config/pkl/renderers/claude-content.pkl`; tests. Out — changes to `claude-mutation-scope` handling of the same event.
  - Dependencies: T02
  - Done when: AC2, AC6, and AC7 hold; `nix run .#pkl-check-generated` passes with the new registration present.
  - Verify: `nix flake check`; `nix run .#pkl-check-generated`
  - Completed: 2026-12-02
  - Files changed: `cli/src/services/hooks/claude_transforms.rs`, `cli/src/services/hooks/conversation_trace.rs`, `cli/src/services/hooks/mcp_tool_part.rs`, `config/pkl/renderers/claude-content.pkl`
  - Result: Added `transform_claude_post_tool_use_failure` / `_with`. They require `hook_event_name == "PostToolUseFailure"` and return zero items for tool names without the `mcp__` prefix. For MCP tools they build `McpToolPart::failure` from `tool_input` (`null` when absent) and `error` (`""` when missing or non-string). The private success builder became a shared `claude_mcp_tool_items`, which takes a part-building closure and keeps the trimmed non-empty `session_id`/`tool_use_id` zero-item rule for both paths. `conversation_trace_payload_from_request` gained a `"PostToolUseFailure"` arm, and the unsupported-event message now names `'UserPromptSubmit', 'Stop', 'PostToolUse' and 'PostToolUseFailure'`. Removed the last `expect(dead_code)`, on `McpToolPart::failure`. The Claude Pkl renderer now registers `sce hooks conversation-trace` under `PostToolUseFailure`, before the unchanged `claude-mutation-scope` entry.
  - Verify: `nix flake check` passed (all checks; `cli-tests` 968 passed, plus `cli-clippy` and `cli-fmt` after one rustfmt import-wrap fix). Five new `claude_transforms::tests` cover: exact error-part JSON (AC2), missing/empty `error` and missing `tool_input`, truncation of an oversized multibyte error (AC3), missing `tool_use_id`/`session_id` giving zero items, and `Bash`/`Write`/`Edit`/`Read` failures giving zero items. Two new conversation-trace intake tests cover an MCP failure persisting `persisted_messages=1, persisted_parts=1, skipped=0` with a `cc_` session and `PartType::McpTool`, and a non-MCP failure building an empty trace with no skips (AC2). `nix run .#pkl-check-generated` passed (157 files). The `pkl-generate` output's `config/.claude/settings.json` `PostToolUseFailure` entry lists `conversation-trace`, then `claude-mutation-scope` (AC6). AC7: in a scratch git repo with an isolated `XDG_STATE_HOME`, ran `sce setup --claude --non-interactive --hooks` with the rebuilt binary, then piped Claude-shaped MCP `PostToolUse`, MCP `PostToolUseFailure`, and `Bash` `PostToolUseFailure` events through `sce hooks conversation-trace`. All three exited 0. `SELECT type, count(*) FROM parts WHERE session_id = 'cc_ac7-sess' GROUP BY type;` returned `mcp_tool|2`, with statuses `success` and `error`.
  - Context impact: localized to Claude hook routing in hooks conversation-trace and the generated Claude settings. Affects `context/sce/agent-trace-hooks-command-routing.md` (new `PostToolUseFailure` branch, MCP-only error parts, updated unsupported-event message) and `context/cli/cli-command-surface.md` / Claude generated-settings context (`PostToolUseFailure` now also routes to `conversation-trace`).
  - Deviations: AC7 was exercised by running the rebuilt binary with Claude-shaped hook payloads in a setup-initialized scratch repo, not by a live interactive Claude Code session. A true end-to-end check needs the rebuilt `sce` installed and settings regenerated in a real repo.
  - Context synchronization: synced

- [x] T04: `Persist Claude MCP completions atomically and simplify the mcp_tool contract` (status:done)
  - Task ID: T04
  - Scope: In — rename `insert_conversation_text_event` to `insert_conversation_event` (helper, operation name, Codex callers, tests) with a message/part identity check; build each Claude MCP completion as one typed message/part pair with message ID `cc:mcp:<tool_use_id>` and persist it through `insert_conversation_event`; replace `McpToolStatus` + optional fields with the tagged `McpToolOutcome`; drop the stored `server`/`tool`; capture `input` as well as the response/error under an escape-aware budget; consolidate tests. Out — migrating other conversation producers, sync batching, control-plane.
  - Dependencies: T03
  - Completed: 2026-12-03
  - Files changed: `cli/src/services/agent_trace_db/{mod.rs,repository.rs,transaction_tests.rs}`, `cli/src/services/db/transaction_cancellation_tests.rs`, `cli/src/services/sync/sync.rs`, `cli/src/services/hooks/codex/{stop.rs,user_prompt_submit.rs}`, `cli/src/services/hooks/{mcp_tool_part.rs,conversation_trace.rs}`, `cli/src/services/hooks/claude_transforms.rs` (restored to `main`)
  - Result: `persist_conversation_trace_request` (called by `run_conversation_trace_subcommand_from_payload` after the DB opens) first asks `claude_mcp_tool_event` for an MCP completion. When there is one, it calls `db.insert_conversation_event(message, part)` and reports inserted or replayed. Otherwise the unchanged batch path runs. Removed: `McpToolStatus`, `McpToolPartError`, `BoundedPayload`, `McpToolPart::{success, failure, new, parse, validate, to_part_text}`, `split_mcp_tool_name`, `bound_mcp_tool_response`/`bound_mcp_tool_error`, `transform_claude_post_tool_use_failure[_with]`, `claude_mcp_tool_items`, and the UUIDv7 MCP message IDs. The JSON `null` success response now round-trips. Serde strictness was verified by tests: `deny_unknown_fields` on the flattened, internally tagged enum rejects unknown and contradictory fields, and `deserialize_with` on `response` makes a missing response an error rather than `null`.
  - Verify: `nix flake check` passed (8 checks, x86_64-linux); `nix run .#pkl-check-generated` passed (181 files); end-to-end hook replay passed (see Validation Report).
  - Context impact: `context/sce/agent-trace-hooks-command-routing.md`, `context/sce/agent-trace-db.md`, `context/sce/codex-integration-runtime.md`, `context/sce/config-generation.md`, `context/context-map.md`, `context/glossary.md`.
  - Deviations: The wire contract changed. `server`/`tool` were removed, and `input_truncated`/`input_original_bytes` were added. `original_bytes` is now the serialized JSON size for errors as well, and an oversized string payload is truncated from its raw text rather than from its serialized form. Control-plane does not consume `mcp_tool` yet.
  - Context synchronization: synced

- [x] T05: `Persist every Claude conversation event as one typed atomic message/part pair` (status:done)
  - Task ID: T05
  - Scope: In — a minimal `ConversationEvent` (private `InsertMessageInsert` + `InsertPartInsert`, one constructor applying the canonical `cc_` prefix); `transform_claude_event(payload, enrichment, generated_at_unix_ms) -> Result<Option<ConversationEvent>>` dispatching `UserPromptSubmit`, `Stop`, `PostToolUse` Write/Edit, and MCP `PostToolUse`/`PostToolUseFailure`; splitting `persist_conversation_trace_request` into the Claude path (`insert_conversation_event`) and the unchanged normalized batch path; `cc:patch:<tool_use_id>` patch identity with UUIDv7 fallback; outcome messages for inserted, replayed, and ignored events; tests on typed events and DB rows. Out — OpenCode/Pi/Codex behavior, schema, sync, diff-trace, mutation scope, new captured tools. The `insert_conversation_event` rename and the tagged `McpToolOutcome` already landed in T04.
  - Dependencies: T04
  - Completed: 2026-12-03
  - Files changed: `cli/src/services/hooks/{claude_transforms.rs,conversation_trace.rs,mcp_tool_part.rs}`
  - Result: Claude flow is now raw hook JSON → `transform_claude_event` → `Option<ConversationEvent>` → `insert_conversation_event` (one `BEGIN IMMEDIATE` transaction). Removed: `transform_claude_user_prompt_submit[_with]`, `transform_claude_stop[_with]`, `transform_claude_post_tool_use[_with]` (and their ID/clock closures), `conversation_trace_payload_with_db`, the Claude branch of `conversation_trace_payload_from_request` (now `normalized_conversation_trace_payload`), `validate_mcp_tool_part_text`, `Deserialize` on `McpToolPart`/`McpToolOutcome` plus `deny_unknown_fields` and the `required_value` helper, the redundant completion guard in `claude_mcp_tool_event`, and the crate-visible `CONVERSATION_TRACE_MESSAGE_*` constants (now private). Unsupported-event errors no longer embed the raw event. The serialized `mcp_tool` wire format is unchanged. Production lines in the three files went from 1331 to 1185. Test lines went from 554 to 717 (new text-event, patch-identity, replay, scope, and normalized regression coverage).
  - Verify: `nix flake check` passed (5 checks on x86_64-linux: build, `cli-clippy`, `cli-fmt`, `cli-tests`, `setup-schema-upgrade-check`); `nix run .#pkl-check-generated` passed (181 files); end-to-end hook run passed (see Validation Report).
  - Context impact: `context/sce/agent-trace-hooks-command-routing.md` (Claude typed event path, identity/replay guarantees, outcomes, `mcp_tool` contract moved from mixed-batch to the Claude path), `context/sce/agent-trace-db.md` (`insert_conversation_event` callers, atomicity vs replay safety, batch helpers now OpenCode/Pi only), `context/glossary.md`, `context/sce/codex-integration-runtime.md`, `context/sce/claude-raw-hook-capture.md`.
  - Deviations: The normalized parser now rejects `mcp_tool` parts instead of validating them (AC5/AC9 revised). No producer other than Claude emits them, and Claude no longer uses that parser. Claude hook success text changed from the mixed-batch summary to per-event outcome text. A DB write failure on the Claude path now fails open through `sce.hooks.conversation_trace.error` instead of the batch-only `agent_trace_db_batch_failed` warning.
  - Context synchronization: synced

- [x] T06: `Record every failed Claude tool call and API-error turn ending` (status:done)
  - Task ID: T06
  - Scope: In — `PartType::{ToolFailure, TurnFailure}` (`tool_failure`, `turn_failure`); generalizing the MCP builder into a shared tool-call builder (`mcp_tool_part.rs` renamed to `tool_call_part.rs`; `McpToolPart`/`McpToolOutcome` renamed to `ToolCallPart`/`ToolCallOutcome`; budget constant renamed to `TOOL_CALL_CAPTURE_BUDGET_BYTES`); a `PostToolUseFailure` arm for non-MCP tools; a `StopFailure` arm; the `StopFailure` → `conversation-trace` registration in `config/pkl/renderers/claude-content.pkl`; the normalized parser rejecting the new Claude-only types; tests. Out — recording successful non-Write/Edit built-in tools, `PermissionDenied`, control-plane rendering, and schema.
  - Dependencies: T05
  - Completed: 2026-12-03
  - Files changed: `cli/src/services/agent_trace_db/mod.rs` (two `PartType` variants), `cli/src/services/hooks/{claude_transforms.rs,conversation_trace.rs,tool_call_part.rs (renamed from mcp_tool_part.rs),mod.rs}`, `config/pkl/renderers/claude-content.pkl`
  - Result: A failed built-in tool call becomes `cc:tool:<tool_use_id>` + `tool_failure`, with the same JSON shape as an `mcp_tool` error. `is_interrupt` is added to the error outcome only when `true`, so stored MCP payloads stay byte-identical. `StopFailure` becomes a UUIDv7 assistant message + `turn_failure` `{ error, error_details, message }`. A `PostToolUseFailure` with no `tool_name`, or a `StopFailure` with no `error`, is a validation error that fails open. Successful built-in tools other than Write/Edit are still ignored.
  - Verify: `nix flake check` passed (exit 0, x86_64-linux); `nix run .#pkl-check-generated` passed (181 files); synthetic end-to-end run: after `sce setup --claude --hooks`, generated `StopFailure` hooks include `sce hooks conversation-trace`. Bash failure → `tool_failure` 1/1, its replay → "already persisted" 1/1, Edit failure 2/2, MCP failure → `mcp_tool` 3/3, interrupted Read → `tool_failure` with `is_interrupt: true` 4/4, `StopFailure` with details 5/5, bare `StopFailure` (`error_details`/`message` null) 6/6, and a failure without `tool_name` → failed open with only the validation message logged, 6/6. All exits were 0.
  - Context impact: `context/sce/agent-trace-hooks-command-routing.md`, `context/sce/agent-trace-db.md`, `context/glossary.md`, `context/sce/claude-raw-hook-capture.md`.
  - Deviations: The `mcp_tool` text now uses `ToolCallPart` naming internally; its wire format is unchanged except that an interrupted MCP failure, if Claude reports one, carries `is_interrupt: true`. Control-plane ignores the new part types until it adds support. Not validated in a live Claude session; real `StopFailure` and interrupt payloads were not observed, only the documented shapes.
  - Context synchronization: synced

## Open questions

- Sync batching is not byte-aware. One `mcp_tool` part is bounded to about 32 KiB plus identifiers, so a 100-part `sce sync` batch could reach about 3.3 MB of part text. If control-plane rejects bodies that large, sync batching (or the budget) needs revisiting.
- MCP inputs and responses are recorded and synced without redaction, like other conversation text. A redaction or opt-out policy for MCP payloads is an unresolved product decision.

## Validation Report

**Status:** validated (T05 re-validation)
**Date:** 2026-12-03

### T05 commands run

- `nix flake check` -> exit 0 ("all checks passed", 5 checks on x86_64-linux)
- `nix run .#pkl-check-generated` -> exit 0 (181 files)
- Synthetic end-to-end hook run (not a live Claude session): rebuilt `cli/target/debug/sce`, scratch git repo with a remote and an isolated `XDG_STATE_HOME`, `sce setup --claude --non-interactive --hooks`, then raw payloads piped through `bash .claude/hooks/run-sce-or-show-install-guidance.sh sce hooks conversation-trace`, with rows read through `turso --experimental-multiprocess-wal --readonly`. Session `cc_e2e-sess` (messages/parts after each step): `UserPromptSubmit` 1/1; `Stop` 2/2; Write 3/3; Write replay "already persisted" 3/3; MCP success 4/4; its replay 4/4; MCP failure for the same `tool_use_id` 4/4 (first completion wins); MCP failure for a new ID 5/5; its replay 5/5; `PostToolUse` Bash "ignored" 5/5; MCP without `tool_use_id` "failed open" 5/5; `SessionStart` "failed open" 5/5. All exits were 0. Message IDs: two UUIDv7s, `cc:patch:toolu_e2e_write`, `cc:mcp:toolu_e2e_mcp1`, `cc:mcp:toolu_e2e_mcp2`. Orphan parts: 0; at most one part per message. Fail-open log lines held only the validation message, with no payload content.
- Live Claude session: not run for T05. This session's hooks use the installed `sce`, not the branch build.

### T04 commands run

- `nix flake check` -> exit 0 (all 8 checks on x86_64-linux, including `cli-tests`, `cli-clippy`, `cli-fmt`, `pkl-generated-check`)
- `nix run .#pkl-check-generated` -> exit 0 (181 files)
- End-to-end: rebuilt `cli/target/debug/sce`, scratch git repo with an isolated `XDG_STATE_HOME`, `sce setup --claude --non-interactive --hooks`, then raw hook payloads piped through the generated `.claude/hooks/run-sce-or-show-install-guidance.sh sce hooks conversation-trace` with the rebuilt binary first on `PATH`. Same success payload twice -> `messages: 1`, `mcp_tool parts: 1` (second run: "already persisted; nothing written"). A second `tool_use_id` (JSON `null` response) -> `2`/`2`. Failure payload, its replay, and a failure for the already-succeeded first `tool_use_id` -> `3`/`3`. Payload without `tool_use_id` -> "intake failed open", exit 0, counts unchanged. Stored message IDs were `cc:mcp:toolu_e2e_{1,2,3}` under session `cc_e2e`.
- `tool_use_id` scope check: across 926 tool-use IDs in 17 local Claude sessions with subagent transcripts, the only cross-file repeat was the same API message copied into a forked subagent transcript, not a distinct call.

### Success-criteria verification

- [x] AC1/AC2/AC8/AC9: `conversation_trace::tests::claude_mcp_completion_persists_one_atomic_replay_safe_event` (success with a `null` response, failure, exact stored text, replay and cross-outcome replay with DB row counts), `claude_mcp_event_identity_is_scoped_by_tool_use_id_and_session`, `agent_trace_db::transaction_tests::{conversation_event_replay_writes_nothing, conversation_event_failure_before_part_rolls_back_message, conversation_event_rejects_part_of_another_message}`, plus end-to-end replay
- [x] AC3: `mcp_tool_part::tests::{capture_keeps_payloads_within_budget_and_cuts_larger_ones_at_char_boundaries, oversized_input_and_response_keep_part_text_bounded}`
- [x] AC4: Write/Edit patch attribution tests in `conversation_trace::tests` (now through the entry point and DB rows); `claude_invalid_events_error_and_ignored_events_write_nothing` (non-MCP `PostToolUse`/`PostToolUseFailure` write nothing)
- [x] AC5 (T05): `conversation_trace::tests::normalized_batches_still_persist_and_reject_mcp_tool_parts`
- [x] AC10/AC11 (T05): `claude_transforms::tests::*`, `conversation_trace::tests::{claude_text_events_persist_one_message_and_text_part_each, claude_tool_event_replays_write_nothing, claude_tool_event_identity_is_scoped_by_tool_use_id_and_session}`, plus the T05 end-to-end run
- [x] AC12 (T05): `git diff` touches only the three hooks files and context; the `agent_trace_db::transaction_tests` rollback/replay tests and the Codex tests pass unchanged
- [x] AC6: `nix run .#pkl-check-generated`; the setup-generated `.claude/settings.json` lists `conversation-trace` under `PostToolUseFailure`
- [x] AC7: re-run live for T04 with the branch-built `sce` on 2026-12-03. A real `mcp__claude_ai_Claude_Docs__guide` call in session `cc_5ae74e35-d1e5-4133-8054-43e7b2bfa2b1` wrote exactly one message `cc:mcp:toolu_012FBardM7XV4YwMpHXyrbSB` (`assistant`) with one `mcp_tool` part (`status: "success"`, `input: {"items":["refusal.access"]}`, `truncated: false`, `original_bytes: 3243`). Verified with `turso --experimental-multiprocess-wal --readonly`.

### Residual risks

- `nix flake check` covered x86_64-linux only.
- `UserPromptSubmit`, `Stop`, and Write/Edit events without a `tool_use_id` use generated UUIDv7 IDs. They are atomic but not replay-safe: a redelivered prompt or response is stored again.
- T05 was validated with synthetic hook payloads, not a live Claude session.
- Open questions above (sync body size, MCP payload redaction policy).
