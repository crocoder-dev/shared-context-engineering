# Plan: claude-model-usage-observations

## Change summary

Record Claude token usage per model invocation in the existing local
`agent_observations` table. One model invocation is one Anthropic API call. It
is identified by the transcript `message.id`. A new `ClaudeModelUsage` variant of
`AgentObservationPayload` stores one usage snapshot of one invocation. The
existing `sce hooks claude-observation` intake streams the whole Claude
transcript with bounded memory and appends usage snapshots on `Stop`,
`StopFailure`, `SubagentStop`, `SessionEnd`, and `UserPromptSubmit`.

Insertion is idempotent without transcript cursors or new state. The
`observation_id` of a usage snapshot is a deterministic hash of the snapshot's
invocation identity and measurements. It excludes the session, the agent, the
transcript timestamp, and the hook time. A multi-row
`INSERT ... ON CONFLICT (observation_id) DO NOTHING` against the existing
`UNIQUE` constraint ignores every snapshot already stored. The hash is only a
deduplication key. It never selects a snapshot. The table stays append-only. A
different snapshot of the same invocation is a new row. Each snapshot stores the
transcript timestamp and its completeness, so a later consumer can select the
authoritative snapshot per invocation. This plan adds no production read or
aggregation API; tests prove the selection semantics, and ClickHouse implements
the aggregation later. This extends `context/plans/agent-observations.md` and
`context/plans/claude-lifecycle-observations.md`. It needs no migration.

### Transcript evidence (inspected 2026-12-04)

The findings below come from 683 local Claude transcripts (Claude Code
2.1.309 and 2.1.329, 22,842 invocations) and from the Dash0 reader that
`context/plans/claude-sce-owned-telemetry.md` cites
(`internal/transcript/transcript.go` at `093fb794`). Only parsing findings are
reused. The checkpoint, lock, session-state, span, pricing, and export
architecture of that plan is not reused.

- **Streaming.** Claude writes one `type: "assistant"` record per content block.
  All records of one invocation share `message.id`, the top-level `requestId`,
  and the usage. A record written before the stream finishes has
  `message.stop_reason: null` and a smaller `output_tokens`. 12 invocations had
  only such records, for example `output_tokens: 3`, which is an interrupted call.
- **Usage fields.** `usage` holds `input_tokens`, `output_tokens`,
  `cache_read_input_tokens`, `cache_creation_input_tokens`, an optional
  `cache_creation` object with `ephemeral_5m_input_tokens` and
  `ephemeral_1h_input_tokens`, and `iterations`.
- **Fallback iterations.** Each `iterations` entry carries `input_tokens`,
  `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`,
  `cache_creation`, and `type: "message"`. No entry carries a model ID. The
  record carries one `message.model` and one `requestedModel`. Dash0 reports
  that on a fallback retry the top-level fields mirror only the final attempt.
  So the model of a non-final attempt cannot be determined from the transcript.
  All 47,551 local records had 0 or 1 iterations, and every single iteration
  equaled the top-level counters.
- **Synthetic records.** They have `message.model: "<synthetic>"`, all-zero
  usage, no `requestId`, and a UUID `message.id`. They are not API calls.
- **Forked subagent.** Its transcript starts with a `fork-context-ref` record
  (`agentId`, `parentSessionId`, `parentLastUuid`). The parent's last invocation
  follows as an assistant record with `parentUuid: null` and the subagent's
  `agentId`, before the subagent's first `user` record. The same `message.id`
  is in the parent's main transcript. All 38 other subagent transcripts start
  with a `user` record.
- **Copied session history.** A session started from another session's history
  copied that history into a new transcript. Each copied record kept its `uuid`,
  `timestamp`, `message`, and `requestId`; only `sessionId` changed. The copy
  holds no fork marker or origin field. Recovering the original owner would
  require searching sibling transcripts for the same record `uuid`.
- **Ownership otherwise.** Subagent invocations live only in the subagent
  transcript. No `message.id` appeared in more than one transcript except in the
  two copy cases above.
- **Flush lag.** Claude flushes the transcript asynchronously. At `Stop`, the
  final invocation may not be on disk yet (Dash0 `TurnComplete`).
- **Size and speed.** Transcript sizes: p50 1.0 MB, p99 4.3 MB, max 7.4 MB.
  1 of 2,344 turns exceeded 4 MiB, so a tail window can miss usage. A full
  line-by-line parse of the 7.4 MB transcript (712 usage records) took 17 ms
  in CPython with a substring prefilter, and 4 ms for the raw read. T02 measures
  the Rust reader before any cursor or optimization is considered.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [ ] AC1: A `ClaudeModelUsage` payload round-trips through `agent_observations.payload` as tagged JSON (`"type":"claude_model_usage"`). It carries `message_id` and `transcript_timestamp_ms`, and optionally `request_id`, `model_id`, `stop_reason`, `input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `cache_creation_5m_input_tokens`, `cache_creation_1h_input_tokens`, and `iterations`. Each `iterations` entry carries the same optional counters and no model ID. A measurement absent from the transcript is absent from the stored JSON. It is never stored as `0`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`
- [ ] AC2: Transcript extraction streams the whole file one record at a time with the existing 1 MiB record cap. It yields one snapshot per distinct (`message.id`, measurements, `stop_reason`) combination, with `transcript_timestamp_ms` from the first record that carries it. Streamed records with identical usage collapse to one snapshot. A `stop_reason: null` record and a later final record yield two snapshots. Records without `message.id`, synthetic records, records without `usage`, malformed lines, oversized lines, and an unterminated last line yield no snapshot. A record with more than one `usage.iterations` entry keeps the top-level counters and every iteration's counters unchanged and unsummed. `model_id` is the record's `message.model`. The bounded model-resolution reader is unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript`
- [ ] AC3: Usage ownership comes from the transcript, not from hook timing. A main-transcript snapshot is stored with the hook's session and `agent_id = NULL`. A subagent-transcript snapshot is stored with the record's `agentId`. In a subagent transcript, assistant records before the first `user` record are copied fork context and yield no snapshot, so the forked parent invocation is stored only from the parent's main transcript, whichever hook runs first.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`
- [ ] AC4: Usage insertion is idempotent. Replaying a hook adds no row. Rescanning a transcript whose snapshots are stored adds no row. A copied session transcript that repeats stored snapshots adds no row. A new snapshot of a stored invocation adds one row and changes no existing row. Concurrent writers that offer the same snapshots store one row per `observation_id`. No code path updates or deletes an `agent_observations` row.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `rg -n -i '(update|delete).*agent_observations' cli/src cli/migrations` returns no match.
- [ ] AC5: The stored snapshots support one authoritative snapshot per `message_id` without using `observation_id`. The rule, implemented only as a test helper, selects: a snapshot with a `stop_reason` over one without; then the later `transcript_timestamp_ms`; then more measurements present; then the larger `output_tokens`. A test proves that a snapshot with cache measurements is never discarded for one without them, that the result does not depend on row order, and that summing the selected snapshots of a fixture with streamed, progressive, interrupted, forked-subagent, and copied-session records equals the hand-computed per-invocation totals.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `rg -n 'fn .*authoritative' cli/src` matches only `#[cfg(test)]` code.
- [ ] AC6: `sce hooks claude-observation` appends usage snapshots from the main transcript on `Stop`, `StopFailure`, and `UserPromptSubmit`; from the agent's own transcript on `SubagentStop`; and from the main transcript plus every `subagents/agent-*.jsonl` transcript of the session on `SessionEnd`. `SubagentStop` and `SessionEnd` still append their lifecycle observation. Generated Claude settings register `claude-observation` on `Stop`, `StopFailure`, and `UserPromptSubmit`, and the generated output is in sync.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix run .#pkl-check-generated`
- [ ] AC7: Usage capture fails open. A missing, unreadable, or malformed transcript logs an error and returns empty hook output, and the lifecycle observation is still appended. Usage capture writes no file outside the Agent Trace DB, and no export reader or `sce sync` path reads `agent_observations`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `rg -n 'agent_observations' cli/src/services/agent_trace_export cli/src/services/sync cli/src/services/agent_trace_sync` returns no match.
- [ ] AC8: The plan records the measured release-build time and peak memory of usage extraction over the largest local transcript and over a 64 MiB synthetic transcript. Memory stays bounded by the record cap plus one entry per distinct snapshot.
  - Validate: inspection of the T02 completion record in this plan.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of
which criterion they map to.

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- `context/sce/agent-trace-db.md`: the `ClaudeModelUsage` variant, the deterministic usage `observation_id`, the idempotent batch insert, and the authoritative-snapshot rule that consumers must apply.
- `context/sce/agent-trace-db-schema.md`: `observation_id` is UUID v7 for lifecycle observations and a content hash for usage snapshots.
- `context/sce/agent-trace-hooks-command-routing.md`: `claude-observation` usage capture per event, ownership rules, and the new `Stop`, `StopFailure`, and `UserPromptSubmit` registrations.
- `context/sce/claude-model-resolver.md`: the usage reader streams the whole transcript; the model-resolution tail window is unchanged.
- `context/glossary.md`: `model invocation`, `usage snapshot`, and `authoritative usage snapshot`.
- `context/context-map.md`: the `agent-trace-db.md` annotation names Claude model usage.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/mod.rs`, `repository.rs`, and `agent_observation_tests.rs`; `cli/src/services/hooks/claude_transcript.rs`; `cli/src/services/hooks/claude_observation.rs`; `config/pkl/renderers/claude-content.pkl` and its generated outputs; test fixtures next to those modules; the context files listed under Context sync.
- **Out of scope:** pricing and cost; OTEL metrics or spans; `sce sync`, export readers, ClickHouse, and backend changes; a production read or aggregation API; Codex, OpenCode, and Pi usage; the `claude_model_state` register, the Claude model resolver chain, and the bounded model-resolution reader; workarounds for the Turso multiprocess WAL defect in `context/reports/claude-observation-multiprocess.md`, which is fixed upstream.
- **Constraints:** No new table, migration, dependency, state file, lock file, transcript cursor, or polling. Use the existing `sha2` dependency. Reuse `read_capped_record` and `CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES`. Usage capture must not change lifecycle observations, model-state writes, or hook output. Follow the repository Rust conventions: concrete types, typed errors where they add meaning, no `dyn Trait`.
- **Non-goal:** a usage framework, an ownership registry, a cross-harness abstraction, a local aggregate, a summing of snapshots or iterations, a per-iteration model guess, or an update of a stored snapshot.

## Assumptions

- The invocation key is `message.id`. It is required. A record without it is skipped. Local data had no assistant record without it.
- The usage `observation_id` is `claude-usage-` followed by the lowercase SHA-256 hex digest of the serialized payload without `transcript_timestamp_ms`. Copies of one snapshot can carry different timestamps, and they must still collide. Lifecycle observations keep UUID v7 IDs.
- `transcript_timestamp_ms` is the record `timestamp` in Unix milliseconds. A record without a parseable timestamp yields no snapshot, because a snapshot without transcript order cannot be ranked.
- An interrupted invocation keeps its in-progress snapshot as the authoritative one. It undercounts output tokens that the transcript never recorded. The value stays as recorded and is not estimated.
- `model_id` uses the existing `normalize_claude_model_id` form (`claude/<model>`). For an invocation with more than one iteration, `model_id` is the model of the final attempt only. The iterations keep their measurements, but which model consumed them is unknown. This limitation is documented in `context/sce/agent-trace-db.md`.
- Copied session history is not recognized as a copy. Its snapshots collide with the original's rows when the original session's usage was captured first. A copy is always created after the original's turns ended, so the original's `Stop` normally captured them first. If the original was never captured in this repository database, for example before SCE was installed, the copied session owns those snapshots. This limitation is documented instead of searching sibling transcripts.
- Full-transcript streaming may store history that predates SCE installation once. It is counted once, not twice.
- Every hook offers every snapshot of the scanned transcript. The insert is split into statements below the SQLite parameter limit; each statement is idempotent. Pre-filtering stored IDs is an optimization and waits for the T02 measurement.
- `UserPromptSubmit` recovers only the main transcript. Interrupted subagents without `SubagentStop` are recovered by the `SessionEnd` sweep. If `SessionEnd` exceeds its 1.5 s hook timeout, a later resume's hooks capture the rest.
- Every Claude hook payload carries `transcript_path`. `SubagentStop` resolves the subagent transcript from `agent_transcript_path` when present, otherwise from `claude_subagent_transcript_path`.

## Task stack

- [ ] T01: `Store idempotent Claude model usage snapshots` (status:todo)
  - Task ID: T01
  - Scope: In — the `ClaudeModelUsage` variant of `AgentObservationPayload` and its iteration type, with `Option` measurements omitted when absent; the deterministic `claude-usage-<sha256>` observation ID over the payload without `transcript_timestamp_ms`; `RepositoryAgentTraceDb::insert_claude_model_usage_snapshots`, multi-row `INSERT ... ON CONFLICT (observation_id) DO NOTHING` statements in the style of `insert_messages_with`, split below the parameter limit; a `#[cfg(test)]` authoritative-snapshot helper implementing the AC5 rule; tests in `agent_observation_tests.rs`, including concurrent inserts from independent handles. Out — transcript parsing, hook wiring, production read APIs, migrations.
  - Dependencies: none
  - Done when: the variant round-trips with absent fields omitted; snapshots that differ only in timestamp, session, or agent share one ID; inserting the same snapshots twice adds no row; a distinct snapshot adds one row; concurrent inserts store one row per ID; the test helper applies the AC5 rule without reading `observation_id`; lifecycle observations still get UUID v7 IDs.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
  - Context synchronization: pending

- [ ] T02: `Stream Claude usage snapshots from transcripts` (status:todo)
  - Task ID: T02
  - Scope: In — a streaming function in `claude_transcript.rs` that reads the whole transcript one record at a time through `read_capped_record`; skips an unterminated last line, malformed and oversized lines, non-assistant records, records without `message.id`, `usage`, or a parseable `timestamp`, `<synthetic>` records, and assistant records before the first `user` record of a subagent transcript; preserves top-level and iteration measurements unsummed; and returns deduplicated `ClaudeModelUsage` snapshots with the record `agentId`. Fixture tests cover streamed duplicates, progressive and interrupted snapshots, missing `requestId`, missing `cache_creation`, multiple iterations, a forked-subagent transcript, a copied session transcript, a compaction replay, a partial last line, and a usage record beyond the old 4 MiB window. Record the release-build time and peak memory over the largest local transcript and a 64 MiB synthetic transcript in this task's completion record. Out — database writes, hook wiring, and changes to the model-resolution reader.
  - Dependencies: T01
  - Done when: each AC2 and AC3 extraction case has a passing test; the existing `claude_transcript` tests pass unchanged; the measurements are recorded.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript`
  - Context synchronization: pending

- [ ] T03: `Capture Claude usage in the claude-observation hook` (status:todo)
  - Task ID: T03
  - Scope: In — `claude_observation.rs`: recognize `Stop`, `StopFailure`, and `UserPromptSubmit` as usage-only events; select transcripts per AC6; insert snapshots after the lifecycle observation when one applies; log failures fail-open with a dedicated event ID; register `claude-observation` on `Stop`, `StopFailure`, and `UserPromptSubmit` in `config/pkl/renderers/claude-content.pkl` and regenerate outputs. Out — changes to lifecycle variants, model state, or other hooks.
  - Dependencies: T01, T02
  - Done when: hook tests cover each event's transcript selection, replay with no new rows, a resumed session that rescans stored history with no new rows, a late-flushed snapshot captured by the next `UserPromptSubmit`, an interrupted subagent captured by `SessionEnd`, parallel subagents with separate `SubagentStop` events, a forked subagent whose `SubagentStop` runs before the parent's `Stop` with the parent invocation stored under the main agent, and fail-open on a missing transcript; generated settings are in sync.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix run .#pkl-check-generated`
  - Context synchronization: pending

## Open questions

- The forked-subagent rule (skip assistant records before the first `user` record) rests on one local forked-subagent transcript. If more samples show copied context in another layout, the rule needs revision before T02 lands. A real forked-subagent fixture captured during T02 would settle it.
