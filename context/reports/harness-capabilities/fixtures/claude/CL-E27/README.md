# CL-E27: Interactive spot check

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` unless stated (CL-E19 and part of CL-E27 used `claude-sonnet-5-5`).
- Experiment: E27. Date 2026-12-13. Mode: interactive TUI under tmux.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event (settings from [`tooling/claude-capture-settings.sh`](../../../tooling/claude-capture-settings.sh)); `claude -p --output-format stream-json --verbose --include-hook-events`; transcript excerpts where noted. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <lab>`.
- Prompt / action: trust dialog; auto-mode Write; manual-mode Write approve + reject; /model sonnet; /model haiku; Esc during Bash; /compact; /exit
- Expected side effect: see README
- Observed: Startup warning lists 35 valid events incl. Interrupt; all events carry scratchpad_dir; PermissionRequest+Notification(permission_prompt); approval -> PostToolUse; rejection -> Interrupt(reason permission_denied, via terminal), no Post*; Pre/PostModelSwitch(source command); Esc -> Interrupt(reason stop); ConfigChange(user_settings); SessionEnd prompt_input_exit
- Missing events: PermissionDenied

## Hook event sequence (per run)

- `CL-E27`: SessionEnd → SessionStart → UserPromptSubmit → PreToolUse(Write) → PostToolUse(Write) → PostToolBatch → MessageDisplay → Stop → UserPromptSubmit → PreToolUse(Write) → PermissionRequest(Write) → Notification → PostToolUse(Write) → PostToolBatch → MessageDisplay → Stop → UserPromptSubmit → PreToolUse(Write) → PermissionRequest(Write) → Notification → Interrupt → PreModelSwitch → PostModelSwitch → UserPromptSubmit → MessageDisplay → Stop → PreModelSwitch → PostModelSwitch → UserPromptSubmit → PreToolUse(Bash) → Interrupt → ConfigChange → PreCompact → SubagentStop → SessionStart → PostCompact → SessionEnd

## events.jsonl

Records by source: 37 hook. Hook records are in delivery order with local `recv_ts`; `stream-json` records follow per run (`recv_ts` = `written_at` when present, else null; `hook_started` and successful silent `hook_response`, `rate_limit_event`, and `thinking_tokens` records omitted; init trimmed). `transcript` records (if any) are cut to the records that establish the finding (`session-owner` account records dropped, `api-request` params dropped, text and thinking truncated). Strings longer than 700 characters are cut and marked `…[cut]`.

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) (`<LAB>`, `<HOME>`, `<USER>`), plus `<SCRATCH>`, `<LAB_ENC>` (encoded project dir), `<SESSION_SCRATCHPAD>`, `<CLAUDE_TMP>`, `<ACCOUNT_UUID>`, `<ORG_UUID>`. Session, prompt, message, request and tool-use identifiers are kept.

## Notes

- The first hook record (`SessionEnd`, reason `other`, no `prompt_id`) belongs to the preceding trust-dialog session `4a1717e0…`, ended by killing its tmux pane (SIGHUP). No other hook fired in that session after trust acceptance.
- `startup-warning.txt` is the TUI settings warning for the bogus `FutureUnknownEventXyz` registration; it enumerates the 35 valid hook events of 2.1.346.
- Displayed mode "manual" is reported as `permission_mode: "default"`; the session started in `auto` (account default) and was cycled with shift+tab; no hook reports the mode change itself.
- `/model` in the TUI persisted the choice to the user settings file even though only `project,local` sources were loaded; it was restored by hand, which produced the `ConfigChange(source user_settings)` record.
