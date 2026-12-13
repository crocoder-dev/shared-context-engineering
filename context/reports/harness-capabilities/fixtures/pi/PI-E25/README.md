# PI-E25

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless `pi --approve -e pi-capture.ts --mode json <prompt>`
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: `events-throw.jsonl`: capture extension throws in tool_call; `extension-load-failure-stderr.txt`: `-e` extension with syntax error; `events-missing-sce.jsonl`: SCE lab with `sce` removed from PATH, write tool
- Expected side effect: throw: no file; load failure: n/a; missing sce: write blocked
- Observed: throw → fail-closed (no tool_result, tool_execution_end isError with thrown message, file absent); load failure → Pi exits 1 before any session ('Failed to load extension ... ParseError'); missing sce → SCE fails closed for write ('SCE could not establish Pi mutation attribution'), bash policy fails open, stderr 'sce CLI not found' repeated
- Missing / not delivered: none

## Event sequence (events.jsonl)

n/a

## Files

- `events-missing-sce.jsonl`
- `events-throw.jsonl`
- `extension-load-failure-stderr.txt`
- `missing-sce-stderr.txt`

## Notes

none

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
