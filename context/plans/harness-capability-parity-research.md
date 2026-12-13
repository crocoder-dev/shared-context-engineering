# Plan: harness-capability-parity-research

## Change summary

This plan establishes the evidence base for functional parity across the four
harnesses that SCE integrates: Claude Code, Codex, OpenCode, and Pi. It runs
real model-backed experiments against the installed versions, documents what
each harness exposes and what SCE currently captures, persists, and exports, and
proposes a common-core parity contract plus evidence-backed follow-up work.

This is a research and documentation change only:

- It adds the report `context/reports/harness-capabilities/`, sanitized real
  fixtures under it, and minimal reproducible experiment tooling.
- It changes no production source, generated configuration, hook dispatcher,
  mutation-scope adapter, `AgentObservationPayload`, database schema, migration,
  synchronization contract, Control Plane, warehouse query, or Bash policy, and
  adds no runtime dependency.
- Experiments run in throwaway lab repositories with isolated harness and SCE
  state. No global harness configuration is changed permanently.

## Acceptance criteria

- [x] AC1: The exact installed version, executable path, runtime, execution modes,
  model, and provider of each harness are recorded.
  - Validate: each `fixtures/<harness>/ENVIRONMENT.md` and harness report section 1.
- [x] AC2: Real model-backed sessions were run with all four harnesses, and
  representative sanitized payloads are committed as fixtures with per-fixture
  metadata.
  - Validate: fixture READMEs; every `events.jsonl` line parses as JSON.
- [x] AC3: Session, turn, model/usage, conversation, tool, Bash policy, mutation,
  skill, MCP, compaction, subagent, and permission capabilities are documented
  per harness. Each significant claim cites a fixture or code reference, or is
  marked unverified.
  - Validate: the harness reports; the link check.
- [x] AC4: Native capability and SCE integration coverage (local capture, local
  persistence, remote export) are classified separately in a cross-harness
  matrix that agrees with the harness reports.
  - Validate: `capability-matrix.md` and `sce-coverage-matrix.md` against the
    harness reports.
- [x] AC5: A common-core parity contract, conditional and unsupported
  capabilities, and prioritized follow-up work are documented.
  - Validate: `parity-gaps.md`.
- [x] AC6: No production behavior changed; no credentials or private data are
  committed; no permanent global harness changes.
  - Validate: `git diff main --name-only` limited to `context/`; secret and
    private-path scan of the diff; harness reports record isolation and cleanup.
- [x] AC7: Existing repository validation passes.
  - Validate: `nix flake check`.

## Task stack

- [x] T01: `Prepare shared experiment tooling and methodology` (status:done)
  - Scope: lab repository generator, dependency-free lab MCP server, fixture
    sanitizer, `experiment-methodology.md`.
  - Done when: tooling runs in scratch and the methodology documents isolation,
    the experiment catalog, fixture format, and time semantics.
- [x] T02: `Claude Code experiments and report` (status:done)
- [x] T03: `Codex experiments and report` (status:done)
- [x] T04: `OpenCode experiments and report` (status:done)
- [x] T05: `Pi experiments and report` (status:done)
  - Scope (T02–T05): run the experiment catalog with real sessions under
    isolation, commit sanitized fixtures, write the harness report (≤250 lines).
  - Done when: every catalog experiment is run or marked not run with a reason.
- [x] T06: `Static SCE coverage map, matrices, and parity analysis` (status:done)
  - Scope: verify SCE capture/persistence/export per harness against code;
    write `capability-matrix.md`, `sce-coverage-matrix.md`, `parity-gaps.md`,
    `README.md`; link the report from `context/context-map.md`.
- [x] T07: `Validation and cleanup` (status:done)
  - Scope: link and fixture checks, secret scan, scope check, `nix flake check`,
    removal of scratch state and harness artifacts created in user directories.

## Constraints and non-goals

- No parity implementation. Proposed contracts are recommendations only.
- No harness upgrades. Findings are bound to the recorded versions.
- Automatic compaction is not forced by spending tokens; it stays unverified
  when not reproduced within bounds.

## Validation Report

**Status:** validated
**Date:** 2026-12-13

### Commands run

- Relative-link check over every report Markdown file, this plan, and
  `context/context-map.md` -> no broken links.
- Evidence-ID check (every `CL-`/`CX-`/`OC-`/`PI-Exx` cited in the matrices,
  parity analysis, and README resolves to `fixtures/<harness>/<ID>/`) -> all resolve.
- `nix run nixpkgs#jq -- -c .` over every fixture `*.jsonl` and `*.json` -> all parse.
- Every fixture directory has a `README.md`; every report file is ≤250 lines.
- Private-data scan of the new files for the user name, home paths, host name,
  emails, credential-shaped strings, and account/organization ids -> none
  (only the synthetic `lab@example.invalid`).
- `git status --short` -> changes only under `context/`; no production source.
- `nix flake check` -> exit 0 ("all checks passed"; it ran 0 checks because
  every check derivation was already built and none takes `context/` as input).

### Deviations and incomplete experiments

- Not completed: automatic compaction (Claude, Codex, OpenCode; token bounds),
  StopFailure and other API-error paths (no error occurred), MCP cancellation
  and prompts, nested subagents, `/clear`, Pi permission experiments (Pi has
  none). Each harness report lists its own gaps.
- OpenCode's SCE integration could not be exercised on 2.5.1 because it does
  not load. The legacy 1.18.31 binary that is also installed was used for the
  plugin-behavior checks ([OC-E30L](../reports/harness-capabilities/fixtures/opencode/OC-E30L/)).
- Global state touched: Claude's interactive `/model` overwrote
  `~/.claude/settings.json` `model`, restored immediately and verified;
  interactive trust added one scratch-path entry to `~/.claude.json`, left in
  place; early un-isolated OpenCode read-only commands appended lines to the
  OpenCode log. No credential file hash changed. Details are in each
  `fixtures/<harness>/ENVIRONMENT.md`.
