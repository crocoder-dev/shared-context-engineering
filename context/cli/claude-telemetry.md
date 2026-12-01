# Claude telemetry collection

The SCE CLI collects observations from Claude Code hook payloads and transcripts and exports them as OTLP log records. The backend reconstructs telemetry from them, and the warehouse aggregates it. The CLI does no pricing, cost estimation, token aggregation, deduplication, turn or trace reconstruction, or active-time calculation.

## Breaking change (beta)

Earlier SCE versions configured Claude Code's native OpenTelemetry export (`env` block plus `otelHeadersHelper = "sce auth telemetry-headers"`). That integration is gone, along with the helper command and any migration, cleanup, doctor, or preflight support for it. Start from clean Claude settings: remove the old SCE `env` OTEL entries and `otelHeadersHelper` from user-level Claude `settings.json` if present, then rerun `sce setup`. Existing warehouse metrics and dashboards that read native `claude_code.*` metrics stop receiving data; see [backend requirements](claude-telemetry-backend-requirements.md#rollout-dependency).

## Module

`cli/src/services/hooks/claude_telemetry/`:

| File | Owns |
|---|---|
| `hook.rs` | Payload parsing, the lifecycle observation, the per-hook flow (`observe`) and the locked transcript drain (`drain`), subagent discovery, the `Collector`, and the fail-open `observe_hook` entry point |
| `transcript.rs` | Safe opening and bounded reading of appended transcript records into observations, cursors, and baselines |
| `checkpoint.rs` | Per-session collection state, its advisory lock (the only writer of the checkpoint), lock-free revocation, and atomic replace |
| `export.rs` | Field validators, deterministic observation ids, OTLP record building, and the single OTLP/HTTP protobuf request |
| `error.rs` | Typed errors |

`sce hooks claude-mutation-scope` calls `observe_hook` after the mutation-scope decision and its output are fixed. `observe_hook` returns nothing and logs failures at debug level through the existing logger, so telemetry never changes the hook result. The generated Claude settings register the same command for `SessionStart` and `PostModelSwitch` (each as a separate matcher group beside `sce hooks claude-model-state`) and for `SubagentStart`, `PreCompact`, and `PostCompact`, in addition to the events the mutation-scope hook already receives.

## Per-hook flow

Observed events: `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionDenied`, `PostModelSwitch`, `PreCompact`, `PostCompact`, `SubagentStart`, `SubagentStop`, `Stop`, `StopFailure`, `SessionEnd`. Others (`WorktreeRemove`) are ignored.

Every hook resolves the `CLAUDE_PROJECT_DIR` Git root (identity never comes from the event `cwd` or any payload field), authorizes once, builds one lifecycle observation from allowlisted payload fields, and exports it. Authorization uses existing services: `resolve_observability_runtime_config` (no validation errors, telemetry enabled), `repository_id_for`, `authorized_repository_credential_with` with `load_repository_telemetry_credential` under `CREDENTIAL_LOOKUP_DEADLINE`, then `select_mode` for expiry. A denied hook sends nothing and revokes the checkpoint (see [Locking and revocation](#locking-and-revocation)). What else a hook does depends on whether it updates the checkpoint.

**Lifecycle hooks** (`PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PermissionDenied`, `PostModelSwitch`, `PreCompact`, `SubagentStart`, and `SessionStart` or a drain event without a transcript path) never take the session lock, never read transcripts, and never create or advance a checkpoint. After authorizing, they read the binding of an existing checkpoint without the lock; if it differs from the authorized binding, they revoke the checkpoint. They then export their lifecycle record alone. They create no files, and a session without a checkpoint does not prevent their export.

**Checkpoint hooks** (`SessionStart` and the drain events `UserPromptSubmit`, `PostCompact`, `SubagentStop`, `Stop`, `StopFailure` with a transcript path, and `SessionEnd`) do this:

1. Take the session lock (`LOCK_TIMEOUT`, 100 ms). Taking it applies any pending revocation. If no lock file exists yet, the hook first authorizes without the lock, so a session without consent never gets files, and authorizes again under the lock. If the lock cannot be taken, the hook behaves as a lifecycle hook: it authorizes, checks the binding, and exports only its lifecycle record. Its transcript records stay pending for the next drain that gets the lock.
2. Authorize under the lock. A denial removes the checkpoint under the lock.
3. Load the checkpoint. One whose binding differs from the authorized binding, or that was written by an earlier version, is treated as absent.
4. `SessionStart` saves a baseline if there is no checkpoint and keeps an existing one unchanged, so its pending records stay pending. It never reads transcript records. It releases the lock, then exports its lifecycle record.
5. `SessionEnd` without a checkpoint or without a transcript path removes the state file, releases the lock, and exports its lifecycle record.
6. A drain (and `SessionEnd` with a checkpoint) starts from the checkpoint or a new baseline, discovers subagent transcripts (see [Subagent discovery](#subagent-discovery)), then reads new complete records from the main transcript and every tracked subagent transcript within the invocation budget. Each source is opened safely (see [Transcript sources](#transcript-sources)).
7. Immediately before sending, the drain checks for a revocation recorded while it held the lock. If there is one, it removes the state file and sends nothing, not even its lifecycle record.
8. It sends its lifecycle record and the transcript observations in one OTLP/HTTP protobuf request to the pinned managed logs endpoint, while still holding the lock.
9. On full acceptance it saves the advanced cursors, otherwise the cursors it started from. `SessionEnd` removes the state file instead. Then it releases the lock.

Each hook exports its lifecycle record exactly once: in its drain request, or alone. Drain events are where Claude finishes writing a unit of work. Tool hooks fire mid-turn, and any records they could have read are read by the next `Stop`, `SubagentStop`, or `UserPromptSubmit` anyway.

## Locking and revocation

- The holder of `<session_id>.lock` (`File::try_lock`, 10 ms polling) is the only process that writes or removes the checkpoint. The lock file is never unlinked, so all processes of a session contend on the same inode.
- A drain holds the lock from authorization through discovery, reading, export, and checkpoint save or removal. Two drains of one session never read or advance cursors concurrently. Lifecycle exports hold no lock, so several of them can be in flight beside at most one locked drain.
- A checkpoint is created or advanced only by a hook whose authorization started after it took the lock. A revocation recorded before that is applied when the lock is taken; one recorded while the lock is held cancels the holder's transcript export.
- Revocation: a denied hook, or a hook that detects a rebinding without the lock, creates an empty marker file `<session_id>.revoked` and then tries the lock without waiting. If it gets the lock, taking it applies the revocation at once. If another hook holds the lock, the marker stays: that holder sends nothing before its next export check, and the next hook that takes the lock removes the marker and then the state file, in that order, so a revocation that lands in between is kept. The marker carries no data. A session without a lock file has no checkpoint, so its revocation creates no files. A denied hook never waits for the lock.
- Consequently, records written after a detected denial or rebinding and before the next authorization that starts under the lock are never exported, even when the hook that detected it could not take the lock.
- A rebinding detected under the lock is handled by starting a new baseline for the authorized binding; it needs no second authorization.
- Limitation: authorization is a point-in-time check in each hook process, and a revocation is a file write after a denied authorization returns. A revocation that lands after a drain's export check cannot cancel that request; the drain still saves its cursors, and the next hook that takes the lock discards them. A lifecycle export depends only on its own hook's authorization, so a revocation detected by another hook concurrently does not cancel it. This is intentional (see [Authorization semantics](#authorization-semantics)). There is no atomicity between authorization and network transmission, and none is attempted. If a `SessionStart` saves a baseline while a revocation is pending, the next lock holder discards it, and that session's first baseline moves to that later hook.

A contended `SessionEnd` exports only its lifecycle record and does not remove the state file. Records not yet drained when it fires are collected only if a later hook of the same session runs, which normally does not happen, so they are lost. The state, lock, and marker files stay on disk (there is no garbage collection).

## Authorization semantics

- **Point in time, per hook.** Each hook process resolves policy, repository identity, and the repository-bound credential, and acts on that result. A checkpoint hook that creates the first lock file resolves twice, once before and once under the lock. No authorization state, lease, or generation is shared between hook processes.
- **Lifecycle exports are stateless and best effort.** A lifecycle record describes only the hook that produced it, is authorized only by that hook's own resolution, and is never retransmitted. It is not transactionally consistent with checkpoint revocation. A revocation recorded by another hook after this hook authorized does not cancel its export, even if the cause (telemetry disabled, logout, rebinding) already holds when the request is sent. Lifecycle exports do not check the `.revoked` marker and do not re-resolve authorization. Worst case: each hook in flight at the moment of revocation sends one lifecycle record, with the binding and bearer that were valid when it resolved.
- **The `.revoked` marker protects transcript checkpoints.** A checkpoint carries authorization forward in time: transcript records written now are exported by a later hook. Without revocation, a later authorized drain could export records written while consent was off or under a previous binding. The marker makes a detected denial or rebinding discard that state, so no drain exports historical records across it (see [Locking and revocation](#locking-and-revocation)).
- **Why the asymmetry.** A stale lifecycle export discloses the metadata of one action that happened while its hook was authorized. A stale checkpoint could disclose an unbounded backlog of transcript records written after consent was withdrawn. Rechecking before each lifecycle send was tried and dropped. The marker cannot carry the signal: an uncontended revoker removes its own marker at once, and every lock holder removes a pending one. So the recheck needed a second authorization, which has the same race, and only narrowed the window.
- **Backend enforcement is the real isolation boundary.** It was read from `control-plane` at `0ff799e2` (repository docs, collector config, and `otel/openbaoauth`), not from a deployed system:
  - Enforced: every public OTLP request is authenticated by an OpenBao token lookup, with no lookup cache, so an expired or server-revoked telemetry token is rejected per request. The workspace comes from the token, overwrites any client-supplied workspace attribute, and selects the destination dataset and S3 prefix, so a client cannot write into another workspace.
  - Not enforced: local consent changes do not reach the backend. Disabling telemetry in config, or `sce auth logout`, deletes or ignores the local credential but does not revoke the token, which stays valid until its 90-day TTL expires. `sce.repository.id` is asserted by the client, and user attribution is not taken from the token. Repository-level and consent-level isolation are therefore enforced only by the client, best effort, and subject to the race above.
  - Not verified: production deployment, Dash0 handling, and whether any server-side token revocation path exists or is used on logout.

## Timeouts

Architectural limits:

- `LOCK_TIMEOUT` (`checkpoint.rs`): 100 ms wait for the session lock by a checkpoint hook. Lifecycle hooks and revocations never wait for it.
- `EXPORT_BUDGET` (`export.rs`): 1 s per OTLP request, locked or not. A slower export fails.
- `CREDENTIAL_LOOKUP_DEADLINE` (`managed_telemetry.rs`): 2 s for credential lookup in each authorization.
- A test requires `LOCK_TIMEOUT + EXPORT_BUDGET` plus a 250 ms margin to fit within Claude's default 1.5 s `SessionEnd` hook timeout.

The sum is not a bound on hook duration. A hook also spends time on process startup, repository and config resolution, mutation-scope work, and authorization. Credential lookup alone may take longer than the `SessionEnd` timeout. The first checkpoint hook of a session authorizes twice, and a contended hook authorizes after its 100 ms lock wait. A drain holds the lock through its authorization and stalled export, during which other checkpoint hooks of the session send only their lifecycle record. If Claude kills a slow `SessionEnd`, its final drain and state removal are lost.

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

Filtering happens on the client by explicit field extraction. Attribute keys are compile-time constants. The CLI never exports prompt or response content, tool inputs (except the Skill tool's `skill` name), tool results, source code, paths, environment values, credentials, or any other transcript field. This guarantee rests on explicit field allowlisting plus per-field format validation, not on secret detection: the CLI does not scan values for secrets. A free-form field is exported only when its value fits a narrow format. For model attributes that format is a recognized Claude model identifier, so a path or credential reported as a model is dropped. Workspace and user identity come only from the stored credential; they are hashed into observation ids but never exported as attributes. Collection state holds the binding (repository id, workspace id, user id), a millisecond timestamp, and per-source offsets with 64-bit fingerprints of the 64 bytes before each offset. It lives at `<state_root>/sce/claude-telemetry/<session_id>.json` (mode `0600`, directory `0700`), next to `<session_id>.lock` and, while a revocation is pending, an empty `<session_id>.revoked`. Session ids must match `[A-Za-z0-9_-]{1,128}`.

## Collection semantics

- **Baseline:** the first `SessionStart` or drain hook without valid state that holds the lock, normally `SessionStart`, records `not_before` (now) and a main cursor at the end of the last complete record (a backward scan of at most 1 MiB + 1 bytes), so a baseline never starts inside a record. `SessionEnd` never creates a baseline.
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

- Lifecycle delivery is best effort without retransmission: a lifecycle record is sent at most once, and lost when its export fails or times out. A drain's lifecycle record is also lost when a revocation cancels the drain.
- Records Claude writes after the session's last hook (normally `SessionEnd`) are not collected.
- A failed final export loses the remaining observations.
- State and lock files of sessions that never send `SessionEnd`, or whose `SessionEnd` could not get the lock, stay on disk. There is no garbage collection.
- Consent is evaluated per hook. Records written while consent was off are collected later only if no hook detected the denial and the timestamps are after `not_before`. A detected denial or rebinding, contended or not, revokes the checkpoint (see the limitation under [Locking and revocation](#locking-and-revocation)).
- A checkpoint hook that cannot get the session lock within 100 ms sends only its lifecycle record. Its transcript records wait for the next drain that gets the lock. A contended hook that is denied still revokes the checkpoint. A contended `SessionEnd` loses the final drain (see [Locking and revocation](#locking-and-revocation)).
- Only `SessionStart` and drain events create a baseline. When a checkpoint is revoked mid-turn and authorization returns, the next drain starts the new baseline, so records written in that turn before it are not collected.
- Checkpoints written by versions that stored an invalidation generation are not loaded. The first checkpoint hook after an upgrade starts a new baseline, so records pending at the upgrade are not collected.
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

`cli/src/services/hooks/claude_telemetry/tests.rs` drives `observe_hook` against a loopback OTLP receiver (no production endpoint) and covers drain-only reading, identity attributes and headers, revocation under the kept lock (inode unchanged), a denial racing the first checkpoint (it does not wait for the lock, cancels the holder's export, and the holder that applies it owns the checkpoint again), a contended denial during checkpoint creation and during an in-flight drain export (the next lock holder never loads the checkpoint, and after authorization is restored only records written afterward are collected), a revocation after authorization and checkpoint load but before export (made deterministic by a test logger that revokes when a truncated discovery scan emits its diagnostic, so no pause in file I/O is needed; nothing from the batch, main or subagent, is sent, the checkpoint is removed, and the next authorized hook starts a new baseline), a denial during an authorization (that hook's export is cancelled), a denial during an in-flight lifecycle export (it does not wait and removes the checkpoint), no files created by a revocation of an unseen session, `SessionEnd` waiting for the lock, rebinding by drain and lifecycle hooks, missing-versus-zero and 64-bit token values, observation identity across rereads, streamed records, replaced records, and other bindings, partial and malformed records, transcript replacement and truncation, baselines at a partial record, replay of the eight real Claude 2.1.329 sessions with correlation checks (subagents, skills, tool results, prompts, interrupts), failed, partially rejected, and stalled exports, request byte and record limits with an oversized observation, an observation that fits a request but not beside the lifecycle record, concurrent hooks, a held lock leaving transcript records pending while lifecycle observations are kept, and `SessionEnd`. The `contention` group covers 8 and 16 concurrent lifecycle hooks each exported once, a slow lifecycle export not blocking other lifecycle exports, a stalled drain not preventing authorized lifecycle exports, concurrent drains keeping cursor progress, a failed lifecycle export leaving cursors unchanged, a contended `SessionEnd` exporting its lifecycle and keeping state, a revocation during a drain's authorization cancelling its export, a rebinding replacing the checkpoint with a single authorization, a contended rebinding exporting its lifecycle under the new binding while leaving the checkpoint to the lock holder, which discards it, lifecycle hooks exporting without a checkpoint and creating no files, a contended denial never letting records written meanwhile be exported after restoration, and a checkpoint written by an earlier version (with a `generation` field) being replaced by a baseline without replaying its pending records. The `transcript_sources` group (Unix) replaces a tracked subagent transcript with a symlink to a file holding extra records, a FIFO, and a directory. For each, the hook finishes within a 5 s deadline (the FIFO case runs on a guarded thread that opens a writer to release a blocked reader if the deadline passes), the replaced source's cursor is unchanged, the main transcript and another subagent are still collected, and after the regular file is restored the next drain resumes from the kept cursor without re-exporting records. It also calls `read_source` on a symlink, a FIFO, a directory, and `/dev/null`, and checks that each is rejected with no records and no budget consumed. Both tests were confirmed to fail when `read_source` used a plain `File::open`. The `session_lifecycle` group covers `SessionStart` baselines for missing, resumed, and forked transcripts, a byte-identical checkpoint on a repeated `SessionStart`, no files for an unauthorized `SessionStart`, `SessionEnd` draining from the baseline, `SessionEnd` without a transcript path, and event-scoped lifecycle fields. The `claude_version` group covers accepted, missing, and rejected record versions. The `permission` group covers lifecycle permission mode, prompt id, and effort, the `PermissionDenied` allowlist, and the user-record permission fields. The `model_switch` group covers `model_field`, `PostModelSwitch` attributes, and served versus requested model on model usage. The `compaction` group covers the compaction triggers, `PostCompact` draining pending usage and the boundary exactly once, cursors after an appended and a truncated transcript, the boundary attributes, and the raw compact-summary flags on the verified fixture's summary record (true, false, missing, and malformed). The `turn_duration` group covers raw turn duration values and a single drain after the baseline. The `pricing_metadata` group covers the usage metadata, the per-iteration cache-creation split, the session context attributes, and a check that existing token and cache attributes match the raw records of every fixture. The `privacy` group is the single privacy check. It decodes every request body and rejects any attribute key, at any depth, whose leaf matches the prohibited-field list (content, paths, commands, tool inputs and responses, credentials, raw error text, permission explanations, compaction instructions and summaries, `estimated_cache_write_usd`, `pricing`). The match is exact, so identifiers such as `claude_code.prompt.id` pass. It also checks exported string values and headers for sentinels and paths, allows only the known checkpoint keys, and requires every prohibited text field in every fixture to be absent or to hold the scrub placeholder (`scrubbed` or `[scrubbed]`), with tool inputs limited to `skill`. Its sentinel tests cover prompts, tool inputs and results, paths, `StopFailure` `error_details` and `last_assistant_message`, `PermissionDenied` `reason`, `permission_suggestions`, and `tool_input`, and `custom_instructions`, `compact_summary`, boundary `content`, and compact summary content. The `regressions` group covers concurrent `SessionStart`, `PreCompact`, `PostCompact`, and drain hooks on one session (each observation exported once), wrong-typed values for every new lifecycle and transcript field, unauthorized sessions for every new event, stable ids for retransmitted enriched observations, the request byte and record limits with enriched and large observations, and lock plus export fitting within the `SessionEnd` hook timeout. The `subagent_discovery` group covers 256 phantom agents followed by a real subagent (every record exported, lifecycle observations kept), a transcript created after `SubagentStop`, several transcripts with independent cursors across repeated drains and later appends, nested subagents without their own hooks, a failed export retransmitting newly discovered records under the same ids, resumed and forked sessions with historical and stale-modified transcripts, restored authorization and rebinding, invalid directory entries (unrelated and metadata files, malformed and over-long names, a directory, a FIFO, a symlink, another session), recovery of phantom capacity in an existing checkpoint without losing cursor progress, more than 128 real transcripts, and a directory with more than 4096 entries.

`claude_mutation_scope::lifecycle::tests::hook_outputs_and_seam_effects_do_not_depend_on_telemetry` drives every event in `OBSERVED_EVENTS` (and asserts that the payload list covers all of them, `PermissionDenied`, `PostToolUseFailure`, `SubagentStart`, `SubagentStop`, and `StopFailure` included) and checks that hook outputs and seam effects are identical with telemetry off, exporting, unauthorized, rejected, unreachable, and rebinding on every hook.

The real fixtures were scrubbed of record `uuid`, `parentUuid`, and `agentId` fields, so uuid-anchored identity is covered by synthetic records only. No live Claude session was run against a local receiver: the endpoint is pinned and authorization needs an enrolled credential. Full CLI invocations were measured only at an earlier revision, without a credential and without network (see [Timeouts](#timeouts)). Real credential resolution, TLS, and the real receiver were not measured, and no isolated real session has checked the documented hook fields.

## Attribution

The synthetic fixtures `fixtures/*.jsonl` are derived from <https://github.com/dash0hq/dash0-agent-plugin> at commit `093fb794a98a04f935eb91d7865aac959cc35eb0` (Apache-2.0). `fixtures/LICENSE` and `fixtures/NOTICE.md` carry the attribution. Free-text values in every fixture hold the `scrubbed` placeholder. `fixtures/verified/compaction.jsonl` is not derived from that source. It reproduces scrubbed record shapes from local Claude Code 2.1.309 transcripts, as `fixtures/verified/NOTES.md` describes.

## Related context

- [Claude telemetry backend requirements](claude-telemetry-backend-requirements.md)
- [Claude mutation-scope integration](claude-mutation-scope-integration.md): the hook command that calls `observe_hook`.
- [CLI observability contract](../sce/cli-observability-contract.md): the pinned managed endpoints.
- [Telemetry credential](../sce/telemetry-credential.md): the repository-bound credential.
