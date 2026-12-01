# Claude telemetry collection

The SCE CLI collects observations from Claude Code hook payloads and transcripts and exports them as OTLP log records. The backend reconstructs telemetry from them, and the warehouse aggregates it. The CLI does no pricing, cost estimation, token aggregation, deduplication, turn or trace reconstruction, or active-time calculation.

## Breaking change (beta)

Earlier SCE versions configured Claude Code's native OpenTelemetry export (`env` block plus `otelHeadersHelper = "sce auth telemetry-headers"`). That integration is gone, along with the helper command and any migration, cleanup, doctor, or preflight support for it. Start from clean Claude settings: remove the old SCE `env` OTEL entries and `otelHeadersHelper` from user-level Claude `settings.json` if present, then rerun `sce setup`. Existing warehouse metrics and dashboards that read native `claude_code.*` metrics stop receiving data; see [backend requirements](claude-telemetry-backend-requirements.md#rollout-dependency).

## Module

`cli/src/services/hooks/claude_telemetry/`:

| File | Owns |
|---|---|
| `hook.rs` | Payload parsing, the lifecycle observation, authorization under the session lock and the contended lifecycle-only fallback, subagent discovery, the `Collector`, and the fail-open `observe_hook` entry point |
| `transcript.rs` | Safe opening and bounded reading of appended transcript records into observations, cursors, and baselines |
| `checkpoint.rs` | Per-session collection state, its advisory lock, and atomic replace |
| `export.rs` | Field validators, deterministic observation ids, OTLP record building, and the single OTLP/HTTP protobuf request |
| `error.rs` | Typed errors |

`sce hooks claude-mutation-scope` calls `observe_hook` after the mutation-scope decision and its output are fixed. `observe_hook` returns nothing and logs failures at debug level through the existing logger, so telemetry never changes the hook result. The generated Claude settings register the same command for `SessionStart` and `PostModelSwitch` (each as a separate matcher group beside `sce hooks claude-model-state`) and for `SubagentStart`, `PreCompact`, and `PostCompact`, in addition to the events the mutation-scope hook already receives.

## Per-hook flow

Observed events: `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionDenied`, `PostModelSwitch`, `PreCompact`, `PostCompact`, `SubagentStart`, `SubagentStop`, `Stop`, `StopFailure`, `SessionEnd`. Others (`WorktreeRemove`) are ignored.

1. Resolve the `CLAUDE_PROJECT_DIR` Git root. Identity never comes from the event `cwd` or any payload field.
2. Take the session lock (`LOCK_TIMEOUT`, 100 ms). If it cannot be taken, the hook falls back to a lifecycle-only export (see [Contended hooks](#contended-hooks)).
3. Under the lock, read the invalidation generation (the lock file length), then authorize with existing services: `resolve_observability_runtime_config` (no validation errors, telemetry enabled), `repository_id_for`, `authorized_repository_credential_with` with `load_repository_telemetry_credential` under `CREDENTIAL_LOOKUP_DEADLINE`, then `select_mode` for expiry.
4. On failure, record an invalidation (one byte appended to the lock file) and remove the state file while still holding the lock. Nothing is sent. On success, load the checkpoint. It is discarded if its generation differs from the generation read in step 3, or if the lock file grew during authorization. If its binding differs from the authorized binding, the hook records an invalidation, removes the state file, and authorizes again for the new generation. This happens for every hook, lifecycle-only included.
5. Build one lifecycle observation from allowlisted payload fields.
6. Lifecycle-only hooks (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionDenied`, `PostModelSwitch`, `PreCompact`, `SubagentStart`) never read transcripts. If the session has no baseline yet, they save one under the lock without reading any records. An `agent_id` in the payload never allocates a subagent cursor. They then release the lock and send their lifecycle record outside it (step 8).
   `SessionStart` is the baseline event. If the payload has a transcript path and no valid checkpoint exists, it saves a new baseline. If a valid checkpoint exists, it keeps it unchanged, so its pending records stay pending. It never reads transcript records. Without a transcript path, it exports only its lifecycle record. Like other lifecycle-only hooks, it sends outside the lock.
7. Drain hooks (`UserPromptSubmit`, `PostCompact`, `Stop`, `StopFailure`, `SubagentStop`, `SessionEnd`) first discover subagent transcripts (see [Subagent discovery](#subagent-discovery)), then read new complete records from the main transcript and every tracked subagent transcript within the invocation budget. Each source is opened safely (see [Transcript sources](#transcript-sources)). The lifecycle record goes in the same request as the transcript observations.
8. Immediately before sending, read the lock file length again. If it differs from the generation read in step 3, or cannot be read, nothing is sent, not even the lifecycle record. A drain hook, which still holds the lock, also removes the state file. This check runs on every export path: locked drains, lifecycle-only exports outside the lock, and the contended fallback. Otherwise send the observations of the invocation in one OTLP/HTTP protobuf request to the pinned managed logs endpoint.
9. Drain hooks keep the lock through export and checkpoint persistence: on full acceptance they save the advanced cursors, otherwise the previous cursors. `SessionEnd` with a valid checkpoint and a transcript path drains, then removes the state file under the lock.
10. `SessionEnd` without a valid checkpoint or without a transcript path removes the state file under the lock, releases it, and sends only its lifecycle record.

Drain events are where Claude finishes writing a unit of work. Tool hooks fire mid-turn, and any records they could have read are read by the next `Stop`, `SubagentStop`, or `UserPromptSubmit` anyway. `SubagentStart` is kept for lifecycle only.

## Locking and invalidation

- Every authorization whose result can create, advance, or remove state runs under `<session_id>.lock` (`File::try_lock`, 10 ms polling), together with the load, save, or removal that follows it. The lock file is never unlinked, so all processes of a session contend on the same inode.
- Stateful transcript collection keeps exclusive synchronization end to end: a drain hook holds the lock from authorization through discovery, reading, export, and checkpoint save or removal. Two drains of one session never read or advance cursors concurrently.
- Lifecycle-only exports run outside the lock. A hook that only sends its lifecycle record (lifecycle-only events, `SessionStart`, `SessionEnd` without a valid checkpoint or transcript path, and the contended fallback) releases the lock before the network send, so a stalled lifecycle export never blocks other hooks of the session. Several independently authorized lifecycle requests of one session can therefore be in flight at the same time, alongside at most one locked drain.
- A denial under the lock records an invalidation and removes the state file. The next authorized hook starts a new baseline, so records written before it are never exported.
- The lock file length is the session's invalidation generation. It only grows. A detected authorization denial, under the lock or contended, and an identity rebinding (an authorized binding that differs from the checkpoint's) each append one byte (`SessionFiles::invalidate`). An invalidation never creates the lock file, so an unseen session gets no files.
- Every checkpoint stores the generation that its creator read under the lock before authorizing. A checkpoint is loaded only if its generation equals that value and the lock file did not grow during the authorization. A save whose generation no longer matches the lock file removes the state file instead of writing it. A contended denial therefore invalidates the checkpoint even while another hook holds the lock: a hook that is creating, exporting, or advancing a checkpoint cannot restore it, and the next authorized hook starts a new baseline after the records written during the unauthorized interval. A denial detected while another hook's authorization is in progress also invalidates that hook's checkpoint, which can drop records written before the denial.
- Every export, locked or not, re-reads the generation immediately before network transmission and sends nothing if it changed or cannot be read (fail closed). An invalidation recorded after authorization, but before that check, therefore drops the whole request. A locked drain also removes the state file, so the checkpoint cannot be restored and the next authorized hook starts a new baseline. Load and save keep their own generation checks.
- Limitation: authorization is a point-in-time check in each hook process, and a denial is recorded by a file write after its authorization returns. The final generation check is the last point at which an invalidation is observed. A denial whose write lands after that check cannot cancel a request already in flight, so each request that passed its check is still sent. For a drain, the following save then fails the generation check and the checkpoint is discarded. Because lifecycle exports are unlocked and concurrent, more than one already-checked lifecycle request can be in flight when a denial lands. The window is the time between the final generation read and the start of the network send, plus the time between a denied authorization returning and its single `write`. There is no atomicity between authorization and network transmission, and none is attempted.
- While no lock file exists, a hook first authorizes without the lock. A denial then returns without touching the disk, unless a lock file appeared meanwhile, in which case it takes the lock and invalidates as above. An approval creates the lock file and authorizes again under it. Repositories without telemetry consent therefore never get lock or state files, and the first authorized hook of a session authorizes twice.

### Contended hooks

A hook that cannot get the lock within `LOCK_TIMEOUT` does not wait further and does not touch transcripts or state. It falls back to a lifecycle-only export:

1. Read the generation without the lock, then authorize. A denial records an invalidation and sends nothing.
2. Require a checkpoint bound to this generation: the state file must exist, store the same generation, and the lock file must not have grown during authorization. Without one (no baseline yet, or invalidated meanwhile), nothing is sent (fail closed).
3. Require the checkpoint's binding to equal the authorized binding. A different binding records an invalidation and sends nothing.
4. Send only the lifecycle record, after the final generation check.

A contended drain hook sends no transcript observations and leaves its records pending for the next drain that gets the lock. A contended hook never saves, advances, or removes the checkpoint.

Limitations of a contended `SessionEnd`: it exports only its lifecycle record and does not remove the state file. Records not yet drained when it fires are collected only if a later hook of the same session runs, which normally does not happen, so they are lost. The state and lock files stay on disk (there is no garbage collection).

## Timeouts

Architectural limits:

- `LOCK_TIMEOUT` (`checkpoint.rs`): 100 ms wait for the session lock before the contended fallback.
- `EXPORT_BUDGET` (`export.rs`): 1 s per OTLP request, locked or not. A slower export fails.
- `CREDENTIAL_LOOKUP_DEADLINE` (`managed_telemetry.rs`): 2 s for credential lookup in each authorization.
- A test requires `LOCK_TIMEOUT + EXPORT_BUDGET` plus a 250 ms margin to fit within Claude's default 1.5 s `SessionEnd` hook timeout.

The sum is not a bound on hook duration. A hook also spends time on process startup, repository and config resolution, mutation-scope work, and authorization. Credential lookup alone may take longer than the `SessionEnd` timeout. The first hook of a session authorizes twice, and a contended hook authorizes after its 100 ms lock wait. A drain stalled on export holds the lock for up to 1 s, during which other hooks of the session take the contended fallback. A stalled lifecycle-only export holds no lock. If Claude kills a slow `SessionEnd`, its final drain and state removal are lost.

Measurements: the only recorded timings were taken during plan `claude-telemetry-observation-enrichment` (task T04), before lifecycle exports moved outside the lock and before transcript-driven discovery. They are historical and have not been repeated against the current implementation, so they do not establish current release-binary performance. They covered full CLI invocations without a credential and without network, and an in-process path with a loopback receiver. No measurement exists for real credential resolution from the encrypted auth database and keyring, TLS to the managed endpoint, or a real receiver's latency.

## Observation contract

Transport: OTLP/HTTP protobuf (`application/x-protobuf`) `ExportLogsServiceRequest` to `MANAGED_OTLP_LOGS_ENDPOINT` (`https://otel.crocoderlab.dev/v1/logs`) on `trace_export::pinned_http_client` (redirects disabled, 3 s client timeout; the 1 s export budget below ends the request first) with the sensitive bearer header from `trace_export::bearer_authorization`. Resource attributes: `service.name = sce`, `service.version`. Instrumentation scope: `sce.claude_code`. The response is decoded as `ExportLogsServiceResponse`. A non-2xx status, an undecodable body, or `partial_success.rejected_log_records > 0` is a failed export.

Every record has `event_name` set and carries:

| Attribute | Meaning |
|---|---|
| `session.id` | Claude `session_id` |
| `sce.repository.id` | Canonical repository identity of the `CLAUDE_PROJECT_DIR` Git root (client-asserted, see backend requirements) |
| `sce.observation.id` | Observation identity (UUID string, see below) |

### `claude_code.hook`

`time_unix_nano` is the hook's wall-clock time.

| Attribute | Source | Validation |
|---|---|---|
| `claude_code.hook.event` | `hook_event_name` | One of the observed events |
| `claude_code.tool.name` | `tool_name` | name |
| `claude_code.tool.use_id` | `tool_use_id` | token |
| `claude_code.agent.id` | `agent_id` | token |
| `claude_code.agent.type` | `agent_type` | name |
| `claude_code.permission_mode` | `permission_mode` (verbatim) | token |
| `claude_code.prompt.id` | `prompt_id` | token |
| `claude_code.effort.level` | `effort.level` (verbatim); not on `PermissionDenied` | token |
| `claude_code.skill.name` | `tool_input.skill` when `tool_name = Skill`; not on `PermissionDenied` | name |
| `claude_code.session.source` | `SessionStart` `source` (verbatim, for example `startup`, `resume`, `clear`, `compact`) | token |
| `claude_code.model` | `SessionStart` `model`; absent when Claude omits it | model |
| `claude_code.session.end_reason` | `SessionEnd` `reason` (verbatim) | token |
| `claude_code.error.type` | `StopFailure` `error` (the enumerated failure type, verbatim) | token |
| `claude_code.model_switch.from_model`, `.to_model` | `PostModelSwitch` `from_model`, `to_model` | model |
| `claude_code.model_switch.requested_model` | `PostModelSwitch` `requested_model`; absent when null | model |
| `claude_code.model_switch.source` | `PostModelSwitch` `source` (verbatim) | token |
| `claude_code.compaction.trigger` | `PreCompact` and `PostCompact` `trigger` (verbatim, for example `manual` or `auto`) | token |
| `claude_code.session.seconds_since_last_response` | `SessionStart` `seconds_since_last_response`, in seconds (documented on `resume` and `fork`) | unsigned integer |
| `claude_code.context.tokens` | `SessionStart` and `PostModelSwitch` `context_tokens`, in tokens | unsigned integer |
| `claude_code.prompt_cache.likely_expired` | `SessionStart` `prompt_cache_likely_expired` | bool |
| `claude_code.prompt_cache.warm` | `PostModelSwitch` `prompt_cache_warm` | bool |

The `SessionStart`, `SessionEnd`, `StopFailure`, `PostModelSwitch`, `PreCompact`, and `PostCompact` attributes are read only on their own event. Integer and boolean hook values follow the raw measurement rule below: a zero or `false` is kept, and a string, negative number, fractional number, or `null` is omitted. The `PreCompact` `custom_instructions` and the `PostCompact` `compact_summary` are never read. The same payload keys on other events are ignored, so the raw `PostToolUseFailure` `error` text is never read. Lifecycle records carry no Claude version, because hook payloads do not contain one.

`PermissionDenied` records carry only the event, tool name, tool use id, agent id, agent type, permission mode, and prompt id. Its `reason`, `permission_suggestions`, and `tool_input` are never read. `PermissionDenied` fires only for auto-mode classifier denials, and SCE registers no `PermissionRequest` hook. Permission requests that end without a recorded decision therefore cannot be counted. User decisions come from the `claude_code.user_record` permission attributes.

### `claude_code.model_usage`

One record per assistant transcript record with `message.usage`. `time_unix_nano` is the record's `timestamp`.

| Attribute | Source | Validation |
|---|---|---|
| `claude_code.transcript.offset` | Byte offset of the record in its transcript | integer |
| `claude_code.agent.id` | Subagent id; absent for the main transcript | token |
| `claude_code.record.uuid` | `uuid` | UUID |
| `claude_code.record.parent_uuid` | `parentUuid` | UUID |
| `claude_code.prompt.id` | `promptId` | UUID |
| `claude_code.request.id` | `requestId` | token |
| `claude_code.version` | Record `version` (the Claude Code version that wrote the record) | version |
| `claude_code.message.id` | `message.id` | token |
| `claude_code.model` | `message.model`, the served model (raw; includes `<synthetic>`) | model |
| `claude_code.requested_model` | Record `requestedModel`, the model the session requested | model |
| `claude_code.effort` | Record `effort` (verbatim) | token |
| `claude_code.stop_reason` | `message.stop_reason` | token |
| `claude_code.usage.input_tokens`, `.output_tokens`, `.cache_read_input_tokens`, `.cache_creation_input_tokens` | `message.usage.*` | integer |
| `claude_code.usage.cache_creation.ephemeral_5m_input_tokens`, `.ephemeral_1h_input_tokens` | `message.usage.cache_creation.*` | integer |
| `claude_code.usage.service_tier`, `.speed`, `.inference_geo` | `message.usage.*` (raw values, for example `standard` or `global`) | token |
| `claude_code.usage.server_tool_use.web_search_requests`, `.web_fetch_requests` | `message.usage.server_tool_use.*`, request counts | integer |
| `claude_code.usage.output_tokens_details.thinking_tokens` | `message.usage.output_tokens_details.thinking_tokens`, in tokens | integer |
| `claude_code.usage.iterations` | `message.usage.iterations`: list of maps with the four token fields, `ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens` (from the iteration's `cache_creation`), `type` (token), and `model` (model) | |
| `claude_code.tool_uses` | `tool_use` content blocks: list of maps with `id` (token), `name` (name), and `skill` (name, only for the Skill tool, from `input.skill`) | |

### `claude_code.user_record`

One record per user transcript record. It carries no content, only what links turns, tools, and model calls. `time_unix_nano` is the record's `timestamp`.

| Attribute | Source |
|---|---|
| `claude_code.transcript.offset`, `claude_code.agent.id`, `claude_code.record.uuid`, `claude_code.record.parent_uuid`, `claude_code.prompt.id`, `claude_code.version` | As above |
| `claude_code.record.meta` | `true` when `isMeta` is true |
| `claude_code.record.is_compact_summary` | `isCompactSummary` (raw bool: `true` and `false` kept, missing or non-bool omitted) |
| `claude_code.record.is_visible_in_transcript_only` | `isVisibleInTranscriptOnly` (raw bool: `true` and `false` kept, missing or non-bool omitted) |
| `claude_code.tool_results` | `tool_result` content blocks: list of maps with `tool_use_id` (token) and `is_error` (bool) |
| `claude_code.permission.decision`, `.source`, `.reason_type` | `permissionDecision.decision`, `.source`, `.reasonType` (verbatim, token) |
| `claude_code.tool.denial_kind` | `toolDenialKind` (verbatim, token) |

A user record is not necessarily a human prompt. Claude writes the generated compaction summary as a user record with `isCompactSummary` and `isVisibleInTranscriptOnly` set. The CLI exports these records with their flags and does not filter or classify them.

### `claude_code.compaction` and `claude_code.turn_duration`

Transcript records with `type = "system"` produce an observation only for these two subtypes. Other system subtypes are not exported. Both observations carry `claude_code.transcript.offset`, `claude_code.agent.id`, `claude_code.record.uuid`, `claude_code.record.parent_uuid`, and `claude_code.version` as above. `time_unix_nano` is the record's `timestamp`.

| Event | Attribute | Source | Validation |
|---|---|---|---|
| `claude_code.compaction` | `claude_code.compaction.trigger` | `compact_boundary` `compactMetadata.trigger` (verbatim) | token |
| `claude_code.compaction` | `claude_code.compaction.pre_tokens` | `compactMetadata.preTokens`, the context size before compaction, in tokens | integer |
| `claude_code.compaction` | `claude_code.compaction.duration_ms` | `compactMetadata.durationMs`, in milliseconds | integer |
| `claude_code.turn_duration` | `claude_code.turn.duration_ms` | `turn_duration` `durationMs`, in milliseconds | integer |
| `claude_code.turn_duration` | `claude_code.turn.message_count` | `turn_duration` `messageCount` | integer |

`claude_code.turn.duration_ms` is wall-clock turn duration as Claude recorded it. It is not active time. The CLI derives no active time from it. The boundary record's `content`, the preserved segment, and the compact summary user record's content are never read.

Raw measurement semantics are preserved: a missing field is omitted, a zero stays zero, a value of the wrong type or failing validation is omitted. Streamed records that share a `message.id` are all exported.

### Observation identity

- Transcript observations: a UUIDv8 built from SHA-256 over the trusted workspace, user, and repository, the session id, the event name, the source (`main` or the subagent id), an anchor (the record `uuid`, or `offset:<n>` when there is none), and the protobuf encoding of the sanitized attributes, excluding offset and agent id. The same record retransmitted gets the same id. Records at the same offset with different content, streamed revisions, main and subagent records, and records under different repositories, workspaces, or users get different ids. A record with a `uuid` keeps its id when it reappears at another offset.
- Lifecycle observations: a UUIDv7 per hook invocation. They are never retransmitted.

Field validators (`export.rs`): UUID (canonical hyphenated form); token `[A-Za-z0-9_-]{1,128}`; name `[A-Za-z0-9_.:@<>\[\]-]{1,200}`; version: 1 to 64 bytes, a leading ASCII digit, then ASCII alphanumerics, `.`, `-`, or `+`; model: at most 200 bytes and one of the recognized Claude model formats, exported verbatim (never normalized or resolved):
- a Claude Code alias: `default`, `best`, `sonnet`, `opus`, `haiku`, `fable`, `opusplan`, or `sonnet[1m]`, `opus[1m]`, `fable[1m]`, `opusplan[1m]`;
- the collector's synthetic marker `<synthetic>`;
- a Claude model id: `claude-` followed by one or more lowercase ASCII letters, digits, `-`, or `.` (`claude-opus-5-5`, `claude-sonnet-4-5-20250929`), optionally followed by one `@` (Vertex AI, `claude-sonnet-4-5@20250929`) or `:` (Bedrock, `...-v1:0`) and a non-empty ASCII alphanumeric tag;
- that id with a provider qualifier: `anthropic/` (`anthropic/claude-sonnet-4-5`) or the Bedrock prefix `anthropic.`, optionally preceded by one of the cross-region inference prefixes `us.`, `eu.`, `apac.`, `jp.`, `au.`, `us-gov.`, `global.` (`us.anthropic.claude-sonnet-4-5-20250929-v1:0`);
- a Claude model id, plain or qualified, may end with `[1m]`.

The aliases and Bedrock prefixes are those listed by the installed Claude Code binary. Any other value, including other providers' models, arbitrary `provider/model` pairs, relative and absolute paths, URLs, ARNs, Windows paths, and credential-shaped strings such as `sk-ant-...`, is omitted without logging. Every model attribute (`SessionStart` `model`, the `PostModelSwitch` model fields, transcript `message.model` and `requestedModel`, and usage iteration `model`) uses the model validator, and no other attribute does. Whitespace, quotes, backslashes, and other punctuation are rejected everywhere, and `/` is rejected outside model attributes.

## Privacy guarantees

Filtering happens on the client by explicit field extraction. Attribute keys are compile-time constants. The CLI never exports prompt or response content, tool inputs (except the Skill tool's `skill` name), tool results, source code, paths, environment values, credentials, or any other transcript field. This guarantee rests on explicit field allowlisting plus per-field format validation, not on secret detection: the CLI does not scan values for secrets. A free-form field is exported only when its value fits a narrow format. For model attributes that format is a recognized Claude model identifier, so a path or credential reported as a model is dropped. Workspace and user identity come only from the stored credential; they are hashed into observation ids but never exported as attributes. Collection state holds the binding (repository id, workspace id, user id), the invalidation generation (an integer), a millisecond timestamp, and per-source offsets with 64-bit fingerprints of the 64 bytes before each offset. It lives at `<state_root>/sce/claude-telemetry/<session_id>.json` (mode `0600`, directory `0700`), next to `<session_id>.lock`. Session ids must match `[A-Za-z0-9_-]{1,128}`.

## Collection semantics

- **Baseline:** the first authorized hook without valid state, normally `SessionStart`, records `not_before` (now) and a main cursor at the end of the last complete record (a backward scan of at most 1 MiB + 1 bytes), so a baseline never starts inside a record. `SessionEnd` never creates a baseline.
- **Authorization boundary:** a transcript observation is exported only if its `timestamp` parses and is not earlier than `not_before`. Records without a timestamp are never exported. The rule applies to subagent transcripts (read from offset 0), transcripts restarted after truncation or replacement, and history copied into resumed or forked sessions.
- **Binding:** state is bound to repository, workspace, and user. A different binding starts a new baseline.
- **Cursors:** a cursor advances only past complete, newline-terminated records whose observations were in an accepted request, or that produce no observation. A trailing partial record waits for a later hook. If a cursor is beyond the file end, or the 64 bytes before it no longer match its fingerprint (transcript truncated, replaced, rewritten, or `transcript_path` changed), that source restarts at 0. A complete line that is not JSON or exceeds 1 MiB is skipped. An unterminated line already over 1 MiB is passed over in parts, so a huge record cannot stall a source. A source that is missing or fails safe opening keeps its cursor unchanged (see [Transcript sources](#transcript-sources)).
- **Budget per invocation:** 8 MiB of transcript bytes across all sources, 512 records including the lifecycle record, and 1 MiB of request bytes measured exactly from protobuf encoded lengths minus a 1 KiB envelope reserve. One request with a 1 s export budget. Reading stops when any budget runs out, and later sources are not opened. A valid observation that does not fit beside the observations already collected stays before the cursor and is sent first by the next drain hook. An observation that cannot fit even in a request holding only this hook's lifecycle record is skipped, so it can never block the cursor.
- **Failed export:** cursors stay where they were. New baselines and newly discovered subagent sources are kept at their initial offsets. The next drain hook resends the same transcript observations with the same ids. The lifecycle record is lost.
- **Late transcript writes:** Claude often flushes the final records of a turn or subagent after the corresponding hook. They are collected by the next drain hook of the session. The real-session replay test feeds each hook exactly the transcript lengths Claude had written at that point, and every recorded session's usage is fully exported by its last hook with drains limited to drain events.
- **Compaction:** Claude appends the `compact_boundary` record and the compact summary to the transcript. It does not truncate the transcript. Compaction never resets the checkpoint or `not_before`. `PostCompact` drains like `Stop`, so pending usage and the boundary observation are exported once, and later drains continue from the advanced cursor. If Claude has not yet flushed the boundary or summary record when `PostCompact` runs, or that export fails, the compaction observations appear in a later drain instead of right after `PostCompact`. If a transcript is truncated anyway, the cursor rule above restarts it at offset 0, and `not_before` filters the older records.
- **Subagents:** tracked sources are discovered from the filesystem at drain hooks, not registered from hook payloads. See below.

## Transcript sources

Every transcript read, the drain read of each source and the backward scan that places a baseline, opens the file through `open_regular` (`transcript.rs`). Discovery's metadata check is not trusted at read time, because a tracked file can be replaced afterwards.

- On Unix the file is opened with `O_NOFOLLOW | O_NONBLOCK`. A symlink at the final path component fails to open, and opening a FIFO never waits for a writer.
- The type is then checked with `fstat` on the opened handle, not on the path, so there is no check-then-open race. Anything other than a regular file (directory, FIFO, socket, character or block device) is closed without reading.
- A missing or rejected source is skipped for this hook. Its cursor is left exactly as it was: not advanced, not reset, and no read budget is consumed. Other sources are still read.
- When a valid regular file reappears at the path, the next drain reads it from the kept cursor under the usual fingerprint rule: the same content continues where it stopped, and different content restarts at offset 0 under the `not_before` filter.
- A baseline whose main transcript fails safe opening starts at offset 0, and `not_before` still filters earlier records.
- Platform limits: `O_NOFOLLOW` only covers the final component. Symlinked parent directories, for example a symlinked home or Claude projects directory, are still followed. On non-Unix platforms there are no no-follow or non-blocking flags: the open follows symlinks, and only the type check on the opened handle applies.

## Subagent discovery

The checkpoint tracks transcript sources, not agent identities observed in lifecycle events. Claude creates internal agents (prompt suggestions, compaction, and others) that report an `agent_id` but may never write a transcript, so payload-driven registration would let them exhaust capacity. Their lifecycle observations are still exported.

- **Where:** at every drain hook, `discover` (`hook.rs`) lists `<project>/<session-id>/subagents/`, resolved by `claude_subagents_dir` in `claude_model_resolver.rs`, the same helper behind `claude_subagent_transcript_path`. A subagent `transcript_path` from another session resolves to no directory. Nested subagents write to the same directory and are discovered without their own hooks.
- **What:** only regular files (symlinks, directories, FIFOs rejected without following links) named `agent-<agent-id>.jsonl`, parsed by `claude_subagent_id`, whose id is a valid token. Metadata files (`agent-<id>.meta.json`), malformed names, and unrelated files are ignored.
- **Initial cursor:** `Cursor::default()`, so the source is read from offset 0 under the `not_before` filter. Discovery never bypasses authorization or exports records before the applicable baseline.
- **Historical transcripts:** a file whose modification time is more than 2 s before `not_before` cannot hold eligible records and is skipped without consuming capacity. It is rediscovered once Claude appends to it.
- **Late creation:** a transcript Claude creates or flushes after its `SubagentStart` or `SubagentStop` hook is found by the next drain of the session, with no further agent-specific hook.
- **Pruning:** a tracked source with a default cursor whose transcript is absent or not a regular file is dropped, which reclaims capacity held by phantom agents in checkpoints written by earlier versions. Sources with cursor progress are kept even while their transcript is unavailable or invalid. Discovery only decides which sources are tracked; every read still goes through safe opening.
- **Limits:** these are intentional best-effort collection limits, not defects to be worked around:
  - At most 4,096 directory entries (`MAX_DISCOVERY_ENTRIES`) are inspected per discovery pass. Every entry counts, including metadata and unrelated files. There is no pagination: each pass reads the directory from the start, in the filesystem's listing order, so in a directory that stays oversized, eligible transcripts beyond the scan limit can stay hidden permanently.
  - At most 128 subagent transcript sources (`MAX_SUBAGENTS`) are tracked per session. Tracked sources are never evicted before `SessionEnd`, so a session with more than 128 subagent transcripts does not export the rest.
  - Exceeding either limit produces a sanitized `warn` diagnostic (`sce.claude_telemetry.subagents_untracked`) with only the untracked count and whether the scan was truncated, never ids or paths.

## Delivery is best effort

Delivery is neither exactly once nor guaranteed at least once. Retransmission is opportunistic and the backend must deduplicate on `sce.observation.id`.

- Lifecycle delivery is best effort without retransmission: a lifecycle record is sent at most once, and lost when its export fails, times out, or is cancelled by an invalidation.
- Records Claude writes after the session's last hook (normally `SessionEnd`) are not collected.
- A failed final export loses the remaining observations.
- State and lock files of sessions that never send `SessionEnd`, or whose `SessionEnd` could not get the lock, stay on disk. There is no garbage collection.
- Consent is evaluated per hook. Records written while consent was off are collected later only if no hook detected the denial and the timestamps are after `not_before`. A detected denial, contended or not, invalidates the checkpoint (see the limitation under [Locking and invalidation](#locking-and-invalidation)).
- A hook that cannot get the session lock within 100 ms sends only its lifecycle record, and only with a valid checkpoint of the current generation and binding. It sends nothing in a session without a baseline. Its transcript records wait for the next drain that gets the lock. A contended hook that is denied still invalidates the checkpoint. A contended `SessionEnd` loses the final drain (see [Contended hooks](#contended-hooks)).
- Hook duration is not bounded by the lock and export timeouts alone (see [Timeouts](#timeouts)). A `SessionEnd` that Claude kills loses its final drain.
- A transcript rewritten in place without stable record `uuid`s changes the offset anchors, so the restarted source can export the same records again under new observation ids.
- A source that is a symlink, FIFO, directory, or other non-regular file is not read while it stays that way. A main transcript that is itself a symlink is therefore never collected (symlinked parent directories are followed on Unix).
- If a source is rewritten so that the 64 bytes before the cursor are unchanged, records before the cursor in the new content are not read.
- Model ids outside the recognized Claude formats (for example Bedrock ARNs, custom or gateway model names, and other providers' models) are not exported.
- A transcript that keeps filling the budget can delay subagent sources until it catches up.
- Subagent transcripts beyond the 128-source limit, or beyond the first 4,096 entries of the subagents directory in its listing order, are not collected. Each affected drain logs a count-only warning.
- A subagent transcript whose clock-reported modification time lags its record timestamps by more than 2 s can be skipped until its next write.

## Omitted fields

- `message.usage.cache_ttl` is not exported, because its type and units are undocumented.
- `message.usage.fallback_credit` is not exported, because its meaning is undocumented.
- `estimated_cache_write_usd`, `pricing`, and `cost-state` records are never exported. The CLI has no price table, cost estimate, or currency.
- Provider identity is not exported, because no reliable source exists.
- `permissionDecision.reasonCode`, `ruleSource`, `grantScope`, and `mcp_server` are not exported.
- `seconds_since_last_response` and `context_tokens` are documented hook fields that no real capture has verified yet. A fractional value is omitted.

## Test evidence

`cli/src/services/hooks/claude_telemetry/tests.rs` drives `observe_hook` against a loopback OTLP receiver (no production endpoint) and covers drain-only reading, identity attributes and headers, invalidation under the kept lock (inode unchanged), a denial racing the first checkpoint (it waits for the lock, then prevents the checkpoint from being saved), a contended denial during checkpoint creation and during an in-flight drain export (the checkpoint is invalidated, and after authorization is restored only records written afterward are collected), an invalidation after authorization and checkpoint load but before export (made deterministic by a test logger that records the invalidation when a truncated discovery scan emits its diagnostic, so no pause in file I/O is needed; nothing from the batch, main or subagent, is sent, the checkpoint cannot be restored, and the next authorized hook starts a new baseline), a denial during an authorization (that hook's checkpoint is invalidated), a denial during an in-flight lifecycle export (the state file is not touched while the lock is held), no lock file created by an invalidation of an unseen session, `SessionEnd` waiting for the lock, rebinding by drain and lifecycle-only hooks, missing-versus-zero and 64-bit token values, observation identity across rereads, streamed records, replaced records, and other bindings, partial and malformed records, transcript replacement and truncation, baselines at a partial record, replay of the eight real Claude 2.1.329 sessions with correlation checks (subagents, skills, tool results, prompts, interrupts), failed, partially rejected, and stalled exports, request byte and record limits with an oversized observation, an observation that fits a request but not beside the lifecycle record, concurrent hooks, a held lock leaving transcript records pending while lifecycle observations are kept, and `SessionEnd`. The `contention` group covers 8 and 16 concurrent lifecycle hooks each exported once, a slow lifecycle export not blocking other lifecycle exports, a stalled drain not preventing authorized lifecycle exports, concurrent drains keeping cursor progress, a failed lifecycle export leaving cursors unchanged, a contended `SessionEnd` exporting its lifecycle and keeping state, denials under the lock and contended denials cancelling prepared lifecycle exports, invalidation during authorization and after preparation preventing transmission, rebinding cancelling prepared exports, the fallback refusing an incompatible binding and failing closed without a valid checkpoint, and checkpoints of earlier generations never being loaded. The `transcript_sources` group (Unix) replaces a tracked subagent transcript with a symlink to a file holding extra records, a FIFO, and a directory. For each, the hook finishes within a 5 s deadline (the FIFO case runs on a guarded thread that opens a writer to release a blocked reader if the deadline passes), the replaced source's cursor is unchanged, the main transcript and another subagent are still collected, and after the regular file is restored the next drain resumes from the kept cursor without re-exporting records. It also calls `read_source` on a symlink, a FIFO, a directory, and `/dev/null`, and checks that each is rejected with no records and no budget consumed. Both tests were confirmed to fail when `read_source` used a plain `File::open`. The `session_lifecycle` group covers `SessionStart` baselines for missing, resumed, and forked transcripts, a byte-identical checkpoint on a repeated `SessionStart`, no files for an unauthorized `SessionStart`, `SessionEnd` draining from the baseline, `SessionEnd` without a transcript path, and event-scoped lifecycle fields. The `claude_version` group covers accepted, missing, and rejected record versions. The `permission` group covers lifecycle permission mode, prompt id, and effort, the `PermissionDenied` allowlist, and the user-record permission fields. The `model_switch` group covers `model_field`, `PostModelSwitch` attributes, and served versus requested model on model usage. The `compaction` group covers the compaction triggers, `PostCompact` draining pending usage and the boundary exactly once, cursors after an appended and a truncated transcript, the boundary attributes, and the raw compact-summary flags on the verified fixture's summary record (true, false, missing, and malformed). The `turn_duration` group covers raw turn duration values and a single drain after the baseline. The `pricing_metadata` group covers the usage metadata, the per-iteration cache-creation split, the session context attributes, and a check that existing token and cache attributes match the raw records of every fixture. The `privacy` group is the single privacy check. It decodes every request body and rejects any attribute key, at any depth, whose leaf matches the prohibited-field list (content, paths, commands, tool inputs and responses, credentials, raw error text, permission explanations, compaction instructions and summaries, `estimated_cache_write_usd`, `pricing`). The match is exact, so identifiers such as `claude_code.prompt.id` pass. It also checks exported string values and headers for sentinels and paths, allows only the known checkpoint keys, and requires every prohibited text field in every fixture to be absent or to hold the scrub placeholder (`scrubbed` or `[scrubbed]`), with tool inputs limited to `skill`. Its sentinel tests cover prompts, tool inputs and results, paths, `StopFailure` `error_details` and `last_assistant_message`, `PermissionDenied` `reason`, `permission_suggestions`, and `tool_input`, and `custom_instructions`, `compact_summary`, boundary `content`, and compact summary content. The `regressions` group covers concurrent `SessionStart`, `PreCompact`, `PostCompact`, and drain hooks on one session (each observation exported once), wrong-typed values for every new lifecycle and transcript field, unauthorized sessions for every new event, stable ids for retransmitted enriched observations, the request byte and record limits with enriched and large observations, and lock plus export fitting within the `SessionEnd` hook timeout. The `subagent_discovery` group covers 256 phantom agents followed by a real subagent (every record exported, lifecycle observations kept), a transcript created after `SubagentStop`, several transcripts with independent cursors across repeated drains and later appends, nested subagents without their own hooks, a failed export retransmitting newly discovered records under the same ids, resumed and forked sessions with historical and stale-modified transcripts, restored authorization and rebinding, invalid directory entries (unrelated and metadata files, malformed and over-long names, a directory, a FIFO, a symlink, another session), recovery of phantom capacity in an existing checkpoint without losing cursor progress, more than 128 real transcripts, and a directory with more than 4096 entries.

`claude_mutation_scope::lifecycle::tests::hook_outputs_and_seam_effects_do_not_depend_on_telemetry` drives every event in `OBSERVED_EVENTS` (and asserts that the payload list covers all of them, `PermissionDenied`, `PostToolUseFailure`, `SubagentStart`, `SubagentStop`, and `StopFailure` included) and checks that hook outputs and seam effects are identical with telemetry off, exporting, unauthorized, rejected, unreachable, and rebinding on every hook.

The real fixtures were scrubbed of record `uuid`, `parentUuid`, and `agentId` fields, so uuid-anchored identity is covered by synthetic records only. No live Claude session was run against a local receiver: the endpoint is pinned and authorization needs an enrolled credential. Full CLI invocations were measured only at an earlier revision, without a credential and without network (see [Timeouts](#timeouts)). Real credential resolution, TLS, and the real receiver were not measured, and no isolated real session has checked the documented hook fields.

## Attribution

The synthetic fixtures `fixtures/*.jsonl` are derived from <https://github.com/dash0hq/dash0-agent-plugin> at commit `093fb794a98a04f935eb91d7865aac959cc35eb0` (Apache-2.0). `fixtures/LICENSE` and `fixtures/NOTICE.md` carry the attribution. Free-text values in every fixture hold the `scrubbed` placeholder. `fixtures/verified/compaction.jsonl` is not derived from that source. It reproduces scrubbed record shapes from local Claude Code 2.1.309 transcripts, as `fixtures/verified/NOTES.md` describes.

## Related context

- [Claude telemetry backend requirements](claude-telemetry-backend-requirements.md)
- [Claude mutation-scope integration](claude-mutation-scope-integration.md): the hook command that calls `observe_hook`.
- [CLI observability contract](../sce/cli-observability-contract.md): the pinned managed endpoints.
- [Telemetry credential](../sce/telemetry-credential.md): the repository-bound credential.
