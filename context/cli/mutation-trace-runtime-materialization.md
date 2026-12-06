# Mutation-cursor runtime materialization (`mutation_trace`)

How the finite, pre-populated Quint `SCOPES`/`WORKTREES` universes map onto
the Rust protocol's unbounded identity space: the coordinator/store layer
projects scope identities and materializes durable worktree/scope state, and
[`protocol.rs`](mutation-trace-protocol.md) only transitions identities present
in its input state.

## Scope materialization

The Quint model's `SCOPES` universe is finite: `init` populates every
possible `ScopeId` with a `ScopeState` up front (`scopes' =
SCOPES.mapBy(scope => { status: NeverSeen, actorKind: scopeActor(scope),
worktreeId: scopeWorktree(scope) })`), so by the time any boundary is
evaluated, `scopeActor`/`scopeWorktree` already resolve for that scope — its
identity is a static fact of the model, not something a transition
establishes.

Production ScopeIds are unbounded strings. The coordinator reads and validates
an existing durable scope, or constructs an in-memory `ScopeState` with
`status: NeverSeen` and the canonical actor/worktree identity supplied by the
boundary. The projected scope is added to `ProtocolState.scopes` before
`prepare` / `commit`; the pure protocol never creates or infers identities.

A new scope row is inserted only in the boundary's own CAS transaction,
with its post-transition status (`Active` for Start, `Closed` for an
out-of-order Close, `NeverSeen` for an out-of-order Advance). Eligible Start
provenance is inserted in that same transaction. Recovery does not register
either row. A failed CAS or interrupted transaction leaves no partial
registration; the normal per-worktree lock serializes same-worktree calls.

### Identity immutability

Once a `ScopeId` is materialized, its `actor_kind` and `worktree_id` are
immutable identity facts for the lifetime of that scope. Only lifecycle
`status` transitions, exactly as the protocol already governs:

```text
NeverSeen -> Active -> Closed
NeverSeen -> Closed
Active -> Abandoned
```

If a future adapter observes an existing `ScopeId` with a conflicting
`actor_kind` or `worktree_id`, that is an identity/protocol error to reject
and report — never a record to silently overwrite. This is the concrete
adapter-side half of `ScopeActorIdentityIsStable` (`spec/mutation_cursor.qnt`);
the protocol-side half is that no transition in `protocol.rs` ever writes
`actor_kind`/`worktree_id` (only `status` fields change).

### Missing scope vs. `NeverSeen` scope

Distinguish the pure kernel's input from the database representation:

- A missing entry in `ProtocolState.scopes` is unresolved kernel input.
  `boundary_worktree` returns `None`; the pure kernel does not synthesize it.
- A projected or stored `NeverSeen` scope is a resolved identity whose
  Start has not been accepted.
- For a hook boundary, an absent durable scope row projects to `NeverSeen`,
  which is the Quint initial state. No separately durable initial row is
  required. A durable `NeverSeen` row can still exist after an out-of-order
  Advance or from an older binary.

Abandonment deliberately does not synthesize a missing scope. Both missing
and durable `NeverSeen` targets return `RecoveryRequired` with their
respective reasons, without registration. See
[scope abandonment](mutation-trace-scope-abandonment.md).

## Worktree materialization

The same representation/refinement boundary applies to `WorktreeId`, one
level up from scope identity, and governs `taint`/`database_failure`/
`abandon`/`recover`:

- **Quint**: `WorktreeId` ranges over the finite `WORKTREES` universe, and
  `init` materializes a `WorktreeState` for every member up front — every
  `WorktreeId` already resolves before any action runs. This is why
  `recordDatabaseFailure` (`spec/mutation_cursor.qnt:808-828`) states no
  explicit worktree-existence guard: there is no state for it to guard
  against. That omission is a fact about the closed, pre-populated Quint
  domain, not evidence that an arbitrary unknown worktree is valid protocol
  input.
- **Rust production**: `WorktreeId` is an unbounded opaque runtime string, so
  `ProtocolState.worktrees` contains only worktrees the coordinator/
  store layer has actually materialized. Every pure protocol action requires
  its target `WorktreeId` to already exist in `ProtocolState.worktrees`; an
  unknown `WorktreeId` is invalid/unresolved kernel input and causes a
  defensive no-op, exactly as an unregistered `ScopeId` does for `prepare`/
  `commit`. The pure kernel never creates a `WorktreeState`, infers one, or
  synthesizes a worktree from context.

A **missing** `WorktreeId` (absent from `ProtocolState.worktrees`) is not
equivalent to a **healthy** `WorktreeState` (`tainted: false`,
`failure_kind: Healthy`, ...): the former means the protocol has no
materialized state for that identity at all, while the latter means the
identity is known and currently healthy. `taint`, `database_failure`,
`abandon`, and `recover` all enforce this distinction with the same existence
guard — `abandon` resolves it through the referenced scope's own materialized
`worktree_id` rather than taking a `WorktreeId` directly — which keeps
`external_taint ⊆ ProtocolState.worktrees` an invariant of every state this
module can produce, since `database_failure` is the sole path that inserts
into `external_taint`. The concrete runtime refinement of `external_taint` is
the worktree-local `<git-dir>/sce/mutation-cursor-tainted` marker (see
[`mutation-trace-external-taint.md`](mutation-trace-external-taint.md)), armed
write-ahead before Agent Trace DB acquisition and overlaid onto
`database_failure` recovery only when a later invocation inherits it;
`WorktreeProjection::into_protocol_state()` itself always returns an empty
`external_taint`. A pre-protected marker inspect/persist failure means no
mutation boundary committed; a marker-*clear* failure means the boundary already
committed durably — the coordinator surfaces that as
`CoordinateError::MarkerClearAfterCommit`, carrying the committed
`CoordinateOutcome` so no evidence is lost, and leaves the marker armed so the
next invocation still promotes it to protocol `external_taint`.

Responsibility split (mirrors "Scope materialization" above):
the coordinator/store layer resolves/materializes worktree identity/state and
loads a `ProtocolState`; `protocol.rs` only transitions already-known ones.

## Authoritative source

`spec/mutation_cursor.qnt` (verified Quint model) and `spec/mutation_cursor.md`
remain authoritative; [mutation-trace-protocol.md](mutation-trace-protocol.md)
describes the pure protocol module these rules sit beneath.
