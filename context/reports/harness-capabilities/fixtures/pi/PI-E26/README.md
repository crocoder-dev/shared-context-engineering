# PI-E26

- Harness: Pi coding agent `1.10.0`; 2026-12-13; model `openai-codex/gpt-5.6-luna` (thinking low)
- Execution mode: headless RPC, run inside the PI-E30 session (step `p8` plus a driver `shell` step)
- Action: the model runs `sleep 8 && echo slept` (SCE scope n=5 open); 4 s later a process outside Pi appends `human-external` to `src/math.sh`
- Expected side effect: the external edit is not attributed to AI
- Observed: Pi emits no event for the external edit (no file watcher). SCE closed scope n=5 with a mutation event `attribution_kind: ai_exclusive` whose tree diff is exactly the human edit (`before_tree 7ccd09a… → after_tree 10920ca…`, `src/math.sh +human-external`). See [`../PI-E30/db-mutation-events.jsonl`](../PI-E30/db-mutation-events.jsonl) row 4 and [`../PI-E30/events.jsonl`](../PI-E30/events.jsonl).
- Contrast: the human `!`-style RPC `bash` command (`user_bash`, step `b1`) ran through `sce hooks external-mutation-guard` and produced no AI-attributed event (gap between `after_tree 2d41923…` and `before_tree 7ccd09a…`), and the later commit attributed that line as `unknown` ([`../PI-E24/agent_trace.json`](../PI-E24/agent_trace.json)).
- Missing: any signal for out-of-band human edits during an open AI scope.
