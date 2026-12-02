# Evidence and authority

This workflow performs no network access. Do not fetch a URL, search the web,
query a package registry, call a remote API, or read any external documentation
source.
Use only local repository evidence. Record unavailable or shallow history and
other unavailable evidence as coverage gaps; do not fetch to fill gaps.

## Implementation discovery

Read the current source, not its current-state documentation, first.

Establish:

- Entry points, executables, and published interfaces.
- Module and package boundaries, and the dependency direction between them.
- Data shapes, persistence, and external integrations.
- Error handling, configuration surfaces, and observable behavior.

Read, when present:

- Test suites, for intended behavior, invariants, and edge cases the code alone
  does not state.
- Schemas and migrations, for the data model and its history.
- Build, packaging, and dependency manifests, for the artifact set and toolchain.
- Runtime and deployment configuration, for environments, services, and
  operational behavior.

Trace reachable execution paths, business invariants, security, authorization,
isolation, feature flags, defaults, errors, failure semantics, background
processing, and orchestration. Distinguish reachable behavior from disabled,
incomplete, obsolete, and unreachable code. Deployment configuration establishes
configured behavior, not observed production behavior.

## Decisions and intent

Do not assume a README is the only documentation. Sweep the repository for it:

- Repository-root Markdown and plain-text documents.
- `docs/`, `doc/`, `documentation/`, `wiki/`, `adr/`, `decisions/`, `rfcs/`,
  `design/`, and `notes/` directories, at any depth.
- Per-package or per-module `README`, `CONTRIBUTING`, `ARCHITECTURE`, and
  `CHANGELOG` files.
- Comment blocks that document a whole module rather than a single line.
- Issue, pull-request, and agent-instruction files committed to the repository,
  such as `AGENTS.md` or equivalent.

Inspect accepted decision records, applicability, constraints, rationale,
trade-offs, and explicit supersession. Never infer supersession merely because
code violates an ADR. Distinguish historical decisions from applicable ones.

Read approved plans, acceptance criteria, requirements, specifications, recorded
user instructions, task completion and validation evidence, and tests expressing
expected behavior. Distinguish approved intent from proposals, abandoned work,
and assumptions. A completion marker alone does not establish satisfaction.

Read at least three months of available local Git history, or all available
history if the repository has less. Explain any history gap in coverage.

Use it for:

- When and why current structure arrived.
- Migrations, renames, deletions, and reversals.
- Recurring risk areas and repeatedly repaired code.

Read older history only when recent evidence points at a still-relevant
architectural decision, migration, rename, deletion, or recurring risk. Follow
that thread as far back as it stays relevant, and no further.

History explains change; it never overrides current implementation evidence of
actual behavior.

## Evidence authority

For actual behavior, prefer reachable implementation, then executable
configuration, schemas, migrations and tests, then documentation and history.
For decisions, prefer explicitly accepted records and their recorded
supersession relationships. For intent, prefer approved requirements, explicit
user decisions and approved acceptance criteria. Apply authority within each
dimension; do not silently override another dimension. Existing current-state
context supplies claims to verify, not independent proof of those claims.

## Evidence ledger

Maintain an internal ledger with one entry per important fact:
the statement, its supporting evidence, its status, and a confidence score from
`1` to `100`.
Include the claim's dimension, source paths or commands, supporting and
contradicting evidence, and resolution.

Assign the score from the evidence, not from how plausible the statement sounds:

- 90–100 **Verified** — directly established by authoritative evidence.
- 70–89 **Strongly supported** — consistent across independent evidence sources.
- 50–69 **Inferred** — supported, but not directly established.
- 1–49 **Unresolved** — unsupported, ambiguous, or materially contradictory.

Score against the appropriate authority. Never write a claim below 50 as
established truth. Require direct evidence for critical correctness, security,
persistence, and consistency guarantees. Label inferences and limitations
rather than presenting them as verified facts. Resolve material contradictions
only when evidence establishes the resolution; disclose all material
contradictions in the report, including resolved ones. Keep confidence and
investigation metadata out of durable current-state context.
