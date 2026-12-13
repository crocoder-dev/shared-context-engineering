# CL-E15: Explicit skill invocation

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E15. Date 2026-12-13. Mode: headless -p.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: run 1: '/lab-echo'; run 2: 'Please use the lab echo skill now.'
- Expected side effect: LAB_ECHO_SKILL_RAN
- Observed: Run 1: UserPromptExpansion(slash_command, command_name lab-echo, command_source projectSettings) and no Skill tool. Run 2: Skill tool Pre/PostToolUse (tool_input.skill) then expanded SKILL.md injected as a user text message (stream only)
- Missing events: expansion event for model-invoked skill

## Hook event sequence (per run)

- `CL-E15`: SessionStart → UserPromptSubmit → UserPromptExpansion → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd
- `CL-E15b`: SessionStart → UserPromptSubmit → PreToolUse(Skill) → PostToolUse(Skill) → PostToolBatch → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd

## events.jsonl

Records by source: 20 hook, 14 stream-json. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.
