# PI-E21

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless RPC (`pi --mode rpc`) driven by [`tooling/pi-rpc-driver.mjs`](../../../tooling/pi-rpc-driver.mjs); SIGINT 7 s into a bash tool (twice, `events-run2.jsonl`); `events-sigterm.jsonl`: SIGTERM; `events-interactive-ctrl-d.jsonl`: TUI under tmux, Ctrl+C keys during the tool (no abort), Ctrl+D afterwards
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: bash 'sleep 30'
- Expected side effect: process ends
- Observed: SIGINT (RPC): process exits immediately (signal SIGINT), no tool_execution_end/agent_end/session_shutdown, bash child orphaned and kept running; SIGTERM (RPC): tool aborted, tool_execution_end isError, agent_settled, session_shutdown(quit), exit 143; TUI Ctrl+C is a key binding (did not abort the tool); Ctrl+D → session_shutdown(quit)
- Missing / not delivered: SIGINT: every terminal event

## Event sequence (events.jsonl)

session_start → resources_discover → input → before_agent_start → agent_start → turn_start → message_end(system) → message_end(user) → message_end(assistant) → tool_execution_start(bash) → tool_call(bash)

## Files

- `events-interactive-ctrl-d.jsonl`
- `events.jsonl`
- `events-run2.jsonl`
- `events-sigterm.jsonl`
- `rpc-stdout.jsonl`

## Notes

Interactive `kill -INT <pi pid>` also exited without session_shutdown (see PI-E27).

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
