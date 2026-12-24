# Agent Trace export readers (read-only)

`cli/src/services/agent_trace_export/mod.rs` defines `AgentTraceExportReader<'a, L: Logger>`, the local read/export boundary between one repository-scoped Agent Trace source database and outbound sync. It is purely additive over the existing schema: it adds no table, no migration, and no writer.

## Layering

```mermaid
flowchart LR
    A["SCE local source DB\n(RepositoryAgentTraceDb)"] --> B["Incremental export reader\n(AgentTraceExportReader)"]
    B --> C["Control-plane client\n(sce sync)"]
```

- **SCE local source DB** — the existing repository-scoped `RepositoryAgentTraceDb` (see [agent-trace-db.md](agent-trace-db.md)), written by the hook/lifecycle paths already documented there. This reader does not change its writer, schema, or migrations.
- **Incremental export reader** — `AgentTraceExportReader<'a>`, described below. Read-only, stateless across calls, no network.
- **Control-plane client** — `sce sync` (see [agent-trace-sync-command.md](../cli/agent-trace-sync-command.md)) composes this reader with the authenticated control-plane HTTP client; the reader itself remains unaware of that caller. `sce sync` consumes all four reader methods, one per remote stream.

## Composition point

`AgentTraceExportReader::new(&db, &logger)` takes a `&RepositoryAgentTraceDb` and a `Logger`. The reader does not resolve storage, open a database, or generate identity itself. The existing storage resolver composes cleanly with it:

```rust
let storage = resolve_agent_trace_storage(&context).await?;
let reader = AgentTraceExportReader::new(&storage.db, logger);
let rows = reader.read_messages_after(cursor, limit).await?;
```

`storage.metadata` (`RepositoryMetadata { repository_id, source_instance_id }`, see [agent-trace-db.md](agent-trace-db.md#repository-scoped-adapter-seam)) identifies *which* physical database produced the rows; the reader never reads, generates, or accepts a source identity of its own. Identity and progress tracking are deliberately separate concerns:

- `repository_id` / `source_instance_id` identify the *source* (the physical database).
- Each stream's `table.id` (returned as `sourceRowId`) is the per-stream *progress marker* — the caller's cursor. It has no relationship to `source_instance_id` and is never used to derive or validate it.

## Reader contract

Four async methods, one per exported table, sharing one shape: `(cursor: i64, limit: usize) -> Result<Vec<...>>`, awaiting the DB query and row materialization. Each query selects `WHERE id > ?1 ORDER BY id ASC LIMIT ?2`, with the extra filters in [Export boundary](#export-boundary). The four methods read `messages`, `parts`, `agent_traces`, and `agent_observations` respectively (`read_messages_after`, `read_parts_after`, `read_agent_traces_after`, `read_agent_observations_after`). `diff_traces` is a local-only capture stream with no reader method. `cursor` is the last server-accepted `id` for that stream; the reader makes no gap or contiguity assumption about IDs. `claude_model_state` is local attribution state outside these reader methods and has no reader method or sync cursor. `agent_traces.trace_json` is returned raw and unmodified — no patch parsing, no JSON reparsing.

Every call validates, before executing any query:

- `cursor >= 0`
- `1 <= limit <= AGENT_TRACE_EXPORT_BATCH_SIZE` (100)

and validates, per returned row before returning:

- every exportable numeric field falls within `0..=9_007_199_254_740_991` (`Number.MAX_SAFE_INTEGER`), rejecting out-of-range rows instead of truncating or casting.

Each stream has an owned `serde::Serialize` export-row DTO (`AgentTraceMessageExportRow`, `AgentTracePartExportRow`, `AgentTraceAgentTraceExportRow`, `AgentTraceAgentObservationExportRow`) with `#[serde(rename_all = "camelCase")]` matching the shipped control-plane ingestion contract; `sourceRowId` is the local `id` unmodified.

`AgentTraceAgentTraceExportRow` carries `commit_patch_id: Option<String>`, read from the nullable `agent_traces.commit_patch_id` column (migration `007_commit_patch_id`, see [agent-trace-db.md](agent-trace-db.md)) and returned unchanged. It always serializes as `commitPatchId`: a lowercase hex Git patch ID string, or `null` when the post-commit fingerprint was unavailable (empty commit, merge commit, helper failure) or the row predates migration `007`. The field is never omitted, and adding it does not change `traceJson` bytes, the other existing fields, or `sourceRowId` ordering.

`AgentTracePartExportRow` carries the optional keys `toolCallId`, `agentId`, and `agentType`, read from the nullable `parts` metadata columns (migration `010_part_metadata`, see [agent-trace-db-schema.md](agent-trace-db-schema.md)). Each key is omitted when its value is `NULL`, empty, or over the ID bound (3,074 bytes). An omitted key never withholds the row. A part without metadata exports byte-identical to a part that existed before the migration ([decision](../decisions/2026-12-16-typed-nullable-part-metadata-columns.md)).

`AgentTraceAgentObservationExportRow` serializes with exactly the keys `sourceRowId`, `observationId`, `sessionId`, `agentId`, `harness`, `observedAtMs`, and `payload`. `agentId` is always present and is `null` for main-agent rows. `payload` is a JSON string that the reader re-serializes from the typed stored value (see [Export boundary](#export-boundary)). The reader validates `sourceRowId` and `observedAtMs` as JS-safe integers.

## Export boundary

The readers fail closed. A current binary uploads only data that it can identify as exportable ([decision](../decisions/2026-12-10-fail-closed-local-only-export-boundary.md)). New Claude capture is written with its remote identity, so it exports through the projections below ([decision](../decisions/2026-12-10-write-new-claude-capture-with-remote-identities.md)). Tool part text follows the Control Plane part contract ([decision](../decisions/2026-12-10-export-tool-parts-under-control-plane-part-contract.md)). Prompt expansion and subagent response parts follow the same contract ([decision](../decisions/2026-12-10-export-prompt-expansion-and-subagent-response-parts-under-control-plane-part-contract.md)).

- **Historical local-only identities.** `read_messages_after` and `read_parts_after` exclude `message_id` values with the `cc:local:` prefix. `read_agent_observations_after` excludes `observation_id` values with the `local-` prefix. The constants are `LOCAL_MESSAGE_ID_PREFIX` and `LOCAL_OBSERVATION_ID_PREFIX` in `agent_trace_db`. No current writer produces either prefix. Earlier binaries wrote them for Claude tool, batch, attempt, prompt expansion, and subagent response parts, and for the nine [extended lifecycle variants](agent-trace-db.md#extended-lifecycle-observation-variants). Those historical rows are never uploaded, promoted, copied, or backfilled.
- **Part-type allowlist.** `read_parts_after` reads only `text`, `reasoning`, `patch`, `question`, `mcp_tool`, `tool_failure`, `turn_failure`, `tool_call`, `tool_result`, and `prompt_expansion`.
- **Typed projection.** `tool_call`, `tool_result`, `mcp_tool`, and `tool_failure` text is re-serialized through `remote_tool_call_part_text(part_type, text)`. See [Remote tool part projection](#remote-tool-part-projection). `prompt_expansion` text and subagent response `text` parts are projected as described in [Remote prompt expansion and subagent response projection](#remote-prompt-expansion-and-subagent-response-projection). Observation payloads are re-serialized through `AgentObservationPayload::to_remote()`. See [Remote observation projection](#remote-observation-projection). Other part types pass through unchanged.
- **Withheld rows.** A row is withheld when it does not deserialize, does not round-trip (for example, an unknown field), or has no remote form. The reader logs `sce.sync.export_row_withheld` with `source_row_id` only. `read_messages_after` does not read parts. A message whose part is withheld therefore still uploads, with no part. The contract requires pairing only from a part to its message.

## Remote tool part projection

`remote_tool_call_part_text` produces the tool part text of the Control Plane part contract. The contract bounds are constants in `agent_trace_export::remote_bounds`: the ID bound (3,074 bytes), the Long bound (16,384 bytes), and the tool part text bound (40,960 bytes). Each byte bound applies to the JSON-encoded UTF-8 form. Local capture uses the same `capture_value` and `capture_text` helpers with the 8 MiB local limit.

- **Status.** The status must match the part type: `tool_call` takes `requested`, `tool_result` takes `success` or `delivered`, `mcp_tool` takes `success` or `error`, and `tool_failure` takes `error`. Any other pair withholds the row.
- **Required fields.** An empty `tool_use_id` or `tool_name`, or one over the ID bound, withholds the row. A stored byte count that is not a JS-safe integer also withholds the row.
- **Metadata.** The projection keeps `agent_id`, `agent_type`, `duration_ms`, `effort_level`, `mcp_server`, `prompt_id`, `permission_mode` (`requested` only), and `batch_index` (`delivered` only). An optional string that is empty or over the ID bound is omitted. An integer that is not JS-safe is omitted. `mcp_server` keeps only `name` and `source`, each with the ID bound, and is omitted when it is not an object or keeps neither field.
- **Content.** `input`, `response`, and `error` are each cut to the Long bound at a character boundary. A non-string value over the bound becomes a string prefix of its JSON text. When the whole text still exceeds 40,960 bytes, the largest content field is cut further until the text fits.
- **Flags.** A cut sets `input_truncated` or `truncated`. `input_original_bytes` and `original_bytes` keep their stored values. The projection never writes `content_omitted`.

A stored row without metadata that fits the bounds exports byte-identical text.

The projection is harness-neutral. Pi `tool_call`, `tool_result`, and `tool_failure` parts use the same rules, and they export `toolCallId` without `agentId` or `agentType`. Their message IDs start with `pi:`. The vendored contract lists only the Claude message ID templates, so the test-only checker does not match a Pi tool part. Consumers must treat message IDs as opaque.

## Remote prompt expansion and subagent response projection

`remote_prompt_expansion_part_text` in `hooks::claude_transforms` produces the `prompt_expansion` text of the Control Plane part contract. It uses the `remote_bounds` helpers and `PROMPT_EXPANSION_TEXT_MAX_BYTES` (24,576 bytes).

- **Withheld rows.** An empty `command_name`, or one over the ID bound, withholds the row. A row that does not round-trip through `PromptExpansionPart` is also withheld. This includes a row with an unknown field or with `content_omitted`.
- **Metadata.** `expansion_type`, `command_source`, and `prompt_id` are omitted when they are `null`, empty, or over the ID bound.
- **Content.** `prompt` and `command_args` are each cut to the Long bound at a character boundary. No truncation flag is written, because the contract defines none for this shape. A `null` field and an empty `prompt` are omitted. An empty `command_args` is kept.
- **Part bound.** When the whole text exceeds 24,576 bytes, the remaining content budget is split between `prompt` and `command_args`. A field smaller than half of the budget keeps its size, and the other field takes the rest. Otherwise each field gets half.

The stored local shape keeps every key and stores an absent optional as `null`. Only the remote text omits them.

A `text` part is a subagent response when its stored `agent_id` is non-empty, or when its message ID starts with the legacy `SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX` (`cc:subagent:`, in `agent_trace_db`). A subagent response is cut to 16,384 bytes as a JSON-encoded string. The rule does not parse the message ID for any other purpose, so an opaque message ID with `agent_id` set also gets the cut. A stored `agent_id` over the ID bound still triggers the cut, but its `agentId` key is omitted. Other `text` parts, and other part types, export unchanged.

## Remote observation projection

`AgentObservationPayload::to_remote()` in `agent_trace_db::remote_observation` produces the observation payload of the Control Plane observation contract ([decision](../decisions/2026-12-10-export-observation-new-fields-under-control-plane-observation-contract.md)). It covers the nine existing lifecycle variants and the nine [extended lifecycle variants](agent-trace-db.md#extended-lifecycle-observation-variants) ([decision](../decisions/2026-12-10-export-new-observation-variants-under-control-plane-observation-contract.md)). `claude_model_usage` and `claude_model_invocation_time` are returned unchanged.

- **Existing fields.** These fields are copied unchanged, and no new bound applies to them. A payload without [new observation fields](agent-trace-db.md#new-observation-fields) exports byte-identical.
- **Strings.** A new string is omitted when it is empty or over its ID bound or Long bound. `permission_mode` gets the ID bound only.
- **Required fields of the extended lifecycle variants.** `source`, `tool_name`, `tool_use_id`, `task_id`, `notification_type`, and `trigger` use the ID bound. An empty or over-bound required field withholds the row. `old_cwd` and `new_cwd` are required locally but optional remotely: `to_remote()` returns the dedicated `RemoteCwdChanged` form, which omits an empty or over-Long-bound path and keeps the row ([decision](../decisions/2026-12-10-export-cwd-changed-paths-as-independently-optional-remote-fields.md)). Every field of these variants is new, so the string, `tool_input`, and nested rules apply to each optional field.
- **Numbers.** An integer must satisfy `Number.isSafeInteger()` and be non-negative. An integral number such as `42.0` is accepted and exported as `42`. A number must be finite and non-negative. An invalid value is omitted.
- **`tool_input`.** A value over the Long bound is sent as a string prefix of its JSON text.
- **Nested values.** `mcp_server`, `background_tasks`, `session_crons`, and `permission_suggestions` (with `rules` and `directories`) are rebuilt from typed remote structs. Only allowlisted element fields are kept, and an invalid element field is dropped. A nested value is omitted whole in these cases:
  - It has the wrong shape.
  - It holds a non-object element or an invalid string element.
  - It has more than 64 elements (`NESTED_ELEMENTS_MAX`).
  - Its encoding is over 16,384 bytes (`NESTED_BOUND_BYTES`).
  - It is an `mcp_server` that keeps no field.
- **Payload bound.** The size is measured on the stored form, with `tool_input` counted as its JSON text string. While the size exceeds 65,536 bytes (`OBSERVATION_PAYLOAD_MAX_BYTES`), the new S field with the largest stored size is dropped. Ties are broken by name. Existing fields and M fields are never dropped.
- **Execution observations.** The execution variants, from `turn_started` to `session_usage_reported`, follow their own rules: an empty or over-ID-bound native identifier or `kind` withholds the row, and a valid row is always exported. See [execution observation remote projection](agent-trace-execution-observations.md#remote-projection) and the SCE-proposed contract in `cli/src/services/agent_trace_export/fixtures/execution_observations/`.
- **Shared lifecycle observations.** The ten harness-neutral lifecycle variants, such as `session_started` and `permission_denied`, follow their own rules: an empty or over-ID-bound `tool_name` or `turn` identifier withholds the row, an empty or over-bound optional string is omitted, and `permission_denied.reason` is local-only and never exported. See [shared lifecycle remote projection](agent-trace-shared-lifecycle-observations.md#remote-projection).

For parts and observations, a batch is filled across internal reads: the reader projects each internal page before it reads the next, and continues until it has `limit` exportable rows or reaches the table end. A batch therefore holds fewer rows than `limit` only at the table end, and it is empty only when no exportable row remains, because sync stops on an empty batch. The cursor is the `source_row_id` of the last returned row.

The internal page size is separate from the batch size. Parts and observations are read at most eight rows at a time (`PAYLOAD_READ_PAGE_SIZE`). One stored tool part can hold two payloads of the 8 MiB local capture limit, and an observation can hold large stored fields.

An SCE binary without this boundary can upload historical local-only records. SCE does not support a downgrade after expanded local capture is enabled.

## Remote contract conformance checker (test-only)

The Control Plane defines the remote payload contract for exported rows. SCE carries a vendored, test-only copy in `cli/src/services/agent_trace_export/fixtures/control_plane/`. The source is Control Plane PR #224, as amended by commit `56b057f`.

- The four Control Plane fixture files are copied byte for byte. They are warehouse rows, so the tests convert them to the outbound row form.
- `remote-contract.json` is a machine-readable transcription of the contract. For every part shape, observation type, and nested value, it records the field allowlist, value kinds, requiredness, data classes (`M`, `S`, `M+S`), bounds, and the "New" marker. It also holds the outbound row keys and the message and observation identity templates.
- The README in that directory names the source documents and the update procedure. It also states how the checker interprets the contract where the contract text leaves a choice.

The `#[cfg(test)]` module `agent_trace_export::control_plane_contract` checks one row against this file. It provides `check_part_row`, `check_message_row`, `check_part`, `check_observation_row`, `check_observation_payload`, and `check_observation_identity`, and each returns typed `Violation` values. The vendored contract does not list the part keys `toolCallId`, `agentId`, and `agentType` until SCE-212. `take_proposed_part_metadata` removes these three keys from an outbound part row and returns their values. Tests that check real Claude part rows must call it, assert the returned values, and check the remaining row against the unchanged vendored contract. Production code does not read the vendored contract. The production projections are typed Rust code. `flake.nix` includes the fixture directory in `workspaceSrc`, so the Nix test build can read it.

The `outbound_contract` tests in `services::sync` apply the checker to the real `POST /agent-trace/ingestion/batch` bodies. They seed a database through the production Claude capture paths from the 2.1.337 fixtures, add historical local-only rows and over-bound payloads, and run the `sce sync` stream loop (`run_sync_async`) against a scripted control plane. The tests check the SCE-proposed part metadata of each part, row conformance, part-to-message pairing, batch keys, stream names, the batch size, cursor chaining, and the exclusion of historical and withheld rows. Every observation row, including each execution observation row, goes through `check_observation_row`. The vendored contract predates execution observations, so the tests accept only these named gaps:

- `payload.type` `UnknownObservationType` for `turn_started`, `turn_ended`, `request_started`, `request_ended`, `request_turn_linked`, `input_observed`, `session_consumption_observed`, and `session_usage_reported`.
- For a Codex execution row only: `harness` `UnexpectedValue`, and `sessionId` `UnmatchedIdentity` when the session ID is a valid `cx_` identity (the `cx_` prefix plus a non-empty raw ID, checked by `is_prefixed_session_id`). A malformed Codex session ID still fails.
- For a Pi execution row only: `harness` `UnexpectedValue`, and `sessionId` `UnmatchedIdentity` when the session ID is a valid `pi_` identity. A malformed Pi session ID, or a Pi row under the `cx_` prefix, still fails. The `pi.jsonl` fixture rows pass with only these gaps.
- For an OpenCode execution row only: `harness` `UnexpectedValue`, and `sessionId` `UnmatchedIdentity` when the session ID is a valid `oc_` identity. A malformed OpenCode session ID still fails. The `opencode.jsonl` fixture rows pass with only these gaps.

SCE exports valid OpenCode rows immediately, and the sync cursor moves past them. The Control Plane contract that Control Plane PR #240 merged as commit `23b8c06b` must therefore be deployed before an SCE release ships OpenCode capture. That contract accepts the OpenCode request and turn [keys](agent-trace-execution-observations.md#keys), including `source: compaction_input`, and `session_usage_reported`. It has no OpenCode consumption key. The warehouse therefore keeps only the type of an automatic compaction row, and the tokens of that compaction reach it only inside the cumulative session totals. A manual compaction arrives as a [`request_ended` row](agent-trace-execution-observations.md#opencode-compactions) and keeps its usage. A consumer must exclude the cumulative totals from additive consumption. The warehouse keeps the `tokens` of a `session_usage_reported` row and drops `snapshot` and `source` from the approved payload; its raw payload keeps them. `opencode.jsonl` holds rows of each case ([decision](../decisions/2026-12-23-opencode-keys-and-non-additive-session-usage-snapshots.md)).

Any other violation fails the test. Claude execution rows must pass every envelope rule, including the `cc_` session prefix. The [Claude capture smoke script](claude-hook-payload-fixtures.md#runtime-validation) runs the same checks against real Claude Code captures.

## Shared contract fixtures (SCE-proposed)

`cli/src/services/agent_trace_export/fixtures/shared_contract_v1/` holds the SCE-proposed outbound contract that SCE-212 implements. It is not vendored and no production code reads it. The directory name carries the contract version.

- `observations.jsonl`, `messages.jsonl`, and `parts.jsonl` hold the exact reader output for the listed cases. The cases are session, model change, subagent, compaction, permission, working directory, all optional fields absent, subagent text, multi-stage tool, legacy Claude, content omitted, local-only, and denial reason.
- The README holds the field tables, identity rules, projection rules, the SCE-212 release prerequisite, and the unsupported native evidence.
- UUIDv7 observation IDs and the UUIDv7 suffix of a legacy `cc:subagent:` message ID are not deterministic. The files hold documented example values in their place.

The `#[cfg(test)]` module `services::hooks::codex::shared_contract_export` seeds a repository DB through production write paths: the Codex dispatcher with the CX-E18, CX-E20, and CX-E28 hooks, the Claude conversation transform and observation capture with the 2.1.337 fixtures, and `insert_agent_observation`. It compares the reader output with the three files. A change to any shared projection must update these files in the same change.

## What does not exist

This reader introduces no local sync state and no outbound transport:

- No local sync cursor is stored anywhere; the caller (`sce sync`) derives cursors from the control plane's `/state` response on every invocation, entirely outside this module.
- No `agent-trace-sync.db` or any other new database or table exists.
- No Turso Sync, no ETL pipeline, and no data-warehouse (DWH) integration exists.
- No network call, no HTTP client, and no auth/WorkOS code exists in this module.

See also: [agent-trace-db.md](agent-trace-db.md), [agent-trace-sync-command.md](../cli/agent-trace-sync-command.md), [context-map.md](../context-map.md)
