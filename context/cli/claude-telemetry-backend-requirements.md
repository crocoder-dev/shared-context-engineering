# Claude telemetry backend requirements

The SCE CLI exports raw Claude observations as OTLP log records (see [Claude telemetry collection](claude-telemetry.md)). The CLI collects raw values. The backend interprets them, and the warehouse aggregates them. This file records what was verified against the backend repository (`control-plane`, commit `d016aeba`, read on 2026-11-29), the interpretation and deduplication rules for every observation, and the remaining backend work. Nothing here was verified against a deployed system.

## Verified from the backend repository

| Question | Finding | Evidence |
|---|---|---|
| Do OTLP logs reach raw S3 storage? | Yes, on the public path. `logs/s3-public` receives everything `otlp/public` accepts from enrolled workspaces and writes zstd `otlp_proto` objects under `v1/tenants/id=<base64url(workspace)>/logs/…`. | `otel/otel-collector-config.yaml`, `context/otel/s3-archive.md` |
| Do event names, observation ids, nested iteration arrays, 64-bit integers, booleans, timestamps, and offsets survive? | In S3, yes: objects are the protobuf request as received. Only resource attributes `sce.s3.workspace_id` and `sce.s3.prefix` are added. Log records are not transformed. Dash0 handling of `event_name`, kvlist arrays, and int64 precision is not verified. | Same; `logs/public` has only `batch/public` |
| Is workspace attribution trusted? | Yes. `resource/s3-auth` overwrites `sce.s3.workspace_id` from the authenticated token. | `context/otel/collector.md` |
| Is user attribution trusted? | No. The token's `user_id` is available as `auth.user_id` but no processor writes it to archived data, and the CLI does not send it. | Same |
| Is repository attribution trusted? | No. `sce.repository.id` is computed by the client. The token lookup carries only workspace and user. | Same; `context/sce/telemetry-credential.md` |
| Can the backend tell Claude observations from SCE application logs? | Yes, by instrumentation scope `sce.claude_code` and event names `claude_code.hook`, `claude_code.model_usage`, `claude_code.user_record`, `claude_code.compaction`, and `claude_code.turn_duration`. CLI diagnostics use scope `sce.cli` and attribute `sce.event_id`. | This repository |
| Is an expired or revoked telemetry token rejected? | Yes, per request, if it is revoked in OpenBao. Read at `control-plane` `0ff799e2`: `openbaoauth` performs `auth/token/lookup` for every public request and has no lookup cache. | `otel/openbaoauth/openbao.go`, `context/otel/collector.md` |
| Does withdrawing local consent stop ingestion? | No. Disabling telemetry or `sce auth logout` only removes or ignores the local credential. The token is not revoked and stays valid until its TTL expires. Consent and repository scoping are enforced only by the client. | `context/sce/telemetry-credential.md` (this repository) |
| Does anything read the logs? | No. The event warehouse reads only `metrics/` objects. `traces/` and `logs/` are not read. | `context/otel/s3-archive.md`, `context/event-warehouse/otel-metrics.md` |

## Rollout dependency

Warehouse Claude metrics are built only from native Claude metric points: `@repo/warehouse` `METRIC_FACT_MAPPINGS` (`packages/warehouse/src/session-metrics.ts`) maps `claude_code.token.usage`, `claude_code.cost.usage`, `claude_code.active_time.total`, and `claude_code.lines_of_code.count`, and `ai-usage-metrics.ts` and `ai-economics.ts` reuse them. The dashboards `sce-crocoder-efficiency.json` and `sce-crocoder-agent-economics.json` depend on these too. SCE no longer configures native Claude OTEL, so as soon as users run `sce setup` with this version, those session metrics, AI usage metrics, AI economics, and dashboards stop receiving Claude data. Ship the CLI only after the backend work below is deployed, or accept a gap in Claude metrics.

## General rules

- **Raw values.** Every enumerated value (for example `claude_code.session.source`, `claude_code.permission_mode`, `claude_code.usage.speed`, `claude_code.usage.service_tier`) is the raw Claude value, exported verbatim. The CLI does not map, rename, or validate it against a list. The backend must accept unknown values and must not fail ingestion on them.
- **Missing values.** A missing attribute means unknown. The backend must not treat it as zero or `false`. A zero or `false` that is present is a real measurement.
- **Wrong types.** The CLI omits a value of the wrong type. The backend sees such a value as missing.
- **Evidence levels.** Transcript fields were observed in local Claude Code 2.1.309 transcripts. Hook fields come from the Claude hooks reference (`https://code.claude.com/docs/en/hooks`, read 2026-11-30) and no real capture has verified them. A documented hook field can be absent in practice. The backend must not require any of them.
- **Workspace and user.** Take workspace and user only from the trusted resource attributes, never from record attributes.

## Deduplication

The CLI delivers best effort. Transcript observations can be retransmitted, and the S3 queue can duplicate objects.

1. Keep one row per (workspace, `sce.observation.id`). A retransmission by the same CLI version has the same id and the same content.
2. **Cross-version caveat.** The id is a hash over the sanitized attributes. A newer CLI exports more attributes for the same transcript record, so a record re-exported by a newer CLI has a different id. This happens only when a newer CLI drains records that an older CLI did not commit to its checkpoint, normally once around an upgrade. Apply these per-observation keys after rule 1:

   | Event | Deduplication key | Keep |
   |---|---|---|
   | `claude_code.model_usage` | (`session.id`, `claude_code.agent.id`, `claude_code.message.id`, falling back to `claude_code.request.id`) | The record with the highest `claude_code.transcript.offset`. Offsets restart when a transcript is rewritten, so break ties with `time_unix_nano`. |
   | `claude_code.user_record`, `claude_code.compaction`, `claude_code.turn_duration` | (`session.id`, `claude_code.agent.id`, `claude_code.record.uuid`) | One record. On conflict, prefer the record with more attributes. |
   | `claude_code.hook` | `sce.observation.id` only | Lifecycle ids are UUIDv7 per invocation and are never retransmitted. |

   A transcript record without a `uuid` (and, for model usage, without a message or request id) has no stable key. It can be counted twice across an upgrade, and also when Claude rewrites the transcript in place: the source restarts at offset 0, and its observation id is anchored to the new offset. The backend must tolerate this. There is no migration, version negotiation, or client-side state for this case.

## Interpretation by observation

### `claude_code.hook` (lifecycle)

| Attribute | Event | Interpretation |
|---|---|---|
| `claude_code.session.source` | `SessionStart` | How the session started, verbatim (for example `startup`, `resume`, `clear`, `compact`). A session can have several `SessionStart` records, for example after `clear` or `compact`. The backend must not count each `SessionStart` record as a new session. |
| `claude_code.model` | `SessionStart` | The model at session start. Claude sometimes omits it. On model usage records the same key is the served model (see below). |
| `claude_code.session.seconds_since_last_response` | `SessionStart` | Seconds since the last response before a `resume` or `fork`. Unsigned integer. |
| `claude_code.context.tokens` | `SessionStart`, `PostModelSwitch` | Context size in tokens at that event. Unsigned integer. |
| `claude_code.prompt_cache.likely_expired` | `SessionStart` | Claude's estimate that the prompt cache has expired. Boolean. |
| `claude_code.prompt_cache.warm` | `PostModelSwitch` | Claude's estimate that the prompt cache is still warm after the switch. Boolean. |
| `claude_code.session.end_reason` | `SessionEnd` | Why the session ended, verbatim. |
| `claude_code.error.type` | `StopFailure` | The enumerated API failure type, verbatim. Count API failures per type from these records. Raw error text is never exported. |
| `claude_code.permission_mode` | Every lifecycle event that carries it | The permission mode at that event, verbatim. |
| `claude_code.prompt.id` | Every lifecycle event that carries it | The hook `prompt_id`. Its format is not verified as a UUID, so do not assume it equals the transcript `promptId` without checking. |
| `claude_code.effort.level` | Every lifecycle event except `PermissionDenied` | The effort level at that event, verbatim. |
| `claude_code.model_switch.from_model`, `.to_model`, `.requested_model`, `.source` | `PostModelSwitch` | One record per model switch. `requested_model` is absent when Claude reports null. `source` is verbatim. |
| `claude_code.compaction.trigger` | `PreCompact`, `PostCompact` | `manual` or `auto`, verbatim. |
| `claude_code.tool.name`, `.use_id`, `claude_code.agent.id`, `.type` | `PermissionDenied` | An auto-mode classifier denial. `PermissionDenied` records carry only these attributes plus permission mode and prompt id. |

**Permission counting.** `PermissionDenied` fires only for auto-mode classifier denials. SCE registers no `PermissionRequest` hook. Permission requests that end without a recorded decision are therefore not countable, and the backend must not report a permission request count or a denial rate that implies they are. Count user decisions from the `claude_code.user_record` permission attributes, and classifier denials from `PermissionDenied`.

### `claude_code.model_usage`

- `claude_code.model` is the served model (`message.model`). `claude_code.requested_model` is the model the session requested. They can differ. Price by the served model. Exclude `<synthetic>` models from token totals and use them to mark interrupted turns.
- When `claude_code.usage.iterations` has more than one entry, sum the iterations. Otherwise use the top-level fields. Each iteration can carry `ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens` from its `cache_creation`.
- `claude_code.usage.service_tier`, `claude_code.usage.speed`, and `claude_code.usage.inference_geo` are raw transcript values. The CLI does not interpret them. The backend owns any mapping, for example to a price tier.
- `claude_code.usage.output_tokens_details.thinking_tokens` is reported separately. Whether `output_tokens` already includes it is not verified. The backend must not add it to `output_tokens` until that is verified.
- `claude_code.usage.server_tool_use.web_search_requests` and `.web_fetch_requests` are request counts per model call.
- `claude_code.effort` is the record-level effort, verbatim.
- `cache_ttl` and `fallback_credit` are not exported. `estimated_cache_write_usd` and `pricing` are never exported. The backend owns pricing.

### `claude_code.user_record`

- `claude_code.permission.decision`, `.source`, `.reason_type`, and `claude_code.tool.denial_kind` are raw `permissionDecision` and `toolDenialKind` values. Count user permission decisions from them.
- **Not every user record is a human prompt.** `claude_code.record.is_compact_summary` and `claude_code.record.is_visible_in_transcript_only` are the raw `isCompactSummary` and `isVisibleInTranscriptOnly` booleans. Claude writes the generated compaction summary as a user record with both set to `true`. The backend must not count a record with either flag `true` as a human prompt or a human intervention. A missing flag is unknown, not `false`. Tool-result user records (`claude_code.tool_results`) and records with `claude_code.record.meta` are not human prompts either. The CLI exports all of these records and does not classify them.

### `claude_code.compaction`

- One record per `compact_boundary` transcript record. `claude_code.compaction.trigger` is `manual` or `auto`. `claude_code.compaction.pre_tokens` is the context size before compaction in tokens. `claude_code.compaction.duration_ms` is the compaction duration in milliseconds.
- **Timing:** a compaction observation can arrive in a later drain than the `PostCompact` that follows it, for example when Claude flushes the boundary after the hook or the `PostCompact` export fails. Use `time_unix_nano` (the record timestamp), not arrival order or the nearest `PostCompact`, to place it.
- **Compaction frequency:** count `claude_code.compaction` records per session (and per trigger) after deduplication. Do not count `PreCompact` or `PostCompact` lifecycle records for frequency, because a lifecycle record is lost when its export fails, while a transcript observation is retransmitted.
- **Compaction duration:** use `claude_code.compaction.duration_ms`. When it is missing, the backend may use the time between the `PreCompact` and `PostCompact` lifecycle records of the session as an approximation, and must mark it as approximate.

### `claude_code.turn_duration`

- `claude_code.turn.duration_ms` is the wall-clock turn duration that Claude recorded, in milliseconds. It is not active time. The backend must not report it as active time and must not sum it into an active-time metric without its own definition.
- `claude_code.turn.message_count` is the number of messages in the turn as Claude recorded it.

### Claude version

- Every transcript observation carries `claude_code.version`, the version of Claude Code that wrote the record. Lifecycle records carry no version.
- The session version is the earliest transcript `version` of the session (by `time_unix_nano`). Claude Code can be upgraded during a session, so later records can carry a newer version.

## Delivery limits

- A final drain can still be lost. Records that Claude writes after the last hook of a session (normally `SessionEnd`) are not collected. When the final export fails or `SessionEnd` cannot get the session lock, the remaining observations of the session are lost.
- Lifecycle records are lost when their export fails, and hooks that cannot get the session lock in time are dropped with their lifecycle record. Lifecycle-based counts are therefore lower bounds.
- Delivery is best effort in both directions: observations can be missing or duplicated, and nothing guarantees exactly once or at least once delivery.
- Hook duration is not bounded by the CLI's lock (100 ms) and export (1 s) timeouts alone. Process startup, config resolution, and credential lookup (up to 2 s) also count, so Claude can kill a slow `SessionEnd` and its final drain is lost.
- **Authorization.** Each hook exports only after its own authorization succeeds: telemetry enabled by the access policy, a repository identity, and an unexpired credential bound to that repository. The checkpoint is bound to the repository, workspace, and user, and a different binding starts a new baseline. A detected denial or rebinding revokes the checkpoint, even when another hook of the session holds the lock, so records written while telemetry was denied are not exported after it is restored. A transcript export checks for a revocation immediately before sending and sends nothing if one arrived. Authorization is a point-in-time check per hook, so changes between hooks that no hook observed are not detected, and a revocation recorded after that check cannot cancel a request already in flight (see [Locking and revocation](claude-telemetry.md#locking-and-revocation)). Repository attribution stays client-asserted.

## Remaining backend work

1. **Collector:** upsert a trusted user attribute (for example `sce.s3.user_id` from `auth.user_id`) in `resource/s3-auth`, the same way as the workspace. Until then, user scoping relies on the workspace only.
2. **Repository trust:** treat `sce.repository.id` as client-asserted and check it against the workspace's registered repositories before attributing data.
3. **Log loader:** read `v1/tenants/*/logs/` objects. Select records with scope `sce.claude_code`. Keep `event_name`, `time_unix_nano`, `observed_time_unix_nano` (unset by the CLI), all attributes including kvlist arrays, int64 values as 64-bit integers, and booleans.
4. **Deduplication:** apply the rules in [Deduplication](#deduplication).
5. **Turns:** count human prompts and interventions only from user records that are not compact summaries, not transcript-only, not meta, and not tool results (see [`claude_code.user_record`](#claude_codeuser_record)). Within a source, order `claude_code.user_record`, `claude_code.model_usage`, `claude_code.compaction`, and `claude_code.turn_duration` by offset. A model call belongs to the `claude_code.prompt.id` of the nearest preceding user record, or of its `parent_uuid` chain when uuids are present. Lifecycle `UserPromptSubmit`, `Stop`, and `StopFailure` give turn wall-clock bounds. History copied into a resumed or forked session is not re-exported, because its timestamps precede that session's baseline.
6. **Tools and skills:** link a model call to its tools with `claude_code.tool_uses[].id`, results with `claude_code.tool_results[].tool_use_id`, and lifecycle events with `claude_code.tool.use_id`. Skill attribution comes from `claude_code.tool_uses[].skill` and lifecycle `claude_code.skill.name`.
7. **Subagents:** distinguish parallel subagents by `claude_code.agent.id`, with types from lifecycle `claude_code.agent.type`. Claude does not report a parent agent id, so nesting below the main agent cannot be reconstructed.
8. **Pricing and cost:** normalize model ids, map the raw `service_tier`, `speed`, and `inference_geo` values, and apply a backend-owned price table to the served model. Provider identity has no reliable source in these observations.
9. **Metrics:** reimplement `claude_code` entries of `METRIC_FACT_MAPPINGS` (tokens, cost, active time) over the derived tables. Active time needs a backend definition, because turn duration is not active time. Lines of code have no source in these observations.
10. **Interpretation:** implement the rules in [Interpretation by observation](#interpretation-by-observation), including the permission counting limit, compaction frequency and duration, and the session version.

## Not verified

- Dash0 ingestion of these log records.
- Any deployed Collector configuration or the live S3 contents.
- Collector request body limits beyond the defaults. The CLI keeps each request under 1 MiB.
- The documented hook fields against a real Claude capture.
- Whether `output_tokens` includes `thinking_tokens`.
- Hook latency with real credential resolution, TLS, and the real receiver.
