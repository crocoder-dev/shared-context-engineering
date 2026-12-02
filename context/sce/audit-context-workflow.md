# Context Audit Workflow

Behavior contract for `/audit-context`: audit durable `context/` memory against
the repository's implementation, accepted decisions, and approved intent, and
reconcile the context where evidence supports a repair.

## Current surface

`/audit-context` is the seventh catalog-registered SCE workflow, generated for
OpenCode, Claude, and Pi, and as a skill package with no command for Codex, from
`config/pkl/base/workflow-audit-context.pkl`. Each target emits one thin
command or prompt routed to exactly one `sce-audit-context` package with five
documents: `SKILL.md`, `references/evidence.md`,
`references/context-writing.md`, `references/controlled-english.md`, and
`references/output.md`. Its catalog record assigns the existing
`shared-context-code` OpenCode routing role, so the Code agent's derived
permission list gains `"sce-audit-context": allow`.

Like `/brownfield`, its catalog record sets `optional = true`. The flag is an
install-time statement only: the workflow is generated for every target and
counted by the generation contract like a core workflow, but a default
`sce setup` installs none of its files. A repository opts in with
`sce setup --workflow audit-context`, which records `audit-context` in
`integrations.optional_workflows`; `sce doctor` then expects its command and
skill files. See [Brownfield workflow](brownfield-workflow.md) for the shared
optional-workflow mechanics.

The workflow is phase-free. Its structured composite source supplies a
`compositeSkillBody` and four reference documents instead of phases, and its
`SKILL.md` renders the shared compact execution contract from
`workflow-content.pkl`. The evidence and writing references reuse the shared
fragments in `config/pkl/base/context-evidence.pkl` and
`config/pkl/base/context-writing.pkl`, which `/brownfield` and task context
synchronization also consume.

`generation-contract-check.pkl` treats `audit-context` as a compact workflow,
requires its expanded exact inventory, and asserts that every generated
`sce-audit-context` `SKILL.md` keeps the bootstrap gate, the write boundary, the
ADR prohibition, the dirty-file protection, the clarification gate, the
unsupported-fact rule, the verification step, and the four verdicts.

## Arguments

None. Non-empty arguments render the **Invalid usage** layout and stop before
any investigation or write.

## Flow

1. Establish boundaries: confirm `context/` exists (otherwise render the
   **Missing context bootstrap gate** and stop), read repository instructions,
   and record the initial staged, unstaged, and untracked state.
2. Gather evidence across three dimensions — implementation (actual behavior),
   accepted decisions (rationale), and approved intent (expected behavior) —
   plus at least three months of local Git history. No network access.
3. Audit every durable current-state document, including the five root
   documents, in both directions: context claims against evidence, and
   implemented features, decisions, and intent against reachable context.
   Unresolvable material facts go to the **Clarification gate**, which resumes
   the same invocation.
4. Reconcile context with the smallest evidence-supported changes, applying the
   structural rules (250-line root limit, topic splits, deduplication, map
   reachability) to every current-state file.
5. Verify the result independently with local deterministic checks.
6. Render the **Audit report** and stop.

## Write boundary

- Writes only durable current-state Markdown under `context/`.
- Treats `context/plans/`, `context/handovers/`, `context/decisions/`, and
  `context/tmp/` as read-only evidence, and never creates or supersedes an ADR.
- Never edits, renames, or deletes a file that was dirty or untracked before the
  run; the affected repair is skipped and reported.
- Deletes a redundant file only after its durable facts are preserved in their
  canonical owner and references are repaired.
- Never modifies implementation, tests, schemas, configuration, or deployment
  artifacts. Implementation deviations are reported, not repaired.
- Never stages, commits, or pushes.

A repeated audit of an unchanged, correctly documented repository makes no
modifications.

## Verdicts

- `Accurate`: no material discrepancies or coverage gaps; nothing changed.
- `Reconciled`: documentation discrepancies repaired and verified; established
  implementation deviations are disclosed, not repaired.
- `Incomplete`: unresolved evidence, coverage, or verification gaps remain.
- `Blocked`: safe reconciliation cannot be completed.

## Relationship to other context writers

Task context synchronization owns ongoing, task-scoped maintenance.
`/brownfield` is a cold-start and gap-fill reconstruction. `/audit-context` is
the repository-wide drift audit and repair path. See
[Context workflow rules](context-workflow-rules.md).

## Canonical sources

- `config/pkl/base/workflow-audit-context.pkl`
- `config/pkl/base/context-evidence.pkl`
- `config/pkl/base/context-writing.pkl`
- `config/pkl/base/workflow-catalog.pkl`
- `config/pkl/renderers/generation-contract-check.pkl`
