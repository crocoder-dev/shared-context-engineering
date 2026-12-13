# CL-E13: Command modifies then fails

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E13. Date 2026-12-13. Mode: headless -p.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: echo partial > src/partial.txt && exit 4
- Expected side effect: file written, exit 4
- Observed: PostToolUseFailure "Exit code 4"; src/partial.txt exists (partial side effect invisible in hook payload)
- Missing events: side-effect signal

## Hook event sequence (per run)

- `CL-E13`: SessionStart → UserPromptSubmit → PreToolUse(Bash) → PostToolUseFailure(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd

## events.jsonl

Records by source: 8 hook, 6 stream-json. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.
