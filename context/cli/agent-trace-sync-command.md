# Agent Trace sync architecture

`sce sync` is the composition step that synchronizes a repository's local Agent Trace capture database with the control-plane Agent Trace ingestion API. It composes already-shipped infrastructure — repository/source identity, the read-only export readers, and the existing WorkOS auth/token-storage stack — into one command; it does not redesign the local database, source identity, export readers, or control-plane storage model.

## User flow

```
sce auth login          # obtain and store WorkOS credentials
cd <repository>          # any directory inside the target Git repository
sce sync                  # synchronize this repository's Agent Trace DB
```

`sce sync --format json` produces the same synchronization with machine-readable output; see [sync-command.md](sync-command.md) for the exact rendering contracts.

## Composed data flow

```mermaid
flowchart LR
    A[hooks / plugins] --> B[repository Agent Trace DB]
    B --> C[AgentTraceExportReader]
    C --> D[sce sync]
    D -- "HTTPS + WorkOS Bearer" --> E[control plane<br/>sce.crocoderlab.dev by default]
```

- **hooks/plugins** write local capture rows (`messages`, `parts`, `diff_traces`, `agent_traces`, `agent_observations`) into the current repository's `RepositoryAgentTraceDb` during normal Git/editor activity — this is unchanged by sync.
- **`AgentTraceExportReader`** (PR #198) is the read-only local export boundary sync uses to read rows after a cursor; sync never queries the repository DB directly. The reader exposes four `read_*_after` methods, one per remote stream, and has no `diff_traces` reader.
- **`sce sync`** resolves repository storage through `agent_trace_storage` (not the hook-runtime resolver), builds an `AuthenticatedControlPlaneClient` from stored WorkOS credentials and the resolved `control_plane_base_url`, and drives one authoritative `/state` call before starting four concurrent remote stream state machines (`messages`, `parts`, `agent_traces`, `agent_observations`). Each stream keeps its own batches and reconciliation refreshes sequential and cursor-safe; the bounded per-stream reconciliation loop remains independent. With no environment or config override, that base is `https://sce.crocoderlab.dev`; it is distinct from the `https://sce.crocoder.dev` SCE web and config-schema URL owner.
- **Credential runtime boundary:** `CredentialStore` has native async `load` and `save` methods (returning `Send` futures; the trait is `Send + Sync + 'static`), and `AuthenticatedControlPlaneClient<S: CredentialStore>` owns a concrete generic store behind an `Arc`. `SystemCredentialStore` directly awaits async token storage on the application runtime; credential persistence uses no DB `spawn_blocking` wrapper. Token refresh and HTTP remain asynchronous. The client keeps its refresh single-flight guard: expired-token callers re-check credentials after acquiring it, callers retrying the same rejected access token reuse a token saved by an earlier refresh, and valid-token resolution does not acquire the guard. Refresh-and-save is one owned unit: the WorkOS renewal and the credential save run in a spawned task that holds the guard, so a cancelled or timed-out caller (for example the outer `/state` timeout) detaches the task instead of losing the rotated refresh token before it is persisted. `sce sync` then calls `wait_for_pending_refresh` (acquires the refresh mutex, which the task holds through the save) after the sync futures finish on both success and error, so a normal return cannot shut the runtime down under a started save; `sce auth whoami` directly awaits the task and needs no drain. Remaining limits: the renewal is bounded only by the auth module's retry/timeout policy, and a forced termination, process crash after WorkOS rotates the token but before the save completes still loses the replacement (the user re-runs `sce auth login`).
- **control plane** is the sole source of cursor truth: every invocation starts from `POST /agent-trace/ingestion/state`, uploads via `POST /agent-trace/ingestion/batch`, and advances a stream's cursor only from a validated batch response (`accepted == rows.len()` and `cursor == rows.last().sourceRowId`), never by inferring `cursor + rows.len()`.

The four remote streams (`messages`, `parts`, `agent_traces`, `agent_observations`) start concurrently after the single authoritative state response; batches and cursor-refresh calls remain sequential within each stream. Accepted-batch progress and stream-completion events may arrive as their respective futures complete. A terminal failure in any stream sets a shared flag that stops sibling streams from reading or starting further batches (the flag is rechecked after an in-flight database read, so rows read after termination are discarded); a sibling batch already in flight (including its credential save) runs to completion, aborted siblings emit no completion event, and the first observed stream error is returned. Text mode creates four aligned `indicatif` rows immediately on `stderr`, before any accepted batch can be reported, each with an 18-column stream label, a steady spinner, and a `0 rows uploaded` starting message. Accepted batches update only their stream's cumulative count; each stream changes its spinner to a shared-policy styled `✓` with its final count as soon as its own future completes, including an empty stream with zero uploaded rows. After the progress rows, the final text report contains only a status heading: `Agent Trace already synced.` when all four remote streams uploaded zero rows, otherwise `Agent Trace sync complete.`. Non-TTY output uses stable aligned plain snapshots without ANSI or terminal-control sequences, and `NO_COLOR` disables completion styling. JSON mode uses a no-op progress sink and retains its JSON-only stdout contract without human progress on `stderr`.

## Local capture streams versus remote streams

- **Local capture streams (five):** `messages`, `parts`, `diff_traces`, `agent_traces`, `agent_observations`.
- **Remote `sce sync` streams (four):** `messages`, `parts`, `agent_traces`, `agent_observations`.

`diff_traces` stays local with no remote upload. Its table, hook ingress, structured-patch reconstruction, post-commit direct evidence, staged-diff AI-overlap, and attribution are unaffected by sync, and sync neither reads nor changes its rows.

The `/state` response is `{"cursors": {"messages", "parts", "diffTraces", "agentTraces", "agentObservations"}}`. The client consumes only the four supported cursors: `messages`, `parts`, `agentTraces`, and `agentObservations`. It requires each of them and validates each one as a JS-safe integer. A response that omits a supported cursor or carries an out-of-range supported cursor fails with `ControlPlaneError::InvalidResponse`. The client ignores `diffTraces` and does not validate its value. The client has no `diff_traces` ingestion stream, batch client, export reader, or export row DTO.

The `agent_observations` stream (`IngestionStream::AgentObservations`) starts from the `agentObservations` cursor. `ingest_agent_observations` posts `AgentTraceAgentObservationExportRow` batches with `"stream": "agent_observations"` through the shared batch path. Each row carries a `payload` string that the reader re-serializes from the typed stored value. New Claude capture (tool attempt, result, and batch parts, prompt expansions, subagent responses, and the nine extended lifecycle observation types) uploads through these existing streams with its remote identity and approved metadata and content, automatically and with no setting ([decision](../decisions/2026-12-10-write-new-claude-capture-with-remote-identities.md)). Historical local-only rows (`cc:local:` and `local-` IDs) and withheld rows never upload from a current binary, in this stream or in `messages` and `parts` (see [Export boundary](../sce/agent-trace-export-readers.md#export-boundary)). A release that uploads this capture must follow the Control Plane deployment of ClickHouse migration `014` and the approving transformer. An older binary can upload historical local-only records, and SCE does not support a downgrade after expanded local capture is enabled. The stream uses the same batch size, reconciliation, and terminal semantics as the other streams, and its cursor is independent of theirs.

- **Release dependency:** release an SCE version that syncs `agent_observations` only after the Control Plane has applied Agent Trace migration `011_agent_observations` to every workspace Agent Trace database and deployed the API that accepts `stream: "agent_observations"` and returns `cursors.agentObservations`. Against a database still at `010`, the new API answers an `agent_observations` batch with a `500` (no such table), which this client treats as an ambiguous batch failure. `/state` reconciliation cannot advance the `agentObservations` cursor, so the stream fails once its bounded reconciliation loop is exhausted, and that failure stops sibling streams. `/state` still returns `agentObservations: 0` against such a database, so a `0` cursor does not prove the migration ran. The Control Plane repository's `context/deployment/agent-observations-ingestion.md` owns the rollout order.

SCE does not resolve Claude usage snapshot conflicts; that resolution happens downstream. The decision is recorded in [Sync agent_observations as a fourth remote stream](../decisions/2026-12-07-sync-agent-observations-as-fourth-remote-stream.md).

### Release gate

Each step must not start before the one above it is complete.

```mermaid
flowchart TD
    P2["Phase 2: SCE stops POSTing diff_traces batches<br/>still decodes /state.cursors.diffTraces"] --> R[merge and release a new SCE version]
    R --> V[verify and adopt it so supported clients no longer upload diff_traces]
    V --> P3["Phase 3: Control Plane stops accepting and storing new diff_traces batches<br/>/state keeps returning cursors.diffTraces"]
    P3 --> CR["Compatibility-removal phase:<br/>remove /state.cursors.diffTraces and the retained client/server surfaces"]
```

The client side of the compatibility-removal phase is complete. The client does not decode `cursors.diffTraces` and carries no `diff_traces` protocol surface. The Control Plane `/state` response still returns `cursors.diffTraces`, and the client ignores it. Removing `cursors.diffTraces` from `/state` is a Control Plane change that does not affect the current client. The decision is recorded in [Retire diff_traces from remote sync through a staged compatibility gate](../decisions/2026-10-01-retire-diff-traces-remote-sync-compatibility-gate.md).

### Commit patch ID field

Each `agent_traces` batch row carries an optional `commitPatchId` (lowercase hex Git patch ID or `null`, always present) taken unchanged from the local `agent_traces.commit_patch_id` column; see [agent-trace-export-readers.md](../sce/agent-trace-export-readers.md) and [agent-trace-hooks-command-routing.md](../sce/agent-trace-hooks-command-routing.md) for how it is captured. It rides the existing `agent_traces` stream: it adds no stream or cursor and does not change `/state`, batch validation, retry, or conflict reconciliation.

- **Release dependency:** a Control Plane receiver that accepts and persists optional `commitPatchId` must be deployed before releasing an SCE version that exports it. The current server decoder may strip an unknown field while still acknowledging the row, and acknowledged rows are never re-sent.
- **No backfill:** rows the server acknowledged before the upgrade are not replayed, because sync resumes from the authoritative server cursor. Rows captured before migration `007` export `commitPatchId: null`. Re-sending historical fingerprints would require an explicit later backfill or change stream, not cursor rewinding.
- **Upgrade/downgrade:** the column arrives through migration `007_commit_patch_id`, which only `sce setup` applies; until it reruns, repository hooks fail open and capture nothing, and an older CLI binary may reject the newer migration ledger (see [agent-trace-db.md](../sce/agent-trace-db.md)).

### Patch part attribution

Claude `patch` parts carry filled line `session_id`, hunk `model_id`, and an optional patch-level `attribution` object inside the part `text` JSON. The `parts` stream sends that text unchanged in the existing `text` field. There is no new stream, cursor, column, migration, or `/state` field. The Control Plane stores and passes `text` through as an opaque string and decodes no patch JSON shape, so no Control Plane change or release ordering is required. Querying the new fields in the warehouse needs JSON extraction from the part text. A warehouse join against Claude OpenTelemetry metrics must strip the `cc_` prefix from SCE session IDs.

## No-local-persistence invariants

Sync creates no local sync state anywhere on disk:

- No local sync cursor or cursor file.
- No `agent-trace-sync.db` or equivalent local database/table.
- No Turso Sync and no direct Turso credentials in SCE.
- No `BridgeLock` or local data-warehouse (DWH).

Because every invocation starts from the control plane's authoritative `/state` cursors instead of local progress, restarts, conflicts, and ambiguous network failures are all recoverable without any client-side persisted state, and running `sce sync` twice in a row is naturally incremental — the second run's `/state` reflects the first run's uploads and only unsynced rows are re-read.

## Recovery semantics

- **`401` (unexpected):** the control-plane client refreshes the WorkOS token exactly once, saves it, and retries the request exactly once. Concurrent callers that observed the same rejected token coalesce onto the first refresh and reuse its saved token; a second `401` (`ControlPlaneError::MissingCredentials`/`AuthenticationFailed`) fails the command with `sce auth login` guidance, and there is no further retry.
- **Typed failure classification:** `ControlPlaneError::is_authentication_failure()` is `true` only for `MissingCredentials`/`AuthenticationFailed`, while `ControlPlaneError::is_storage_failure()` identifies local credential-storage failures. `TraceSyncError` uses the storage predicate for direct initial control-plane failures and stream failures; `StreamSyncError::is_storage_failure()` delegates storage classification for `Refresh` and `Terminal` failures, while other stream error variants return false. No sync-stream path erases a `ControlPlaneError` into a bare `String` before it reaches the command boundary. `cli/src/services/sync/command.rs`'s `classify_sync_error` calls these predicates (never string/substring matching) to route authentication failures from the initial `/state` or stream paths to `CliError::User { error: UserError::NotAuthenticated, .. }` and credential-storage failures from the initial `/state`, stream batch, or stream refresh paths to `CliError::User { error: UserError::AuthStorageUnavailable, .. }`; every other `ControlPlaneError` variant (`Forbidden`, `BadRequest`, `Transport`, `ServerError`, `InvalidResponse`, `Protocol`) maps to `CliError::User { error: UserError::UnexpectedFailure, .. }`, with the full technical chain preserved as its optional source. See [CLI error-code taxonomy](../sce/cli-error-code-taxonomy.md) for the `CliError`/`UserError` architecture and [sync-command.md](sync-command.md#error-classification) for the command-level classifier.
- **`409` (cursor conflict):** the per-stream sync engine reconciles by refetching `/state`, replacing only the affected stream's cursor, and resuming from local rows after the refreshed cursor — already-accepted rows are never resent.
- **Ambiguous batch failure (`5xx`, transport failure, or an undecodable `2xx` body):** the engine reconciles via `/state` before any resend. If the refreshed cursor advanced (the batch was actually committed), sync continues from it without resending. If the cursor is unchanged (the batch was not committed), sync may resend once from the authoritative cursor.
- **Reconciliation bound:** both the `409` and ambiguous-failure reconciliation paths share one bounded attempt counter per stream; exhausting it fails that stream with a "did not converge" error instead of looping unboundedly.
- **Invalid response:** a syntactically successful (`2xx`) but semantically inconsistent batch response (`accepted`/`cursor` not matching the sent rows, or an undecodable body) yields `ControlPlaneError::InvalidResponse` and is treated as ambiguous — it still reconciles via `/state` above, rather than failing the command outright.
- **`403` (ownership rejection):** fails the command immediately with a clear message. It never generates a new `source_instance_id`, mutates local repository metadata, or attempts ownership transfer — a `403` is treated as terminal, not reconciled.
- **Terminal protocol/API mismatch (`404`/`405`/`415`/`422` and other unrecognized `4xx` statuses during `/batch`):** classified as `ControlPlaneError::Protocol` and treated as terminal exactly like `400`/`403` — the stream fails immediately with no `/state` refetch and no resend, since a route/format mismatch is not something reconciling cursors can resolve.
- **Sanitized error messages:** every non-2xx control-plane error surfaces at most a narrow, length-bounded `message`/`error` string extracted from the response body (or a generic per-status fallback when the body is malformed, HTML, oversized, or missing that field) — the raw server response body is never included in a command-visible error.

## Related context

- [sync-command.md](sync-command.md) — the `sce sync` command and its text/JSON rendering contract.
- [agent-trace-storage.md](agent-trace-storage.md) — the repository-scoped storage resolver used by sync.
- [agent-trace-export-readers.md](../sce/agent-trace-export-readers.md) — the read-only local export boundary sync reads through.
- [auth-db.md](../sce/auth-db.md) — encrypted WorkOS credential storage sync authenticates through.
- [CLI error-code taxonomy](../sce/cli-error-code-taxonomy.md) — the `CliError`/`UserError` typed boundary that authentication-failure classification renders through.
- [Trace-sync progress stream contract](../decisions/2026-08-13-trace-sync-progress-stream-contract.md) — stderr progress/timestamps and stdout/JSON compatibility boundary.
- [Retire diff_traces from remote sync through a staged compatibility gate](../decisions/2026-10-01-retire-diff-traces-remote-sync-compatibility-gate.md) — `diff_traces` stays local, retained compatibility surfaces, and the release gate.
- [Sync agent_observations as a fourth remote stream](../decisions/2026-12-07-sync-agent-observations-as-fourth-remote-stream.md) — the fourth remote stream.
- [Fail closed at the Agent Trace export boundary](../decisions/2026-12-10-fail-closed-local-only-export-boundary.md) — local-only data, typed projection, and the downgrade limitation.
- [Write new Claude capture with remote identities](../decisions/2026-12-10-write-new-claude-capture-with-remote-identities.md) — remote identities at write time, automatic upload of approved content, and historical-only local prefixes.
