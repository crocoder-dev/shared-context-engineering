# Orphaned mutation scopes

An orphaned scope is `active` in the trace DB but has no live tool execution
that can still close it. While it stays active, every later interval in that
worktree is either `ai_contended` or exclusive to the wrong session, so
Bash-only AI edits lose the commit trailer.

Code: `cli/src/services/hooks/mutation_scope_orphans.rs`.

## Definition

`find_orphaned_scopes` reads the worktree's active scopes, then each harness
adapter's persisted state. A scope is orphaned when its adapter tracks no
attempt for it, or tracks one whose recorded owner process is provably dead
(`mutation_scope_owner::is_definitely_dead`; OpenCode and Pi only).

- **Read order.** Adapters persist the attempt before the scope's `Start` and
  remove it only after the terminal transition. Reading the DB first means an
  untracked scope has lost its attempt or has just terminated, and abandoning a
  terminal scope is a no-op. The reverse order could abandon a live scope.
- **Unreadable adapter state** protects all of that adapter's scopes.
- **Scopes without an adapter scope-ID scheme** (`cc-tool-v1`, `cx-tool-v1`,
  `oc-tool-v1`, `pi-tool-v1`) come from the generic ingress, have no adapter
  state to compare with, and are never judged.
- There is no age limit. Long-running tools are legitimate.

## Reconciliation

Both paths use the ingress `abandon` operation; there is no separate repair
mechanism.

- **Before every `start`**, for any harness, the ingress abandons the worktree's
  orphans. A failure is logged as
  `sce.hooks.mutation_scope.orphan_reconciliation` and never blocks the start.
- **`sce doctor`** reports each orphan as a `mutation_scope_orphaned` problem
  (category `mutation_scope_health`, severity `warning`, `auto_fixable`,
  next action `doctor_fix`). Text output adds a `[WARN] Mutation scopes` row to
  `Repository` only when orphans exist. `sce doctor --fix` abandons them and
  records one fix result per scope. Diagnosis opens only an existing DB.
  When the scopes cannot be read, doctor reports a
  `mutation_scope_inspection_failed` warning, unless an Agent Trace DB problem
  already explains it.

## Known limit

Claude and Codex hooks run through a short-lived shell, so their attempts record
no owner process. If such a session is killed without `SessionEnd`, its attempt
stays tracked and cannot be distinguished from a live long-running tool. It is
neither abandoned nor reported.

## How a scope becomes orphaned

- **Interrupted hook.** A hook killed during a boundary leaves the
  external-taint fence armed. `abandon_scope` then writes nothing and returns
  `RecoveryRequired { InheritedExternalTaint }`. The ingress drives one `Flush`
  to recover the fence and retries. If the fence is still armed it returns an
  error, so the adapter keeps the attempt.
- **Start racing a session sweep.** Claude abandons a scope whose attempt was
  retired before the `Start` committed.
- **Lost or deleted adapter state.** Only reconciliation covers this.

See also [mutation-scope hook ingress](mutation-scope-hook-ingress.md),
[scope abandonment](mutation-trace-scope-abandonment.md), and
[mutation-scope health](../sce/mutation-scope-health-status.md).
