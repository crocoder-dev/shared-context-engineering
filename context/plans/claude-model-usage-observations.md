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
`observation_id` of a usage snapshot is a deterministic hash of the whole stored
payload. The payload holds no session, agent, transcript timestamp, or hook
time, so every copy of one snapshot has the same ID and the same stored content,
whichever copy is inserted first. A multi-row
`INSERT ... ON CONFLICT (observation_id) DO NOTHING` against the existing
`UNIQUE` constraint ignores every snapshot already stored. The hash is only a
deduplication key. It never selects a snapshot. The table stays append-only. A
different snapshot of the same invocation is a new row. The authoritative
snapshot of an invocation is defined by finality and measurement dominance, not
by timestamps or row order. An invocation whose snapshots conflict has no
authoritative snapshot. This plan adds no production read or aggregation API;
tests prove the selection semantics, and ClickHouse implements the aggregation
later. This extends `context/plans/agent-observations.md` and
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
  No local invocation had records with different usage. Every record of every
  invocation carried the same set of usage fields. In the local data, two
  snapshots of one invocation were therefore never observed together. A
  conflict between snapshots is not expected, and the selection rule treats it
  as unresolved instead of guessing.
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
  `timestamp`, `message`, and `requestId`; only `sessionId` changed. The
  forked-subagent copy also kept the original `timestamp` and `message`. The
  session copy holds no fork marker or origin field. Recovering the original owner would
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

- [x] AC1: A `ClaudeModelUsage` payload round-trips through `agent_observations.payload` as tagged JSON (`"type":"claude_model_usage"`). It carries `message_id`, and optionally `request_id`, `model_id`, `stop_reason`, `input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens`, `cache_creation_5m_input_tokens`, `cache_creation_1h_input_tokens`, and `iterations`. Each `iterations` entry carries the same optional counters and no model ID. A measurement absent from the transcript is absent from the stored JSON. It is never stored as `0`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`
- [x] AC2: Transcript extraction streams the whole file one record at a time with the existing 1 MiB record cap. It yields one snapshot per distinct payload, that is, per distinct combination of `message.id`, `requestId`, model, `stop_reason`, and measurements. The payload holds no timestamp. Streamed records with identical usage collapse to one snapshot. A `stop_reason: null` record and a later final record yield two snapshots. Records without `message.id`, synthetic records, records without `usage`, malformed lines, oversized lines, and an unterminated last line yield no snapshot. A record with more than one `usage.iterations` entry keeps the top-level counters and every iteration's counters unchanged and unsummed. `model_id` is the record's `message.model`. The bounded model-resolution reader is unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript`
- [x] AC3: Usage ownership comes from the transcript, not from hook timing. A main-transcript snapshot is stored with the hook's session and `agent_id = NULL`. A subagent-transcript snapshot is stored with the record's `agentId`. In a subagent transcript, assistant records before the first `user` record are copied fork context and yield no snapshot, so the forked parent invocation is stored only from the parent's main transcript, whichever hook runs first.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`
- [x] AC4: Usage insertion is idempotent. Replaying a hook adds no row. Rescanning a transcript whose snapshots are stored adds no row. A copied session transcript that repeats stored snapshots adds no row. Inserting an original snapshot and its copy in either order stores one row with the same `observation_id` and a byte-identical `payload`. The row's `session_id`, `agent_id`, and `observed_at_ms` keep the values from the first successful insert. A new snapshot of a stored invocation adds one row and changes no existing row. Concurrent writers that offer the same snapshots store one row per `observation_id`. No code path updates or deletes an `agent_observations` row.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `rg -n -i '(update|delete).*agent_observations' cli/src cli/migrations` returns no match.
- [x] AC6: `sce hooks claude-observation` appends usage snapshots from the main transcript on `Stop`, `StopFailure`, and `UserPromptSubmit`; from the agent's own transcript on `SubagentStop`; and from the main transcript plus every `subagents/agent-*.jsonl` transcript of the session on `SessionEnd`. `SubagentStop` and `SessionEnd` still append their lifecycle observation. Recovery of an interrupted subagent without `SubagentStop` is best effort. Only a `SessionEnd` sweep reads subagent transcripts. Generated Claude settings register `claude-observation` on `Stop`, `StopFailure`, and `UserPromptSubmit`, and the generated output is in sync.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix run .#pkl-check-generated`
- [x] AC7: Usage capture fails open. A missing, unreadable, or malformed transcript logs an error and returns empty hook output, and the lifecycle observation is still appended. Usage capture writes no file outside the Agent Trace DB, and no export reader or `sce sync` path reads `agent_observations`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `rg -n 'agent_observations' cli/src/services/agent_trace_export cli/src/services/sync cli/src/services/agent_trace_sync` returns no match.
- [x] AC8: The plan records the measured release-build time and peak memory of usage extraction over the largest local transcript and over a 64 MiB synthetic transcript. Memory stays bounded by the record cap plus one entry per distinct snapshot.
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

- `context/sce/agent-trace-db.md`: the `ClaudeModelUsage` variant, the deterministic usage `observation_id`, the idempotent batch insert, the authoritative-snapshot and conflict rule that consumers must apply, and the documented limitations: fallback-iteration model identity, copied-session ownership, and best-effort subagent recovery.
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
- The usage `observation_id` is `claude-usage-` followed by the lowercase SHA-256 hex digest of the serialized payload. Lifecycle observations keep UUID v7 IDs.
- The payload stores no transcript timestamp. Copied records kept their original timestamps in the observed session and subagent copies, but a stored timestamp would still depend on which copy was inserted first if a copy ever differed. Selection does not need a timestamp, because finality and measurement dominance order the snapshots of one invocation.
- An interrupted invocation has only in-progress snapshots. The dominating one is authoritative. It undercounts output tokens that the transcript never recorded. The value stays as recorded and is not estimated.
- The local data held no invocation with two different snapshots. The dominance rule therefore rests on the streaming behavior that Dash0 documents and on the 12 interrupted calls. It does not rest on an observed progressive pair. Real conflicts, if any, surface as conflicted invocations and are not resolved silently.
- `model_id` uses the existing `normalize_claude_model_id` form (`claude/<model>`). For an invocation with more than one iteration, `model_id` is the model of the final attempt only. The iterations keep their measurements, but which model consumed them is unknown. This limitation is documented in `context/sce/agent-trace-db.md`.
- Copied session history is not recognized as a copy. Its snapshots collide with the original's rows when the original session's usage was captured first. A copy is always created after the original's turns ended, so the original's `Stop` normally captured them first. If the original was never captured in this repository database, for example before SCE was installed, the copied session owns those snapshots. This limitation is documented instead of searching sibling transcripts.
- Full-transcript streaming may store history that predates SCE installation once. It is counted once, not twice.
- Every hook offers every snapshot of the scanned transcript. The insert is split into statements below the SQLite parameter limit; each statement is idempotent. Pre-filtering stored IDs is an optimization and waits for the T02 measurement.
- `UserPromptSubmit`, `Stop`, and `StopFailure` read only the main transcript. Subagent transcripts are read only on that subagent's `SubagentStop` and by a `SessionEnd` sweep. Recovery of an interrupted subagent without `SubagentStop` is therefore best effort. It succeeds only when a `SessionEnd` sweep for that session completes. A sweep that exceeds the 1.5 s hook timeout, or a session that never emits `SessionEnd`, can leave those snapshots unrecorded. A resumed session recovers them only if it later reaches a `SessionEnd` that completes. This limitation is documented, and no extra recovery mechanism is added.
- Every Claude hook payload carries `transcript_path`. `SubagentStop` resolves the subagent transcript from `agent_transcript_path` when present, otherwise from `claude_subagent_transcript_path`.

## Task stack

- [x] T01: `Store idempotent Claude model usage snapshots` (status:done)
  - Task ID: T01
  - Scope: In — the `ClaudeModelUsage` variant of `AgentObservationPayload` and its iteration type, with `Option` measurements omitted when absent; the deterministic `claude-usage-<sha256>` observation ID over the whole payload; `RepositoryAgentTraceDb::insert_claude_model_usage_snapshots`, multi-row `INSERT ... ON CONFLICT (observation_id) DO NOTHING` statements in the style of `insert_messages_with`, split below the parameter limit; a `#[cfg(test)]` helper that returns a resolved measurement set or a conflict per `message_id` under the AC5 rule; tests in `agent_observation_tests.rs`, including concurrent inserts from independent handles. Out — transcript parsing, hook wiring, production read APIs, migrations.
  - Dependencies: none
  - Done when:
    - The variant round-trips with absent fields omitted.
    - The same snapshot offered under different session or agent IDs shares one ID.
    - Replaying an original snapshot and its copy in both insertion orders (original then copy, copy then original) stores one row with the same `observation_id` and a byte-identical `payload`. Its `session_id`, `agent_id`, and `observed_at_ms` keep the values from the first successful insert.
    - Inserting the same snapshots twice adds no row, and a distinct snapshot adds one row.
    - Concurrent inserts store one row per ID.
    - The test helper passes every AC5 case, including:
      - a newer final snapshot that lacks measurements the older one has, which resolves to the older one when it dominates and is conflicted otherwise;
      - incomparable final snapshots with cache read/creation of 200/100 and 100/200, which are conflicted;
      - final snapshots with cache read/creation of 100/100 and 200/100, which resolve to the 200/100 snapshot.
    - Every row permutation gives the same result, and the helper reads no `observation_id`.
    - Lifecycle observations still get UUID v7 IDs.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
  - Completed: 2026-12-04
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/repository.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/hooks/claude_observation.rs`, `context/plans/claude-model-usage-observations.md`
  - Result: Added `AgentObservationPayload::ClaudeModelUsage(ClaudeModelUsageSnapshot)` with `ClaudeModelUsageCounters` (flattened top-level counters and the `iterations` entry type); every measurement is an `Option<u64>` omitted when absent. Usage rows get `observation_id` `claude-usage-<sha256 hex of the serialized payload>`. `RepositoryAgentTraceDb::insert_claude_model_usage_snapshots(Vec<ClaudeModelUsageInsert>)` writes multi-row `INSERT ... ON CONFLICT (observation_id) DO NOTHING` statements of at most 150 rows (900 parameters) through `execute_idempotent_write` and returns the number of inserted rows. The `#[cfg(test)]` resolver `resolve_authoritative_usage` in `agent_observation_tests.rs` implements the AC5 rule over payloads only. Lifecycle observations keep UUID v7 IDs.
  - Deviations: `claude_observation.rs` received one match arm (`ClaudeModelUsage(_) => return None` in the model-state derivation) so the exhaustive match compiles; no behavior change. The insert function, insert type, and repository method carry `#[allow(dead_code)]` until T03 wires them. `ClaudeModelUsageCounters` carries `#[allow(clippy::struct_field_names)]` because AC1 fixes the `*_tokens` names.
  - Verify results: `claude_model_usage` — passed (13 tests); `agent_observation` — passed (15 tests); `claude_observation` — passed (8 tests); `clippy --all-targets -D warnings` — passed; `fmt --check` — passed. AC4 `rg` for update/delete of `agent_observations` — no match. AC5 `rg -n 'fn .*authoritative' cli/src` also matches pre-existing, unrelated `open_authoritative_db` functions in `cli/src/services/mutation_trace/runtime/ref_maintenance.rs`; the usage resolver itself is only in `#[cfg(test)]` code. `/validate` needs that check narrowed (for example to `authoritative_usage`).
  - Context impact: localized to the Agent Trace DB domain — new `ClaudeModelUsage` payload variant, content-hash `observation_id` for usage snapshots, idempotent batch insert, and the test-defined authoritative/conflict rule (`context/sce/agent-trace-db.md`, `context/sce/agent-trace-db-schema.md`, glossary terms).
  - Context synchronization: synced

- [x] T02: `Stream Claude usage snapshots from transcripts` (status:done)
  - Task ID: T02
  - Scope: In — a streaming function in `claude_transcript.rs` that reads the whole transcript one record at a time through `read_capped_record`; skips an unterminated last line, malformed and oversized lines, non-assistant records, records without `message.id` or `usage`, `<synthetic>` records, and assistant records before the first `user` record of a subagent transcript; preserves top-level and iteration measurements unsummed; and returns deduplicated `ClaudeModelUsage` snapshots with the record `agentId`. Fixture tests cover streamed duplicates, progressive and interrupted snapshots, missing `requestId`, missing `cache_creation`, multiple iterations, a forked-subagent transcript, a copied session transcript, a compaction replay, a partial last line, and a usage record beyond the old 4 MiB window. Record the release-build time and peak memory over the largest local transcript and a 64 MiB synthetic transcript in this task's completion record. Out — database writes, hook wiring, and changes to the model-resolution reader.
  - Dependencies: T01
  - Done when: each AC2 and AC3 extraction case has a passing test; the existing `claude_transcript` tests pass unchanged; the measurements are recorded.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript`
  - Completed: 2026-12-04
  - Files changed: `cli/src/services/hooks/claude_transcript.rs`, `cli/src/services/agent_trace_db/mod.rs`, `context/plans/claude-model-usage-observations.md`
  - Result: Added `read_claude_transcript_usage_snapshots(path, ClaudeTranscriptKind)` and the generic `read_usage_snapshots_from<R: Read>` core in `claude_transcript.rs`. The reader streams the whole transcript through `read_capped_record` with `CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES`. It deserializes each record into a minimal typed struct and returns `ClaudeTranscriptUsageSnapshot { agent_id, snapshot }` values that are distinct and in first-seen order, deduplicated with a `HashSet`. `ClaudeTranscriptKind::Main` yields `agent_id = None`. `ClaudeTranscriptKind::Subagent` yields the record `agentId` and skips assistant records before the first `user` record. `model_id` uses `normalize_claude_model_id`. Counters and `iterations` entries are copied as recorded; a non-u64 or missing value stays absent. `read_capped_record` now reports `RecordRead::Unterminated` for a final line without a newline; the usage reader skips it, and the model-resolution reader still parses it as before (new test `claude_transcript_bounds_unterminated_last_line_still_resolves_tool_use_model`). `ClaudeModelUsageSnapshot` and `ClaudeModelUsageCounters` now derive `Hash`.
  - Measurements (release build, `/usr/bin/time` via `nix run nixpkgs#time`, three runs each, reader wall time from `Instant` inside a temporary ignored test that was removed afterwards; the test-harness baseline with an empty transcript was 18.3–18.5 MB max RSS):
    - Largest local transcript (7,382,849 bytes, 712 usage records): 316 snapshots, 8.6–10.3 ms, 26.5–26.7 MB max RSS.
    - 64 MiB synthetic transcript (the largest transcript concatenated 10 times with per-copy `message.id` prefixes, truncated to 67,108,864 bytes with an unterminated last line): 2,852 snapshots, 75.6–76.2 ms, 28.5 MB max RSS.
    - Peak memory grows by about 2 MB for 9× the input, so it is bounded by the record cap plus the distinct-snapshot set, not by file size. No cursor or pre-filter of stored IDs is needed.
  - Deviations: The transcript kind is an explicit caller parameter (`ClaudeTranscriptKind`) instead of being detected from the content. `ClaudeTranscriptKind` and `read_claude_transcript_usage_snapshots` carry `#[allow(dead_code)]` until T03 wires them. An empty `iterations` array stays present as an empty list, and a non-object iteration entry keeps its position with all counters absent. The open question about the forked-subagent layout was checked against the local `fork-context-ref` transcript, which has the layout `fork-context-ref` → assistant (`parentUuid: null`) → `user`. That layout matches the rule and the fixture.
  - Verify results: `claude_model_usage` — passed (29 tests: 16 new transcript tests plus 13 T01 tests). `claude_transcript` — passed (28 tests: 11 pre-existing tests unchanged, plus the new unterminated-line bounds test and the 16 usage tests). `clippy --all-targets -D warnings` — passed. `fmt --check` — passed.
  - Context impact: localized to the Claude transcript reader. A new whole-transcript usage reader exists beside the unchanged model-resolution tail-window reader (`context/sce/claude-model-resolver.md`), and it carries the transcript ownership rules (main versus subagent, fork-context skip) that `context/sce/agent-trace-db.md` and `agent-trace-hooks-command-routing.md` will reference once T03 wires the hook.
  - Context synchronization: synced

- [x] T03: `Capture Claude usage in the claude-observation hook` (status:done)
  - Task ID: T03
  - Scope: In — `claude_observation.rs`: recognize `Stop`, `StopFailure`, and `UserPromptSubmit` as usage-only events; select transcripts per AC6; insert snapshots after the lifecycle observation when one applies; log failures fail-open with a dedicated event ID; register `claude-observation` on `Stop`, `StopFailure`, and `UserPromptSubmit` in `config/pkl/renderers/claude-content.pkl` and regenerate outputs. Out — changes to lifecycle variants, model state, or other hooks.
  - Dependencies: T01, T02
  - Done when: hook tests cover each event's transcript selection, replay with no new rows, a resumed session that rescans stored history with no new rows, a late-flushed snapshot captured by the next `UserPromptSubmit`, an interrupted subagent captured by a completed `SessionEnd` sweep, an interrupted subagent that `UserPromptSubmit` and `Stop` do not capture, parallel subagents with separate `SubagentStop` events, a forked subagent whose `SubagentStop` runs before the parent's `Stop` with the parent invocation stored under the main agent, and fail-open on a missing transcript; generated settings are in sync.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation`; `nix run .#pkl-check-generated`
  - Completed: 2026-12-04
  - Files changed: `cli/src/services/hooks/claude_observation.rs`, `cli/src/services/hooks/claude_model_resolver.rs`, `cli/src/services/hooks/claude_transcript.rs`, `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/repository.rs`, `config/pkl/renderers/claude-content.pkl`, `.claude/settings.json`, `context/plans/claude-model-usage-observations.md`
  - Result: `claude_observation.rs` maps each hook event to a `UsageCapture` mode. `Stop`, `StopFailure`, and `UserPromptSubmit` map to `MainTranscript` and are usage-only events. `SubagentStop` maps to `SubagentTranscript`, which uses `agent_transcript_path` or else `claude_subagent_transcript_path`. `SessionEnd` maps to `SessionSweep`, which reads the main transcript and then every `agent-*.jsonl` in the session `subagents` directory, in sorted order; a missing directory means the session has no subagents. Other unrecognized events still return before the database opens. The lifecycle observation and model-state write run first, unchanged. Usage capture follows. It reads and persists each transcript independently: `read_claude_transcript_usage_snapshots` (which already deduplicates) followed by one `insert_claude_model_usage_snapshots` call with the hook session, the record `agent_id`, and the hook time. A failed transcript, or a failed `SessionEnd` subagent-directory discovery, is logged and does not discard usage from the other transcripts; the main transcript is persisted before the sweep lists subagents. Every usage failure is logged fail-open as `sce.hooks.claude_observation.usage_capture_failed`, and hook output stays empty. `claude-content.pkl` registers `claude-observation` on `UserPromptSubmit`, `Stop`, and `StopFailure`. The T03 `dead_code` allowances were removed.
  - Deviations: `claude_model_resolver.rs` gained `claude_subagents_dir`, extracted from `claude_subagent_transcript_path` with the same safe-path rules and no behavior change, so the `SessionEnd` sweep resolves the directory the same way. The tracked installed `.claude/settings.json` was updated to the key-sorted generated settings; that diff is only the three new registrations. Existing tests were adjusted to the new behavior: the "unrecognized event" test now uses `Notification` instead of `Stop`, and the lifecycle `SessionEnd`/`SubagentStop` cases point at empty transcripts in the fixture directory.
  - Verify results: `claude_observation` — passed (16 tests, 8 new, including `SubagentStop` hooks run in parallel on separate threads, main usage kept when subagent discovery fails, and each sweep transcript persisted despite an unreadable sibling or a missing main transcript; per-event transcript selection with replay, late flush plus resumed rescan, interrupted subagent captured only by the `SessionEnd` sweep, parallel `SubagentStop`s, forked subagent stopped before the parent `Stop`, and fail-open on a missing transcript or missing `transcript_path`). `nix run .#pkl-check-generated` — passed (181 files). Additional checks also passed: `claude_model_usage` (32), `claude_transcript` (31), `claude_model_resolver` (10), `services::hooks` (185), `clippy --all-targets -D warnings`, and `fmt --check`. The AC7 `rg` over the export and sync paths found no match.
  - Context impact: `context/sce/agent-trace-hooks-command-routing.md` needs `claude-observation` usage capture per event, the ownership rules, the failure event, and the new `Stop`/`StopFailure`/`UserPromptSubmit` registrations. `context/sce/agent-trace-db.md` needs the documented limitations (best-effort subagent recovery through the `SessionEnd` sweep). `context/sce/claude-model-resolver.md` needs the whole-transcript usage reader beside the unchanged tail window and the `claude_subagents_dir` helper.
  - Context synchronization: synced

## Open questions


## Validation Report

**Status:** validated  
**Date:** 2026-12-04

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (no formatting differences)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (971 + 2 + 1 tests passed)
- `nix run .#pkl-check-generated` -> exit 0 (181 files, generated outputs in sync)
- `nix flake check` -> exit 0 (all checks passed for x86_64-linux)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage` -> exit 0 (23 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript` -> exit 0 (27 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation` -> exit 0 (17 passed)
- `rg -n -i '(update|delete).*agent_observations' cli/src cli/migrations` -> exit 1 (no match, as required)
- `rg -n 'agent_observations' cli/src/services/agent_trace_export cli/src/services/sync cli/src/services/agent_trace_sync` -> exit 1 (no match, as required; all three directories exist)

### Success-criteria verification

- [x] AC1: `ClaudeModelUsage` tagged JSON round-trip with absent measurements omitted -> `claude_model_usage_payload_round_trips_with_absent_measurements_omitted` passed
- [x] AC2: whole-transcript streaming extraction with dedup and skip rules -> `claude_model_usage` (23) and `claude_transcript` (27) passed, covering streamed/progressive/unterminated/oversized/synthetic/multi-iteration cases; existing bounded-reader tests pass
- [x] AC3: transcript-based ownership and fork-context skip -> forked-subagent, main-transcript, and subagent-ownership tests passed
- [x] AC4: idempotent append-only insertion -> idempotency, copy-order, and concurrent-insert tests passed; update/delete `rg` returned no match
- [x] AC6: per-event usage capture and settings registration -> `claude_observation` (17) passed; `pkl-check-generated` passed; `.claude/settings.json` registers `claude-observation` on the new events
- [x] AC7: fail-open usage capture and no export/sync reader -> fail-open tests passed; export/sync `rg` returned no match
- [x] AC8: release-build time and peak memory recorded -> inspected T02 completion record: 7.4 MB transcript 8.6–10.3 ms / 26.7 MB RSS; 64 MiB synthetic 75.6–76.2 ms / 28.5 MB RSS

### Failed checks and follow-ups

- None.

### Residual risks

- The dominance rule rests on documented streaming behavior; no progressive snapshot pair was observed locally (plan Assumptions).
- Subagent recovery without `SubagentStop` is best effort through the `SessionEnd` sweep.
- `nix flake check` ran only for x86_64-linux.
