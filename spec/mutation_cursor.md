# Mutation Cursor model boundary

`mutation_cursor.qnt` is a bounded protocol model, not a production implementation or an exhaustive model of Git.

## Bounded verification domain

The enum values for worktrees, scopes, trees, hook events, and attempts are finite verification identities. They are not runtime limits. The model explores arbitrary interleavings within this finite domain up to the configured verification depth; production code must support larger and unbounded identifier spaces. CI's symbolic verification uses representative subsets of attempts, events, and trees (`Attempt0..2`, `Event0..2`, and `Tree0..2`) to reduce symmetric search; general simulation and deterministic tests retain access to the complete canonical domains.

CI selects `verifyStep`, which includes only enabled protocol actions, excludes no-op mutations, and omits explicit stuttering. The canonical `step` remains available for unrestricted simulation. Because the CI identity subsets are smaller, the bounded CI claim applies to those representative domains rather than every canonical identity.

`ScopeId` is the durable identity of an AI scope/session in this model. `ActorKind` identifies the harness. A separate `SessionId` is unnecessary unless one session can own multiple independent scopes.

## Protocol architecture

The model preserves the protocol boundary:

```text
read durable worktree state at revision R
        ↓
take speculative Git snapshot
        ↓
derive transition
        ↓
DB transaction / CAS
        ↓
fresh → commit
stale → reject/retry
```

`worktreeTrees` is the abstract current worktree tree. Git commands and snapshot mechanics are not modeled.

## Event identity

Hook replay identity is scoped by `ScopeId` and `EventId` through `EventKey`. The real implementation must provide an equivalent uniqueness guarantee. If hook IDs are not unique per scope, the database key must include the actual delivery namespace, such as worktree, harness, session, and hook ID.

## Failure and durability boundary

`worktrees.cursorTree`, `worktrees.revision`, scope state, `processedEvents`, and `mutationEvents` represent state durably stored in the Agent Trace database. `worktrees.needsRebaseline` is a durable protocol marker for an ambiguous cursor interval; it is distinct from both snapshot failure and external database taint. Verification-only histories and attempt bookkeeping are intentionally excluded from database-failure checkpoints.

A snapshot failure occurs while the database is healthy. `taint(worktree)` therefore records `SnapshotFailure` in the durable worktree state and increments the worktree revision. This invalidates speculative attempts that were already prepared before the failure. It does not quarantine later attempts: once a subsequent snapshot is prepared against the tainted state and the normal freshness checks pass, it may advance the cursor. Because failure states weaken attribution, any evidence emitted while tainted is `IneligibleUnscoped` until recovery.

`failureKind` is the semantic source of truth for snapshot health. `tainted` is a redundant stored bit that `FailureKindMatchesTaint` (and `MutationFailureKindMatchesTaint` for mutation events) proves equal to `failureKind != Healthy`. Every semantic health decision reads `failureKind`: `taint` and `verifyTaint` are guarded on `failureKind != Healthy`, and `recover` and `verifyRecover` admit on `failureKind != Healthy or externalTaint or needsRebaseline`. Reads of `tainted` only copy it forward, construct a `MutationEvent`, or state the equality invariants. On every reachable state the two readings agree, so this choice changes no reachable behavior; it fixes which field the implementation must trust when the stored pair could disagree.

Database unavailability is different. `databaseFailure(worktree)` changes only:

```text
externalTaint: Set[WorktreeId]
```

`externalTaint` is the abstract external durability boundary: conceptually, the filesystem `TAINTED` marker that can survive an unavailable database. It is not a database row and does not model marker paths or filesystem syscalls. Its concrete refinement in the CLI is the worktree-local marker file `<git-dir>/sce/mutation-cursor-tainted`, armed write-ahead at the start of the protected runtime section — before Agent Trace DB acquisition — and cleared only after a proven durable completion; it becomes protocol `externalTaint` (overlaid onto `databaseFailure` recovery) only when a later invocation inherits it. If that trailing clear fails *after* the boundary has committed durably, the CLI keeps the marker armed and returns the committed outcome inside a distinct error rather than reporting a boundary failure, so the next invocation still recovers conservatively. See `context/cli/mutation-trace-external-taint.md`.

The SCE-owned Git snapshot refs that protect durable cursor/evidence trees
(`refs/sce/mutation-cursor/<worktree-id>/<tree-sha>`) are **never modeled**.
They are reclaimed by an imperative per-worktree maintenance pass that deletes
only a ref whose tree is a durable root of no worktree in the repository; that
pass deletes **only SCE's own refs, never Git objects directly**, and Git
performs object garbage collection itself on its normal schedule. See
`context/cli/mutation-trace-ref-reconciliation.md`.

Thus the model does **not** perform this contradictory transition:

```text
DB write fails
    ↓
update DB-backed revision or tainted flag
```

Instead:

```text
DB operation fails
    ↓
durable DB protocol state remains unchanged
    ↓
externalTaint contains the worktree
```

While externally tainted, normal attempts cannot commit evidence. Recovery represents the next successful SCE invocation. One recovery action handles snapshot failure (`failureKind != Healthy`), external taint, and a healthy worktree marked `needsRebaseline` identically:

```text
observe taint, externalTaint, or needsRebaseline
    ↓
snapshot current worktree
    ↓
establish current tree as the new cursor baseline
    ↓
produce no evidence for the skipped interval
    ↓
commit recovery to DB
    ↓
clear the taint/failure state, needsRebaseline, and externalTaint
```

Recovery never changes scope status; every active scope survives it. Only the skipped cursor interval is ambiguous, and discarding it is what removes the risk. A failed or killed invocation is not evidence that any other scope's execution has ended. An overlapping agent may still be editing the worktree, so abandoning its scope would make the next started scope look exclusive for edits it did not make (`testReplayedStartRecoveryKeepsOverlappingScopeContended`). A scope therefore leaves `Active` only at its own `Close` or through an explicit `abandon` backed by positive staleness evidence (`AbandonedScopesWereExplicitlyAbandoned`). A scope whose execution really died during the failure stays `Active` until that happens. That errs toward `AiContended` or `IneligibleUnscoped`, never toward a false `AiExclusive`. No filesystem details, SQLite/Turso internals, retries, or OS crash timing are modeled.

## Scope lifecycle

A scope has one of four statuses:

- `NeverSeen` — no accepted start has been observed;
- `Active` — eligible to contribute to attribution;
- `Closed` — ended at a trustworthy normal close boundary;
- `Abandoned` — ended without a trustworthy final observation boundary.

`Closed` and `Abandoned` are terminal. `Abandon(scope)` changes only an active scope to `Abandoned`; it never reactivates a terminal scope. It increments the worktree revision, leaves the cursor unchanged, and sets `needsRebaseline`. Until recovery establishes a new baseline, normal observations emit no mutation evidence. An abandoned scope must not receive exclusive attribution for the unobserved gap preceding abandonment.

Starting a new scope never infers that an existing scope is stale from `ActorKind`. Existing active scopes remain active regardless of harness type, and the new scope becomes active independently:

```text
existing active scopes → remain Active
new scope → Active
```

`ScopeId` is the session/scope identity. If a real session is stale, production must establish that through an explicit session/process/generation guarantee and invoke abandonment or recovery; harness type alone is not sufficient. Until then, subsequent work is `AiContended` while two or more scopes are active.

Attribution is computed for the transition observed *at a boundary*, and is:

- a `Close(scope)` boundary whose scope was `NeverSeen` immediately before the boundary → `IneligibleUnscoped`, regardless of any other live scopes;
- otherwise any unconfirmed live confirmation-required scope (Codex, OpenCode, or Pi) on the worktree → `IneligibleUnscoped`;
- otherwise zero active AI scopes → `IneligibleUnscoped`;
- otherwise one active AI scope → `AiExclusive(scope)`;
- otherwise two or more active AI scopes → `AiContended`.

`Close` from `NeverSeen` is still accepted for idempotency and recovery scenarios: it observes the tree, follows the normal cursor/revision semantics of an observing boundary, and moves the scope to `Closed`. If the worktree already needs rebaseline, the boundary preserves that state and does not itself perform recovery. Only its attribution is restricted. Such a close-only boundary cannot confirm or attribute anything, because its scope's `Start` was never durably observed: the scope was never part of the active set, so it cannot claim the change, and the boundary that observed the change belongs to that unseen scope rather than to any scope that *was* active. Attributing the change to another live scope (for example `AiExclusive` of an active Claude scope while a never-started Codex scope closes) would be a positive claim made under incomplete knowledge. Only an `Active -> Close` boundary is eligible for positive attribution.

Failure and external-taint states can only weaken attribution to `IneligibleUnscoped`; they never strengthen it.

## Unconfirmed confirmation-required scopes

Some actors are **confirmation-required**: `requiresBoundaryConfirmation` is `true` for `Codex`, `OpenCode`, and `Pi`, `false` for `ClaudeCode`.

A confirmation-required actor's `Start` is a write-ahead admission boundary. It records that SCE established the scope before the harness's aggregate pre-tool decision was known — not that the tool ultimately executed. An arbitrary third-party sibling pre-tool hook can deny the execution after SCE's own `Start` succeeded, an OpenCode tool can fail its own in-tool permission or validation check after `tool.execute.before`, a later Pi extension can still return `block: true` after SCE's own `tool_call` handler succeeded, and none of these harnesses exposes an aggregate-denial signal, so the resulting scope state is indistinguishable from a genuinely running one.

A live confirmation-required scope is therefore **unconfirmed** at every boundary except its own `Close` from `Active`. For Codex and OpenCode, `Close` is driven directly by the post-tool signal, and a denied tool never reaches it, so that signal's occurrence is itself positive evidence the tool executed. Pi's terminal event is not equivalent: it fires unconditionally for every tool call, including one Pi's own pre-execution gate blocked or threw on, so its mere occurrence is not execution evidence. Pi's `Close` instead requires a separate, earlier positive execution signal for the same call; only the pairing of that signal with the terminal event confirms the scope. A Pi terminal event reached without that prior signal is not a confirming `Close` — it is evidence the tool never executed, and the scope instead follows the non-executed abandonment path rather than any successful Close. A genuine runtime failure after real execution can still supply the required signal, since failure alone does not mean the tool never ran. One boundary closes at most one scope, so any *other* live confirmation-required scope stays unconfirmed even there.

While a worktree has any unconfirmed live confirmation-required scope, the whole transition is `IneligibleUnscoped` — the uncertain scope is not merely dropped from the live set and the remaining scopes attributed, because that would still be a positive attribution claim made under incomplete knowledge. `MutationEvent.activeScopes` still records the complete actual live set; only attribution eligibility changes.

This deliberately produces a false negative (real contention reported as ineligible) rather than a false positive (a zombie scope reported as contending or exclusive).

## Verification ledger

`protocolHistory` is the single verification-only ledger of durable protocol transitions. Every transition that advances a worktree revision appends exactly one `ProtocolCheckpoint` recording the resulting cursor, `needsRebaseline`, the live scope set on that worktree, and the `ProtocolStep` that caused it (`GenesisStep`, `BoundaryStep(boundary)`, `TaintStep`, `AbandonStep(scope)`, or `RecoveryStep`). Revisions are contiguous per worktree, so each checkpoint's predecessor is the state immediately before its transition, and `ProtocolHistoryHasCurrentState` ties the latest checkpoint, including its live set, to the current durable state. Scope lifecycle changes always advance the revision, so none can escape the ledger.

Cursor ancestry, scope activation and termination, abandonment, recovery baselines, and close-from-`NeverSeen` detection are all read from this one ledger rather than from separate per-concern histories:

- `LiveScopesChangeOnlyThroughOwnTransition`: between consecutive checkpoints a scope may leave the live set only at its own `Close` boundary or its own `AbandonStep`, and may enter it only at its own `Start`. Recovery, snapshot failure, other scopes' boundaries, and `Flush` therefore cannot end a scope under any terminal status, which is strictly stronger than a check keyed on the `Abandoned` status alone.
- `AbandonedScopesWereExplicitlyAbandoned`: an `Abandoned` scope has an `AbandonStep(scope)` checkpoint. Only `abandon` writes that step, and each checkpoint carries exactly one step, so no other transition can supply this evidence.
- `AbandonCreatesRebaselineRequirement`: an `AbandonStep(scope)` removes a previously live scope, keeps the cursor, sets `needsRebaseline`, and leaves the scope `Abandoned`.
- `MutationEventsCrossOnlyTrustworthyProtocolStates`: every mutation event sits on a `BoundaryStep` checkpoint for its own boundary whose predecessor holds its `beforeTree` and whose live scopes exactly equal the event's `activeScopes`, with neither side needing rebaseline. Recovery, taint, and abandonment checkpoints therefore never carry evidence for a skipped interval, and an event cannot report a live set that the ledger does not record.
- `AttributionMatchesObservedScopes`: attribution is recomputed from the predecessor checkpoint's live scopes, not from the event's self-reported `activeScopes`. The event-local checks (`AiExclusiveRequiresExactlyOneActiveScope` and the confirmation-required-scope checks) remain, but are only trustworthy because of the two ledger checks above. `negativeTestIncorrectActiveScopeEvidenceIsRejected` forges an internally consistent `AiExclusive` event over a contended interval: the event-local checks accept it, and both ledger checks reject it.
- `TerminalScopesStayTerminal` and `ScopeStartedAtMostOnce`: a scope that a checkpoint ended is terminal, and a scope enters the live set at most once.

## Verification properties and scenarios

The model includes safety properties covering:

- standalone abandonment requiring a conservative rebaseline;
- protocol history proving mutation evidence crosses only trustworthy cursor states;
- database failure not mutating durable protocol state;
- external taint not strengthening attribution;
- recovery baseline before clearing external taint;
- recovery preserving active scopes, so a scope is `Abandoned` only through explicit abandonment;
- closed and abandoned terminality;
- same-actor and different-actor contention;
- `AiExclusive` requiring exactly one active scope;
- `AiContended` requiring multiple active scopes;
- no positive attribution while an unconfirmed live confirmation-required scope exists;
- a boundary that does not confirm a live confirmation-required scope never contending with it;
- two or more live confirmation-required scopes suppressing attribution even at a confirming `Close`;
- a `Close` from `NeverSeen` never receiving positive attribution (`CloseFromNeverSeenNeverGetsPositiveAttribution`, detected from the event's predecessor checkpoint, in which the closed scope was not live; `AttributionMatchesObservedScopes` requires `IneligibleUnscoped` for those events before any active-scope check);
- CAS/replay safety and cursor/evidence consistency.

Deterministic runs cover database-unavailable state preservation, external-taint and snapshot-taint recovery preserving live scopes, a replayed `Start` whose inherited-taint recovery keeps an overlapping scope `AiContended`, abandoned-scope non-reactivation, same-actor and different-actor contention, an unconfirmed Codex, OpenCode, or Pi scope blocking cross-harness contention, a `Flush` never confirming a Codex, OpenCode, or Pi scope, a Codex, OpenCode, or Pi `Close` confirming both exclusive and contended attribution, a second live confirmation-required scope suppressing a confirming `Close` (including a mixed OpenCode + Codex pair, and a mixed Pi + Codex pair), a terminal Codex scope not suppressing later attribution, and a `Close` of a never-started Codex scope over a tree change while a Claude scope is active yielding `IneligibleUnscoped` rather than `AiExclusive` of the Claude scope, with the closed scope ending `Closed` and the cursor advancing (`testCloseFromNeverSeenNeverGetsPositiveAttribution`).

## Implementation refinement

The Rust/SQL implementation should map these model elements explicitly:

| Model | Implementation responsibility |
| --- | --- |
| `worktrees.cursorTree` | durable per-worktree cursor row |
| `worktrees.revision` | transaction CAS revision |
| `worktrees.tainted` / `failureKind` | durable snapshot-failure state when the DB is healthy; `failure_kind` is the semantic health source, `tainted` a redundant bit that must always equal `failure_kind != Healthy` |
| `externalTaint` | external durability signal, such as the filesystem taint marker |
| `processedEvents` | durable replay/idempotency key table or column |
| `scopes` | durable scope lifecycle records, including abandonment |
| `attempts` | transient speculative observation state |
| `protocolHistory` | verification ledger; production may use mutation/evidence rows |
| `mutationEvents` | durable mutation evidence and attribution |

The transaction that accepts an attempt is the linearization point: it must validate revision, cursor, and replay identity before writing evidence, advancing the cursor, and changing lifecycle state atomically. Database-unavailable handling is outside that transaction because the transaction cannot update the durable protocol state.
