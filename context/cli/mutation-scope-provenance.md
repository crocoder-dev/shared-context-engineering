# Mutation-scope provenance (`mutation_trace_scope_provenance`)

Durable, insert-once metadata answering one question the verified
mutation-cursor protocol deliberately does not: given a `ScopeId`, which session
and model did that scope represent? It is stored beside — never inside — the
protocol state persisted by the
[mutation-trace store](mutation-trace-store.md), and reached through that same
`MutationTraceStore` seam.

## Table shape

Migration `005_mutation_scope_provenance.sql` adds a sixth table alongside
`004_mutation_trace_protocol.sql`'s five, keyed `scope_id TEXT PRIMARY KEY` with
`session_id TEXT NOT NULL`, a nullable `model_id TEXT`, and the same `created_at`
default the `004` tables use. It deliberately does not duplicate `actor_kind`,
`worktree_id`, or `status` — those remain owned by `mutation_trace_scopes` — and
it stores no `agent_id`.

`session_id` holds a canonical SCE session identity verbatim (`cc_` for Claude,
`cx_` for Codex, `oc_` for OpenCode, `pi_` for Pi); `model_id` is already normalized by its producer and may be
`NULL`. Unknown model information is `NULL`, never guessed.

## Provenance is not protocol state

Provenance is metadata *about* an already-established scope. It is not part of
`ProtocolState`, is never derived by `DurableTransition::between`, and never
participates in deciding `IneligibleUnscoped` / `AiExclusive` / `AiContended`.
The runtime only attaches an already-decided row to the `Start` commit's
transition so it is written atomically with admission.
The pure protocol works identically when it is entirely absent. `ScopeId` proves
ownership; scope provenance only describes the owning scope.

## Seams

`DurableTransition::registering_scope_provenance(ScopeProvenance { scope_id,
session_id, model_id })` is the write seam: `MutationTraceStore::commit` inserts
the row inside the CAS transaction, after the worktree guard and, when needed, the owning
scope's insert, expecting exactly one affected row. A CAS conflict or any
failure in that transaction writes no provenance. The idle-insert
`register_scope_provenance` remains only as a `#[cfg(test)]` fixture seam.
`MutationTraceStore::load_scope_provenance(scope_id) ->
Result<Option<ScopeProvenance>>` is the read seam; a scope with no provenance
reads back `None`, which is an ordinary absence of metadata rather than an error.
`MutationTraceStore::fill_null_scope_provenance_model(scope_id, model_id) ->
Result<ScopeProvenanceModelFill>` is the one conditional update seam. It sets
`model_id` only while the stored value is `NULL`, and returns `Filled`,
`AlreadySet`, or `NoRow`. Only the Claude adapter calls it.

## Insert-once semantics

The first persisted row always wins:

- `session_id` is immutable identity. A `scope_id` belongs to exactly one
  session, permanently.
- `model_id` is immutable first-observed descriptive metadata. A stored model is
  never cleared by a later `None` or overwritten by a disagreeing one. A stored
  `NULL` is never backfilled, with one exception: the
  [Claude completion fill](#claude-completion-fill) may change a Claude scope's
  `NULL` to a model once, from exact evidence only. No other `UPDATE` path
  exists, and no path changes `session_id`.

Every replay carrying the same `session_id` therefore succeeds and returns the
stored row unchanged, whatever its model says. The **only** provenance condition
that returns `Err` is a `scope_id` already bound to a different `session_id`, and
that failure leaves the stored row untouched — session identity is never silently
rewritten. A model disagreement is not a conflict: no attribution decision
depends on this metadata, so a disagreement about it is not a reason to deny a
mutation-capable tool.

## Optional on the `Start` ingress

The generic [mutation-scope hook ingress](mutation-scope-hook-ingress.md)
accepts provenance as one optional `provenance` object, on `start` only:

```json
{
  "operation": "start",
  "scope_id": "...",
  "event_id": "...",
  "actor_kind": "codex",
  "provenance": { "session_id": "cx_...", "model_id": "..." }
}
```

Omitting it is a first-class case: a producer that supplies no provenance keeps
the exact pre-provenance behavior and persists no row. When present, the strict
parser requires a JSON object, accepts only `session_id` and `model_id`
(anything else is `unexpected field 'provenance.<key>'`), requires a non-blank
`session_id`, and reads `model_id` as an optional value where an absent key and
an explicit `null` both mean "no model". A blank or whitespace-only `model_id`
is rejected rather than coerced: the shipped producers normalize an unknown
model to an absent value, so a blank string is malformed input, not an
expression of "unknown". `advance`, `close`, `flush`, and `abandon` reject the
key outright, so the ingress establishes provenance only at admission and never
updates it at a later boundary. Every rejection uses the ingress's existing
`Invalid mutation-scope payload from STDIN: <detail>.` diagnostic.

The ingress stays harness-neutral: it forwards the already-canonical
`session_id` and already-normalized `model_id` verbatim onto
`RuntimeBoundary::Start`, whose optional `StartProvenance { session_id,
model_id }` carries them into the runtime. That value omits `scope_id` because
the boundary already names the scope; the
[runtime](mutation-scope-runtime.md) composes the stored `ScopeProvenance` from
both.

## Producers

Provenance is supplied by the harness adapter, never by the generic ingress,
which stays harness-neutral. Each producer canonicalizes its own session and
normalizes its own model before the `Start` leaves the adapter. OpenCode and Pi
also provide admission-time session and model provenance; see their
[OpenCode integration](opencode-mutation-scope-integration.md) and
[Pi integration](pi-mutation-scope-integration.md) contracts.

The [Codex adapter](codex-mutation-scope-integration.md) reads both values off
the same tracked `PreToolUse` payload it already parses: `session_id` becomes
the `cx_`-prefixed canonical session, and `model` is normalized (trimmed, blank
means absent). Both tracked tools — `Bash` and `apply_patch` — establish `Start`
through one path, so both carry provenance. That `model` read is deliberately
the one lenient field in an otherwise strict parser: an absent, `null`, blank,
or non-string `model` yields no model rather than a rejected event, because the
model is descriptive metadata and a malformed one must never fail-closed-deny a
mutation-capable tool. Untracked and delegation tools never reach the `Start`
path, so they establish neither a scope nor provenance.

A Codex session-identity conflict is unreachable in practice: the
`cx-tool-v1|…` scope identity embeds the session length-prefixed, so one
`scope_id` cannot name two sessions.

The [Claude adapter](claude-mutation-scope-integration.md) resolves provenance
through an injectable `ClaudeModelStateResolver` with the shape
`(repository_root, &ClaudeModelEvidence) -> Result<Option<String>>`. The
production resolver calls the full chain of the
[Claude model resolver](../sce/claude-model-resolver.md). The main agent uses
the direct model, the exact transcript record, the `(cc_<session>, "")` state
row, and then the bridge-session chain. A subagent uses only the direct model
and the exact record in its subagent transcript, and never inherits the
main-agent row. Resolution runs when the scope is admitted, before the generic
`Start` ingress is called, and the returned model is normalized before being
sent as provenance. A missing model or a resolver error produces
`model_id = NULL`, keeps the canonical session, and allows `Start` to succeed.
A later `PostModelSwitch` changes only current model state.

### Claude completion fill

A Claude scope admitted with `model_id = NULL` may gain its model once, at the
`PostToolUse` or `PostToolUseFailure` boundary. The adapter runs the fill after
durable `Close` success and before it removes its attempt. The fill reads the
stored row first. A missing row or a non-`NULL` model ends the fill without a
transcript scan. Otherwise the fill resolves the model from exact evidence only
(the direct event model, then the exact `tool_use_id` transcript record). It
never uses `claude_model_state` or the bridge-session chain. A found model is
written through `fill_null_scope_provenance_model`, so a concurrent fill can
never overwrite a stored model. The fill changes no field other than `model_id`.
A fill failure is logged and never fails the hook or the close. The fill is not
ordered against commits: commit-time attribution reads the provenance stored at
that moment, so a commit made before the fill (concurrently, or outside Claude's
tool lifecycle) observes `model_id = NULL`. The fill never rewrites an Agent
Trace that was already generated, and no synchronization or retry orders it
before commits. See
[Claude subagent attribution](../decisions/2026-11-23-claude-subagent-attribution.md).

## Durable `Start` ordering

A `Start` carrying provenance runs these steps in order, inside the existing
protected-worktree boundary:

```mermaid
flowchart TD
    W[initialize worktree] --> S[read scope<br/>validate worktree_id, actor_kind]
    S --> P[read provenance when the scope exists<br/>validate session_id]
    P --> C[pure protocol prepare/commit for Start<br/>missing scope projected as NeverSeen]
    C --> T["one CAS transaction:<br/>worktree guard, insert scope (Active),<br/>insert provenance, processed event, event"]
```

The scope row, its provenance row, and the protocol admission become durable
together or not at all. The provenance insert follows the scope insert in the
same transaction, so it always has its owning `mutation_trace_scopes` row, and
both are in place before the boundary reports success. A CAS conflict rolls back
the whole transaction; the retry reloads the worktree, projects the still-missing
scope as `NeverSeen` again, and rebuilds the same inserts. The `NeverSeen`
intermediate state is never persisted on its own, because a missing row and a
`NeverSeen` row are the same protocol state: the Quint model starts every scope
`NeverSeen` and has no registration step.

## Provenance creation is admission-bounded

Provenance describes the owning scope **as observed at admission**, so it is
never attached retroactively. The runtime reads the durable `ScopeState` and the
existing provenance row to decide what a `Start` carrying provenance may do:

| stored row | durable scope status | behavior |
| --- | --- | --- |
| present | any | validate the stored `session_id` against the incoming one without re-inserting — the insert-once matrix above stays authoritative |
| absent | no scope row | insert scope and provenance in the `Start` commit |
| absent | `NeverSeen` | insert provenance in the `Start` commit |
| absent | `Active` or terminal | do nothing; provenance stays absent |

A provenance row may therefore only be **created** in the commit that admits the
scope. Once a scope has crossed protocol admission, absence of provenance is
permanent, and a later `Start` replay cannot backfill it. That replay is not an
error: it continues through the protocol's normal replay and guard behavior and
simply persists no provenance.

This closes a retroactive-attachment hole. A scope admitted by a `Start`
carrying no provenance could otherwise gain one from a later replay, which for
Claude means a replay after a `PostModelSwitch` could resolve the *newer* model
and attach it to an *older* scope — provenance that no longer describes
admission.

The rule is deliberately not "skip provenance whenever the scope is past
`NeverSeen`". An **existing** provenance row is still checked on every `Start`
carrying provenance, including for a long-admitted scope, so a replay naming a
different `session_id` remains a fail-closed identity conflict. Only *creation*
is admission-bounded; *validation* is not.

A durable `NeverSeen` row without provenance still arises when an `Advance`
arrives before the scope's `Start` (the `Advance` commit inserts the row as
`NeverSeen`), or from a row written by an older binary that registered the scope
before its CAS commit. The `NeverSeen` row of the table covers both, so the
late `Start` still records provenance.

## Failure is fail-closed and pre-commit

Any provenance failure — in practice only a `scope_id` already bound to a
different `session_id` — aborts the `Start` as
`CoordinateError::ScopeProvenanceRegistration` before the pure protocol commits.
The durable scope keeps whatever status it already had, the triggering event is
never recorded as processed, the worktree revision is unchanged, and the stored
provenance row is byte-unchanged. A failure inside the CAS transaction (for
example another worktree registering the same `scope_id` between the read and
the commit) rolls back the scope insert, the provenance insert, and the protocol
transition together; the runtime then re-reads the scope and reports the race as
`CoordinateError::ScopeIdentityConflict`. Because a model disagreement is never
a conflict, the only way provenance denies a mutation-capable tool is a
session-identity contradiction, which neither shipped producer can generate:
both `ScopeId` formats embed the session length-prefixed in the identity
itself.

## Owning-scope requirement

Provenance registration requires its owning row to already exist: the insert is
guarded by `WHERE EXISTS` on the `mutation_trace_scopes` row for `scope_id`
inside the same statement, and in the CAS transaction it runs after the owning
scope's insert. Provenance therefore never creates a scope implicitly, and a
missing scope leaves no orphan row behind. That requirement is enforced in the
store rather than by a `FOREIGN KEY`, leaving `004_mutation_trace_protocol.sql`
unchanged.

End-to-end regressions in `hooks/mod.rs` drive both shipped adapters through a
real temporary Git repository and repository Agent Trace DB. Claude and Codex
`Bash` scopes preserve their canonical session and model into the final
mutation-derived Agent Trace; `ScopeId` proves ownership, while
`ScopeProvenance` describes the owning scope.

## Related context

- [Mutation-scope hook ingress](mutation-scope-hook-ingress.md)
- [Mutation-scope runtime: the harness-adapter contract](mutation-scope-runtime.md)
- [Mutation-trace store](mutation-trace-store.md)
- [Agent Trace DB](../sce/agent-trace-db.md)
