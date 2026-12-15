# CX-E35: Token accounting semantics

- Harness: `codex-cli 0.177.4`, provider `openai` (ChatGPT auth), model `gpt-6-luna` (effort `low`, and `high` in X2/X7). Date 2026-12-15.
- Evidence: the runs and records of [CX-E34](../CX-E34/) (`events.jsonl` there); no separate capture.

## Observed

| Fact | Evidence |
|---|---|
| `total_tokens` = `input_tokens + output_tokens` in every `PostModelRequest` (12017 + 121 = 12138) | all completed requests |
| `input_tokens` includes `cached_input_tokens` (cached 12114 of input 12214) | X1 |
| `reasoning_output_tokens` is included in `output_tokens`: 46 of 121, and `total_tokens` does not add it | X2 |
| `cache_write_input_tokens` was 0 in every request. Measured zero or unreported is **unknown** for this provider | all |
| Cold vs warm: the first request of a new thread had `cached_input_tokens` 9472; later requests cached almost the whole prefix | X1, X2 |
| Per-request usage is final and incremental; `token_usage_record.turn_token_usage` and `thread_token_usage` are cumulative | X2, X6 |
| exec `turn.completed.usage` is thread-cumulative (includes resumed and forked history), and excludes compaction | CX-E34 X5a, X5b, X6 |
| Failed, cancelled and retried attempts carry no usage | CX-E34 X4, X7b |
| Compaction request usage is reported per request (`kind: foreground_compaction`) | CX-E34 X6 |
| No cost field anywhere | all |

Model switching within a thread was not rerun ([CX-E19](../CX-E19/): `model` field changes, no event).
