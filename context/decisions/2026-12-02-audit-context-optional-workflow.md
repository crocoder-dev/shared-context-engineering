# Decision: Register /audit-context as the seventh, optional cross-target workflow and a bounded third writer of durable context

Date: 2026-12-02
Status: Accepted
Plan: None
Task: None

## Context

Durable `context/` had two writers. Task context synchronization maintains it
one task at a time, and `/brownfield` reconstructs it from a repository's own
evidence, additively, as a cold-start and gap-fill tool that is explicitly not a
drift-repair path. Nothing audited the whole context tree against the current
implementation, accepted decisions, and approved intent, so drift that escaped
task synchronization — stale claims, missing features, oversized or duplicated
documents, unreachable files — had no owner.

The repository already had the machinery for adding such a workflow without
Rust changes: the typed workflow catalog, shared composition, and the
install-time `optional` flag introduced for `/brownfield`. The evidence and
writing rules the audit needs had also been extracted into shared Pkl fragments
(`context-evidence.pkl`, `context-writing.pkl`) used by `/brownfield` and task
synchronization.

## Decision

Register `/audit-context` in `config/pkl/base/workflow-catalog.pkl` as the
seventh catalog workflow, with `optional = true`, routed through the existing
`shared-context-code` OpenCode role, and compose it through
`config/pkl/renderers/workflow-composite.pkl` for OpenCode, Claude, Pi, and
Codex as one thin command or prompt (none for Codex) routed to exactly one
phase-free `sce-audit-context` skill package.

Authorize it as a third writer of durable current-state context, bounded as
follows: it writes only durable current-state Markdown under `context/`; it
treats `context/plans/`, `context/handovers/`, `context/decisions/`, and
`context/tmp/` as read-only evidence; it never creates or supersedes an ADR; it
never modifies a file that was dirty or untracked before the run; and it never
modifies implementation, tests, schemas, or configuration.

## Rationale

Making the workflow optional follows the install-time optional-workflow
decision directly: a whole-repository audit is run on demand rather than in
every session, so it should not be installed or doctor-checked unless a
repository opts in. Marking it optional was one catalog line; manifest,
schema enum, CLI flag values, prompt rows, and doctor expectations all derived
from the catalog without new Rust code, which is the outcome that decision was
designed to produce.

Unlike `/brownfield`, the audit must repair existing context, not only add
missing context, so it needs edit, move, consolidate, and delete authority over
current-state files. The boundary compensates: dirty or untracked files are
never touched, deletion requires that durable facts are first preserved in their
canonical owner, and decisions remain immutable so the audit cannot rewrite
rationale to match drifted code. Implementation deviations from decisions or
intent are reported rather than repaired, keeping the audit a context workflow.

## Alternatives considered

- **Give `/brownfield` a drift-repair mode** — Rejected; it would mix cold-start
  reconstruction with repository-wide reconciliation and weaken the additive
  default that makes `/brownfield` safe to run on existing context.
- **Make the audit a core workflow** — Rejected; it is an occasional
  repository-wide operation, and the five core workflows are the product's
  baseline.
- **Allow the audit to write or supersede ADRs** — Rejected; a decision record
  is the evidence the audit checks against, and rewriting it would let drifted
  implementation redefine the intended design.

## Compatibility and risks

- Additive to the generated inventory: `nix run .#pkl-check-generated` now
  expects 181 paths (was 157).
- `integrations.optional_workflows` accepts a second value, `audit-context`.
  Existing config files remain valid.
- The generated OpenCode Code agent lists `"sce-audit-context": allow`
  regardless of installation; the permission is inert when the skill is absent.
- The audit can make broad edits across `context/` in one run. Its protection of
  pre-existing uncommitted files and its no-commit rule leave every change
  reviewable in the working tree.

## Guardrails

- `/audit-context` takes no arguments.
- It writes only durable current-state Markdown under `context/` and never
  touches plans, handovers, decisions, or scratch space.
- It never modifies a file that was dirty or untracked before the run.
- It never stages, commits, or pushes.
- `generation-contract-check.pkl` asserts the bootstrap gate, write boundary,
  ADR prohibition, dirty-file protection, clarification gate, unsupported-fact
  rule, verification step, and verdict set in every generated `SKILL.md`.

## Consequences

- The catalog has seven workflows; `brownfield` and `audit-context` are optional.
- Task synchronization still owns ongoing task-scoped maintenance;
  `/audit-context` is the on-demand, repository-wide drift audit and repair path.

## Follow-up

- None.

## References

- Current-state context: [`Context audit workflow`](../sce/audit-context-workflow.md)
- Current-state context: [`Context workflow rules`](../sce/context-workflow-rules.md)
- Evidence: [`workflow-audit-context.pkl`](../../config/pkl/base/workflow-audit-context.pkl)
- Evidence: [`workflow-catalog.pkl`](../../config/pkl/base/workflow-catalog.pkl)
- Evidence: [`generation-contract-check.pkl`](../../config/pkl/renderers/generation-contract-check.pkl)
- Related decision: [`Make workflow optionality an install-time concern`](2026-07-31-install-time-optional-workflows.md)
- Related decision: [`Register /brownfield as the sixth cross-target SCE workflow`](2026-07-31-brownfield-sixth-cross-target-workflow.md)
