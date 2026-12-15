# CL-E36: Auxiliary and compaction requests, and SCE capture of them

- Harness: Claude Code 2.1.346, model `claude-haiku-5-5`. Date 2026-12-15. SCE `0.4.0-pre-alpha-v19` installed binary.
- Mode: headless stream-json driver in a lab set up with `sce setup --claude --hooks --non-interactive` (no capture hooks; only SCE's), `XDG_STATE_HOME=<scratch>`, lab `.sce/config.json` `auth.mode: disabled`, `agent_trace.auto_sync: false`.
- **S1** (session `6d82e3ff…`): sequential Reads; "Write a 700-word essay" interrupted after 3.5 s; `/compact`; `Reply with exactly: post`.
- **S2** (session `9e9439ec…`): `--resume S1 --fork-session`, `Reply with exactly: forked`.
- Compaction-call evidence without SCE: [CL-E31](../CL-E31/) run F (session `bf9cb259…`, `subagents/model-calls/calls.jsonl.record`).

## Observed

- **Compaction request**: Claude writes it only to `<session>/subagents/model-calls/calls.jsonl.record`: an `attachment{type: model_call, source: compact, sent{model}}`, a `user` record whose `promptId` is the `/compact` prompt id, and an `attachment{model_call, came{requestId, stop_reason, usage}}`. There is **no `msg_…` id, no assistant record and no `api-request`** in the main transcript. Usage example (F): input 1895, cache read 19867, cache write 29 (5m), output 1107.
- SCE reads only `subagents/agent-*.jsonl` (`cli/src/services/hooks/claude_observation.rs:451`), so S1's compaction call produced **no `claude_model_usage` row**; `claude_pre_compact` / `claude_post_compact` / a `claude_subagent_stop` with an internal `agent_id` are the only traces.
- `stream-json result` for `/compact` reports `num_turns: 0` and zero output; the compaction usage is absent from `result.usage`.
- **Interrupted streamed request** (S1, `msg_…t2J3`): persisted by SCE with the provisional snapshot (output 2, no stop reason). The fork S2 copied it with **all counters 0**, and SCE stored a **second `claude_model_usage` row for the same `message_id`** under the fork session (different payload → different content hash). Completed messages copied into the fork were not duplicated.
- Interrupted turn: `claude_user_prompt_submit` without a `claude_stop`.
- Background subagent requests (CL-E31 B) are ordinary assistant messages in `agent-<id>.jsonl`, with their own `api-request` records.
- Title generation: `UserPromptSubmit.session_title` exists, but no title request was observed in any headless transcript or model-calls file. Unverified whether one is made.

## Files

- `events.jsonl`: S1/S2 stream-json records, reduced transcript records (incl. the S1 `model_call` record), and every S1/S2 `agent_observations` row from the scratch Agent Trace DB (`source: sce-agent-trace-db`).

Sanitization as in [CL-E31](../CL-E31/README.md).
