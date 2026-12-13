# CL-E18: Subagent delegation

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E18. Date 2026-12-13. Mode: headless -p.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: Agent tool, general-purpose, model haiku
- Expected side effect: subagent reads src/math.sh
- Observed: Agent runs async by default: PostToolUse(Agent) returns isAsync/resolvedModel immediately, main Stop fires, then SubagentStop, then a UserPromptSubmit with <task-notification> starts a second turn (two result events). Subagent tool events carry agent_id/agent_type/model. subagents/agent-<id>.meta.json links toolUseId
- Missing events: parent tool_use_id on SubagentStart

## Hook event sequence (per run)

- `CL-E18`: SessionStart → UserPromptSubmit → PreToolUse(Agent) → PostToolUse(Agent) → SubagentStart → PostToolBatch → PreToolUse(Read) → PostToolUse(Read) → PostToolBatch → MessageDisplay → Stop → SubagentStop → UserPromptSubmit → MessageDisplay → Stop → SessionEnd

## events.jsonl

Records by source: 16 hook, 1 session-artifact, 18 stream-json, 2 transcript. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.
