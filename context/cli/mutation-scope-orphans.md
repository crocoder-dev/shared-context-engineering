# Orphaned and stale mutation scopes

A scope that stays `active` in the trace DB after its tool call ended makes every
later interval in that worktree either `ai_contended` or exclusive to the wrong
session, so AI edits lose the commit trailer. A scope abandoned while its command
still runs is worse: that command's edits become exclusive to whichever session
is active next.

Code: `cli/src/services/hooks/mutation_scope_orphans.rs`.

## Classification

`classify_active_scopes` reads the worktree's active scopes, then each harness
adapter's persisted state. The same rules apply to all four harnesses.

| Scope | Evidence | Handling |
| --- | --- | --- |
| Orphaned | Its adapter tracks no attempt for it, so nothing will close it | Abandoned automatically |
| Stale | Still tracked, and its harness process has exited or it has been open for over an hour | `sce doctor` warns; only a person abandons it |
| Tracked | Still tracked, neither of the above | Left alone, not reported |
| Unchecked | Its adapter's state cannot be read | Left alone; `sce doctor` reports it |

- **A dead harness does not prove a dead command.** Child processes outlive a
  killed harness and keep writing files, so harness exit only makes a scope stale.
- **Harness exit** comes from the owner process that OpenCode and Pi record
  (`mutation_scope_owner::is_definitely_dead`). Claude and Codex hooks run through
  a short-lived shell and record none, so only the one-hour rule covers them.
- **The one-hour limit is a warning threshold.** Nothing expires. A long-running
  tool is legitimate and may be reported.
- **Read order.** Adapters persist the attempt before the scope's `Start` and
  remove it only after the terminal transition. Reading the DB first means an
  untracked scope has lost its attempt or has just terminated, and abandoning a
  terminal scope is a no-op. The reverse order could abandon a live scope.
- **A deleted state file** reads as empty state, so its scopes are orphaned.
- **Scopes without an adapter scope-ID scheme** (`cc-tool-v1`, `cx-tool-v1`,
  `oc-tool-v1`, `pi-tool-v1`) come from the generic ingress, have no adapter
  state to compare with, and are never judged.

OpenCode's doctor repair of a dead-owner `PendingStart` attempt is not an
exception: the plugin runs the tool only after the start hook succeeds, so no
command was launched. See
[OpenCode health](opencode-mutation-scope-health.md).

## Reconciliation

Automatic abandonment uses the ingress `abandon` operation; there is no separate
repair mechanism.

- **Before every `start`**, for any harness, the ingress abandons the worktree's
  orphaned scopes. Failures, including unreadable adapter state, are logged as
  `sce.hooks.mutation_scope.orphan_reconciliation` and never block the start.
- **`sce doctor --fix`** abandons the same orphaned scopes and records one fix
  result per scope.

Doctor repeats the inspection rather than reading a stored failure record. A
failure that persists is therefore visible, and one that the next start resolves
is only in the log.

## Doctor problems

All are warnings in category `mutation_scope_health`. Text output adds a
`[WARN] Mutation scopes` row to `Repository` only when one exists. Diagnosis opens
only an existing DB.

| Kind | Fixability | Meaning |
| --- | --- | --- |
| `mutation_scope_orphaned` | `auto_fixable` | An orphaned scope, or one whose abandonment keeps failing |
| `mutation_scope_stale` | `manual_only` | A stale scope; the remediation prints its abandon command |
| `mutation_scope_inspection_failed` | `manual_only` | The scopes or one adapter's state cannot be read. Omitted when an Agent Trace DB problem already explains a DB failure |

## Manual abandonment

The printed command pipes `{"operation":"abandon","scope_id":"..."}` into
`sce hooks mutation-scope` from the worktree root. After the scope is terminal,
the command also removes the adapter's attempt (`forget_abandoned_attempt`). A
leftover attempt would keep Claude's or Codex's recovery barrier denying tool
calls. Adapters call the ingress in-process and manage their own attempts, so
this removal applies only to the command.

## Cost

Reconciliation adds one DB open and one indexed query per `start`, plus one
adapter state read per harness that has active scopes. Measured on 2026-12-22
(Linux, 24 cores, release builds, paired Claude `PreToolUse` runs against the same
build without reconciliation):

| Worktree | Without | With | Median paired difference |
| --- | --- | --- | --- |
| Small repo, no other active scope (n=80) | 42.7 ms | 48.4 ms | 5.3 ms |
| Small repo, 20 other tracked scopes (n=60) | 44.6 ms | 49.9 ms | 5.3 ms |
| Clone of this repo, no other active scope (n=80) | 120.0 ms | 125.7 ms | 4.8 ms |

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
