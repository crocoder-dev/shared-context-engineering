# Mutation-scope atomic registration

Follow-up to [mutation-scope write reduction](mutation-scope-write-reduction.md).
A `Start` for a new scope used three write transactions: the scope insert, the
provenance insert, and the CAS commit. Scope and provenance registration now run
inside the boundary's existing CAS transaction, so a complete tracked tool
execution (`start` + `close`) uses two write transactions.

## Is a separately durable `NeverSeen` row required?

No. The investigation covered the protocol, the spec, and every reader:

- **Quint spec.** `spec/mutation_cursor.qnt` initializes every scope in `SCOPES`
  as `NeverSeen` with fixed `actorKind`/`worktreeId` and has no registration
  action. "No row" projected as `NeverSeen` is exactly the spec's state; the
  durable row was an implementation detail. The MBT driver
  (`mbt/driver.rs`) seeds the same fixed partition and exercises the pure
  protocol only, so it is unaffected.
- **Protocol.** `NeverSeen` is not live (`is_live` is `Active` only), so a
  `NeverSeen` row never contributed to `live_scopes_on`, attribution, or another
  process's projection. `load_worktree` loads only `Active` scopes plus the
  referenced one.
- **Abandonment.** `abandon_scope` returns `RecoveryRequired` for both a missing
  and a `NeverSeen` scope; the reason payload is never read.
- **Provenance admission.** The rule "create only while `NeverSeen`" now reads
  "create only in the commit that admits a scope with no row or a `NeverSeen`
  row", which is strictly tighter: the CAS guard proves the scope was still
  unadmitted at commit time.

## What changed

- `coordinator::persist_boundary` reads the scope (`load_scope`) and validates
  identity (`ensure_scope_identity`) instead of calling `register_scope`. A
  missing row is projected into the protocol state as `NeverSeen`. Stored
  provenance is read and session-validated only when the scope row exists.
- `DurableTransition::registering_scope` / `registering_scope_provenance` attach
  the inserts to the boundary transition `between()` produced. `commit` writes,
  after the worktree guard: `INSERT` scope with its post-commit status (`Active`
  for `Start`, so the status `UPDATE` is dropped), then the existing guarded
  provenance insert, each with `expect_rows_affected(1)`.
- The recovery/rebaseline transition never carries registration.
- `register_scope` / `register_scope_provenance` are now `#[cfg(test)]` fixture
  seams. No schema, table, lock, or persistent-state change.

## Failure and concurrency analysis

| Case | Result |
| --- | --- |
| Termination before the transaction | No scope, provenance, or protocol row. The retry sees a missing scope and registers everything. Previously a `NeverSeen` row (and provenance) could remain; both states are protocol-equivalent. |
| Termination during the transaction | SQLite atomicity: all or nothing. |
| Termination after commit, before the hook returns | Same as before: the replay finds the processed event, and provenance exists and is session-validated. |
| CAS conflict (stale revision) | The guard matches 0 rows, so nothing else runs. The retry reloads, re-projects `NeverSeen`, and rebuilds the inserts. Covered by `cas_conflict_discards_new_scope_and_provenance`. |
| Busy/BusySnapshot | Whole transaction retried by the existing contention policy. |
| Same `scope_id` registered by another worktree between read and commit | Primary-key failure rolls back the scope, provenance, worktree, processed-event, and mutation-event writes together (`concurrently_registered_scope_rolls_back_the_whole_commit`). The coordinator re-reads the scope and reports `ScopeIdentityConflict`. Same-worktree races are impossible: the worktree lock serializes them. |
| Existing scope with a different worktree/actor | `ScopeIdentityConflict` before any write (unchanged). |
| Provenance session conflict | `ScopeProvenanceRegistration` before any write (unchanged). |
| Duplicate `Start`/`Close` replay | Scope exists, processed event exists, no write (0 statements measured). |
| Out-of-order `Close` before `Start` | Scope inserted directly as `Closed` with `IneligibleUnscoped` attribution, identical to the old `NeverSeen`→`Closed` path (`close_before_start_inserts_the_scope_closed`). A late `Start` cannot admit it or create provenance. |
| Out-of-order `Advance` before `Start` | Scope inserted as `NeverSeen` with the processed event; a later `Start` admits it and creates provenance in its commit. |
| Recovery/rebaseline | The projected scope is not live, so `recover` leaves it unchanged. Registration happens only in the following boundary commit. |
| Overlapping scopes across processes | Admission and visibility of a new `Active` scope coincide in one commit; another process's projection sees it after that commit, exactly as before (a `NeverSeen` row was never visible to attribution). |
| Revision headroom exhausted | No transition, so nothing is written (previously a `NeverSeen` row plus provenance). Provenance therefore no longer exists for a scope that was never admitted. |

## Method

Same workload and instrumentation as the previous report (`bench.sh`,
`probe.patch`, `analyze.sh`, `verify.sh` in
[`mutation-scope-write-reduction/`](mutation-scope-write-reduction/)): warm-up,
10 + 10 sequential executions, 3 replays, then 4 worktrees × 3 workers × 15
executions concurrently on one shared Turso DB. Three release binaries built
from the same toolchain with the probe applied: **original** (`7063d348`),
**previous** (`075b41f2`), **atomic** (this change). Two trials each, run
interleaved.

## Results

Per tracked tool execution, sequential (identical in both trials):

| Metric | Original | Previous | Atomic |
| --- | --- | --- | --- |
| Write transactions | 7 | 4 | **2** |
| Write statements, no mutation | 11 | 8 | **7** |
| Write statements, mutation + 1 active scope | 13 | 10 | **9** |
| Affected rows, no mutation / mutation | 8 / 10 | 8 / 10 | **7 / 9** |
| No-op writes | 3 | 0 | 0 |
| Replayed execution | 5 statements, 5 txns | 0 | 0 |

Statements per `Start` of a new scope: previous 5 statements in 3 transactions
(scope insert, provenance insert, then worktree CAS + scope status update +
processed event); atomic 4 statements in 1 transaction (worktree CAS, scope
insert as `Active`, provenance insert, processed event). `Close` is unchanged.

Concurrent phase (180 executions + 36 replays, two trials):

| Metric | Original | Previous | Atomic |
| --- | --- | --- | --- |
| Write transactions | 1331 (7.39/exec) | 720 (4.00/exec) | **360 (2.00/exec)**, −50% vs previous, −73% vs original |
| Write statements | 2311–2317 (12.86/exec) | 1632 (9.07/exec) | **1452 (8.07/exec)**, −11% / −37% |
| Affected rows | 1700–1706 | 1689–1694 | **1499–1506**, −11% |
| No-op writes | 610 | 0 | 0 |
| Turso busy failures / CAS conflicts | 0 / 0 | 0 / 0 | 0 / 0 |
| Worktree-lock contended acquisitions | 64–66 | 59–64 | 88–97 |
| Wall clock | 4054–4147 ms | 3963–4044 ms | 3789–3861 ms |

Hook latency per invocation (process start to exit):

| Phase | Original p50 / mean | Previous p50 / mean | Atomic p50 / mean |
| --- | --- | --- | --- |
| Sequential | 34.3–34.6 / 33.8–34.1 ms | 34.0–34.2 / 33.9–34.7 ms | **32.2–32.8 / 32.2–32.8 ms** |
| Replay | 28.4–28.6 mean | 28.3–28.4 mean | 27.6–28.0 mean |
| Concurrent | 38.7–38.8 / 105.7–107.1 ms, p95 545–637 | 38.4–38.7 / 99.1–99.9 ms, p95 536–539 | **36.8 / 94.5–99.4 ms, p95 342–437** |

Removing two transactions (two `BEGIN IMMEDIATE`/commit cycles and their WAL
fsyncs) per `Start` saves about 1.5 ms per sequential execution and 4–7% of
concurrent wall clock. Process start-up and Git snapshot capture still dominate.

The contended worktree-lock count rose. It counts invocations whose first lock
attempt found the lock held, not wait time. With the shorter cycle, workers
re-enter the hook sooner, while overall wall clock, mean latency, and p95
latency all fell. Turso reported no busy failures in any run.

## Correctness verification

- Every run of all three binaries passed every `verify.sh` check: 205 scopes all
  `closed`, 410 processed events, 205 provenance rows with the expected session,
  exclusive/contended active-scope invariants, no orphan active-scope rows,
  unbroken cursor chains, all 106 written files observed exactly once, no wrong
  exclusive attribution, and no file in an ineligible interval. No hook
  failures, empty error logs.
- Sequential-phase events (trees, attribution, boundary, active scopes) and
  scope rows are byte-identical across the original, previous, and atomic
  binaries (same SHA-256).
- `nix flake check` passes (CLI build, tests, clippy, fmt). `protocol.rs` and
  the Quint spec are unchanged, so the protocol refinement checked by MBT is
  unaffected.
- The full CLI test suite passes, including the end-to-end Claude/Codex
  provenance and identity-conflict tests. New store tests cover atomic
  registration, CAS-conflict rollback, concurrent cross-worktree registration
  rollback, and out-of-order `Close`.
