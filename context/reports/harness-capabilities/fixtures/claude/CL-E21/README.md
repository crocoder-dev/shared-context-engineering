# CL-E21: SIGINT during running MCP tool (three runs)

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E21. Date 2026-12-13. Mode: headless -p.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: lab_sleep 60000 then SIGINT to claude
- Expected side effect: tool aborted
- Observed: All runs: PreToolUse then SessionEnd(other); no PostToolUseFailure, no Stop, no Interrupt hook (run c had Interrupt registered); stream gets rejected tool_result + result error_during_execution terminal_reason aborted_tools; MCP server received no notifications/cancelled
- Missing events: PostToolUseFailure, Stop, Interrupt

## Hook event sequence (per run)

- `CL-E21`: SessionStart → UserPromptSubmit → PreToolUse(ToolSearch) → PostToolUse(ToolSearch) → PostToolBatch → PreToolUse(mcp__lab__lab_sleep) → SessionEnd
- `CL-E21b`: SessionStart → UserPromptSubmit → PreToolUse(ToolSearch) → PostToolUse(ToolSearch) → PostToolBatch → PreToolUse(mcp__lab__lab_sleep) → SessionEnd
- `CL-E21c`: SessionStart → UserPromptSubmit → PreToolUse(ToolSearch) → PostToolUse(ToolSearch) → PostToolBatch → PreToolUse(mcp__lab__lab_sleep) → SessionEnd

## events.jsonl

Records by source: 21 hook, 1 mcp-server-log, 24 stream-json, 7 transcript. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.
