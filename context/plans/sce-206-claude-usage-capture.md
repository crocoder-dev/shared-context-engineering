# Plan: sce-206-claude-usage-capture

## Change summary

SCE-206 is PR 1/9 of the Harness Parity module. The GitHub PR title is "Fix Claude usage accounting and compaction capture". Branch: `fix/sce-206-claude-usage-capture`, created from `origin/main` at `a4220b79`. The ticket has no prerequisite tickets, and `main` already contains research PR #381.

The research evidence is bound to Claude Code 2.1.346 (CL-E36, CL-E31, and `execution-contract-validation.md` from PR #381). It shows two defects in Claude usage capture:

1. A `--fork-session` transcript copies an interrupted assistant record. The copy carries `requestSessionId` (the original session) and `sessionId` (the fork session), and Claude rewrites its counters to `0` (output 2 → 0). `read_usage_from` in `cli/src/services/hooks/claude_transcript.rs` emits the copy as a normal snapshot. The content-addressed writer then stores a second, conflicting `claude_model_usage` row for the same `message_id` under the fork session. A completed copy is byte-identical to the original, so it already deduplicates, but only when the original session was captured first.
2. A compaction request exists only in `<session>/subagents/model-calls/*.record` as `model_call` attachments (`sent{model}` → `user` → `came{requestId, isAborted, stop_reason, usage}`, linked by `parentUuid`). It has no `msg_` id. `subagent_transcripts_in` in `claude_observation.rs` reads only `agent-*.jsonl`, so SCE never reads it.

This plan extends existing behavior. The transcript usage reader keeps the origin of each record as typed evidence. It marks a record as a fork copy only when `requestSessionId` and `sessionId` are both present and differ. Fork copies never become persisted usage snapshots or invocation times. A bounded, typed `model_call` record reader and its discovery prepare compaction request facts for SCE-209 (PR 4). They do not persist or export anything. The serialized `ClaudeModelUsageSnapshot` format, the content-addressed `observation_id`, the snapshot selection rule, the sync path, and pricing stay unchanged.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [x] AC1: The CL-E36 regression holds. The original session stores the provisional snapshot of the interrupted message (output 2, no `stop_reason`). A later capture of the fork transcript stores no `claude_model_usage` row and no `claude_model_invocation_time` row for any record whose `requestSessionId` differs from its `sessionId`. The original message keeps exactly its original rows, and the snapshot selection rule resolves it to the same measurements as before the fork. The fork's own new message is stored as before.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage_fork_copy`
- [x] AC2: Completed-message deduplication is unchanged. A record without `requestSessionId`, or with `requestSessionId` equal to `sessionId`, yields the same snapshot as today. Two scans of the same original and fork transcripts add no row on the second scan. Absent counters stay absent in the stored JSON. `iterations` and the 5m and 1h cache-creation counters are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript`
- [x] AC3: When the original session was never captured, the fork capture stores no usage for the copied messages. The reader still returns each copy as typed evidence with its origin session id and its copied counters, unchanged. No consumption is estimated, summed, or attributed to the fork session.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage_fork_copy`
- [x] AC4: The `model_call` reader parses the CL-E36 and CL-E31 compaction records, sanitized from the fixture payloads, into one typed fact for each `came` attachment. Each fact has the call `source` (`compact`), the native `requestId`, `isAborted`, `stop_reason`, usage counters with 5m and 1h cache-creation splits, `iterations`, and the model of the linked `sent` attachment. The fact has no message id. A missing `requestId`, `sent` record, or counter stays absent and is never generated.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_call`
- [x] AC5: The `model_call` reader uses the existing transcript record cap and `read_capped_record` conventions. It skips malformed, oversized, and unterminated last records and non-`model_call` records, and it continues reading. An open or read failure returns the typed `ClaudeTranscriptReadError`. Discovery lists only `subagents/model-calls/*.record` files in sorted order and returns an empty list when the directory is missing.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_call`
- [x] AC6: No hook path persists or exports compaction facts. `AgentObservationPayload`, the remote observation schema, the local DB migrations, pricing, and sync code are unchanged. Existing Claude observation and export tests pass.
  - Validate: `git diff origin/main --stat -- cli/migrations cli/src/services/agent_trace_db/mod.rs cli/src/services/sync cli/src/services/agent_trace_export` shows no change; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of
which criterion they map to.

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- T01 — `context/sce/agent-trace-db.md`: replace the limitation "Copied session history is not recognized as a copy" with the fork-copy rule (`requestSessionId` ≠ `sessionId`), the missing-original behavior, and the fact that rows stored before this change are not repaired.
- T01 — `context/sce/agent-trace-hooks-command-routing.md`: usage capture skips fork-copy records on every capture event.
- T02 — `context/sce/agent-trace-hooks-command-routing.md`: the `model_call` reader and `subagents/model-calls/*.record` discovery exist, but no hook path calls them; compaction usage is not captured until SCE-209.
- T02 — `context/glossary.md`: `fork copy` and `model_call record`, if absent.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/hooks/claude_transcript.rs` and its `tests.rs`; `cli/src/services/hooks/claude_observation.rs` and its `tests.rs`; new version-bound test fixtures under `cli/src/services/hooks/fixtures/claude/2.1.346/`.
- **Out of scope:** a compaction observation writer or export (SCE-209); request and turn identity or usage-state contract (SCE-208); request-to-turn linkage; Control Plane contract, ingestion, resolution, pricing, and display (SCE-212 to SCE-214); repair of conflicting rows already stored; research reports under `context/reports/`.
- **Constraints:** no change to `AgentObservationPayload`, the serialized snapshot JSON, `observation_id` derivation, the remote observation schema, local DB migrations, pricing, hook registration, or unrelated transcript behavior. Use concrete types and explicit typed errors. Do not fabricate message ids, usage, or outcomes. Evidence is bound to Claude Code 2.1.346.
- **Non-goal:** a generic transcript parser hierarchy, a reconciliation engine, a new observation type, or a migration.

## Assumptions

- A fork copy is identified only when both `requestSessionId` and `sessionId` are present, non-empty, and different. A record without either id behaves as today. This follows the ticket's implementation prompt.
- A copied completed message, whose counters are identical to the original, is also not persisted from the fork. Its usage is recorded only when SCE captures the original session. This follows the ticket rule that a copy is not independently billable. The fork keeps the copy as typed evidence in the reader result.
- A `model_call` fact pairs each `came` attachment with the `sent` attachment reached by following `parentUuid` through at most the records of the same file. When the chain does not reach a `sent` record, the model stays absent.
- The workspace denies all warnings, and the new reader and discovery have no production caller until SCE-209. They carry `#[expect(dead_code, reason = "...")]`, so the first caller in SCE-209 must remove the attribute. The repository has no existing dead-code allowance to follow.
- Test fixtures follow the existing `claude_fixture.rs` layout. Raw transcript records are rebuilt from the sanitized CL-E36 and CL-E31 `payload` objects, with the top-level `type` taken from the fixture `event` field.
- The validation commands follow the existing Claude usage plan (`context/plans/claude-model-usage-observations.md`).

## Task stack

- [x] T01: `Keep fork-copy usage records out of persisted snapshots` (status:done)
  - Task ID: T01
  - Scope: In — add `requestSessionId` and `sessionId` to `UsageTranscriptRecord`; add a typed origin (native or fork copy with the origin session id) to `ClaudeTranscriptUsageSnapshot`; keep `stop_reason` absence as provisional evidence; make `persist_transcript_usage` store usage snapshots and invocation times only for native records; add a CL-E36 fixture with the original provisional record, its zero-counter copy, a completed copy, and a new fork message; add reader tests and DB-backed hook tests for the original-then-fork order, the fork-only order, and a repeated scan. Out — the `model_call` reader, any change to `ClaudeModelUsageSnapshot` serialization or the subagent fork-context logic.
  - Dependencies: none
  - Done when: AC1, AC2, and AC3 hold; existing `claude_transcript`, `claude_model_usage`, and `claude_observation` tests pass unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`
  - Completed: 2026-12-16
  - Files changed:
    - `cli/src/services/hooks/claude_transcript.rs`
    - `cli/src/services/hooks/claude_transcript/tests.rs`
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `cli/src/services/hooks/claude_fixture.rs`
    - `cli/src/services/hooks/fixtures/claude/README.md`
    - `cli/src/services/hooks/fixtures/claude/2.1.346/transcript-CL-E36-original.jsonl` (new)
    - `cli/src/services/hooks/fixtures/claude/2.1.346/transcript-CL-E36-fork.jsonl` (new)
    - `context/plans/sce-206-claude-usage-capture.md` (this record)
  - Result: `UsageTranscriptRecord` reads `sessionId` and `requestSessionId`. `ClaudeTranscriptUsageSnapshot` carries `origin: ClaudeUsageRecordOrigin` (`Native` or `ForkCopy { origin_session_id }`). A record is a fork copy only when both ids are non-empty after trimming and differ. The reader still returns fork copies with their copied counters, but they never contribute invocation times. `persist_transcript_usage` inserts only `Native` snapshots. A missing `stop_reason` stays a provisional snapshot. Snapshot serialization, `observation_id`, and the subagent fork-context logic are unchanged. The CL-E36 S1 and S2 transcript fixtures are rebuilt from the sanitized research payloads and are loaded with `claude_transcript_fixture(name)`. New tests are named `claude_model_usage_fork_copy_*`: four reader tests and three DB-backed hook tests (original then fork, fork only, repeated scans including a `SessionEnd` sweep).
  - Verify outcomes:
    - `… test … claude_transcript`: passed (36 passed, 0 failed).
    - `… test … claude_model_usage`: passed (30 passed, 0 failed; includes the 7 `claude_model_usage_fork_copy_*` tests).
    - `… test … claude_observation`: passed (48 passed, 0 failed).
    - Additional: `fmt -- --check` clean; `clippy --all-targets -- -D warnings` clean; `claude_fixture` tests passed (4). Mutation check: removing the `Native` filter in `persist_transcript_usage` fails the original-then-fork and fork-only DB tests.
  - Deviations and assumptions:
    - Existing test struct literals for `ClaudeTranscriptUsageSnapshot` gained `origin: ClaudeUsageRecordOrigin::Native`. `main_snapshots` now also asserts the `Native` origin. Every existing assertion is otherwise unchanged.
    - Fork-copy invocation times are dropped in the reader instead of being tagged with an origin, so `ClaudeTranscriptInvocationTime` is unchanged.
    - Transcript fixtures are named `transcript-<experiment>-<session>.jsonl`. The hook-payload fixture loader (`*.json` under 2.1.337) is unaffected.
  - Context impact: localized behavior change in Claude usage capture. Affects `context/sce/agent-trace-db.md`, which still describes the copied-history limitation, and `context/sce/agent-trace-hooks-command-routing.md`, which covers usage capture skipping fork copies. No root context change expected.
  - Context synchronization: synced

- [x] T02: `Add a bounded model_call record reader and discovery` (status:done)
  - Task ID: T02
  - Scope: In — a `read_claude_model_call_records` reader in `claude_transcript.rs` that reuses `read_capped_record`, `usage_counters`, and `ClaudeTranscriptReadError` and returns typed facts (source, request id, aborted flag, stop reason, counters, iterations, sent model); a `model_call_records_in(subagents_dir)` discovery function in `claude_observation.rs` beside `subagent_transcripts_in`; a fixture rebuilt from the CL-E36 and CL-E31 `model_call` records; tests for fixture parsing, a missing `sent` record, a missing `requestId`, malformed, oversized, and unterminated records, open failure, and discovery filtering. Out — calling the reader from any hook, persistence, export, a new `AgentObservationPayload` variant, generated message ids.
  - Dependencies: T01
  - Done when: AC4, AC5, and AC6 hold; clippy passes with the `expect(dead_code)` attributes.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_call`; `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
  - Completed: 2026-12-16
  - Files changed:
    - `cli/src/services/hooks/claude_transcript.rs`
    - `cli/src/services/hooks/claude_transcript/tests.rs`
    - `cli/src/services/hooks/claude_observation.rs`
    - `cli/src/services/hooks/claude_observation/tests.rs`
    - `cli/src/services/hooks/fixtures/claude/README.md`
    - `cli/src/services/hooks/fixtures/claude/2.1.346/transcript-CL-E36-model-calls.jsonl` (new)
    - `cli/src/services/hooks/fixtures/claude/2.1.346/transcript-CL-E31-model-calls.jsonl` (new)
    - `context/plans/sce-206-claude-usage-capture.md` (this record)
  - Result:
    - `claude_transcript::model_call` provides `read_claude_model_call_records(path)` and `read_model_call_records_from(reader)`. The reader returns one `ClaudeModelCallFact` for each `model_call` `came` attachment, in file order and without deduplication. A fact carries `source` (`Option<ClaudeModelCallSource>`: `Compact` or `Other(String)`), `request_id`, `is_aborted`, `stop_reason`, `model_id`, `counters`, and `iterations`. It has no message id. `model_id` is normalized with `normalize_claude_model_id`.
    - The reader reuses `read_capped_record`, `usage_counters`, a new shared `usage_iterations` helper (factored out of `usage_snapshot`), and `ClaudeTranscriptReadError`. It skips oversized, unterminated, malformed, and non-`model_call` records, and it keeps reading.
    - A `came` gets its model by following `parentUuid` to the nearest `sent` attachment in the same file. The walk stops without a model at an earlier `came`, so a call never borrows the previous call's model. It also stops on a cycle or a broken chain.
    - `claude_observation::model_call_records_in(subagents_dir)` lists regular files named `*.record` with a non-empty stem under `subagents_dir/model-calls`, in sorted order. It returns an empty list when the directory is missing.
    - No hook path calls the reader or discovery.
  - Verify outcomes:
    - `… test … claude_model_call`: passed (12 passed, 0 failed: 9 reader tests and 3 discovery tests).
    - `… clippy … --all-targets -- -D warnings`: passed (clean).
    - Additional checks:
      - `fmt -- --check`: clean.
      - `claude_transcript`: 45 passed.
      - `claude_model_usage`: 30 passed.
      - `claude_observation`: 51 passed.
      - `claude_fixture`: 4 passed.
      - `git diff origin/main --stat -- cli/migrations cli/src/services/agent_trace_db/mod.rs cli/src/services/sync cli/src/services/agent_trace_export`: empty.
      - Mutation check: without the stop at an earlier `came`, `claude_model_call_with_missing_sent_record_does_not_borrow_the_previous_call_model` fails.
  - Deviations and assumptions:
    - The reader's items live in an inline `pub mod model_call` inside `claude_transcript.rs`, so one module-level `#[cfg_attr(not(test), expect(dead_code, reason = "…SCE-209…"))]` covers them. Per-item attributes would need about ten, and a crate-level re-export triggers `unused_imports`. The attribute is `cfg_attr(not(test))` because the test build uses the items. `model_call_records_in` carries the same attribute. SCE-209 must remove both attributes.
    - `model_call_records_in` uses `anyhow`, the same as its neighbor `subagent_transcripts_in`.
    - The source is typed `Compact` or `Other(String)`. Only `compact` is evidenced on 2.1.346.
    - Fixture names follow `transcript-<experiment>-<session>.jsonl`, with `model-calls` as the session. The CL-E31 line source is `transcripts.jsonl` (`transcript:A model-calls`).
  - Context impact: localized and additive. It affects `context/sce/agent-trace-hooks-command-routing.md`, which should record that the reader and discovery exist without a hook caller and that compaction usage is not captured until SCE-209. It affects `context/glossary.md` (`fork copy`, `model_call record`). No root context change is expected beyond the glossary.
  - Context synchronization: synced

## Open questions

- Should a fork-copied completed message stay unpersisted when the original session was never captured? This plan drops it, following the ticket. The cost is that usage from a session SCE did not observe stays unrecorded even though Claude reports exact counters for it. The alternative is to persist only copies whose `stop_reason` is present, but then the copying session owns usage it did not cause.
- Should the reader without a caller ship with `#[expect(dead_code)]`? The smaller alternative is to keep it out of this PR and land it with its first caller in SCE-209. The ticket asks for it here, so this plan keeps it.

## Validation Report

**Status:** validated  
**Date:** 2026-12-17

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (clean)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (clean)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (1138 passed, 0 failed, 1 ignored; 2 and 1 passed in the other targets)
- `nix run .#pkl-check-generated` -> exit 0 (ephemeral Pkl generation passed, 181 files)
- `nix flake check` -> exit 0 (all checks passed; non-host systems omitted)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage_fork_copy` -> exit 0 (7 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage` -> exit 0 (30 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript` -> exit 0 (45 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_call` -> exit 0 (12 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation` -> exit 0 (52 passed)
- `git diff origin/main --stat -- cli/migrations cli/src/services/agent_trace_db/mod.rs cli/src/services/sync cli/src/services/agent_trace_export` -> exit 0 (empty)
- `git status --short --untracked-files=all` -> exit 0 (clean before this report was written; no leftover temporary or untracked files)

### Success-criteria verification

- [x] AC1: CL-E36 original-then-fork regression -> `claude_model_usage_fork_copy` 7 passed, including `..._original_then_fork_adds_only_the_fork_message` and `..._cl_e36_original_keeps_the_provisional_interrupted_snapshot`.
- [x] AC2: Completed-message dedup unchanged -> `claude_model_usage` 30 passed and `claude_transcript` 45 passed, including `..._requires_both_session_ids_present_and_different` and `..._repeated_scans_add_no_rows`.
- [x] AC3: Fork-only capture stores no copied usage; copies kept as evidence -> `..._fork_only_stores_no_copied_usage` and `..._cl_e36_fork_keeps_copies_as_evidence_with_copied_counters` passed.
- [x] AC4: `model_call` reader parses CL-E36/CL-E31 into one fact per `came` -> `claude_model_call` 12 passed, including `..._cl_e36_and_cl_e31_compaction_records_yield_one_fact_per_came` and `..._missing_request_id_outcome_and_counters_stay_absent`.
- [x] AC5: Bounded reading, typed errors, sorted discovery -> `..._skips_unreadable_and_foreign_records_and_keeps_reading`, `..._open_and_read_failures_are_typed_errors`, `..._discovery_lists_only_record_files_in_sorted_order`, `..._discovery_without_directory_is_empty` passed within the 12 `claude_model_call` tests.
- [x] AC6: No persistence/export change -> scoped `git diff origin/main --stat` empty; `claude_observation` 52 passed.

### Failed checks and follow-ups

- None.

### Residual risks

- Rows stored before this change for fork copies are not repaired (out of scope per plan).
- Fork-copied completed messages from never-captured original sessions remain unrecorded (open question in plan).
- `#[expect(dead_code)]` attributes on the `model_call` reader and discovery must be removed by SCE-209.
