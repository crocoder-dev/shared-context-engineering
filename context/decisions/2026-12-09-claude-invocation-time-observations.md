# Decision: Separate content-addressed Claude invocation time observations

Date: 2026-12-09
Status: Accepted

## Context

Claude usage snapshots are stored with the hook execution time as
`observed_at_ms`. Every usage capture rescans the whole transcript, so a rescan
of an old transcript, a copied session, or a late subagent sweep stores
historical usage with a recent time. Consumers then see historical usage as
current consumption. The transcript records carry the original invocation time
in their top-level `timestamp`. The
[content-addressed usage snapshot decision](2026-12-04-content-addressed-claude-usage-snapshots.md)
fixes the usage payload and its ID, and excludes timestamps from both, so the
time cannot be added to the snapshot without changing every stored ID.

## Decision

The hook stores the invocation time as a separate observation variant,
`claude_model_invocation_time`, with payload `{message_id, invocation_at_ms}`.
`invocation_at_ms` is the earliest valid RFC 3339 transcript `timestamp`, as
non-negative Unix milliseconds, among the records of that `message_id` that
yield a usage snapshot in one transcript scan. The `observation_id` is
`claude-invocation-time-` plus the SHA-256 hex digest of the serialized
payload, and inserts reuse the existing `ON CONFLICT (observation_id) DO
NOTHING` batch path. When a later scan finds an earlier time, it appends
another row. Consumers resolve the invocation time of a `message_id` as the
minimum `invocation_at_ms` within their scope; the warehouse uses the
workspace and build. A missing or invalid transcript timestamp yields no row,
and hook time is never substituted.

The `claude_model_usage` payload, its ID derivation, and the
authoritative-snapshot rule are unchanged, and invocation time never takes
part in snapshot selection.

## Rationale

A separate variant keeps the usage identity contract intact, so existing rows
keep their IDs and rescans add no duplicate usage. Content addressing makes
repeated scans, copied sessions, and replays idempotent with the existing
`UNIQUE` constraint. The minimum is order-independent and idempotent, so
append-only rows with "earliest wins" need no updates, cursors, or state. The
existing full-transcript rescans recover times for previously captured usage
with no backfill step.

## Alternatives considered

- **Adding the timestamp to the usage payload** — changes every usage ID, so
  the next rescan would duplicate all stored snapshots, and copies with
  different timestamps would stop collapsing to one row.
- **Using `observed_at_ms` as the invocation time** — this is the defect being
  fixed.
- **Updating a single time row per `message_id`** — breaks append-only
  semantics and needs read-modify-write coordination between concurrent hooks.
- **A new table, migration, or cursor** — out of scope, and not needed.

## Compatibility and risks

- The invocation time payload is part of its identity contract. A change to
  its field order or names would duplicate stored time rows on the next scan.
- One `message_id` can hold several time rows. Consumers that do not take the
  minimum may count it more than once.
- Usage captured from transcripts that are no longer on disk never gains an
  invocation time.

## Guardrails

- No code path updates or deletes an `agent_observations` row.
- Hook time is never stored as `invocation_at_ms`.
- Invocation time never influences authoritative usage snapshot selection.
- No sync protocol change: the rows travel in the existing `agent_observations`
  stream.

## Consequences

- Consumers can place usage at its invocation time by joining on `message_id`.
- The Control Plane transformer must allowlist `claude_model_invocation_time`
  (`message_id` free-form, `invocation_at_ms` required non-negative safe
  integer). An older build stores only the type.

## References

- Prior decision: [`2026-12-04-content-addressed-claude-usage-snapshots.md`](2026-12-04-content-addressed-claude-usage-snapshots.md)
- Current-state context: [`agent-trace-db.md`](../sce/agent-trace-db.md#claude-invocation-time-selection)
- Current-state context: [`claude-model-resolver.md`](../sce/claude-model-resolver.md#transcript-usage-reader)
- Current-state context: [`agent-trace-hooks-command-routing.md`](../sce/agent-trace-hooks-command-routing.md)
- Evidence: [`mod.rs`](../../cli/src/services/agent_trace_db/mod.rs)
- Evidence: [`claude_transcript.rs`](../../cli/src/services/hooks/claude_transcript.rs)
- Evidence: [`claude_observation.rs`](../../cli/src/services/hooks/claude_observation.rs)
