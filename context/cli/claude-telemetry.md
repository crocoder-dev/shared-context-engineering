# Claude telemetry collection

The SCE CLI collects observations from Claude Code hook payloads and transcripts and exports them as OTLP log records. The backend interprets them, and the warehouse aggregates them. The CLI does no pricing, cost estimation, token aggregation, deduplication, turn reconstruction, span building, or active-time calculation.

## Breaking change (beta)

Earlier SCE versions configured Claude Code's native OpenTelemetry export (`env` block plus `otelHeadersHelper = "sce auth telemetry-headers"`). That integration is gone, along with the helper command and any migration, cleanup, doctor, or preflight support for it. Start from clean Claude settings: remove the old SCE `env` OTEL entries and `otelHeadersHelper` from user-level Claude `settings.json` if present, then rerun `sce setup`.

## Module

`cli/src/services/hooks/claude_telemetry/`:

| File | Owns |
|---|---|
| `hook.rs` | Payload parsing, the lifecycle observation, the authorization gate, the `Collector`, and the fail-open `observe_hook` entry point |
| `transcript.rs` | Bounded reading of appended transcript records into model usage observations |
| `checkpoint.rs` | Per-session collection state, its lock, and atomic replace |
| `export.rs` | The `Observation` type, the identifier allowlist, and one OTLP logs request per hook |
| `error.rs` | Typed errors |

`sce hooks claude-mutation-scope` calls `observe_hook` after the mutation-scope decision and its output are fixed. `observe_hook` returns nothing and logs failures at debug level through the existing logger, so telemetry never changes the hook result. The generated Claude settings register the same command for `SubagentStart`, in addition to the events the mutation-scope hook already receives.

## Client responsibilities

For each observed hook (`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `SubagentStart`, `SubagentStop`, `Stop`, `StopFailure`, `SessionEnd`), the CLI:

1. Resolves the `CLAUDE_PROJECT_DIR` Git root. Identity never comes from the event `cwd`.
2. Authorizes with existing services: `resolve_observability_runtime_config` (no validation errors, telemetry enabled), `repository_id_for`, and `authorized_repository_credential_with` with `load_repository_telemetry_credential` under `CREDENTIAL_LOOKUP_DEADLINE`, then `select_mode` for expiry. Any failure deletes the session's collection state and sends nothing.
3. Builds one lifecycle observation from allowlisted payload fields.
4. Under the session lock, reads new complete records from the main transcript and from every subagent transcript seen in this session, and turns each assistant record that carries `message.usage` into one model usage observation.
5. Sends all observations of the invocation in one OTLP logs request to the pinned managed logs endpoint.
6. Advances the checkpoints only when the collector accepted the request.

Other events (`PermissionDenied`, `WorktreeRemove`, `SessionStart`) are ignored.

## Observation contract

Transport: OTLP/HTTP protobuf logs to `MANAGED_OTLP_LOGS_ENDPOINT` (`https://otel.crocoderlab.dev/v1/logs`) through `trace_export::pinned_log_exporter`, the same pinned bearer client the CLI's own log bridge uses. Resource attributes: `service.name = sce`, `service.version`. Instrumentation scope: `sce.claude_code`.

Every record carries:

| Attribute | Meaning |
|---|---|
| `session.id` | Claude `session_id` |
| `sce.repository.id` | Canonical repository identity of the `CLAUDE_PROJECT_DIR` Git root |
| `sce.observation.id` | Stable observation identity (see below) |

Lifecycle records have event name `claude_code.hook`. `time_unix_nano` is the hook's wall-clock time.

| Attribute | Present when |
|---|---|
| `claude_code.hook.event` | Always: the hook event name |
| `claude_code.tool.name`, `claude_code.tool.use_id` | Tool events |
| `claude_code.agent.id`, `claude_code.agent.type` | The payload names a subagent |

Model usage records have event name `claude_code.model_usage`. `time_unix_nano` is the transcript record's `timestamp`. There is one record per transcript record, never an aggregate.

| Attribute | Source |
|---|---|
| `claude_code.transcript.offset` | Byte offset of the record in its transcript (ordering within one source) |
| `claude_code.agent.id` | Subagent id; absent for the main transcript |
| `claude_code.record.uuid` | `uuid` |
| `claude_code.prompt.id` | `promptId` |
| `claude_code.request.id` | `requestId` |
| `claude_code.message.id` | `message.id` |
| `claude_code.model` | `message.model` (raw, unnormalized; includes `<synthetic>` interrupt records) |
| `claude_code.usage.input_tokens`, `.output_tokens`, `.cache_read_input_tokens`, `.cache_creation_input_tokens` | `message.usage.*` |
| `claude_code.usage.cache_creation.ephemeral_5m_input_tokens`, `.ephemeral_1h_input_tokens` | `message.usage.cache_creation.*` |
| `claude_code.usage.iterations` | `message.usage.iterations` as a list of maps with `type`, `model`, and the four token fields |

Raw measurement semantics are preserved. A field missing from the transcript is omitted, a zero stays zero, and a value of the wrong type is omitted. Streamed records that share a `message.id` are all exported. Choosing the last one, summing fallback iterations, and grouping by model are backend decisions.

Observation identity:

- Usage: `<session_id>:<agent_id|main>:<offset>`. It is stable across retransmission, so the backend can deduplicate on it.
- Lifecycle: a UUIDv7 per hook invocation. Lifecycle observations are never retransmitted.

## Backend responsibilities

The backend derives everything the CLI no longer computes: per-call reconciliation (last streamed record per `message.id`/`request.id` within a source, iteration summing), deduplication by `sce.observation.id`, token totals per session, turn, model, and agent, model-id normalization and pricing, turn, tool, and subagent structure from lifecycle records ordered by time and correlated by `tool.use_id`, `agent.id`, and `prompt.id`, and active time. `claude_telemetry::tests::backend_totals` is a reference reduction that reproduces the native Claude token totals of every recorded real session from the exported observations. Required backend work is listed in [Claude telemetry backend requirements](claude-telemetry-backend-requirements.md). Backend support for these records is not verified.

## Privacy guarantees

Filtering happens on the client. Attribute keys are compile-time constants. String values pass `export::identifier`, which accepts only printable ASCII without whitespace, `/`, or `\`, up to 200 characters, and token values are integers. The CLI never exports prompt or response content, tool arguments or results, source code, paths, environment values, credentials, or any other transcript field. Collection state holds only the binding (repository id, workspace id, user id), a millisecond timestamp, and byte offsets. It is stored at `<state_root>/sce/claude-telemetry/<session_id>.json` with mode `0600` in a `0700` directory. Session ids must match `[A-Za-z0-9_-]{1,128}`. The bearer goes only on the pinned client with redirects disabled, and the endpoint cannot be redirected by environment or config.

## Collection and delivery semantics

- **Baseline:** the first authorized hook without valid state for the current binding records `not_before` (now) and the main transcript's current length. `SessionEnd` never creates a baseline.
- **Authorization boundary:** a usage record is exported only if its `timestamp` parses and is not earlier than `not_before`. Records without a timestamp are never exported. This rule also covers subagent transcripts, which are read from offset 0, and transcript history copied into resumed or forked sessions.
- **Binding:** state is bound to repository, workspace, and user. A different binding, or a gate failure, discards the state, and nothing collected under the old binding is exported.
- **Checkpoints:** an offset advances only past complete, newline-terminated records that were included in an accepted request. A trailing partial record is left for a later hook. A complete line that is not JSON or exceeds 1 MiB is skipped. An offset beyond the file end restarts that source from 0, and the timestamp rule still applies.
- **Failed export:** the checkpoints stay where they were, newly seen subagents and a new baseline are kept, and the next hook resends the same usage records with the same identities. The lifecycle record of the failed invocation is lost.
- **Late transcript writes:** Claude often flushes the final records of a turn or subagent after the corresponding hook. Every later hook drains every tracked transcript from its checkpoint, so late records go out with the next hook of the session. The real-session replay test feeds each hook exactly the transcript lengths Claude had written at that point, and every recorded session's usage is fully exported by its last hook.
- **Subagents:** any payload with `agent_id` starts tracking that subagent's transcript (path from `claude_subagent_transcript_path`), up to 128 per session. Tracking continues until `SessionEnd`.
- **Concurrency:** read, export, and checkpoint save run under a per-session advisory lock with a 1 s wait. A hook that cannot get the lock still exports its lifecycle record and leaves transcript collection to a later hook. State is replaced atomically.
- **Bounds:** each source reads at most 8 MiB per hook. A request carries at most 512 usage records. The export has a 3 s budget on a client with a 3 s request timeout. There is no retry, queue, daemon, or background work.
- **SessionEnd:** collects the final window and deletes the state, whatever the export outcome.

## Known limitations

- Records Claude writes after `SessionEnd`, or after a session's last hook, are not collected.
- If an export fails on `SessionEnd`, the final window is lost.
- Consent is evaluated per hook. If telemetry is disabled and re-enabled with no hook in between, records written in that gap are collected. Configuration-file fingerprinting was removed by design.
- State of sessions that never send `SessionEnd` stays on disk. Each file is a few hundred bytes, and there is no TTL sweep.
- Model ids that contain `/` (for example some cloud ARNs) and records over 1 MiB are not exported.
- Lifecycle observations are at most once. Usage observations are at least once and need backend deduplication.

## Test evidence

`cli/src/services/hooks/claude_telemetry/tests.rs` drives `observe_hook` against a loopback OTLP receiver and covers:

- authorized export with identity attributes;
- no export and forgotten state when unauthorized or rebound;
- a sentinel scan of request bodies and the state file, plus file modes;
- missing-versus-zero token fields, iterations, and stable per-record identities;
- partial and malformed records;
- replay of the eight real Claude 2.1.329 sessions in `fixtures/real/`, including parallel subagents, a resumed session with a model change, an interrupted turn, and late flushes;
- checkpoint retention across rejected and stalled exports;
- concurrent hooks;
- a held lock;
- `SessionEnd`.

`claude_mutation_scope::lifecycle::tests::telemetry_golden` checks that hook outputs and seam effects are identical with telemetry off, exporting, unauthorized, rejected, and unreachable.

## Attribution

The synthetic fixtures `fixtures/*.jsonl` are derived from <https://github.com/dash0hq/dash0-agent-plugin> at commit `093fb794a98a04f935eb91d7865aac959cc35eb0` (Apache-2.0). `fixtures/LICENSE` and `fixtures/NOTICE.md` carry the attribution.

## Related context

- [Claude mutation-scope integration](claude-mutation-scope-integration.md): the hook command that calls `observe_hook`.
- [CLI observability contract](../sce/cli-observability-contract.md): the pinned managed endpoints.
- [Telemetry credential](../sce/telemetry-credential.md): the repository-bound credential.
