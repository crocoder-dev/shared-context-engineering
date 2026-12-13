# PI-E20

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless RPC (`pi --mode rpc`) driven by [`tooling/pi-rpc-driver.mjs`](../../../tooling/pi-rpc-driver.mjs); project `.pi/settings.json` compaction.keepRecentTokens=50 (manual run) and reserveTokens=271000 (auto run, `events-auto-threshold.jsonl`)
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: two read prompts then RPC compact; separately two read prompts with low threshold
- Expected side effect: compaction entries
- Observed: manual: session_before_compact(reason manual, customInstructions, tokensBefore) → session_compact(compactionEntry with usage); auto: reason threshold before 2nd prompt
- Missing / not delivered: compaction usage is not on any message_end

## Event sequence (events.jsonl)

session_start → resources_discover → input → before_agent_start → agent_start → turn_start → message_end(system) → message_end(user) → message_end(assistant) → tool_execution_start(read) → tool_call(read) → tool_result(read) → tool_execution_end(read) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(read) → tool_call(read) → tool_result(read) → tool_execution_end(read) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → session_before_compact → session_compact → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → session_shutdown

## Files

- `events-auto-threshold.jsonl`
- `events.jsonl`

## Notes

Auto threshold was forced by configuration, not by consuming context.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
