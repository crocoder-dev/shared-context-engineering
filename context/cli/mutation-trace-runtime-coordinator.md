# Mutation-trace runtime coordinator (`mutation_trace::runtime`)

The imperative shell connects the pure [mutation-cursor protocol](mutation-trace-protocol.md)
and [store](mutation-trace-store.md) to a real Git worktree. The generic
`sce hooks mutation-scope` ingress drives `coordinate()` and `abandon_scope()`;
Claude Code, Codex, OpenCode, and Pi all have concrete lifecycle adapters.
The runtime does not insert into `diff_traces`. Worktree identity comes from
Git topology, not a checkout registry.

## Runtime boundaries

The private modules in `cli/src/services/mutation_trace/runtime/` include:

- `worktree_lock.rs` — bounded per-worktree OS advisory lock at
  `<git-dir>/sce/mutation-cursor.lock`. Acquisition polls `File::try_lock()`
  every 100 ms; the normal boundary timeout is 10 s. A leftover lock file
  alone is not ownership. Lock leases protect in-flight pin/delete workers.
- `git_snapshot.rs` — isolated snapshot capture with a temporary index, tree
  diff/read operations, and SCE-owned snapshot pins in the shared Git object
  database. See [snapshot service](mutation-trace-snapshot-service.md).
  The main worktree resolves to `WorktreeId("main")`; a linked worktree uses
  Git's assigned `worktrees/<name>` identity, sanitized for ref names.
- `protected_worktree.rs` — the shared lock and write-ahead taint fence;
  see [protected worktree](mutation-trace-protected-worktree.md).
- `coordinator.rs` — snapshot capture, pure protocol transitions, and
  durable CAS commits.
- `scope_runtime.rs` — [explicit abandonment](mutation-trace-scope-abandonment.md),
  without snapshot capture or pinning.
- `external_mutation_guard.rs` — the separate long-lived external-mutation
  guard used for Pi's human Bash execution. Its recovery uses the internal
  `coordinate_on_held_worktree` path rather than reacquiring the lock.
  See [external mutation guard](mutation-trace-external-mutation-guard.md).
- `ref_reconciliation.rs` / `ref_maintenance.rs` — explicit snapshot-ref
  maintenance through `sce doctor --fix`, not automatic reclamation.
  See [ref reconciliation](mutation-trace-ref-reconciliation.md).

The boundary and adapter contract lives in
[mutation-scope runtime](mutation-scope-runtime.md). `RuntimeBoundary::Start`
may carry optional `StartProvenance`; the scope-carrying variants use
canonical scope/event/actor identities. `Flush` carries no scope or caller
supplied worktree identity.

## Protected coordination

`coordinate(repository_root, boundary, open_db)` runs the following under
one held worktree lock:

1. Acquire `ProtectedWorktree`: resolve Git directory, acquire lock, arm
   external-taint marker, derive worktree identity.
2. Invoke the caller-supplied async DB provider inside the fence. Construct
   `GitSnapshotService` and capture and pin exactly one observed tree.
3. Persist the boundary using the algorithm below.
4. Clear the marker via `ProtectedWorktree::complete()` only on success.

A capture/pin failure takes the separate bounded taint-retry path, not the
normal boundary path. It reads durable worktree state after the failure on
each iteration: no existing row means no taint write; an already-unhealthy
row is already tainted; otherwise commit the taint transition and retry CAS
conflicts. The failure reports whether taint was persisted.

A lock acquisition failure is `CoordinateError::LockAcquisition`; marker
I/O and DB-provider failures fail closed. A failure clearing the marker after
durable completion is `MarkerClearAfterCommit { source, committed }`:
the committed outcome (including any mutation event) is retained and the
marker remains armed. See [external taint](mutation-trace-external-taint.md).

## Boundary persistence

`persist_boundary` initializes the worktree row if absent, reads the
referenced scope with `load_scope`, and validates an existing scope's
worktree/actor identity. It does **not** pre-register a scope or provenance
row. For a missing scope it constructs an in-memory `NeverSeen` scope with
the boundary's canonical identity; for a provenance-carrying Start it
validates stored session identity and determines whether a new row may be
admitted.

Within the bounded CAS loop (`MAX_CAS_RETRY_ATTEMPTS = 5`):

1. Load a fresh worktree projection, including the referenced durable scope
   and processed-event key where applicable. Add the projected `NeverSeen`
   scope when no durable row exists.
2. Overlay inherited external taint as database failure. If unhealthy,
   externally tainted, or needing rebaseline, recover against the same
   captured tree and commit that recovery separately. Recovery discards
   the uncertain interval, keeps all scope statuses unchanged, and does
   not register the new scope or provenance. Once recovery commits, do
   not re-inject inherited taint on subsequent boundary CAS retries.
3. Run pure `prepare` / `commit` and derive `DurableTransition::between`.
   A settled no-op returns successfully without a boundary write.
4. Attach new scope registration and eligible Start provenance to that
   boundary transition. `store.commit` inserts them inside the same CAS
   transaction as protocol changes and processed/mutation evidence. The
   new scope is inserted with its resulting status, not an intermediate
   durable `NeverSeen` status.
5. On CAS conflict reload and recompute without another snapshot or pin.
   A cross-worktree scope registration collision rolls back the transaction
   and is classified as an identity conflict when the competing row is
   found to have a different identity.

The normal existing-worktree Start/Close execution uses two write
transactions; a processed replay writes nothing in the healthy case.
Initialization and recovery may require additional transactions.
See [runtime materialization](mutation-trace-runtime-materialization.md),
[store](mutation-trace-store.md), and
[provenance](mutation-scope-provenance.md).

## Concurrency and disk layout

Each linked worktree has its own Git directory and independent lock, while
the Agent Trace DB and Git object database are repository-scoped. The explicit
ref-maintenance pass acquires the same worktree lock once, with a bounded 10 s
wait; it repairs missing local pins or prunes unavailable historical evidence
before deleting only unreferenced pins. It fails closed for a missing cursor
tree. The hook advisory only tries the lock without waiting after the
boundary completes. See [ref reconciliation](mutation-trace-ref-reconciliation.md)
for the repository-wide root checks and retired-worktree limitation.

```text
<worktree-git-dir>/sce/
├── mutation-cursor.lock
├── mutation-cursor-tainted
└── tmp/index-<uuid>

<repository's shared Git refs>
└── refs/sce/mutation-cursor/<worktree-id>/<tree-sha>
```

## Verification boundary

The pure protocol has Quint model-based tests in `mutation_trace/mbt` and
unit regressions in `mutation_trace/tests.rs`. Store regressions cover atomic
scope/provenance admission, CAS rollback, cross-worktree registration races,
and out-of-order boundaries. The production-path tests in
`runtime/ref_maintenance/tests/coordination.rs` exercise real coordination
against a parked maintenance pass, marker-clear failure, and replayed Start
recovery preserving overlapping live scopes and contended attribution.

`coordinate_inner` exposes runtime-private contention, after-load, and
after-recovery seams; the normal entrypoint passes no-ops. The
`SnapshotCapture` trait abstracts async capture and lease-protected pinning.
There is no `runtime/tests.rs` cross-module suite or inline coordinator test
module at present. The snapshot and protected-worktree contracts document
their own tests.

The [atomic registration report](../reports/mutation-scope-atomic-registration.md)
records the measured write reduction and integrity checks. Its measurements
are historical evidence, not a claim about all future workloads.
