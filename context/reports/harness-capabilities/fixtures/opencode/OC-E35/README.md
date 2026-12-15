# OC-E35: Token accounting semantics

- Harness: opencode v2.5.1, provider `opencode` (Zen), models `deepseek-v4.1-flash-free` (and `big-pickle` in [OC-E20](../OC-E20/)). Date 2026-12-15.
- Evidence: the native `opencode.db` after the [OC-E33](../OC-E33/) runs (`session_v2` totals and every assistant `session_message`), plus bus payloads from [OC-E29](../OC-E29/) and [OC-E20](../OC-E20/).

## Observed

| Fact | Evidence |
|---|---|
| One `session.step.ended.tokens` / assistant-row `tokens` per model step, keyed by `assistantMessageID`: `{input, output, reasoning, cache{read, write}}`, plus `cost` | OC-E29, this DB |
| `input` excludes cache reads: 112 input with `cache.read` 4992 in one step | OC-E29 |
| `reasoning` is **separate from** `output`: a step reported output 7 with reasoning 49, and `session_v2` keeps `tokens_reasoning` as its own column | OC-E29 `session.usage.updated`; this DB |
| `session.usage.updated` and `session_v2.tokens_*` are cumulative per session and include requests that have no step row (title generation, compaction) | this DB (`has_title` rows), OC-E20 |
| `cache.write` was 0 and `cost` 0 in every step on the free models: measured zero or unreported is **unknown** | all |
| A step rejected with HTTP 429 has an assistant row with `finish: error` and `tokens: null`, while `session_v2` reports every total as **0** and `idle_outcome: failed` (44 sessions): the session total turns unknown into zero | this DB |
| Sessions with a title: totals exceed the step sum (26/26). Sessions without a title: totals equal the step sum, counting null steps as 0 (59/59) | this DB |

Interrupted requests and model switching were not rerun (quota): see [OC-E21](../OC-E21/) and [OC-E19](../OC-E19/)/[OC-E20](../OC-E20/).

## Files

- `events.jsonl`: one row per session in the scratch `opencode.db`: `session_v2` totals, title presence, idle outcome, and every assistant step's `finish`, `agent`, `model`, `tokens`, `cost` and `time`.
