# CL-E35: Token accounting semantics

- Harness: Claude Code 2.1.346, model `claude-haiku-5-5`, Anthropic first-party (claude.ai login). Date 2026-12-15. SCE `0.4.0-pre-alpha-v19`.
- Mode: headless stream-json input/output via [`tooling/claude-stream-driver.mjs`](../../../tooling/claude-stream-driver.mjs) with `--include-partial-messages` (raw `stream_event`s), hooks as in [CL-E31](../CL-E31/).
- Runs:
  - **G**: `--effort high`; "Think carefully: 37*43 − 17*19, then Read src/math.sh …" (two requests: thinking + tool_use, then thinking + text).
  - **H**: "Write a 700-word essay about rivers", SDK interrupt after 3.5 s, then `Reply with exactly: next`.
- Cold, cache-hit, cache-write, multiple-requests, interrupt and compaction evidence also comes from [CL-E31](../CL-E31/) runs A and F and [CL-E36](../CL-E36/) S1/S2; model switching is not rerun (see [CL-E19](../CL-E19/)).

## Observed

| Fact | Evidence |
|---|---|
| `input_tokens` excludes cache reads and cache writes: input 2 with `cache_read_input_tokens` 13968 and `cache_creation_input_tokens` 5087 for one request | G transcript `msg_…UPeX` |
| `cache_creation_input_tokens` = `cache_creation.ephemeral_5m_input_tokens` + `ephemeral_1h_input_tokens` in every record seen (main sampling all 1h; compaction call 29 tokens 5m) | G, CL-E31 A, CL-E31 `model_call` |
| Cold context: first request of a new session wrote 19090 (A) or ~5050 on top of a 13968 global-scope cache read (later sessions) | CL-E31 A, G, H |
| `output_tokens_details.thinking_tokens` ≤ `output_tokens` in every record (78 ≤ 162, 149 ≤ 245) | G |
| Stream-json `assistant` and `message_start` usage are provisional (`output_tokens` 2, `stop_reason` null); `message_delta` and the transcript carry the final value (162, 245) | G |
| Each content-block transcript record repeats the identical final usage (`apiBlockIndex` 0/1) | G |
| `usage.iterations` has one entry per API message; `result.usage` sums the counters of the invocation's requests (output 407 = 162 + 245, thinking 227 = 78 + 149) but its `iterations` holds only the **last** request | G `result` |
| Interrupted mid-stream (H): `message_start` delivered (provisional usage), `message_delta` with `output_tokens: 2` and no `stop_reason`; **no transcript assistant record**; `result{error_during_execution, terminal_reason: aborted_streaming}` with all counters 0 and `iterations: []`; one `api-request` record exists | H |
| Interrupted mid-stream (S1, other run): transcript **does** contain the message, with provisional usage (`stop_reason: null`, output 2, `iterations: []`) | [CL-E36](../CL-E36/) |
| Fork copy of that provisional message has every counter set to **0** | [CL-E36](../CL-E36/) S2 |
| No native total field; no cost per request (only session-cumulative `total_cost_usd`, see CL-E23) | all |

## Files

- `events.jsonl`: G and H hook events, stream-json `assistant`/`result` and `stream_event` `message_start` / `message_delta` / `message_stop` usage, transcript `assistant` / `api-request` records (content replaced by content types).

Sanitization as in [CL-E31](../CL-E31/README.md).
