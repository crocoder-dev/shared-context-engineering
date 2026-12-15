# PI-E35: Token accounting semantics

- Harness: Pi `1.10.0`, provider `openai-codex` (ChatGPT subscription OAuth), model `gpt-5.6-luna`, thinking `low`. Date 2026-12-15.
- Mode and capture: as [PI-E32](../PI-E32/) (runs P1, P2, P4, P6, P7, P8, P9).

## Observed

| Fact | Evidence |
|---|---|
| One `turn_end.message.usage` per provider request, incremental (not cumulative): `{input, output, cacheRead, cacheWrite, reasoning, totalTokens, cost{…, totalFromProvider: false}}` | every `turn_end` |
| `input` excludes cache reads (47 input with 1238 `cacheRead`) | P1 turn 0 of prompt 2 |
| `totalTokens` = `input + output + cacheRead + cacheWrite` in every record (47 + 40 + 1238 = 1325); `reasoning` is not added | all records |
| `reasoning` ≤ `output` in every record (10 ≤ 40, 14 ≤ 43); with `totalTokens` excluding it, reasoning is a subset of `output` | P1 |
| `cacheWrite` was 0 in every request: this provider/model reports no cache writes. Measured zero or unreported is **unknown** | all |
| Aborted request: `responseId: null`, all counters 0, `reasoning` **absent** | P1 abort |
| Cost is computed locally from the price table (`totalFromProvider: false`) | all |
| `get_session_stats.tokens` sums all assistant entries on the session file, **including entries copied by a fork**: the P6 fork reports input 3449 = the 14 copied parent requests (1733) + its own uncached request (1716) | P9 vs P8 |

## Files

- `events.jsonl`: every `turn_end` (reduced) for the runs above and the `get_session_stats` responses (P1, P4, P8, P9).

Sanitization as in [PI-E32](../PI-E32/README.md).
