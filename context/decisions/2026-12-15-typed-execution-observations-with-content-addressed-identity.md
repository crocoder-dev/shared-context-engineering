# Decision: Typed execution observations with content-addressed identity

Date: 2026-12-15
Status: Accepted
Plan: `context/plans/codex-execution-observations.md`
Task: `T01`

## Context

SCE must record agent execution facts: turn start, turn end, request-attempt
start, request-attempt end, and the link from a request attempt to its turn.
Native harness hooks deliver these facts independently. They can replay, and a
later delivery can carry more detail, such as a `response_id` or `model_id`.
The repository Agent Trace DB already has the append-only `agent_observations`
table with a `UNIQUE` `observation_id`. It also already uses a content-addressed
insert for Claude usage snapshots. The Control Plane does not yet accept these
facts, and the sync cursor is one monotonic row ID per stream.

## Decision

Execution facts are stored as five harness-neutral `AgentObservationPayload`
variants in `agent_observations`: `turn_started`, `turn_ended`,
`request_started`, `request_ended`, and `request_turn_linked`. They use no new
table, migration, or mutable lifecycle.

- Execution identity is a typed key in the payload. `RequestKey { harness,
  thread_id, request_id, attempt_number }` identifies one attempt. The logical
  request is the key without `attempt_number`. `TurnKey { harness, thread_id,
  turn_id }` identifies one turn. The row `harness` column is derived from the
  key.
- Observation identity is `exec-` followed by the lowercase SHA-256 hex digest
  of the serialized payload. Inserts use `ON CONFLICT (observation_id) DO
  NOTHING`. A replayed fact writes no row, and the first capture time is kept.
  Enrichment produces a new `observation_id` with an equal key.
- `request_ended.usage` is `RequestUsage`: `final`, `provisional`, or
  `unreported`. Native counters are stored as reported. An absent counter stays
  absent, and a reported `0` stays `0`.
- The remote projection withholds a row only when a required native identifier
  or `kind` is empty or over the ID bound. It never truncates an identifier. It
  omits an over-bound `model_id` or `error` and any counter that is not a
  non-negative safe integer. It exports every valid execution row, even when the
  Control Plane does not support the type yet. Activation uses release
  coordination, not a filter or a feature flag.

## Rationale

The existing table and content-addressed insert already give replay safety
without locks, state, or migrations. Carrying the harness in the typed key lets
one set of variant names serve every harness. Separate start and end facts keep
SCE a recorder of native evidence; the consumer resolves facts and computes
aggregates. Withholding or filtering valid rows would let the monotonic cursor
advance past them and lose them permanently.

## Alternatives considered

- **A new execution table with a mutable request lifecycle** — It needs a
  migration and update logic, and it hides each native delivery behind one
  merged row.
- **Harness-prefixed variant names, such as `codex_turn_started`** — The
  harness is already in the typed key, so a prefix would duplicate it and
  multiply variants per harness.
- **UUID v7 observation IDs** — A replayed hook would append a duplicate row.
- **Holding back execution rows locally until the Control Plane supports them**
  — The cursor would advance past held rows and lose them.

## Compatibility and risks

- The serialized payload is hashed into `observation_id`, so any change to field
  names, order, or tagging changes identity. Such a change needs a new decision.
- Existing Claude variants, stored JSON, and observation IDs are unchanged. The
  harness-parameterized insert passes `claude` for Claude rows.
- No released `sce` binary should produce these rows until a compatible Control
  Plane accepts `harness = codex` and the five types.

## Guardrails

- A missing or empty required native identifier rejects the observation. SCE
  does not generate a substitute.
- SCE never writes a synthetic end fact or normalizes counters.
- `observed_at_ms` is capture time. It is never native execution time.

## Consequences

- Consumers group attempts by `(harness, thread_id, request_id)` and count
  attempts by distinct `RequestKey`.
- A started attempt without an end fact means that the end is unknown.
- The SCE-proposed remote contract lives beside the vendored Control Plane
  contract in a separate fixture directory.

## Follow-up

- Codex hook producers for the five variants (plan task `T02`).

## References

- Plan: [`codex-execution-observations`](../plans/codex-execution-observations.md)
- Task: `T01`
- Current-state context: [`agent-trace-execution-observations.md`](../sce/agent-trace-execution-observations.md)
- Current-state context: [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Evidence: [`execution_observations/README.md`](../../cli/src/services/agent_trace_export/fixtures/execution_observations/README.md)
- Related decision: [`Content-addressed Claude usage snapshots`](2026-12-04-content-addressed-claude-usage-snapshots.md)
- Related decision: [`Sync agent observations as fourth remote stream`](2026-12-07-sync-agent-observations-as-fourth-remote-stream.md)
- Related decision: [`Fail-closed local-only export boundary`](2026-12-10-fail-closed-local-only-export-boundary.md)
