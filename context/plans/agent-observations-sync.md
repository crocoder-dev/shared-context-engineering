# Plan: agent-observations-sync

## Change summary

`sce sync` currently uploads three remote streams: `messages`, `parts`, and
`agent_traces`. The local `agent_observations` table (migration
`009_agent_observations`) is written by `sce hooks claude-observation`, but no
code exports or uploads it. This plan adds `agent_observations` as a fourth
remote stream. It extends the existing pieces in the same way as the three
current streams. It does not add a new mechanism.

The change extends `AgentTraceExportReader` with
`read_agent_observations_after`. This method reads rows with `id > cursor` in
`id` order and returns every column unchanged. The `payload` column is returned
as the original JSON string, without parsing. The change extends
`IngestionStream`, `AgentTraceCursors`, and `AuthenticatedControlPlaneClient`
with the `agent_observations` stream, the `agentObservations` cursor, and the
batch method, as defined by the merged Control Plane contract. It extends
`sce sync` to run four streams concurrently through the existing
`sync_one_stream`, `sync_stream`, batch size, reconciliation, retry, and
progress code. The sync report, JSON output, and text progress rows gain an
`agent_observations` entry. The capture path is unchanged.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [x] AC1: `AgentTraceExportReader::read_agent_observations_after(cursor, limit)` returns `agent_observations` rows with `id > cursor`, in ascending `id` order, at most `limit` rows. It applies the same cursor, limit, and JS-safe integer validation as the other reader methods, and it validates `sourceRowId` and `observedAtMs`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export` passes, including a test that reads with a non-zero cursor and a limit smaller than the backlog and asserts the returned IDs.
- [x] AC2: Each agent observation export row serializes with exactly the camelCase keys `sourceRowId`, `observationId`, `sessionId`, `agentId`, `harness`, `observedAtMs`, and `payload`. `agentId` is always present and is `null` for main-agent rows. `payload` is a JSON string whose bytes equal the stored column value, including non-canonical whitespace and key order.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export` passes, including a serialization test that inserts a non-canonical payload string directly through SQL and asserts byte equality and the exact key set.
- [x] AC3: The control-plane client decodes `/state` with four cursors (`messages`, `parts`, `agentTraces`, `agentObservations`), validates each one as a JS-safe integer, and posts agent observation batches with `"stream": "agent_observations"` through the existing batch path.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane` passes, including the updated four-cursor decode test and the out-of-range cursor rejection test.
- [x] AC4: `sce sync` uploads local agent observation rows after the authoritative `agentObservations` cursor, and it uploads the other three streams in the same run. The report contains `agent_observations`, the JSON output contains `streams.agentObservations`, and text mode shows an `agent_observations` progress row aligned with the other rows. The text heading reports `Agent Trace already synced.` only when all four streams uploaded zero rows.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync` passes, including a test that seeds all four remote streams, asserts the batch streams sent, and asserts `report.streams.agent_observations`; and the updated `render_sync` JSON test that lists four streams.
- [x] AC5: The `agentObservations` cursor is independent of the other cursors. A test starts the control plane with an `agentObservations` cursor that differs from the other cursors. Sync sends no already-acknowledged agent observation rows. Each stream's `initialCursor` and `finalCursor` match only its own cursor.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync` passes, including the cursor-independence test.
- [x] AC6: The four streams keep the existing failure and completion semantics. A terminal failure in any stream stops sibling streams from starting further batches, in-flight sibling work completes, and the first observed error is returned after all four streams finish. A `409` or ambiguous `agent_observations` batch reconciles through `/state` and replaces only the `agentObservations` cursor.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync` passes, including the existing sibling-failure tests updated to four streams and an `agent_observations` reconciliation test that uses the existing scripted control plane.
- [x] AC7: The change adds no migration, table, local cursor, dependency, background process, or generic stream abstraction, and it does not change the observation capture path or writer.
  - Validate: `git diff --stat fix-mutation-scope -- cli/migrations cli/Cargo.toml cli/Cargo.lock cli/src/services/hooks cli/src/services/agent_trace_db` is empty.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of
which criterion they map to.

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix flake check`

### Context sync

- `context/sce/agent-trace-export-readers.md`: four reader methods, the `AgentTraceAgentObservationExportRow` DTO, and the raw `payload` rule.
- `context/cli/sync-command.md`: four concurrent remote streams, the `agent_observations` progress row and the widened stream-label field, the four-stream JSON shape, and the four-stream heading rule.
- `context/cli/agent-trace-sync-command.md`: five local capture streams versus four remote streams, and the four-cursor `/state` response.
- `context/sce/agent-trace-db.md` and `context/glossary.md`: remove the claim that `agent_observations` is local only and has no export reader or `sce sync` stream; state that usage snapshot resolution happens downstream.
- `context/context-map.md`: update the `sync-command.md`, `agent-trace-sync-command.md`, and `agent-trace-export-readers.md` annotations from three streams to four.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_export/mod.rs`; `cli/src/services/agent_trace_sync/mod.rs` (the `AgentTraceExportRow` impl for the new DTO); `cli/src/services/agent_trace_sync/control_plane.rs`; `cli/src/services/sync/sync.rs`, `render_sync.rs`, and `progress.rs`; tests in those modules; the context files listed under Context sync.
- **Out of scope:** the `agent_observations` schema, migrations, and writers; `sce hooks claude-observation` and every other capture path; `diff_traces` and `claude_model_state`, which stay local; the Control Plane server implementation; backfill or cursor rewinding; resolution of Claude usage snapshot conflicts, which stays downstream.
- **Constraints:** Naming follows the existing streams: stream `agent_observations`, cursor field `agentObservations`, Rust variant `IngestionStream::AgentObservations`, and `agent_observations`/`AgentObservation` forms in method, field, and DTO names. The wire shape follows the merged Control Plane contract. The control plane remains the sole cursor authority. Sync must not store a local cursor or create a local table or database. Batches use `AGENT_TRACE_EXPORT_BATCH_SIZE`. Cursor reconciliation, `401` refresh, `403`/protocol terminal handling, the reconciliation bound, and sanitized errors stay unchanged. Batches and refreshes stay sequential within each stream. The change must add no dependency and no background process. The observation writer must not change; raw-payload tests insert rows through SQL.
- **Non-goal:** a generic stream registry, stream trait object, or table-driven stream loop. `join_three_to_completion` is extended to four futures in the same explicit style rather than generalized over N futures. Unrelated refactoring of the sync, export, or client code is excluded.

## Assumptions

- Following the existing per-stream naming, the reader method is `read_agent_observations_after`, the client method is `ingest_agent_observations`, the cursor and report fields are `agent_observations`, the progress label is `agent_observations`, and the DTO is `AgentTraceAgentObservationExportRow` (after `AgentTraceAgentTraceExportRow`). Its fields map one-to-one to the table columns, with `id` exported as `sourceRowId`.
- `payload` serializes as a JSON string field, the same way `agent_traces.trace_json` is exported as `traceJson`. Embedding it as a JSON value would require parsing it.
- The `agent_observations` label is 18 characters and exceeds the current 15-column `STREAM_LABEL_WIDTH`. The width grows to 18 so all rows stay aligned. The fixed stream order is `messages`, `parts`, `agent_traces`, `agent_observations`.
- `join_three_to_completion` becomes `join_four_to_completion` with a fourth `JoinSlot`. The existing three-stream test call sites pass a fourth future.

## Task stack

- [x] T01: `Read agent observations incrementally in the export reader` (status:done)
  - Task ID: T01
  - Scope: In — `AgentTraceAgentObservationExportRow` with camelCase serialization; `SELECT_AGENT_OBSERVATIONS_AFTER_SQL`; `read_agent_observations_after` with cursor, limit, and JS-safe validation of `source_row_id` and `observed_at_ms`; the row mapper; reader tests for serialization (exact keys, `agentId` null, raw `payload` bytes from a non-canonical payload inserted directly through SQL) and incremental reads (non-zero cursor, limit smaller than backlog, empty result after the last ID), using `transaction_tests::open`. Out — the control-plane client, sync orchestration, the observation writer, and any schema change.
  - Dependencies: none
  - Done when: the reader returns agent observation rows after a cursor in `id` order with every column unchanged, and the new reader tests pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`.
  - Completed: 2026-12-07
  - Files changed: `cli/src/services/agent_trace_export/mod.rs`
  - Result: Added `AgentTraceAgentObservationExportRow` (camelCase; `agentId` serializes as `null` for main-agent rows), `SELECT_AGENT_OBSERVATIONS_AFTER_SQL`, `read_agent_observations_after` with cursor, limit, and JS-safe validation of `source_row_id` and `observed_at_ms`, and the row mapper. Added two tests that insert rows through raw SQL. One checks the exact key set, the null `agentId`, and byte-equal non-canonical `payload`. The other checks the cursor-4 limit-2 page `[5, 8]`, the next page `[13, 21]`, an empty page after the last ID, and rejection of an invalid cursor or limit. Deviation: the reader method carries `#[cfg_attr(not(test), expect(dead_code, ...))]` because no non-test caller exists before T03. The `expect` fails the build once a caller exists, so T03 must remove it.
  - Verify outcome: `agent_trace_export` tests passed (3 passed, 0 failed). Also passed: `fmt -- --check`; `clippy --all-targets -- -D warnings`.
  - Context impact: localized. The new public reader method and DTO in `agent_trace_export`. `context/sce/agent-trace-export-readers.md` is the affected durable context. No sync stream exists yet, so the stream-level context claims stay accurate until T03.
  - Context synchronization: synced

- [x] T02: `Add the agent_observations stream to the control-plane client` (status:done)
  - Task ID: T02
  - Scope: In — `IngestionStream::AgentObservations`; `AgentTraceCursors.agent_observations` (`agentObservations`) with validation; `ingest_agent_observations` over the existing `post_batch`; the `cursor_for_stream` arm in `sync.rs` required for the build; the `AgentTraceExportRow` impl for `AgentTraceAgentObservationExportRow`; updates to the existing `/state` decode and out-of-range tests and to test control-plane stubs so their `/state` payloads include `agentObservations`. Out — starting the `agent_observations` stream in `sce sync`, report and progress changes.
  - Dependencies: T01
  - Done when: the client decodes four cursors, rejects an invalid `agentObservations` cursor, can post an `agent_observations` batch, and all existing tests pass with four-cursor `/state` stubs.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`.
  - Completed: 2026-12-07
  - Files changed: `cli/src/services/agent_trace_sync/control_plane.rs`, `cli/src/services/agent_trace_sync/mod.rs`, `cli/src/services/sync/sync.rs`
  - Result: Added `IngestionStream::AgentObservations` (serialized as `agent_observations`). Added `AgentTraceCursors.agent_observations` (`agentObservations`), which `validate` checks as a JS-safe integer. Added `ingest_agent_observations` over `post_batch`, the `AgentTraceExportRow` impl for `AgentTraceAgentObservationExportRow`, and the `cursor_for_stream` arm. Every `/state` test uses the actual five-field Control Plane response, which includes `diffTraces`. The decode test checks that the client ignores `diffTraces` and decodes four distinct cursors. A separate test checks that an invalid `diffTraces` value is not validated. New tests reject an out-of-range `agentObservations` cursor and a `/state` response that lacks `agentObservations`. A new batch test checks the request path, `"stream":"agent_observations"`, `expectedCursor`, and the exact row JSON, including `agentId: null`. Its `payload` is a valid `claude_session_start` observation with non-canonical whitespace and key order, and the test checks that the string is sent unchanged. The test capture server now appends the request body to the captured head. Both `/state` stubs in `sync.rs` return five cursors, including `diffTraces` and `agentObservations`. Deviation: `ingest_agent_observations` carries `#[cfg_attr(not(test), expect(dead_code, ...))]` until T03 adds its caller, and T03 must remove it.
  - Verify outcome: `control_plane` tests passed (21 passed, 0 failed). `services::sync` tests passed (12 passed, 0 failed). Also passed: `fmt -- --check`; `clippy --all-targets -- -D warnings`.
  - Context impact: localized. The client gains a fourth stream variant, cursor, and batch method, but `sce sync` does not start the stream yet. The durable claims about stream count and the `/state` response in `context/cli/agent-trace-sync-command.md` and `context/cli/sync-command.md` are the affected areas.
  - Context synchronization: synced

- [x] T03: `Synchronize agent_observations as a fourth concurrent sce sync stream` (status:done)
  - Task ID: T03
  - Scope: In — a fourth `sync_one_stream` call in `run_sync_async`; `join_four_to_completion`; `StreamSyncReports.agent_observations`; the `agentObservations` JSON entry and four-stream heading rule in `render_sync.rs`; the `agent_observations` progress label and the widened `STREAM_LABEL_WIDTH`; updates to existing join and sibling-failure tests for four futures; new tests in the existing sync test modules for successful four-stream sync, `agentObservations` cursor independence, and `agent_observations` conflict or ambiguous-batch recovery through the scripted control plane. Out — changes to `sync_stream`, the reconciliation bound, the retry policy, credential handling, batch size, or the capture path.
  - Dependencies: T02
  - Done when: `sce sync` uploads agent observation rows alongside the other three streams with unchanged failure and completion semantics, the report and both output formats include `agent_observations`, and the new and updated tests pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`; `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`.
  - Completed: 2026-12-07
  - Files changed: `cli/src/services/sync/sync.rs`, `cli/src/services/sync/render_sync.rs`, `cli/src/services/sync/progress.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_sync/control_plane.rs`
  - Result: `run_sync_async` now starts a fourth `sync_one_stream` for `IngestionStream::AgentObservations`. It starts from `state.cursors.agent_observations` and uses `read_agent_observations_after` and `ingest_agent_observations`. `join_three_to_completion` became `join_four_to_completion` with a fourth `JoinSlot`. `StreamSyncReports` gained `agent_observations`. JSON output gained `streams.agentObservations`. The text heading counts all four streams. The progress labels gained `agent_observations`, and `STREAM_LABEL_WIDTH` grew from 15 to 18. The T01 and T02 `expect(dead_code)` attributes were removed. Tests changed as follows:
    - The four-future join call sites were updated.
    - The three-stream sibling-failure test now has a fourth backlogged `agent_observations` stream.
    - A new test makes `agent_observations` fail terminally in the fourth join slot and checks that sibling ingestion stops and the error is returned.
    - The scripted control plane gained a `409` `Conflict` reply. A new test checks that an `agent_observations` conflict reconciles to the `agentObservations` cursor (1), not to the other committed cursors (7, 5, 3).
    - The contract test `sync_uploads_four_streams_and_skips_local_diff_traces` now uploads one row from each of the four streams.
    - A new contract test, `agent_observations_cursor_is_independent_of_other_stream_cursors`, starts with remote cursors 0/1/3/5. It checks that the only observation batch has `expectedCursor` 5 and rows `[9, 14]`, and that the per-stream initial and final cursors are `(0,1)`, `(1,1)`, `(3,3)`, and `(5,14)`.
    - The render tests now cover the four-stream JSON shape and the four-stream heading rule.
  - Deviation: clippy `large_futures` failed after the fourth stream was added, so `run_sync_async` now awaits `Box::pin(join_four_to_completion(...))`. The extended sibling-failure test carries `#[allow(clippy::too_many_lines)]`.
  - Verify outcome: `services::sync` tests passed (16 passed, 0 failed). `clippy --all-targets -- -D warnings` passed. Also passed: `fmt -- --check`, `control_plane` tests (21 passed), and `agent_trace_export` tests (3 passed).
  - Context impact: cross-domain. `sce sync` now uploads four remote streams. Affected durable context: `context/cli/sync-command.md`, `context/cli/agent-trace-sync-command.md`, `context/sce/agent-trace-export-readers.md`, `context/sce/agent-trace-db.md`, `context/glossary.md`, and the `context/context-map.md` annotations listed under Context sync.
  - Context synchronization: synced

## Open questions

None. The merged Control Plane PR defines the API contract, and usage snapshot resolution stays downstream.

## Validation Report

**Status:** validated  
**Date:** 2026-12-07

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (no formatting differences)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (985 + 2 + 1 passed, 0 failed)
- `nix flake check` -> exit 0 (all checks passed on x86_64-linux; other systems omitted by default)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export` -> exit 0 (3 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane` -> exit 0 (21 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync` -> exit 0 (16 passed)
- `git diff --stat fix-mutation-scope -- cli/migrations cli/Cargo.toml cli/Cargo.lock cli/src/services/hooks cli/src/services/agent_trace_db` -> exit 0 (empty output)

### Success-criteria verification

- [x] AC1: Incremental reader with cursor, limit, and JS-safe validation -> `read_agent_observations_after_pages_by_cursor_and_limit` passed (non-zero cursor, limit below backlog, asserted IDs)
- [x] AC2: Exact camelCase key set, null `agentId`, byte-equal raw `payload` -> `read_agent_observations_after_exports_raw_payload_with_exact_keys` passed
- [x] AC3: Four-cursor `/state` decode, cursor validation, `agent_observations` batch -> `state_response_ignores_diff_traces_and_decodes_four_stream_cursors`, `state_response_rejects_out_of_range_cursor`, `state_response_rejects_out_of_range_agent_observations_cursor`, `agent_observations_batch_posts_stream_and_raw_payload_rows` passed
- [x] AC4: Four-stream upload, report, JSON, progress, heading rule -> `sync_uploads_four_streams_and_skips_local_diff_traces`, `json_report_lists_the_four_synchronized_streams`, `text_heading_reports_already_synced_only_when_all_four_streams_uploaded_nothing` passed
- [x] AC5: Independent `agentObservations` cursor -> `agent_observations_cursor_is_independent_of_other_stream_cursors` passed
- [x] AC6: Unchanged failure/completion semantics and isolated reconciliation -> `agent_observations_terminal_failure_stops_sibling_streams`, `first_terminal_error_wins_when_sibling_also_fails_and_backlogged_streams_stop`, `agent_observations_conflict_reconciles_only_the_agent_observations_cursor` passed
- [x] AC7: No migration, dependency, or capture-path change -> scoped `git diff --stat fix-mutation-scope` produced empty output

### Failed checks and follow-ups

- None.

### Residual risks

- `nix flake check` ran only for x86_64-linux; darwin and aarch64 systems were not checked.
- Interop with the live Control Plane `agent_observations` endpoint is covered by stubbed contract tests only.
