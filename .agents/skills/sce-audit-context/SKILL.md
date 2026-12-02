---
name: sce-audit-context
description: >
  Audit and reconcile durable repository context
---

# SCE Context Audit

## Execution contract

Own this workflow from input through its terminal user-visible response.
Follow its steps, gates, and stops in order; do not add, skip, reorder, or merge them.
Keep intermediate workflow state private and continue immediately until a defined wait or stop.
Resume user waits in this same skill and session.
Render user-visible output only from the named workflow layouts or reports.
Do not expose raw internal state or add text around a rendered layout or report.
Non-SCE helpers may assist, but must return to the active step without changing
workflow order, gates, waits, writes, validation, stops, or terminal output.
Do not invoke another SCE skill, package, or workflow command.

Audit and reconcile durable repository context. Decisions explain why the system
is designed as it is. Approved intent establishes expected behavior.
Implementation establishes actual behavior. Do not silently substitute one for
another. Repair context, not implementation.

## Input

`invocation input` must be empty. This workflow has no modes or path
arguments. Reject non-empty arguments using the **Invalid usage** layout in
`references/output.md` without investigating or writing.

For example: `$sce-audit-context`.

## Workflow

### 1. Establish boundaries

Confirm the repository root and that `context/` exists before investigation.
If absent, render the **Missing context bootstrap gate** layout from `references/output.md`
and stop. Never create the root; `sce setup --bootstrap-context` owns that.

Read repository instructions and read `references/context-writing.md` before
classifying context. Record the initial staged, unstaged, and untracked state,
including both sides of renames. Preserve exact contents of pre-existing
uncommitted files and their index state. Do not stage, unstage, stash, reset,
commit, or push. Never edit, rename, delete, or overwrite a dirty or untracked
pre-existing file, even inside context.

The only permitted writes are durable current-state Markdown files under
`context/`. Treat `context/plans/`, `context/handovers/`,
`context/decisions/`, and `context/tmp/` as read-only evidence. Never follow
a symlink or use a rename to escape this boundary. Do not modify application
code, tests, schemas, migrations, configuration, or deployment artifacts.
Do not create or supersede an ADR.

### 2. Gather evidence

Read `references/evidence.md` and follow its discovery and authority rules.
Investigate implementation independently of current-state context. Cover all
material domains, approved intent, accepted decisions, and available history.
Record coverage and evidence gaps. Keep the claim ledger internal.

### 3. Audit semantic correctness and completeness

Read every durable current-state context document, including all five canonical
root documents listed in `references/context-writing.md`. Record the material
claims and compare them against the three evidence dimensions. Independently
check the reverse direction: every material implemented feature, applicable
decision, and durable intent must have a canonical representation reachable
from the context map.

Classify each discrepancy: stale, incorrect, incomplete, unsupported, obsolete,
or ambiguous context; duplicated context; intent drift; decision violation;
missing rationale. Distinguish documentation defects from implementation
deviations. Do not treat a completed task marker as proof of acceptance criteria.

Score and investigate all material contradictions using `references/evidence.md`.
When local evidence cannot resolve a material fact, use the **Clarification gate**
layout in `references/output.md`, naming evidence, plausible interpretations, and
why the answer matters. Ask grouped concrete questions before speculative edits.
Resume this same invocation after answers. If the user cannot establish the fact,
record it as unresolved. Do not repeat investigation or re-ask answered questions
without new evidence. Never write an unsupported fact as established truth.

### 4. Reconcile context

Read `references/controlled-english.md` before making any edits. Apply the
content and structural rules in `references/context-writing.md` to every
current-state file, not just files with semantic defects.

Record the proposed repairs and original line counts. Make the smallest
coherent changes supported by evidence. Preserve applicable decisions and
approved intent; correct actual-behavior claims and report deviations instead
of changing the expected contract. Do not invent rationale.

Create, edit, move, rename, or consolidate only permitted current-state files.
Delete a redundant file only when every useful durable fact has been preserved
in its canonical owner and all affected references have been repaired. If a
repair would require editing a pre-existing dirty file, skip the repair and
report the resulting gap. Never delete useful knowledge to satisfy a line limit.

### 5. Verify reconciliation

Perform an independent pass over all audited current-state documents and all
material implementation domains. Check semantic accuracy, completeness,
decision/intent separation, structural rules, relative links, map reachability,
terminology, and preservation of knowledge. Account for all five roots,
including missing or untouched roots. Use local deterministic checks where
possible: count physical lines (including a final unterminated line), enumerate
links and map reachability, inspect the Git diff, and compare the final staged,
unstaged, untracked and protected-file state against the baseline. Verify content
preservation, not just unchanged status labels.

Repair unambiguous failures within the permitted boundary and rerun affected
checks. If a material check remains unverified or a safe repair is impossible,
report the gap. Do not run full application or plan validation. Do not claim a
check passed unless it ran.

### 6. Report and stop

Render the **Audit report** layout in `references/output.md`. Disclose every
material contradiction, including resolved ones, coverage gaps, semantic and
structural findings, implementation deviations, changed paths and verification
outcomes. Select Accurate, Reconciled, Incomplete, or Blocked using the report
contract. Do not commit or push, select or execute tasks, modify plan state,
redesign the system, or run another workflow.

Execute this audit once per invocation. A repeated audit of an unchanged,
correctly documented repository must make no modifications. Stop after the
report.
