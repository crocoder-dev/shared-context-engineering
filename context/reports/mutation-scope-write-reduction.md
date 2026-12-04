# Mutation-scope write reduction

Reduction of SQL writes issued by `coordinate()` against the repository Agent
Trace DB (Turso, multiprocess WAL), measured before and after on the same
machine with the same instrumentation. Schema, transaction boundaries, the
protocol, and the CAS commit are unchanged.

## What changed

| Write | Before | After |
| --- | --- | --- |
| `mutation_trace_worktrees` idle insert | blind `INSERT … ON CONFLICT DO NOTHING` on every boundary | read first; insert only when the row is absent |
| `mutation_trace_scopes` idle insert | worktree read + blind insert + scope re-read on every scoped boundary | scope read first; an existing scope is identity-validated and reused. A new scope uses one `INSERT … SELECT … WHERE EXISTS (worktree)`, trusted on 1 affected row, re-read and validated on 0 |
| `mutation_trace_scope_provenance` insert on `Start` | scope read + blind insert + provenance re-read, even when the coordinator had just loaded an existing row | the coordinator's existing provenance read is reused: a stored row is session-validated with no write; creation uses `INSERT … SELECT … WHERE EXISTS (scope)` |
| `mutation_trace_event_active_scopes` | one `INSERT` per active scope inside the CAS transaction | one multi-row `INSERT` with `expect_rows_affected(n)` |

Guarantees kept: scope identity (`worktree_id`, `actor_kind`) is validated on
every scoped boundary; a scope can still not be created for a missing worktree,
nor provenance for a missing scope (now enforced atomically in the insert
statement instead of by a prior read); a different `session_id` for existing
provenance is still `ScopeProvenanceRegistration`; admission-bounded provenance
creation (`NeverSeen` only) is unchanged; inserts remain `ON CONFLICT DO NOTHING`
so concurrent registration races still resolve to one row that is then validated.

## Method

- `bench.sh` drives the real `sce hooks mutation-scope` binary in an isolated
  `HOME` with a fresh repository: warm-up, 10 sequential tool executions
  (`start` with provenance + `close`) without mutation, 10 with a file write,
  3 replayed executions, then a concurrent phase of 4 Git worktrees × 3 workers
  (12 concurrent processes, one shared Turso DB) × 15 executions. Odd iterations
  write a file and every 5th `close` is replayed.
- `probe.patch` (measurement only, never committed) logs each autocommit write,
  each CAS transaction and its statements with affected rows, Turso busy
  failures, and worktree-lock contention, gated by `SCE_WRITE_PROBE`.
- `analyze.sh` aggregates the probe; `verify.sh` checks DB integrity with the
  Turso CLI.
- Two full trials per binary, run one after another.

## Results

Per tracked tool execution (`start` + `close`), sequential phases (identical in
both trials):

| Metric | Before | After |
| --- | --- | --- |
| Write statements, no mutation | 11 | **8** |
| Write statements, mutation + 1 active scope | 13 | **10** |
| Write transaction attempts | 7 | **4** |
| Affected rows, no mutation / mutation | 8 / 10 | 8 / 10 |
| No-op writes (0 affected rows) | 3 | **0** |
| Replayed execution (already processed) | 5 write statements, 5 txns, 0 rows | **0 writes** |

Concurrent phase (180 executions + 36 replays, mean of trials):

| Metric | Before | After |
| --- | --- | --- |
| Write statements | 2287 (12.71/exec) | 1632 (9.07/exec), −29% |
| Write transaction attempts | 1331 (7.39/exec) | 720 (4.00/exec), −46% |
| Affected rows | 1676 | 1680 (same work; varies with contention mix) |
| No-op writes | 610 | 0 |
| Turso busy failures / CAS conflicts | 0 / 0 | 0 / 0 |
| Worktree-lock contended acquisitions | 51–52 | 43–58 |
| Wall clock | 4.04–4.15 s | 4.04–4.09 s |

Concurrent statements per execution fall by more than 3 because multi-scope
(`AiContended`) events now write their active scopes in one statement, so
affected rows per execution (9.3) exceed statements (9.07).

Hook latency per invocation (process start to exit):

| Phase | Before p50 / mean | After p50 / mean |
| --- | --- | --- |
| Sequential | 33.8–34.2 / 33.8–34.2 ms | 33.4–33.7 / 33.7 ms |
| Replay | 28.6–28.9 ms mean | 28.0–28.1 ms mean |
| Concurrent | 38.4–38.6 / 99.6–101.0 ms (p95 ≈ 440 ms) | 38.4–38.5 / 96.8–100.3 ms (p95 ≈ 443 ms) |

Latency changes are within noise locally: process start-up and Git snapshot
capture dominate, and concurrent tail latency is the per-worktree file lock
(3 workers per worktree). Turso absorbs short WAL waits inside its busy timeout,
so they do not show up as busy failures. Fewer write transactions mainly mean
fewer WAL frames/fsyncs and a shorter window for the DB write lock across
worktrees.

## Correctness verification

Every run, baseline and optimized, passed all `verify.sh` checks: 205 scopes all
`closed`; 410 processed events (replays added none); 205 provenance rows with
the expected session per scope; every `ai_exclusive` event has exactly one
active scope equal to its attribution scope; every `ai_contended` event has ≥2;
no orphan active-scope rows; an unbroken cursor chain per worktree
(`after_tree` → next `before_tree` → final `cursor_tree`); all 106 written files
appear in exactly one event; no file is exclusively attributed to a scope other
than its writer; and no file lands in an ineligible interval. The sequential
phase's events (trees, attribution, boundary, active scopes) are byte-identical
between binaries. Zero hook failures and empty error logs in all runs.
`nix flake check` (CLI tests, clippy, fmt, Quint MBT) passes. New store tests
cover scope identity conflicts, the missing-worktree guard, provenance session
conflicts, the missing-scope guard, and a three-scope contended event commit.

## Remaining writes that could be avoided

- **A `Start` for a new scope still uses three write transactions**: the scope
  insert, the provenance insert, and the CAS commit. Folding the first two into
  the CAS transaction would reach 2 transactions per execution, but it changes
  transaction boundaries and the registration/admission ordering. This was out
  of scope for this iteration.
- **`Flush` now spends one read instead of one no-op write** for the worktree
  existence check. Every scoped boundary breaks even on reads because the old
  worktree read inside `register_scope` is gone. `Start` for a new scope does
  2 fewer reads than before.
- Every applied boundary rewrites the full worktree row (CAS guard, includes
  `updated_at`) and updates the scope status even when only the processed-event
  key changes. All of it is protocol state the CAS needs.
- The first boundary on a fresh worktree performs a separate recovery/rebaseline
  commit. This happens once per worktree.
- The Claude adapter's completion-time `fill_null_scope_provenance_model`
  already reads first and skips when a model is stored, so it adds no write in
  the common case.
