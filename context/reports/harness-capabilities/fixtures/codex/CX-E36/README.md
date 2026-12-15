# CX-E36: Auxiliary and compaction requests

- Harness: `codex-cli 0.177.4`, `gpt-6-luna`. Date 2026-12-15. Evidence: [CX-E34](../CX-E34/) `events.jsonl` (runs X3, X6) and [CX-E20](../CX-E20/) (manual `/compact` in the TUI, 2026-12-13).

## Observed

- **Automatic compaction** was triggered with the supported setting `model_auto_compact_token_limit=12300` on a resumed thread (X6): `PreCompact{trigger: auto}` → `PreModelRequest{kind: foreground_compaction}` → `PostModelRequest` (own `request_id`, `response_id`, usage, same `turn_id` as the user turn) → `PostCompact{trigger: auto}` → `SessionStart{source: compact}` → the next sampling request. Individually observable and attributable to the turn.
- Manual compaction (CX-E20) has the same request shape with `trigger: manual`.
- **Subagent requests** (X3) are individually observable with `agent_id`, the child `thread_id` and the child `turn_id`; linking them to the parent turn needs the child rollout's `turn_attribution.parent_turn_id`.
- `background_compaction` exists as a request kind string in the binary but was not observed: documented-only.
- No title-generation or other internal request was observed in any hook, exec line or rollout.
