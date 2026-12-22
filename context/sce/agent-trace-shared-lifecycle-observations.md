# Agent Trace Shared Lifecycle Observations

Shared lifecycle observations record harness-neutral lifecycle facts in the
repository Agent Trace DB `agent_observations` table. Every harness adapter maps
its native lifecycle events onto the same ten variants. Harness adapters
interpret native events; shared code owns representation, identity, and export.
See the
[shared lifecycle observation decision](../decisions/2026-12-16-shared-lifecycle-observations-with-native-evidence-identity.md).

The types live in `cli/src/services/agent_trace_db/mod.rs`. The remote
projection lives in `cli/src/services/agent_trace_db/remote_observation.rs`.
Three producers exist. `sce hooks codex` writes seven of the ten variants; see
[Codex lifecycle observations](codex-lifecycle-observations.md). The OpenCode
`lifecycle` items of `sce hooks conversation-trace` write six and also write
`session_usage_reported`; see
[OpenCode lifecycle observations](opencode-lifecycle-observations.md).
`sce hooks pi-observation` writes `session_started`, `session_ended`,
`model_changed`, and `compaction_ended`; see
[Pi execution observation capture](pi-execution-observations.md). The legacy Claude lifecycle variants in
[Agent Trace DB adapter](agent-trace-db.md) stay native and unchanged.

The harness-neutral `session_usage_reported` variant shares the row envelope,
the UUIDv7 identity, and the shared contract fixtures with the ten lifecycle
variants. See [Session usage snapshots](#session-usage-snapshots).

## Payload variants

| `type` | Fields | Required |
|---|---|---|
| `session_started` | `source?`, `model_id?` | none |
| `session_ended` | `reason?` | none |
| `model_changed` | `from_model?`, `to_model?`, `source?` | none |
| `subagent_started` | `agent_type?`, `turn?` (child `TurnKey`) | row `agent_id` |
| `subagent_ended` | `agent_type?`, `turn?` (child `TurnKey`) | row `agent_id` |
| `compaction_started` | `trigger?`, `turn?` | none |
| `compaction_ended` | `trigger?`, `turn?` | none |
| `permission_requested` | `tool_name`, `tool_call_id?`, `permission_mode?` | `tool_name` |
| `permission_denied` | `tool_name`, `tool_call_id?`, `reason?`, `permission_mode?` | `tool_name` |
| `working_directory_changed` | `old_cwd?`, `new_cwd?` | none |

- A field marked `?` is omitted from the stored JSON when it is absent.
- String values such as `source`, `reason`, and `trigger` are native strings.
  SCE stores them unchanged and does not enumerate them.
- `turn` reuses the [execution observation](agent-trace-execution-observations.md)
  `TurnKey`. No new turn or request type exists.
- Harness, session, and agent identity stay in the row envelope. No payload
  repeats the harness.
- A variant stores only fields that the native event delivered. An adapter must
  not fill an absent field from another event, timestamps, ordering, or model
  names.
- The variants carry no tool input, prompt text, or free-form metadata bag.
- `observed_at_ms` is SCE capture time. No variant holds a native timestamp.

## Session usage snapshots

`session_usage_reported { tokens }` stores one cumulative session token total
exactly as the harness reported it.

- `tokens` is a required `TokenCounters` object, the type that
  [`request_ended` usage](agent-trace-execution-observations.md) also uses.
  Each counter (`input_tokens`, `output_tokens`, `cache_read_tokens`,
  `cache_write_tokens`, `reasoning_tokens`, `total_tokens`) is optional.
- An absent counter is omitted. A reported `0` is stored as `0`.
- The row is not a request, not a per-request value, and not a delta. It holds
  no cost. An adapter must not derive a counter from other events.
- Equal snapshots can recur, and the native event has no durable identity. The
  row therefore gets a UUIDv7 ID per delivery. Consumers must treat the rows of
  one session as monotonic cumulative totals, so a duplicate adds no
  consumption.
- OpenCode is the only producer. It writes one row per native
  `session.usage.updated`; see
  [OpenCode lifecycle observations](opencode-lifecycle-observations.md).

## Storage and identity

`RepositoryAgentTraceDb::insert_agent_observation(AgentObservation)` is the
write path.

```mermaid
flowchart TD
    A[insert_agent_observation] --> B{subagent_started or subagent_ended?}
    B -- no --> U[UUIDv7 ID, plain INSERT]
    B -- yes --> C{agent_id blank?}
    C -- yes --> R1[reject: MissingAgentId]
    C -- no --> D{turn present?}
    D -- no --> U
    D -- yes --> E{turn.thread_id == agent_id?}
    E -- no --> R2[reject: TurnThreadMismatch]
    E -- yes --> L["life-&lt;sha256&gt; ID, ON CONFLICT DO NOTHING"]
```

- A subagent fact requires a row `agent_id` that is non-empty after trimming.
  When `turn` is present, its `thread_id` must equal that `agent_id`. The insert
  rejects a failing fact before any write with the typed
  `SubagentIdentityError` (`MissingAgentId` or `TurnThreadMismatch`). SCE writes
  no substitute identity.
- `subagent_started` and `subagent_ended` with a `turn` get the ID `life-` plus
  the lowercase SHA-256 hex digest of the serialized payload. They use the
  content-addressed insert shared with execution observations, so a replayed
  fact writes no row.
- Every other shared lifecycle observation, including a subagent fact without a
  `turn`, gets a UUIDv7 ID. No native per-delivery identity exists for these
  events, and equal payloads can be distinct legitimate events. A replayed
  delivery therefore stores a new row. SCE adds no other deduplication.

## Remote projection

`AgentObservationPayload::to_remote()` handles the shared variants as follows:

- An empty or over-ID-bound `tool_name` withholds the row.
- An empty or over-ID-bound identifier in `turn` withholds the row, as for
  execution keys.
- `source`, `model_id`, `reason`, `from_model`, `to_model`, `agent_type`,
  `trigger`, `tool_call_id`, and `permission_mode` are omitted when they are
  empty or over the ID bound. `old_cwd` and `new_cwd` are omitted when they are
  empty or over the Long bound. An omitted optional field never withholds the
  row.
- `permission_denied.reason` is stored locally and is never exported.
- A `session_usage_reported` counter that is not a non-negative safe integer is
  omitted, never replaced by `0`. An omitted counter never withholds the row.
  `request_ended` usage uses the same counter bound.
- A variant with every optional field absent exports unchanged.
- A valid row is always exported. No flag, SQL filter, or prefix defers it,
  because the sync cursor would advance past it. The SCE release that ships
  these variants must not ship before SCE-212 is deployed to the Control Plane.
- The vendored Control Plane contract checker does not know these types yet.

## Harness mapping and rollout

| Owner | Shared contract scope | State |
|---|---|---|
| Codex (`sce hooks codex`) | Seven lifecycle variants and the `SubagentStop` subagent text part | Implemented. Codex has no native event for `model_changed`, `permission_denied`, or `working_directory_changed`. |
| Claude (SCE-209) | Lifecycle variants | Not migrated. The legacy Claude variants stay native. Claude tool, patch, and subagent response parts already fill the `tool_call_id`, `agent_id`, and `agent_type` part columns. |
| OpenCode (SCE-210) | Lifecycle variants and part metadata | Lifecycle implemented: `subagent_started`, `compaction_started`, `compaction_ended`, `model_changed`, `permission_requested`, and `permission_denied`, all without `turn`. Session usage snapshots implemented: one `session_usage_reported` per `session.usage.updated`. OpenCode 2.5.1 has no native event for `subagent_ended`, `session_ended`, `working_directory_changed`, or a headless `session_started`. Part metadata implemented: `tool_call_id` on `question` and `patch` parts, and `agent_id`/`agent_type` on parts of a known child session (see [opencode-agent-trace-plugin-runtime.md](opencode-agent-trace-plugin-runtime.md#part-metadata)). |
| Pi (SCE-211) | Lifecycle variants and part metadata | The `sce hooks pi-observation` intake maps `session_start`, `session_shutdown`, `model_select`, and `session_compact` to four variants. Pi `1.10.0` has no native event for the permission, working-directory, or subagent variants. No part metadata producer. |
| Control Plane (SCE-212) | Ingestion of the shared observation types and part metadata keys | Consumes the SCE-proposed contract in `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/`. |

SCE exports valid shared rows as soon as they are written. The SCE release
that contains this contract therefore must not ship before SCE-212 is deployed
to the Control Plane. This is a release prerequisite, not a runtime check.
See [shared contract fixtures](agent-trace-export-readers.md#shared-contract-fixtures-sce-proposed).

## Related context

- [Agent Trace DB adapter](agent-trace-db.md)
- [Agent Trace execution observations](agent-trace-execution-observations.md)
- [Agent Trace export readers](agent-trace-export-readers.md)
- [Codex lifecycle observations](codex-lifecycle-observations.md)
- [OpenCode lifecycle observations](opencode-lifecycle-observations.md)
