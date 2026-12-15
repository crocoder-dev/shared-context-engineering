# PI-E36: Auxiliary and compaction requests

- Harness: Pi `1.10.0`, `openai-codex/gpt-5.6-luna`. Date 2026-12-15.
- P8: `--session <P1 file>`; `get_session_stats`; RPC `compact`; `Reply with exactly: post-compact`; `get_session_stats`. P9: `get_session_stats` on the P6 fork.

## Observed

- Manual compaction on a small session failed without a model request: `session_compact_failed{reason: manual, errorMessage: "Compaction failed: Nothing to compact (session too small)"}`. No tokens were spent forcing it larger.
- Compaction evidence therefore comes from [PI-E20](../PI-E20/) / [PI-E29](../PI-E29/) (manual and threshold, 2026-12-13, same Pi version): the `compaction` entry and `session_compact.compactionEntry` carry `usage` (e.g. input 245, output 87, reasoning 33) and an entry `id`, but **no `responseId` and no model**. A threshold compaction happens between `turn_end`s of the running execution, before `agent_settled`.
- Fork stats (P9) include copied history (see [PI-E35](../PI-E35/)).
- Pi has no native subagents (extension child processes, [PI-E18](../PI-E18/)), no title generation request, and branch summarization is reachable only through `/tree` (not exercised: **unverified**).

## Files

- `events.jsonl`: P8 compaction events and RPC responses, P9 stats.

Sanitization as in [PI-E32](../PI-E32/README.md).
