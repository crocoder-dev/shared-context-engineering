# PI-E27

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: interactive TUI in tmux (`pi --approve -e pi-capture.ts`)
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: prompt with bash; '!echo human-interactive >> src/greeting.txt'; /name; /model openai-codex/gpt-5.6-terra; prompt; /compact; Escape during bash sleep; kill -INT during bash sleep
- Expected side effect: same events as headless
- Observed: same tool bracket as headless; user_bash; session_info_changed; model_select; session_before_compact/session_compact (manual); Escape → 'Command aborted', agent_settled aborted=true; kill -INT → process exit with no session_shutdown
- Missing / not delivered: session_shutdown on SIGINT

## Event sequence (events.jsonl)

session_start → resources_discover → input → before_agent_start → agent_start → turn_start → message_end(system) → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → user_bash → session_info_changed → model_select → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → session_before_compact → session_compact → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash)

## Files

- `events.jsonl`
- `session-file.jsonl`

## Notes

`session-file.jsonl` includes bashExecution, session_info, model_change and compaction entries.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
