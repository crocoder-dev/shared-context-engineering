# Mutation-trace store (`mutation_trace::store`)

Durable persistence for the verified mutation-cursor protocol
([`protocol.rs`](mutation-trace-protocol.md)), built by the
`mutation-cursor-store-persistence` plan. `store.rs` is the protocol's first
real database call site: it stores worktree/scope/processed-event/mutation-event
state in the repository-scoped Agent Trace DB (`RepositoryAgentTraceDb`) via
migration `004_mutation_trace_protocol.sql`. A sixth, separate table added by
migration `005_mutation_scope_provenance.sql` holds
[mutation-scope provenance](mutation-scope-provenance.md) — observational
metadata about a scope, not protocol state.

## Boundary shape

```mermaid
flowchart LR
    protocol["protocol.rs\n(pure prepare/commit/taint/\nabandon/recover)"]
    diff["DurableTransition::between\n(pure structural diff of\nbefore/after ProtocolState)"]
    store["MutationTraceStore\n(SQL translation)"]
    db["RepositoryAgentTraceDb\n(TursoDb<M>)"]

    protocol -->|before, after| diff --> store --> db
```

The boundary is one-directional and structural. `protocol.rs` never depends
on SQL or `RepositoryAgentTraceDb`. `DurableTransition::between` diffs two
`ProtocolState` values field-by-field — it never branches on `Boundary`,
`BoundaryKind`, `Attribution`, or taint state, so it cannot make a persistence
decision based on protocol meaning. `store.rs` never interprets protocol
semantics either: it only translates an already-validated `DurableTransition`
into SQL statements and reconstructs domain values out of query rows.

## What's persisted, and what isn't

Five tables (`mutation_trace_worktrees`, `mutation_trace_scopes`,
`mutation_trace_processed_events`, `mutation_trace_events`,
`mutation_trace_event_active_scopes`) hold `WorktreeState`, `ScopeState`,
`EventKey` replay identity, and historical `MutationEvent`s.

Two `ProtocolState` fields are deliberately never persisted:

- `AttemptState` — explicitly transient in the domain model; no
  `mutation_trace_attempts` table exists.
- `external_taint` — a `database_failure()` cannot use the database it just
  failed against as the authoritative record that the write was uncertain.
  `DurableTransition::between` returns `Ok(None)` for a `database_failure`-only
  transition, so `store.commit` is never even called for it.

`revision` (on both worktree and event rows) is stored as an 8-byte
big-endian `BLOB`, via `encode_revision`/`decode_revision`, never a SQLite
`INTEGER` — every revision column carries
`CHECK (typeof(revision) = 'blob' AND length(revision) = 8)`, so this survives
`u64::MAX` exactly and rejects a same-length `TEXT` value. Every other
enum-shaped column (`ActorKind`, `FailureKind`, `ScopeStatus`, and the
`AttributionKind`/`BoundaryKind` discriminants derived from `Attribution` and
`Boundary`) has an explicit `encode_*`/`decode_*` function pair — none derives
from `Debug` or a serde representation.

## Health encoding invariant (migration 006)

`failure_kind` is the semantic health source; `tainted` is a redundant bit that
must equal `failure_kind != 'healthy'`. Migration
`006_mutation_trace_health_invariant.sql` rebuilds `mutation_trace_worktrees`
and `mutation_trace_events` inside one `BEGIN IMMEDIATE … COMMIT`, adding
`CHECK (tainted = CASE WHEN failure_kind = 'healthy' THEN 0 ELSE 1 END)`; every
other column, `CHECK` and primary key is unchanged from `004`. The copy
recomputes `tainted` from `failure_kind` (legacy mismatches resolve to
`failure_kind`), keeps other columns byte-for-byte, bumps no revision or
timestamp, and leaves the other four tables untouched. The body re-runs as a
no-op, covering a finished body whose `__sce_migrations` insert did not land;
the runner and its concurrent-opener race are unchanged. Decoding fails
closed: `worktree_state_row_from_turso`, `mutation_event_row_from_turso` and
`mutation_event_page_row_from_turso` all call the shared
`validate_health_encoding` and return `Err` with table context on a mismatch;
no read repairs a value.

## Read path

`MutationTraceStore::load_worktree(worktree, scope, event_key)` is the hot
path: it loads one worktree row, only that worktree's currently `Active`
scopes, plus one optional *effective referenced scope* (from `scope` or
`event_key.scope_id` — the two must agree when both are given), included
regardless of status. It never queries `mutation_trace_events`. A missing
effective scope, a `scope`/`event_key.scope_id` disagreement, or an effective
scope belonging to a different worktree all return `Err` rather than silently
loading, omitting, or reassigning it. The result, `WorktreeProjection`,
widens into a full `ProtocolState` via `into_protocol_state` (with `attempts`,
`mutation_events`, and `external_taint` always empty) so unmodified
`protocol.rs` functions can operate on it.

`MutationTraceStore::load_mutation_event(worktree, revision)` is the separate
cold path: it reconstructs one historical `MutationEvent`, including full
`Attribution`/`Boundary` decoding, by `(worktree_id, revision)`. It is never
called from `load_worktree` or from any hook-boundary path, so a
projection load never pays for the full historical event set.

`MutationTraceStore::load_mutation_event_page(worktree, revision_cursor,
requested_limit)` is the attribution-history cold reader. It selects only the
revision, tree transition, health pair (validated, but only `failure_kind` is
kept on `MutationEventPageRow`), attribution kind, and optional exclusive scope; filters by exact `worktree_id`; orders the fixed-width
big-endian revision BLOB descending; and applies `revision < cursor` when a
cursor is supplied. Each request caps `requested_limit` at
`MUTATION_ATTRIBUTION_PAGE_SIZE` (32), and it does not read active scopes,
processed events, boundary fields, or timestamps. The caller owns any broader
history horizon and advances the cursor from the last returned revision.
[Attribution](mutation-trace-agent-attribution.md) reverses each page to replay
oldest-to-newest, and starts the cursor at `ceiling + 1` (exclusive) so only
`revision <= ceiling` events are eligible.

`MutationTraceStore::load_mutation_event_page_before_commit(worktree,
revision_cursor, requested_limit, cutoff)` is the post-commit attribution
variant. It returns the same row shape with the same 32-row page cap,
descending revision order, and exclusive `revision < cursor` semantics, and
additionally requires `created_at < strftime('%Y-%m-%dT%H:%M:%fZ', <cutoff
seconds>, 'unixepoch')`: database insertion strictly before the start of the
trusted commit second. The predicate sits in the `WHERE` clause, so it filters
before `ORDER BY revision DESC LIMIT` and late events never displace eligible
ones from a page. `load_mutation_event_page` stays timestamp-independent for
its other consumers. See [commit-time
cutoff](mutation-trace-agent-attribution.md#commit-time-cutoff).

`MutationTraceStore::latest_mutation_event_revision(worktree) -> Result<Option<u64>>`
is a one-row cold read of the highest `mutation_trace_events.revision` for the
worktree (or `None` when it has none). Post-commit attribution reads it under
the worktree lock as its revision ceiling: the highest revision visible when
post-commit takes its snapshot, not necessarily the highest revision that
existed at commit creation. Temporal eligibility is enforced by the
commit-time filter above.

`MutationTraceStore::load_scope(scope_id) -> Result<Option<ScopeState>>` is the
public single-scope read seam: one `mutation_trace_scopes` row by primary key,
returning the durable `status` / `actor_kind` / `worktree_id`, or `None` when no
row exists. It is a cold path and deliberately the narrowest scope read there
is — it consults neither `mutation_trace_events`,
`mutation_trace_processed_events`, nor the scope's `mutation_trace_worktrees`
row, and it must not widen into a projection; `load_worktree` remains the
projection seam for any caller that needs worktree state alongside a scope.

Unlike `load_worktree`, it **never adjudicates worktree identity**: a scope whose
stored `worktree_id` differs from the caller's own worktree is returned as-is
rather than rejected. The same row is a legitimate read from its owning worktree
and a cross-worktree reference from any other, so the comparison — and the
decision of what a mismatch means — belongs to the caller. `load_worktree`'s
stricter contract is unchanged: an effective referenced scope on another
worktree is still an `Err` there.

## Durable tree-root reads (ref reconciliation)

`load_tree_roots(worktree)` and `load_all_tree_roots()` are two further
cold-path, read-only queries — siblings of `load_mutation_event`, never
reached from `load_worktree` or a hook-boundary path — that expose the set of
Git tree SHAs the mutation-cursor protocol still durably depends on, for the
per-worktree ref-reconciliation pass, which runs only through `sce doctor --fix` (the single-event loaders `load_mutation_event` / `load_mutation_event_active_scopes` and their SQL/row-mapping helpers have no production reader and carry declaration-level `dead_code` allows saying so; attribution history uses `load_mutation_event_page`; see
[`mutation-trace-runtime-coordinator.md`](mutation-trace-runtime-coordinator.md)).

- `load_tree_roots(worktree) -> BTreeSet<TreeId>` returns one worktree's roots:
  its `mutation_trace_worktrees.cursor_tree` plus the `before_tree` and
  `after_tree` of every `mutation_trace_events` row for that worktree,
  deduplicated. A worktree with no durable row yields the empty set, not an
  error. Nothing from another worktree, from `mutation_trace_scopes` /
  `mutation_trace_processed_events` / `mutation_trace_event_active_scopes`, or
  from transient `AttemptState` / `external_taint` is ever included.
- `load_all_tree_roots() -> BTreeSet<TreeId>` returns the union of those same
  three `TreeId` columns across **every** worktree, deduplicated; an empty
  repository yields the empty set. This is the reconciler's repository-wide
  retention set: linked worktrees share one Git object database, so a ref
  owned by one worktree may be the last SCE ref protecting a tree only another
  worktree durably requires.

Each query is backed by a **single SQL statement** — a `UNION` of the
`cursor_tree` / `before_tree` / `after_tree` columns
(`SELECT_TREE_ROOTS_BY_WORKTREE_SQL` / `SELECT_ALL_TREE_ROOTS_SQL`) — run
through one `query_map` call, never independent per-table `SELECT`s unioned in
Rust. So the whole root set is read from one coherent database snapshot: a
concurrent mutation-cursor commit that atomically moves `cursor_tree` from `T`
to `X` and inserts `MutationEvent { before_tree = T, after_tree = X }` in the
same transaction cannot expose a torn set that omits `T` — the statement
observes either the pre-commit snapshot (`cursor_tree` still `T`) or the
post-commit snapshot (`before_tree` is `T`). The one-statement property is the
concurrency boundary here, and it is enforced by a regression test, not left
to code review: a `#[cfg(test)]` read-statement counter in `services::db`
(`count_read_statements`) asserts that one `load_tree_roots` / one
`load_all_tree_roots` call issues exactly one `TursoDb` read — splitting
either into a cursor `SELECT` plus an events `SELECT` fails it. A separate
state-transition test only checks that `T` stays a root across an atomic
cursor advance and is explicitly not treated as proof of snapshot isolation.
These are pure reads: no schema change, no migration, no write path.

## Write path

`MutationTraceStore::commit(&mut self, transition: &DurableTransition) -> Result<CasResult>`
(the store holds an exclusive `&mut` to the DB) translates the transition into one worktree CAS `UPDATE`, an optional
new-scope `INSERT` and new-provenance `INSERT` (see
[Scope registration](#scope-registration)), zero or more scope
status `UPDATE`s, an optional processed-event `INSERT`, and an optional
mutation-event `INSERT` plus its active-scope `INSERT`s — all run through
`TursoDb::execute_transactional_cas_batch` inside exactly one
`BEGIN IMMEDIATE` transaction. The worktree `UPDATE`'s `WHERE worktree_id = ?
AND revision = ?` clause is the CAS guard: `execute_transactional_cas_batch`
treats its affected-row count as the outcome (`0` rows → no-op commit,
`CasResult::Conflict`; `1` row → every other statement runs,
`CasResult::Applied`). Every non-guard statement also carries
`expect_rows_affected(1)`, which fails the transaction deterministically on an
unexpected affected-row count. The one exception is the event's
`mutation_trace_event_active_scopes` rows, written by a single multi-row
`INSERT ... VALUES (?, ?, ?), ...` that expects exactly one affected row per
active scope (and is omitted when the event has no active scope). A `(scope_id, event_id)` replay is a distinct
failure path: the processed-event `INSERT`'s `PRIMARY KEY` constraint rejects
it as a SQL error before any row-count check applies. Both paths roll back
the transaction and propagate out of `commit()` as `Err`, never as
`CasResult::Conflict`, and neither is retried unless the underlying error is
`Busy`/`BusySnapshot`.

`execute_transactional_cas_batch` keeps three outcomes distinct: a stale revision is a
`Conflict` that is never retried; a transient failure (`Busy`/`BusySnapshot`) retries the
whole transaction from a fresh `BEGIN IMMEDIATE` under the Agent Trace write-contention
policy ([shared-turso-db.md](../sce/shared-turso-db.md)); any other deterministic failure
propagates out of `commit()` as `Err`, never as `CasResult::Conflict`.

`DurableTransition`'s fields are private — `between()` is the only way to
construct one outside `store.rs`, so `commit()` can trust the structural
invariants `between()` already proved (single worktree, revision advances by
exactly one, at most one new processed/mutation event) without re-validating
them. The two registration builders below only add inserts to a transition
`between()` produced.

## Initialization

`initialize_worktree` is a read-first idempotent idle-insert outside the CAS
commit path, so the common case of an already-existing row costs one read and no
write. It reads the worktree row and only when it is absent runs
`INSERT ... ON CONFLICT DO NOTHING` via `execute_idempotent_write`; it never
overwrites an existing cursor.

## Scope registration

A scope row is never written on its own. The runtime reads the scope with
`load_scope` and validates an existing row's `worktree_id`/`actor_kind` with
`ensure_scope_identity`. A missing row is projected into the protocol state as
`NeverSeen` — the protocol's initial scope state — and
`DurableTransition::registering_scope(scope, after)` turns that scope's status
change into a plain `INSERT` of its post-commit state (`Active` for `Start`,
`Closed` for an out-of-order `Close`, `NeverSeen` for an out-of-order
`Advance`). `registering_scope_provenance(provenance)` adds the guarded
provenance `INSERT ... SELECT ... WHERE EXISTS (scope row) ON CONFLICT DO
NOTHING`. Both run inside the boundary's CAS transaction, after the worktree
guard, and expect exactly one affected row, so:

- a stale revision (`CasResult::Conflict`) writes neither row;
- a scope inserted concurrently by another worktree fails the primary key and
  rolls back the scope, provenance, worktree, processed-event and mutation-event
  writes together;
- process termination before or during the transaction leaves no scope or
  provenance row, exactly as if the boundary had never run.

The recovery transition that may precede the boundary commit never carries
registration. Both registration builders are status-blind — deciding *whether*
a `Start` may create provenance is the runtime's admission-bounded rule, not the
store's. See [mutation-scope provenance](mutation-scope-provenance.md).
`register_scope`/`register_scope_provenance` (idle-inserts of a `NeverSeen`
scope and of provenance) remain only as `#[cfg(test)]` fixture seams.

The store boundary is covered end to end by adapter regressions: the mutation
event is written through the protocol tables, scope provenance is read during
post-commit projection, and only the final Agent Trace row receives the
combined mutation evidence. The direct `diff_traces` and
`post_commit_patch_intersections` layers remain separate.

## Non-goals

- No Git or filesystem I/O — `store.rs` itself calls neither Git nor the
  filesystem. `runtime/git_snapshot.rs` and `runtime/coordinator.rs` (through
  its public `coordinate()` entrypoint) now wire this store together with the
  Git snapshot service (see
  [`mutation-trace-runtime-coordinator.md`](mutation-trace-runtime-coordinator.md));
  `store.rs` itself remains unmodified and still performs no Git or
  filesystem I/O of its own.
- No attribution or boundary-kind decisions — `DurableTransition::between`
  and `store.rs` are both structurally blind to protocol meaning.
- No retry-after-`Conflict` loop — `CasResult::Conflict` is returned to the
  caller; retrying with a freshly reloaded revision is the calling adapter's
  responsibility, not this module's. `runtime::coordinator`'s bounded
  CAS-retry loop is now that adapter.
- No row deletion — `store.rs` never deletes a terminal (`Closed`/`Abandoned`)
  scope row or a historical `mutation_trace_events` row; scope garbage
  collection is out of scope. `load_tree_roots` / `load_all_tree_roots` are
  read-only durable-tree queries for ref reconciliation and change nothing
  about this.
