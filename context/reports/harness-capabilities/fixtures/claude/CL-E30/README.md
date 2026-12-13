# CL-E30: Real SCE integration

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E30. Date 2026-12-13. Mode: headless -p, SCE lab (sce setup --claude --hooks) + capture overlay via --settings.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: read/edit/bash ok/bash fail/denied touch/MCP/skill/write; plus E17 and subagent run CL-E30b
- Expected side effect: rows in Agent Trace DB
- Observed: All SCE hooks exit 0 on 2.1.346; db.jsonl lists tables, counts, observations, messages/parts, diff_traces, mutation scopes; doctor.json readiness ready
- Missing events: see report section 8

## Hook event sequence (per run)

- `CL-E30`: SessionStart → UserPromptSubmit → PreToolUse(Read) → PostToolUse(Read) → PostToolBatch → PreToolUse(Edit) → PostToolUse(Edit) → PostToolBatch → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → PreToolUse(Bash) → PostToolUseFailure(Bash) → PostToolBatch → PreToolUse(Bash) → PostToolBatch → PreToolUse(ToolSearch) → PostToolUse(ToolSearch) → PostToolBatch → PreToolUse(mcp__lab__lab_ok) → PostToolUse(mcp__lab__lab_ok) → PostToolBatch → PreToolUse(Skill) → PostToolUse(Skill) → PostToolBatch → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → PreToolUse(Write) → PostToolUse(Write) → PostToolBatch → MessageDisplay → Stop → SessionEnd
- `CL-E30b`: SessionStart → UserPromptSubmit → PreToolUse(Agent) → PostToolUse(Agent) → SubagentStart → PostToolBatch → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SubagentStop → UserPromptSubmit → MessageDisplay → Stop → SessionEnd

## events.jsonl

Records by source: 50 hook, 52 stream-json. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.

## Extra files

- `db.jsonl`: read-only dump of the repository-scoped Agent Trace DB after runs CL-E30, CL-E17 and CL-E30b (table list, row counts, all `agent_observations`, messages joined with parts (text prefix 400 chars), `diff_traces`, `mutation_trace_scopes`, `mutation_trace_scope_provenance`).
- `doctor.json`: `sce doctor --format json` in the lab (readiness `ready`, `mutation_scope_health` healthy).
- The SCE `PreToolUse Bash` policy hook denied `touch DENIED.txt` through `hookSpecificOutput.permissionDecision: "deny"` (see stream record `system:hook_response` with stdout).
