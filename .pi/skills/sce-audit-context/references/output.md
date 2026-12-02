# SCE Context Audit output

Use only the applicable layout. Populate every section from actual evidence;
use an explicit none when a section has no findings. Do not emit raw internal
state. The report is terminal, not a persisted context document.

## Invalid usage

# SCE Context Audit Report

**Verdict:** Blocked

Expected `/audit-context` or its explicit skill invocation without arguments.
State the unexpected input. No investigation or mutation performed.

## Missing context bootstrap gate

# SCE Context Audit Report

**Verdict:** Blocked

`context/` is absent. Run `sce setup --bootstrap-context` and invoke the audit
again. No context was created or modified.

## Clarification gate

# SCE Context Audit — clarification required

For each unresolved material fact, state the affected context/implementation
paths, evidence, plausible interpretations (including freeform clarification),
and why the answer matters. Do not write speculative repairs while waiting.

## Audit report

# SCE Context Audit Report

**Verdict:** {Accurate | Reconciled | Incomplete | Blocked}

### Coverage

{Implementation domains, decisions, intent sources, history range, context
documents and each of the five root documents inspected; excluded areas and
evidence gaps.}

### Semantic findings

{For each material finding: classification, context path, existing claim,
relevant decision or intent, actual implementation evidence, confidence and
resolution. Disclose resolved contradictions as well as unresolved ones.}

### Structural findings

{Oversized roots and domains, multi-topic files, duplicate knowledge, orphaned
documents, broken links and missing glossary entries. For each affected file
give original and final physical line counts and extracted/consolidated paths.}

### Implementation deviations

{Every material discrepancy between approved intent, accepted decisions and
actual implementation. Separate documentation defects from implementation
defects. Record deviations without repairing implementation.}

### Updated files

{Each created, modified, moved, renamed or deleted current-state file and reason.}

### Unresolved questions

{Unresolved contradictions, missing evidence or rationale, protected-file
blockers, and required user decisions.}

### Verification

{Each check actually performed and its outcome, including semantic coverage,
all roots, line counts, topic coherence, duplicate knowledge, links, map
reachability, terminology, diagrams, protected boundaries and preservation of
pre-existing changes. Name checks not performed.}

## Verdict rules

- Accurate: no material discrepancies or coverage gaps; no mutations needed;
  verification passed.
- Reconciled: documentation discrepancies repaired, with verification passed
  and no unresolved evidence or coverage gaps. Disclose established
  implementation deviations rather than treating them as repaired.
- Incomplete: unresolved evidence, implementation coverage, or context
  verification gaps remain; safe repairs may have completed.
- Blocked: safe reconciliation cannot be completed, including an unavailable
  repository or a mutation boundary that prevents the required repair.

Do not claim success when evidence or verification is insufficient. Report
every material finding, even when no file was modified.
