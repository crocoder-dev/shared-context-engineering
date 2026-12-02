# Plan: claude-mcp-tool-call-parts

## Change summary

`sce hooks conversation-trace` drops every Claude Code `PostToolUse` event whose `tool_name` is not `Write` or `Edit`. The drop happens in `transform_claude_post_tool_use_with` (`cli/src/services/hooks/claude_transforms.rs`), so MCP tool calls (`tool_name` starting with `mcp__`) leave no conversation part. In session `cc_674ba6d8-486a-4ac9-8f97-ad291197c0fb`, about 20 `mcp__dash0__*` calls produced no `parts` rows between the prompt and the `Stop`.

This plan extends existing behavior. It adds an `mcp_tool` conversation part type with a validated JSON text contract. Each successful Claude MCP call (`PostToolUse`) and each failed one (`PostToolUseFailure`) persists one assistant `message` plus one `mcp_tool` `message.part`. The part keeps the full tool input. It truncates the response, or the error text, to a fixed byte budget and records that it did so. The control-plane session detail page in crocoder/control-plane can then render these parts as cards in later work. Today control-plane ignores part types it does not know (`RENDERABLE_SESSION_PART_TYPES` = `text|question|patch`), so syncing the new type is safe before control-plane adds support. The existing `Write`/`Edit` patch path and all other non-MCP tools are unchanged.

## Acceptance criteria

- [x] AC1: A raw Claude `PostToolUse` event with `tool_name: "mcp__dash0__getSpans"` persists exactly one `assistant` message and one `mcp_tool` part, with a `cc_`-prefixed session ID. The part text is JSON carrying `tool_use_id`, `tool_name`, `server: "dash0"`, `tool: "getSpans"`, `status: "success"`, the unchanged `tool_input` as `input`, and the `tool_response` as `response`.
  - Validate: `nix flake check` (`checks.cli-tests` runs the `services::hooks` conversation-trace tests for the successful MCP transform and persistence)
- [x] AC2: A raw Claude `PostToolUseFailure` event for an `mcp__` tool persists one `assistant` message and one `mcp_tool` part with `status: "error"`, the unchanged input, and the event's error text. A `PostToolUseFailure` event for a non-MCP tool persists nothing and still returns hook success.
  - Validate: `nix flake check` (`checks.cli-tests` covering MCP and non-MCP `PostToolUseFailure` intake)
- [x] AC3: A response (or error text) whose serialized size is over the byte budget is stored truncated at a UTF-8 boundary, with `truncated: true` and the original byte length. A response within the budget is stored unchanged as its JSON value, with `truncated: false`.
  - Validate: `nix flake check` (`checks.cli-tests` boundary tests: under budget, exactly at budget, over budget, and multibyte content at the cut point)
- [x] AC4: Non-MCP `PostToolUse` events behave as before: `Write`/`Edit` still produce `patch` parts, and `Read`, `Bash`, and other built-in tools still produce zero items.
  - Validate: `nix flake check` (existing and added `checks.cli-tests` conversation-trace tests)
- [x] AC5: The shared `message.part` parser accepts `part_type: "mcp_tool"` only when the text matches the `mcp_tool` JSON contract. Malformed `mcp_tool` text is skipped through the existing per-item validation path, and valid sibling items still persist.
  - Validate: `nix flake check` (`checks.cli-tests` mixed-batch parser tests for valid and malformed `mcp_tool` items)
- [x] AC6: Generated Claude settings register `sce hooks conversation-trace` on `PostToolUseFailure`, alongside the existing `claude-mutation-scope` registration.
  - Validate: `nix run .#pkl-check-generated`, then inspect the generated Claude `settings.json` `PostToolUseFailure` entry
- [x] AC7: Running a real Claude Code session that makes at least one MCP call writes `mcp_tool` rows to the repository Agent Trace DB for that session.
  - Validate: after a rebuilt `sce` and regenerated settings, run `SELECT type, count(*) FROM parts WHERE session_id = 'cc_<session>' GROUP BY type;` against `~/.local/state/sce/repos/<hash>/agent-trace.db` and confirm the `mcp_tool` count is greater than 0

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

- Part type name is `mcp_tool`. Text is a JSON object `{ tool_use_id, tool_name, server, tool, status, input, response?, error?, truncated, original_bytes }`. `status` is `success` or `error`. `response` is present on success and `error` on failure (user confirmed the name and core fields; `status`/`error`/`truncated`/`original_bytes` extend it for failures and truncation).
- `server` and `tool` come from stripping `mcp__` and splitting the remainder at its first `__`. A name with no further `__` keeps the whole remainder as `server`, and `tool` is an empty string.
- The byte budget is 16 KiB (16384 bytes) on the serialized response or error text, a fixed crate constant (user chose option (b)). Within budget, `response` keeps its original JSON value. Over budget, `response` becomes the serialized JSON cut at a UTF-8 char boundary and stored as a string. `input` is never truncated.
- `tool_use_id` is required from the event, because control-plane needs it to match cards with Claude Code's OTel `tool_result` logs. An MCP event without a non-empty `session_id` or `tool_use_id` produces zero items, logged through the existing fail-open path. A missing `tool_input` is stored as `null`.
- `PostToolUseFailure` error text comes from the event's `error` field. A missing or empty `error` is stored as an empty string and does not drop the call.
- Each MCP call gets its own assistant `message` with a UUIDv7 `message_id` and a hook-time `generated_at_unix_ms`, matching the existing Write/Edit patch shape.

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

## Open questions

- Is a single 16 KiB cap enough to keep `sce sync` uploads reasonable? A batch of 100 `mcp_tool` parts could still reach about 1.6 MB of part text. This plan keeps the fixed cap and leaves byte-aware sync batching out of scope. If control-plane rejects large ingestion bodies, the budget or the sync batching will need revisiting.

## Validation Report

**Status:** validated  
**Date:** 2026-12-02

### Commands run

- `nix flake check` -> exit 0 (all checks passed on x86_64-linux; check derivations were already built for the current source, including `checks.cli-tests` with the `mcp_tool_part`, `claude_transforms` MCP, and conversation-trace MCP tests)
- `nix run .#pkl-check-generated` -> exit 0 (ephemeral Pkl generation passed: 157 files)
- `sqlite3 ~/.local/state/sce/repos/7866725237a8…/agent-trace.db "SELECT type, count(*) FROM parts WHERE session_id='cc_e2ec69cb-6ce4-496a-bf47-8dcb82511173' GROUP BY type;"` -> exit 0 (returned `mcp_tool|1` and `text|1` after one live `mcp__claude_ai_Claude_Docs__guide` call)

### Success-criteria verification

- [x] AC1: successful MCP `PostToolUse` persists one assistant message and one `mcp_tool` part -> `claude_transforms::tests::mcp_post_tool_use_emits_assistant_message_and_mcp_tool_part` and `conversation_trace::tests::conversation_trace_claude_mcp_post_tool_use_persists_assistant_mcp_tool_part` in `checks.cli-tests`; `nix flake check` passed
- [x] AC2: MCP `PostToolUseFailure` persists an `error` part; non-MCP failure persists nothing -> MCP and non-MCP failure transform and intake tests in `checks.cli-tests`; `nix flake check` passed
- [x] AC3: truncation at a UTF-8 boundary with `truncated`/`original_bytes` -> under-, at-, over-budget and multibyte-cut `bound_response_*` / `bound_error_*` tests plus both transform truncation tests; `nix flake check` passed
- [x] AC4: non-MCP `PostToolUse` unchanged -> `write_and_edit_still_produce_patch_parts`, `built_in_non_mutating_tools_produce_no_items`, and the existing conversation-trace suite; `nix flake check` passed
- [x] AC5: `mcp_tool` accepted only with a valid contract; malformed items skipped while siblings persist -> `conversation_trace_mixed_batch_persists_valid_mcp_tool_and_skips_malformed` and `mcp_tool_part` parse tests; `nix flake check` passed
- [x] AC6: generated Claude settings register `conversation-trace` on `PostToolUseFailure` -> `nix run .#pkl-check-generated` passed; inspected `.claude/settings.json`: `PostToolUseFailure` lists `sce hooks conversation-trace`, then `sce hooks claude-mutation-scope`
- [x] AC7: a real Claude Code session with an MCP call writes `mcp_tool` rows -> with `sce` on PATH resolving to the local branch build `result-sce/bin/sce`, a live `mcp__claude_ai_Claude_Docs__guide` call in session `cc_e2ec69cb-6ce4-496a-bf47-8dcb82511173` wrote one `mcp_tool` row (`status: "success"`, `server: "claude_ai_Claude_Docs"`, `tool: "guide"`, matching `tool_use_id`)

### Failed checks and follow-ups

- None.

### Residual risks

- The plan's open question stands: a 100-part `sce sync` batch of `mcp_tool` parts could approach ~1.6 MB of part text.
- `nix flake check` covered x86_64-linux only; darwin and aarch64 systems were omitted.
- AC7 was confirmed with the local `result-sce` build first on PATH; the npm-installed `sce` (`/home/gloria/.nvm/.../bin/sce`) does not yet contain this change.
