# PI-E17

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless RPC (`pi --mode rpc`) driven by [`tooling/pi-rpc-driver.mjs`](../../../tooling/pi-rpc-driver.mjs) in the SCE lab (`sce setup --pi`); abort after 15 s
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: prompt template '/handover'
- Expected side effect: workflow starts
- Observed: input text '/handover' (source rpc); before_agent_start.prompt is the expanded template ('Invoke the sce-handover skill ...'); model read .pi/skills/sce-handover/SKILL.md; SCE persisted the expanded text as a user text part
- Missing / not delivered: no workflow/skill identity field; identity only in text and read path

## Event sequence (events.jsonl)

session_start → resources_discover → input → before_agent_start → agent_start → turn_start → message_end(system) → message_end(user) → message_end(assistant) → tool_execution_start(read) → tool_call(read) → tool_result(read) → tool_execution_end(read) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_execution_start(bash) → tool_call(bash) → tool_execution_start(read) → tool_call(read) → tool_execution_start(read) → tool_call(read) → tool_result(read) → tool_execution_end(read) → tool_result(read) → tool_execution_end(read) → tool_result(bash) → tool_execution_end(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_settled → session_shutdown

## Files

- `events.jsonl`

## Notes

Long strings cut to 600 chars.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
