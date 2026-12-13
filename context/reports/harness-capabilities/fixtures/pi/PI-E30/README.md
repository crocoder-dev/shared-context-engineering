# PI-E30

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless RPC (`pi --mode rpc`) driven by [`tooling/pi-rpc-driver.mjs`](../../../tooling/pi-rpc-driver.mjs) in a lab after `sce setup --pi --non-interactive --hooks` (auth disabled, auto_sync false, XDG_STATE_HOME in scratch), plus custom bash policy lab-deny-touch
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: read; edit; write; bash tests; bash denied by SCE policy; MCP lab_write; /skill:lab-echo; RPC bash (user_bash); bash sleep 8 while an external process appends to src/math.sh; get_session_stats
- Expected side effect: SCE extension loads and persists
- Observed: SCE extension (1.10.0) loaded: policy deny returned block; messages/parts, diff_traces, mutation scopes persisted (db-*.jsonl); MCP write → ineligible_unscoped event; user_bash went through external-mutation-guard (no event, no scope); external human edit during scope n=5 attributed ai_exclusive; `events-untrusted-headless.jsonl`: same lab without --approve → SCE extension not loaded, deny-marker.txt created, no rows
- Missing / not delivered: agent_observations (0 rows), tool_call/tool_result parts, usage, model on messages

## Event sequence (events.jsonl)

session_start → resources_discover → input → before_agent_start → agent_start → turn_start → message_end(system) → message_end(user) → message_end(assistant) → tool_execution_start(read) → tool_call(read) → tool_result(read) → tool_execution_end(read) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(edit) → tool_call(edit) → tool_result(edit) → tool_execution_end(edit) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(write) → tool_call(write) → tool_result(write) → tool_execution_end(write) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(mcp__lab__lab_write) → tool_call(mcp__lab__lab_write) → tool_result(mcp__lab__lab_write) → tool_execution_end(mcp__lab__lab_write) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → user_bash → input → before_agent_start → agent_start → turn_start → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash) → tool_result(bash) → tool_execution_end(bash) → message_end(toolResult) → turn_end → turn_start → message_end(assistant) → turn_end → agent_end → agent_before_settle → agent_settled → session_shutdown

## Files

- `db-diff-traces.jsonl`
- `db-messages.jsonl`
- `db-mutation-events.jsonl`
- `db-mutation-scopes.jsonl`
- `db-parts.jsonl`
- `db-table-counts.txt`
- `events.jsonl`
- `events-untrusted-headless.jsonl`
- `rpc-stdout.jsonl`
- `rpc-steps.json`
- `sce-doctor.json`

## Notes

DB snapshots cover all sessions run in this lab (also PI-E17, PI-E24, PI-E25 missing-sce). Long strings cut.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
