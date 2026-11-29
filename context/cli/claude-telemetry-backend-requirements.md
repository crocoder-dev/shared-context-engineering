# Claude telemetry backend requirements

The SCE CLI exports raw Claude observations as OTLP log records (see [Claude telemetry collection](claude-telemetry.md)). This file lists the minimum backend work needed to consume them. None of it is verified as implemented. The repository does not contain the backend, and no change in this repository depends on it.

## Ingest

- Accept `claude_code.hook` and `claude_code.model_usage` log records on the managed collector's `/v1/logs` endpoint. Do not drop them as CLI diagnostics, which arrive on the same endpoint with scope `sce.cli` and attribute `sce.event_id`. Claude observations use scope `sce.claude_code`.
- Keep `session.id`, `sce.repository.id`, `sce.observation.id`, and every `claude_code.*` attribute. Take the workspace from the collector-authenticated identity as today.
- Deduplicate on (`workspace`, `sce.observation.id`). Usage records can be retransmitted after a failed export, with the same identity and the same content.

## Derivation

- **Per-call usage:** group usage records by (`session.id`, `claude_code.agent.id`, `claude_code.message.id`, falling back to `claude_code.request.id`), and keep the record with the highest `claude_code.transcript.offset`. When `claude_code.usage.iterations` has more than one entry, sum the iterations' token fields. Otherwise use the top-level fields. Treat missing fields as unknown, not zero.
- **Totals:** sum per-call usage by session, model, and agent. Exclude `<synthetic>` model records, which mark interrupts and have zero usage.
- **Pricing and cost:** normalize model ids and apply a backend-owned price table. The client no longer emits cost.
- **Turns, tools, subagents:** order lifecycle records by time within a session. `UserPromptSubmit` opens a turn, and `Stop`/`StopFailure` close it. Pair tool start and end by `claude_code.tool.use_id`, and treat `PostToolUseFailure` as failed. Pair subagents by `claude_code.agent.id`. `claude_code.prompt.id` on usage records links calls to turns.
- **Active time:** compute from lifecycle intervals if needed.

## Migration

- Historical native `claude_code.*` metrics and SCE-reconstructed metrics from the superseded PR design are not produced any more. Consumers that read `claude_code.token.usage`, `claude_code.cost.usage`, or `claude_code.active_time.total` need equivalent views over the log records.
