# OC-E36: Auxiliary and compaction requests

- Harness: opencode v2.5.1, Zen free models. Date 2026-12-15. Evidence: [OC-E35](../OC-E35/) `events.jsonl` (title rows), [OC-E20](../OC-E20/) (manual compaction), [OC-E18](../OC-E18/) (subagent).

## Observed

- **Title generation**: for every session with a title (26/26), `session_v2` totals exceed the sum of its assistant step rows (for example input 3961 vs 3745, output 8 vs 3, reasoning 93 vs 47). No step event, assistant row or message exists for the title request. Bus `session.usage.updated` shows the jump only as a cumulative value. Session-level only.
- Sessions without a title (59) had totals equal to the step sum. Whether a title request was started and abandoned when the standalone process exited is **unknown**.
- **Manual compaction** (OC-E20): `session.compaction.started{reason: manual, inputID}` → cumulative `session.usage.updated` jump (input +5017, output +200) → `session.compaction.ended{model, text}`. No `step.*` events and no per-request usage or id. Session-level only; the model is known.
- **Subagents** (OC-E18): child sessions emit their own `step.*` events and usage under the child `ses_` id, with `session.created.parentID`. Individually observable; linking a step to the parent turn needs the parent's `subagent` tool call.
- Automatic compaction: not reproduced (no supported threshold setting found within bounds): **unverified**.
