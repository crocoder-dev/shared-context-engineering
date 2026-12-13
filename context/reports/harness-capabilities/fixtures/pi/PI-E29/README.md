# PI-E29

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux; 2026-12-13
- Model: `openai-codex/gpt-5.6-luna`, thinking `low` (unless noted)
- Execution mode: headless RPC (`pi --mode rpc`) driven by [`tooling/pi-rpc-driver.mjs`](../../../tooling/pi-rpc-driver.mjs) (data from PI-E19 and PI-E20)
- Capture: observe-only extension [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) loaded with `-e` (all 41 `pi.on` events of 1.10.0); `recv_ts` is local receive time inside the Pi process. High-volume events (`message_update`, `provider_stream_event`, `context*`, `before_provider_*`, `tool_execution_update`, `message_start`) are omitted from `events.jsonl`; the system message keeps only section names. `ctx` is capture-side context (`sessionManager.getSessionId()/getLeafId()`, `ctx.model`, `ctx.mode`), not part of the native payload.
- Action: compare per-message usage with get_session_stats
- Expected side effect: n/a
- Observed: assistant message usage is per provider request (input/output/cacheRead/cacheWrite/reasoning/totalTokens, cost computed locally totalFromProvider=false); get_session_stats sums messages + tool-reported usage + compaction usage
- Missing / not delivered: none

## Event sequence (events.jsonl)

message_end()

## Files

- `compaction-usage.jsonl`
- `events.jsonl`
- `rpc-get-session-stats.jsonl`

## Notes

`events.jsonl` here keeps only assistant message_end usage fields.

Sanitized with `tooling/sanitize.sh` (lab root → `<LAB>`, isolated agent dir → `<FAKE_HOME>`, real home → `<HOME>`, scratch root → `<SCRATCH>`). Session, response, entry and tool-call ids are kept.
