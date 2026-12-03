# Plan: agent-observations

## Change summary

Add one append-only `agent_observations` table to the repository-scoped Agent
Trace database. Each row stores one typed observation from an agent harness. The
`payload` column holds a serialized Rust enum. A new observation type is a new
enum variant, not a new table or migration.

The first producer is the existing `sce hooks claude-model-state` intake in
`cli/src/services/hooks/claude_model_state.rs`. That intake already parses
Claude `SessionStart` and `PostModelSwitch` events into a typed
`ClaudeModelStateObservation` and upserts the `claude_model_state` register.
This plan reuses that parse path. The intake records agent lifecycle
observations, not only model-state changes, so a `SessionStart` event without a
model is also recorded, with no model ID. For each recognized event, the intake
first performs the existing upsert unchanged when one applies, then appends one
`agent_observations` row. Model state is critical for attribution; observations
are supplementary. Each write is attempted independently of the other's result.

This extends existing behavior. The `claude_model_state` table, its guarded
upsert, the bridge-inheritance path, and the Claude model resolver stay as they
are. The new table is local only: no export reader, no `sce sync` stream, and no
backend change.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [x] AC1: A repository Agent Trace DB created or upgraded by `sce setup` has an `agent_observations` table with the columns `id`, `observation_id` (unique), `session_id`, `agent_id` (nullable), `harness`, `observed_at_ms`, and `payload`, recorded under migration ID `009_agent_observations`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
- [x] AC2: An `AgentObservationPayload` value round-trips through the `payload` column: the inserted enum value equals the value read back, and the stored text is the serde JSON form with a variant tag.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
- [x] AC3: A Claude `SessionStart` event appends one `agent_observations` row with `harness = 'claude'`, the `cc_`-prefixed session ID, and a `SessionStart` payload whose `model_id` is the event's model, or absent when the event carries no model. A model-less `SessionStart` never stores a fabricated or bridge-inherited model ID in the payload. A Claude `PostModelSwitch` event appends one row with a model-switch payload that carries both `from_model` and `to_model`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
- [x] AC4: Replaying the same Claude event appends a second observation row. The `claude_model_state` register still holds the same row it held before this change for the same event sequence, including the bridge-inheritance path for a model-less `SessionStart`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
- [x] AC5: When an upsert applies, it runs before the observation append. A failed observation write does not undo or skip the `claude_model_state` upsert, a failed upsert does not skip the observation append, and the hook returns empty output in both cases.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
- [x] AC6: No code path updates or deletes an `agent_observations` row, and no export reader or `sce sync` path reads the table.
  - Validate: `rg -n 'agent_observations' cli/src` shows only the insert, the test reads, and the migration reference; `rg -n 'agent_observations' cli/src/services/agent_trace_export cli/src/services/sync` returns no match.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of
which criterion they map to.

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix flake check`

### Context sync

- `context/sce/agent-trace-db.md`: migration `009_agent_observations`, the insert method, and a Migration-009 upgrade note.
- `context/sce/agent-trace-db-schema.md`: the `agent_observations` table columns.
- `context/sce/agent-trace-hooks-command-routing.md`: `sce hooks claude-model-state` also appends an observation row.
- `context/glossary.md`: `agent observation` and the updated `sce hooks claude-model-state` entry.
- `context/context-map.md`: the `agent-trace-db.md` annotation names `agent_observations`.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/migrations/agent-trace-repository/009_agent_observations.sql`; `cli/src/services/agent_trace_db/mod.rs` and `repository.rs` (payload enum, row struct, insert method); `cli/src/services/hooks/claude_model_state.rs` (append the observation); tests next to those modules; the context files listed under Context sync.
- **Out of scope:** removing or changing `claude_model_state`; changing the Claude model resolver or the bridge-inheritance path; read APIs beyond what tests need; export readers, `sce sync`, and backend changes; observations from Codex, OpenCode, Pi, or other Claude hook events.
- **Constraints:** Hooks never run migrations. Hook readiness requires exact migration-ledger parity, so an existing repository must rerun `sce setup` before hooks write again; document this like the Migration-007 and Migration-008 upgrade notes. The upsert runs first when it applies; both writes are fail-open, and a failure in either must not prevent attempting the other. Use the `serde` and `uuid` dependencies that `cli/Cargo.toml` already declares. Follow the repository Rust conventions: concrete types, no `dyn Trait`.
- **Non-goal:** a generic event framework, an observation trait, a harness registry, a writer abstraction, storage of raw hook payloads, or a transaction that couples the observation insert to the state upsert.

## Assumptions

- `observation_id` is a UUID v7 string generated at write time, as in `cli/src/services/agent_trace.rs`. A replayed hook event therefore appends a new row; the table does not deduplicate events.
- `harness` is the existing `CLAUDE_TOOL_NAME` value `claude` from `cli/src/services/hooks/runtime.rs`.
- `session_id` uses the existing `cc_<session_id>` form. `agent_id` is `NULL` for a main-agent event; the `claude_model_state` register keeps its `""` convention.
- The payload enum uses an internally tagged serde representation, for example `{"type":"claude_session_start",...}`. Variant names carry the harness, so the enum stays one flat type: `ClaudeSessionStart { model_id: Option<String>, source }` and `ClaudeModelSwitch { from_model, to_model, source }`. A `None` `model_id` is omitted from the stored JSON. Model IDs use the existing `claude/` normalization.
- Every recognized `SessionStart` and `PostModelSwitch` event records one observation, including a model-less `SessionStart`. The existing parser checks (required `session_id` and `source`, valid `agent_id`, required switch models) still apply. A model-less `SessionStart` upserts `claude_model_state` only through the existing bridge-inheritance path; its observation still carries no model ID, because the inherited model is derived, not observed.
- The migration uses the requested column set. It adds `CHECK (observed_at_ms >= 0)` to match `claude_model_state` and adds no secondary index, because no reader queries the table yet.

## Task stack

- [x] T01: `Record Claude agent observations in an agent_observations table` (status:done)
  - Task ID: T01
  - Scope: In — migration `009_agent_observations.sql`; `AgentObservationPayload` serde enum with the two Claude variants; an `AgentObservation` insert struct; `RepositoryAgentTraceDb::insert_agent_observation`; `cli/src/services/hooks/claude_model_state.rs`: extend the existing parse to keep `from_model` and to recognize a model-less `SessionStart` with no model ID, open the DB for every recognized event, run the existing `upsert_claude_model_state` call first when it applies (direct observation or bridge inheritance, both unchanged), then append one `AgentObservation`, and log an insert failure under a new `sce.hooks.claude_model_state.agent_observation_write_failed` event; a payload round-trip test, a setup-upgrade test that a pre-009 database gains the table, and hook tests through `run_claude_model_state_from_payload_with` against a temporary repository DB. Out — changes to the bridge-inheritance logic or the resolver, read APIs for production callers, export or sync readers, generated Claude settings, and other harnesses.
  - Dependencies: none
  - Done when: a fresh and an upgraded repository DB both carry the table under migration ID `009_agent_observations`; an inserted payload reads back in a test as the same enum value in tagged JSON form, through a plain `INSERT` with no upsert or update path; `SessionStart` with a model, model-less `SessionStart`, and `PostModelSwitch` each append exactly one row with the expected payload variant, and the model-less row has no model ID; a replay appends a second row; `claude_model_state` contents match the pre-change behavior for the same events; the upsert runs before the append; a forced observation insert failure leaves the upsert applied, a forced upsert failure still appends the observation, and the hook output stays empty in both cases.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_storage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
  - Completed: 2026-12-03
  - Files changed: `cli/migrations/agent-trace-repository/009_agent_observations.sql` (new); `cli/src/services/agent_trace_db/mod.rs`; `cli/src/services/agent_trace_db/repository.rs`; `cli/src/services/agent_trace_db/agent_observation_tests.rs` (new); `cli/src/services/agent_trace_storage/mod.rs`; `cli/src/services/hooks/claude_model_state.rs`; `context/plans/agent-observations.md`
  - Result: Migration `009_agent_observations` creates the `agent_observations` table: `id INTEGER PRIMARY KEY`, `observation_id TEXT NOT NULL UNIQUE`, `session_id`, nullable `agent_id`, `harness`, `observed_at_ms` with `CHECK >= 0`, and `payload`. It adds no index. `AgentObservationPayload` is an internally tagged (`type`, snake_case) serde enum with the variants `ClaudeSessionStart { model_id?, source }` and `ClaudeModelSwitch { from_model, to_model, source }`. `RepositoryAgentTraceDb::insert_agent_observation(AgentObservation)` runs a plain `INSERT` with a UUID v7 `observation_id` (`Uuid::now_v7`). The hook now parses every recognized `SessionStart` and `PostModelSwitch` event into a private `ClaudeLifecycleEvent`, including a model-less `SessionStart`. The hook then opens the DB, runs the unchanged upsert path first (direct observation or bridge inheritance), and appends one observation. Each failure logs separately: an upsert failure under `agent_trace_db_write_failed` and an append failure under `sce.hooks.claude_model_state.agent_observation_write_failed`. The hook output stays empty. Deviation: a bridge-candidate parse error is now logged under `sce.hooks.claude_model_state.error` and skips only the upsert, not the observation. A model-less `SessionStart` now opens the DB even without a bridge candidate.
  - Verify outcome: `agent_observation` passed (5 tests); `agent_trace_storage` passed (9 tests, including the new pre-009 upgrade and hook-refusal tests); `claude_model_state` passed (12 tests: 9 new hook tests cover each variant, replay, bridge inheritance, forced insert and upsert failures, upsert-before-append ordering, and unrecognized-event no-open). Extra task-level checks: `cargo fmt -- --check` clean, `cargo clippy --all-targets -D warnings` clean, `claude_model` filter passed (22 tests), and a grep for `agent_observations` under `agent_trace_export` and `sync` found no match.
  - Context impact: localized-to-agent-trace-domain. Affects `context/sce/agent-trace-db.md`, `context/sce/agent-trace-db-schema.md`, `context/sce/agent-trace-hooks-command-routing.md`, `context/glossary.md`, and `context/context-map.md`. The change adds a new table, migration, insert method, and hook side effect, and needs a Migration-009 upgrade note.
  - Context synchronization: synced

## Open questions

None.

## Validation Report

**Status:** validated  
**Date:** 2026-12-03

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (no formatting diffs)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (944 + 2 + 1 tests passed, 0 failed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation` -> exit 0 (5 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state` -> exit 0 (12 passed)
- `rg -n 'agent_observations' cli/src` -> exit 0 (matches only `INSERT_AGENT_OBSERVATION_SQL` and `#[cfg(test)]` code)
- `rg -n 'agent_observations' cli/src/services/agent_trace_export cli/src/services/sync` -> exit 1 (no match); `cli/src/services/agent_trace_sync` also has no match
- `nix flake check` (working tree) -> exit 1 (the flake's git-filtered source leaves out the two untracked new files, so `cargo fmt` cannot resolve `mod agent_observation_tests`)
- `nix flake check` (scratch copy of the same tree with the two new files staged) -> exit 0 (all checks passed, including `setup-schema-upgrade-check`)

### Success-criteria verification

- [x] AC1: `agent_observations` table with the required columns under migration `009_agent_observations` -> `agent_observation_table_exists_on_fresh_database_under_migration_009` and `agent_observations_setup_upgrades_pre_009_database_and_preserves_rows` passed
- [x] AC2: payload round-trips as tagged serde JSON -> `agent_observation_payload_round_trips_as_tagged_json` passed
- [x] AC3: `SessionStart` (with model, model-less, bridge-inherited) and `PostModelSwitch` append the expected rows -> the matching `claude_model_state` hook tests passed
- [x] AC4: a replay appends a second row and keeps the state row; the bridge path is unchanged -> `claude_model_state_replay_appends_second_observation_and_keeps_state_row` and `claude_model_state_bridge_inherited_state_is_not_stored_in_observation` passed
- [x] AC5: upsert runs before append; the writes are independent and fail open -> the `upsert_is_attempted_before_observation_append`, `observation_write_failure_keeps_upsert`, and `upsert_failure_still_appends_observation` tests passed
- [x] AC6: no update or delete path, and no export or sync reader -> the rg checks above; no `UPDATE`/`DELETE` statement targets `agent_observations` in `cli/src` or `cli/migrations`

### Failed checks and follow-ups

- None.

### Residual risks

- `cli/migrations/agent-trace-repository/009_agent_observations.sql` and `cli/src/services/agent_trace_db/agent_observation_tests.rs` are untracked. `nix flake check` passes only after they are staged, so they must be included in the commit.
- Existing repositories must rerun `sce setup` before hooks write again (Migration-009 ledger parity), as documented.

