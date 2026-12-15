# PI-E23

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless `pi --approve -e pi-capture.ts --mode json <prompt>`
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: E23a: prompt in new session; E23b: `--session <id>` second prompt; E23c: `--fork <id>`
- Expected side effect: context carries over
- Observed: --session keeps the same session id and file, session_start reason 'startup' (not 'resume'); --fork creates a new UUIDv7 id, header parentSession, copied entries keep their entry ids and assistant responseIds (corrected 2026-12-15: an earlier version of this line said new entry ids; the fixture and [PI-E32](../PI-E32/) show the ids preserved)
- Missing / not delivered: session_start reason resume/fork only for in-process /resume, /fork

## Event sequence (events.jsonl)

n/a

## Files

- `events-E23a.jsonl`
- `events-E23b.jsonl`
- `events-E23c.jsonl`
- `session-file-fork.jsonl`

## Notes

`session-file-fork.jsonl` is the forked session file.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
