# PI-E24

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless `pi --approve -e pi-capture.ts --mode json <prompt>` in the SCE lab (`sce setup --pi --hooks`)
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: bash 'bash tests/run.sh && git add -A && git commit'
- Expected side effect: commit with SCE trailer and agent trace
- Observed: commit created with Co-authored-by trailer; agent_traces row: tool.name pi; AI ranges for SCE-scoped edit/write with model_id, 'unknown' for MCP-written and human `!`-written lines
- Missing / not delivered: none

## Event sequence (events.jsonl)

session_start → resources_discover → input → before_agent_start → agent_start → turn_start → message_end(system) → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → session_shutdown

## Files

- `agent_trace.json`
- `events.jsonl`
- `gitlog.txt`

## Notes

A first attempt failed because a simulated human edit (PI-E26) broke tests/run.sh; the file was restored before this run.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
