# Harness capabilities and parity evidence

Real-runtime evidence of what the four harnesses SCE integrates actually expose,
what SCE currently captures from each, and what a parity contract can promise.
It is research only: no production behavior depends on it.

| Harness | Version tested | SCE evidence pin | SCE integration on the tested version |
|---|---|---|---|
| Claude Code | 2.1.346 | 2.1.337 | loads and persists ([report](claude.md)) |
| Codex | codex-cli 0.177.4 | 0.153.4 | loads after hook trust; no observations ([report](codex.md)) |
| OpenCode | 2.5.1 (`@opencode/cli`) | 1.15.4 (`opencode-ai`) | **did not load**, silently; loads and persists since the 2.x port in `1658d8d2` ([OC-E30P](fixtures/opencode/OC-E30P/)); execution observations verified on 2.6.7 ([OC-E39](fixtures/opencode/OC-E39/)) ([report](opencode.md#8a-sce-coverage-after-the-2x-port-commit-1658d8d2)) |
| Pi | 1.10.0 | 0.80.6 | loads only in trusted projects; no observations ([report](pi.md)) |

Experiments E01–E30 ran on 2026-12-13 against SCE `0.4.0-pre-alpha-v18`
(commit `49ca7816`), on Linux 6.18.37 (NixOS). E31–E36 (turn and request
semantics) ran on 2026-12-15 on the same harness versions against SCE
`0.4.0-pre-alpha-v19` ([execution-contract-validation.md](execution-contract-validation.md)).

## Contents

- [experiment-methodology.md](experiment-methodology.md): isolation, lab
  repository, experiment catalog E01–E36, fixture format, time semantics.
- [execution-contract-validation.md](execution-contract-validation.md): turn
  and request identity, request-to-turn attribution, token accounting,
  auxiliary consumption, OpenCode exit durability, and the minimal execution
  contract the evidence supports (E31–E36).
- [claude.md](claude.md), [codex.md](codex.md), [opencode.md](opencode.md),
  [pi.md](pi.md): per-harness environment, interfaces, event inventory,
  experiment results, identifier and usage semantics, limitations, SCE
  coverage, additional capture paths.
- [capability-matrix.md](capability-matrix.md): native capability per harness,
  plus the semantic differences behind equal statuses.
- [sce-coverage-matrix.md](sce-coverage-matrix.md): SCE capture, persistence,
  and export per harness.
- [parity-gaps.md](parity-gaps.md): common-core contract, conditional and
  unsupported capabilities, SCE parity on the common core, which Claude
  observation types generalize, and
  prioritized follow-up work.
- `fixtures/<harness>/<PREFIX>-Exx/`: sanitized real payloads (`events.jsonl`)
  with a `README.md` per experiment; `fixtures/<harness>/ENVIRONMENT.md`
  records exact versions, isolation, and global state touched.
- `tooling/`: lab repository generator, lab MCP server, sanitizer, and the
  per-harness capture hooks, plugins, and drivers.

## Classification

Native capability (what the harness exposes):

- `verified`: real runtime evidence demonstrates it.
- `conditional`: demonstrated only under specific modes, sources, providers,
  or configurations.
- `documented-only`: docs, types, or binary strings claim it; not observed.
- `unavailable`: not exposed through the investigated supported interfaces.
- `unknown`: insufficient evidence.

SCE integration (classified separately for local capture, local persistence,
and remote export):

- `complete`, `partial`, `missing` (the native capability exists but SCE does
  not use it), `not-applicable`, `unknown`.

No harness gets an aggregate score: a missing attribution capability cannot be
averaged against unrelated features.

## Key findings

1. **Version drift is the largest risk.** All four pins lag the installed
   versions. Claude and Codex drift is additive. OpenCode 2.x changed its
   plugin API, tool names, and event vocabulary, and SCE's three plugins are
   rejected at load with only a WARN log line ([OC-E30](fixtures/opencode/OC-E30/)).
   Fixed by the 2.x port in `1658d8d2`, verified by the E30 rerun
   [OC-E30P](fixtures/opencode/OC-E30P/). OpenCode 1.x is no longer
   supported. The `--standalone` loss of the final assistant text is fixed by
   synchronous bus-event persistence ([OC-E37](fixtures/opencode/OC-E37/):
   20/20 runs, 0 records missing).
2. **Inactive integrations look healthy.** OpenCode load failures, untrusted Pi
   projects, and untrusted Codex hooks all disable SCE silently, including the
   Bash policy. `sce doctor` reports ready for OpenCode and Pi. The port did
   not change this: doctor still cannot see whether an OpenCode plugin loaded.
3. **A real common core exists:** session id, prompt and turn-end events,
   pre/post tool events with stable ids, shell blocking, edit boundaries,
   per-invocation model id and usage with dedup keys, manual compaction, and
   MCP identity ([parity-gaps.md §1](parity-gaps.md#1-common-core-all-four-harnesses-verified)).
4. **Observations were Claude-only in the E30 runs.** Codex, OpenCode, and Pi expose
   per-invocation usage and lifecycle events natively, but SCE wrote no
   `agent_observations` rows for them. SCE now writes execution
   observations for all three ([coverage](sce-coverage-matrix.md#coverage-by-data-family)).
   After the OpenCode port, all four
   harnesses have parity on conversation and attribution data, but only
   Claude has telemetry parity ([parity-gaps.md §1a](parity-gaps.md#1a-sce-parity-on-the-common-core-after-the-opencode-port)).
5. **Terminal events are unreliable.** No harness reports SIGKILL. Pi reports
   nothing on SIGINT. Claude and Codex emit no terminal tool event for denied
   or invalid calls.
6. **Usage semantics differ.** Codex `input_tokens` includes cached input.
   Claude's per-message usage is final only in the transcript, while
   stream-json is provisional. Session totals are cumulative across resumes
   and forks (Claude) and include title-generation calls (OpenCode). Codex
   exec turn usage is thread-cumulative, not per turn, and Pi fork stats
   count copied history.
7. **Turns and requests need harness-native keys.** No harness carries one id
   from turn start through every request to turn end. Inputs can merge into a
   running turn (Claude, Pi). Codex separates request, attempt and response.
   Turn ends are missing on interrupts and failures. Claude compaction usage
   is not captured by SCE, and fork copies of interrupted Claude messages
   produce a second, zeroed usage row
   ([execution-contract-validation.md](execution-contract-validation.md)).

## Reproducing

Follow [experiment-methodology.md](experiment-methodology.md). Every run needs
configured harness credentials and spends model usage. Results are bound to
the versions above; rerun the catalog after any harness upgrade.
