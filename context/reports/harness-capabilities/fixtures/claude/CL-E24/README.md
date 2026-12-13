# CL-E24: Test run and git commit

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E24. Date 2026-12-13. Mode: headless -p.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: run tests then git add/commit
- Expected side effect: commit created
- Observed: Plain Bash events; stream-json emits system vcs_state_changed kind commit; no hook for commits
- Missing events: commit hook

## Hook event sequence (per run)

- `CL-E24`: SessionStart → UserPromptSubmit → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd

## events.jsonl

Records by source: 11 hook, 9 stream-json. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.
