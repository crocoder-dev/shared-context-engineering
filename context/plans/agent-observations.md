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

- [ ] AC1: A repository Agent Trace DB created or upgraded by `sce setup` has an `agent_observations` table with the columns `id`, `observation_id` (unique), `session_id`, `agent_id` (nullable), `harness`, `observed_at_ms`, and `payload`, recorded under migration ID `009_agent_observations`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
- [ ] AC2: An `AgentObservationPayload` value round-trips through the `payload` column: the inserted enum value equals the value read back, and the stored text is the serde JSON form with a variant tag.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`
- [ ] AC3: A Claude `SessionStart` event appends one `agent_observations` row with `harness = 'claude'`, the `cc_`-prefixed session ID, and a `SessionStart` payload whose `model_id` is the event's model, or absent when the event carries no model. A model-less `SessionStart` never stores a fabricated or bridge-inherited model ID in the payload. A Claude `PostModelSwitch` event appends one row with a model-switch payload that carries both `from_model` and `to_model`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
- [ ] AC4: Replaying the same Claude event appends a second observation row. The `claude_model_state` register still holds the same row it held before this change for the same event sequence, including the bridge-inheritance path for a model-less `SessionStart`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
- [ ] AC5: When an upsert applies, it runs before the observation append. A failed observation write does not undo or skip the `claude_model_state` upsert, a failed upsert does not skip the observation append, and the hook returns empty output in both cases.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
- [ ] AC6: No code path updates or deletes an `agent_observations` row, and no export reader or `sce sync` path reads the table.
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

- [ ] T01: `Record Claude agent observations in an agent_observations table` (status:todo)
  - Task ID: T01
  - Scope: In — migration `009_agent_observations.sql`; `AgentObservationPayload` serde enum with the two Claude variants; an `AgentObservation` insert struct; `RepositoryAgentTraceDb::insert_agent_observation`; `cli/src/services/hooks/claude_model_state.rs`: extend the existing parse to keep `from_model` and to recognize a model-less `SessionStart` with no model ID, open the DB for every recognized event, run the existing `upsert_claude_model_state` call first when it applies (direct observation or bridge inheritance, both unchanged), then append one `AgentObservation`, and log an insert failure under a new `sce.hooks.claude_model_state.agent_observation_write_failed` event; a payload round-trip test, a setup-upgrade test that a pre-009 database gains the table, and hook tests through `run_claude_model_state_from_payload_with` against a temporary repository DB. Out — changes to the bridge-inheritance logic or the resolver, read APIs for production callers, export or sync readers, generated Claude settings, and other harnesses.
  - Dependencies: none
  - Done when: a fresh and an upgraded repository DB both carry the table under migration ID `009_agent_observations`; an inserted payload reads back in a test as the same enum value in tagged JSON form, through a plain `INSERT` with no upsert or update path; `SessionStart` with a model, model-less `SessionStart`, and `PostModelSwitch` each append exactly one row with the expected payload variant, and the model-less row has no model ID; a replay appends a second row; `claude_model_state` contents match the pre-change behavior for the same events; the upsert runs before the append; a forced observation insert failure leaves the upsert applied, a forced upsert failure still appends the observation, and the hook output stays empty in both cases.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_storage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
  - Context synchronization: pending

## Open questions

None.
