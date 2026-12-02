# Context writing and reconciliation

## Durable knowledge

Durable context includes non-obvious repository knowledge such as:

- User-visible or externally observable behavior.
- Architecture, boundaries, ownership, and dependency direction.
- Public interfaces, data contracts, and persistence behavior.
- Operational procedures and important failure modes.
- Security or privacy behavior.
- Shared terminology.
- Intentional limitations and meaningful design decisions.

Include intentional limitations and established rationale. Prefer extending an
existing authoritative document to creating a parallel description. Do not
document obvious implementation detail, generic engineering practices,
temporary debugging information, execution transcripts, file-by-file change
narratives, raw test output, or speculative future work as current behavior.

- Keep one authoritative statement for each durable fact.
Describe resulting behavior, not the investigation. Do not write confidence
scores, audit metadata, investigation narratives, commit hashes, or execution
timestamps in durable current-state context.

## Mandatory root audit

Inspect these five documents independently, whether or not a modification
appears necessary. Report missing roots as gaps; create a missing root document
only if local evidence supports its content and the context root already exists.

- `context/overview.md`
- `context/architecture.md`
- `context/glossary.md`
- `context/patterns.md`
- `context/context-map.md`

- Overview: purpose, major capabilities, essential cross-cutting behavior.
- Architecture: system boundaries, ownership, dependency direction and relations.
- Patterns: established repository-wide conventions and reusable patterns.
- Glossary: concise canonical terminology; remove obsolete terms and duplicates.
- Context map: concise relative links and descriptions; use domain indexes
  where necessary without losing discoverability.

Move feature-specific behavior, subsystem architecture, domain-specific patterns
and extensive terminology explanations to their owning domain files. Retain
concise cross-cutting summaries or definitions and relative pointers.

## Structural invariants

Apply these to all durable current-state files, including unmodified files:

- One topic per file.
- At most 250 lines. When an edit would push a file past 250 lines, split it
  into focused files and link them rather than letting it grow.
- Relative paths in every link to another context file.
- A Mermaid diagram where structure, boundaries, or flows are complex enough
  that prose alone would not carry them.
- Concrete code examples only where they clarify non-trivial behavior.
- Keep one authoritative statement for each durable fact.

All canonical documents must be reachable through the context map, directly or
through authoritative domain indexes. Keep root files concise and put
domain-specific detail under `context/{domain}/`. Use consistent terminology.
Verify every implemented feature has a canonical description.

When detail outgrows a shared file, migrate it into `context/{domain}/`, leave a
concise pointer behind, and link the new file from `context/context-map.md`.

### Oversized root files

For each root file over 250 physical lines, identify domain-owned knowledge.
Move it into existing authoritative domain files when possible or create focused
domain files when no owner exists. Keep concise cross-cutting summaries and
relative links in the root. Update the context map and affected references.
Verify that all affected files are at most 250 physical lines. Never split root
documents into arbitrary numbered continuation files.

### Oversized or multi-topic domain files

For each oversized or multi-topic domain file, including multi-topic files
under 250 lines, split into cohesive, meaningfully named files in the owning
domain. Split by responsibility, behavior or concept, not arbitrary line
ranges. Retain an introductory document or index where useful. Update the
context map and affected references and verify each resulting line count.

### Duplicated, orphaned and misplaced knowledge

Select the authoritative owner for duplicate knowledge and consolidate there.
Replace other descriptions with concise references. Restore discoverability
for orphaned canonical documents and move misplaced knowledge into its owning
domain. Update links on addition, movement, rename, or consolidation. Do not
introduce a new domain hierarchy unless the implementation establishes a
meaningful ownership boundary. Preserve all useful knowledge.
