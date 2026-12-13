# CL-E25: Hook failure modes

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E25. Date 2026-12-13. Mode: headless -p.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: capture hook in fail / block / sleep>timeout / garbage modes; SCE lab with sce removed from PATH
- Expected side effect: see README
- Observed: exit 1: non-blocking, tool ran; exit 2: tool blocked, stderr fed to model; timeout (10 s): hook cancelled, tool ran, stream informational hook_no_verdict; garbage stdout: ignored, tool ran; missing sce: helper prints guidance on stderr, exits 0, SCE bash policy not enforced
- Missing events: none

## Hook event sequence (per run)

- `CL-E25-fail`: SessionStart → UserPromptSubmit → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd
- `CL-E25-block`: SessionStart → UserPromptSubmit → PreToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd
- `CL-E25-sleep`: SessionStart → UserPromptSubmit → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd
- `CL-E25-garbage`: SessionStart → UserPromptSubmit → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd
- `CL-E25-nosce`: SessionStart → UserPromptSubmit → PreToolUse(Bash) → PostToolUse(Bash) → PostToolBatch → MessageDisplay → Stop → SessionEnd

## events.jsonl

Records by source: 39 hook, 46 stream-json. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.

## Modes

`CL_HOOK_MODE` makes the capture hook act on `PreToolUse` only: `fail` exit 1 + stderr; `block` exit 2 + stderr; `sleep` sleeps 15 s against `timeout: 10`; `garbage` prints non-JSON stdout and exits 0. `CL-E25-nosce` ran in the SCE lab with every PATH entry that provides `sce` removed. Side effect file `src/hookprobe.txt` was written in fail, sleep, garbage; absent in block.
