# PI-E19

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless RPC (`pi --mode rpc`) driven by [`tooling/pi-rpc-driver.mjs`](../../../tooling/pi-rpc-driver.mjs)
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: prompt; set_model gpt-5.6-terra; set_thinking_level minimal; prompt with bash printing PI_PROVIDER/PI_MODEL/PI_REASONING_LEVEL; compact (too small); prompt; get_session_stats; RPC bash
- Expected side effect: model switch effective
- Observed: model_select (source, previousModel) + thinking_level_select; next assistant message model=gpt-5.6-terra; bash env shows openai-codex/gpt-5.6-terra minimal; RPC `bash` fires user_bash; manual compact failed 'Nothing to compact (session too small)' → session_compact_failed
- Missing / not delivered: none

## Event sequence (events.jsonl)

session_start → resources_discover → input → before_agent_start → agent_start → turn_start → message_end(system) → message_end(user) → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → model_select → thinking_level_select → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → session_compact_failed → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → user_bash → session_shutdown

## Files

- `events.jsonl`
- `rpc-stdout.jsonl`

## Notes

`rpc-stdout.jsonl` holds the RPC stdout.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
