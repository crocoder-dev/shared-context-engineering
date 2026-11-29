# Claude telemetry backend requirements

The SCE CLI exports raw Claude observations as OTLP log records (see [Claude telemetry collection](claude-telemetry.md)). This file records what was verified against the backend repository (`control-plane`, commit `d016aeba`, read on 2026-11-29) and the remaining backend work. Nothing here was verified against a deployed system.

## Verified from the backend repository

| Question | Finding | Evidence |
|---|---|---|
| Do OTLP logs reach raw S3 storage? | Yes, on the public path. `logs/s3-public` receives everything `otlp/public` accepts from enrolled workspaces and writes zstd `otlp_proto` objects under `v1/tenants/id=<base64url(workspace)>/logs/…`. | `otel/otel-collector-config.yaml`, `context/otel/s3-archive.md` |
| Do event names, observation ids, nested iteration arrays, 64-bit integers, timestamps, and offsets survive? | In S3, yes: objects are the protobuf request as received. Only resource attributes `sce.s3.workspace_id` and `sce.s3.prefix` are added. Log records are not transformed. Dash0 handling of `event_name`, kvlist arrays, and int64 precision is not verified. | Same; `logs/public` has only `batch/public` |
| Is workspace attribution trusted? | Yes. `resource/s3-auth` overwrites `sce.s3.workspace_id` from the authenticated token. | `context/otel/collector.md` |
| Is user attribution trusted? | No. The token's `user_id` is available as `auth.user_id` but no processor writes it to archived data, and the CLI does not send it. | Same |
| Is repository attribution trusted? | No. `sce.repository.id` is computed by the client. The token lookup carries only workspace and user. | Same; `context/sce/telemetry-credential.md` |
| Can the backend tell Claude observations from SCE application logs? | Yes, by instrumentation scope `sce.claude_code` and event names `claude_code.hook`, `claude_code.model_usage`, `claude_code.user_record`. CLI diagnostics use scope `sce.cli` and attribute `sce.event_id`. | This repository |
| Does anything read the logs? | No. The event warehouse reads only `metrics/` objects. `traces/` and `logs/` are not read. | `context/otel/s3-archive.md`, `context/event-warehouse/otel-metrics.md` |

## Rollout dependency

Warehouse Claude metrics are built only from native Claude metric points: `@repo/warehouse` `METRIC_FACT_MAPPINGS` (`packages/warehouse/src/session-metrics.ts`) maps `claude_code.token.usage`, `claude_code.cost.usage`, `claude_code.active_time.total`, and `claude_code.lines_of_code.count`, and `ai-usage-metrics.ts` and `ai-economics.ts` reuse them. The dashboards `sce-crocoder-efficiency.json` and `sce-crocoder-agent-economics.json` depend on these too. This PR removes the native Claude OTEL configuration, so as soon as users run `sce setup` with this version, those session metrics, AI usage metrics, AI economics, and dashboards stop receiving Claude data. Ship the CLI only after the backend work below is deployed, or accept a gap in Claude metrics.

## Remaining backend work

1. **Collector:** upsert a trusted user attribute (for example `sce.s3.user_id` from `auth.user_id`) in `resource/s3-auth`, the same way as the workspace. Until then, user scoping relies on the workspace only.
2. **Repository trust:** treat `sce.repository.id` as client-asserted and check it against the workspace's registered repositories before attributing data.
3. **Log loader:** read `v1/tenants/*/logs/` objects. Select records with scope `sce.claude_code`. Keep `event_name`, `time_unix_nano`, `observed_time_unix_nano` (unset by the CLI), all attributes including kvlist arrays, and int64 values as 64-bit integers. Take workspace and user only from the trusted resource attributes, never from record attributes.
4. **Deduplication:** keep one row per (workspace, `sce.observation.id`). Transcript observations can be retransmitted with the same id and content. The S3 queue can also duplicate objects.
5. **Per-call usage:** group `claude_code.model_usage` by (`session.id`, `claude_code.agent.id`, `claude_code.message.id`, falling back to `claude_code.request.id`) and keep the record with the highest `claude_code.transcript.offset`. Offsets restart when a transcript is rewritten, so break ties with `time_unix_nano`. When `claude_code.usage.iterations` has more than one entry, sum the iterations. Otherwise use the top-level fields. Missing fields are unknown, not zero. Exclude `<synthetic>` models from token totals and use them to mark interrupted turns.
6. **Turns:** within a source, order `claude_code.user_record` and `claude_code.model_usage` by offset. A model call belongs to the `claude_code.prompt.id` of the nearest preceding user record, or of its `parent_uuid` chain when uuids are present. Lifecycle `UserPromptSubmit`, `Stop`, and `StopFailure` give turn wall-clock bounds. History copied into a resumed or forked session is not re-exported, because its timestamps precede that session's baseline.
7. **Tools and skills:** link a model call to its tools with `claude_code.tool_uses[].id`, results with `claude_code.tool_results[].tool_use_id`, and lifecycle events with `claude_code.tool.use_id`. Skill attribution comes from `claude_code.tool_uses[].skill` and lifecycle `claude_code.skill.name`.
8. **Subagents:** distinguish parallel subagents by `claude_code.agent.id`, with types from lifecycle `claude_code.agent.type`. Claude does not report a parent agent id, so nesting below the main agent cannot be reconstructed.
9. **Pricing and cost:** normalize model ids and apply a backend-owned price table.
10. **Metrics:** reimplement `claude_code` entries of `METRIC_FACT_MAPPINGS` (tokens, cost, active time) over the derived tables. Lines of code have no source in these observations.

## Not verified

- Dash0 ingestion of these log records.
- Any deployed Collector configuration or the live S3 contents.
- Collector request body limits beyond the defaults. The CLI keeps each request under 1 MiB.
