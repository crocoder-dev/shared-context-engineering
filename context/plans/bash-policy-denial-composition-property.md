# Plan: bash-policy-denial-composition-property

## Change summary

Add one Hegel property in the existing `cli/src/services/bash_policy.rs` test module. The property checks that a custom `git commit` denial survives composition with a harmless `echo` command. Existing example tests cover selected shell operators, but not generated arguments, separators, and command order together. This plan adds evidence without changing the evaluator.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the check that proves it. `/validate` runs these checks; no task in the stack performs final validation.

- [x] AC1: For generated harmless `echo` arguments, each of `;`, newline, `&&`, `||`, and `|` blocks `git commit` on either side with the custom policy ID.
  - Validate: Run the single Hegel property by its exact test name; inspect its assertion and generated case construction for all separators and both orders.
- [x] AC2: A failed case is reproducible and shrinks to a small command without executing any generated command.
  - Validate: Inspect the Hegel test attributes for `derandomize = true` and `database = None`, its bounded argument generator, and its failure message containing the evaluated command. Inspect that it calls only the policy evaluator.
- [x] AC3: A bypass leaves the property red and is reported as a counterexample rather than repaired in this plan.
  - Validate: Inspect the targeted test outcome and implementation report. If the test fails, confirm that no evaluator change was made and the smallest reported counterexample is preserved.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of which criterion they map to.

- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- T01 — Verify that `context/sce/bash-tool-policy-enforcement-contract.md` already states denial under shell composition. Record the new property coverage there only if it adds durable knowledge beyond that contract.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** One test in `cli/src/services/bash_policy.rs`; the SCE plan and its normal context synchronization.
- **Out of scope:** Production code, configuration, fixtures, literal-text false positives, and exemption locality.
- **Constraints:** Reuse the installed `hegeltest` dependency and local test helpers. Generate a harmless `echo` argument and choose among the five named separators and two orders. Evaluate command strings; never execute them. Run the new test alone during implementation. Leave a discovered bypass red and report its smallest counterexample.
- **Non-goal:** Repairing a policy-evaluator bypass or generalizing the property to shell forms not named here.

## Task stack

- [x] T01: `Add Hegel denial-under-composition property` (status:done)
  - Task ID: T01
  - Scope: In — one test in `cli/src/services/bash_policy.rs` with a test-only custom `["git", "commit"]` rule, a bounded harmless `echo` argument, five separators, and both command orders. Out — evaluator, config, fixtures, and other properties.
  - Dependencies: none
  - Done when: The property evaluates each generated command and asserts `Blocked` with the custom ID. It uses deterministic shrinking cases. The single targeted test is run; a bypass remains red and its smallest counterexample is reported.
  - Verify: `nix develop -c sh -c './scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::bash_policy::tests::denial_survives_shell_composition -- --exact --nocapture'` passed: 1 property test, 0 failures; other test binaries ran 0 tests. `git diff --check -- cli/src/services/bash_policy.rs` passed. Diff inspection showed only one test and its import in `bash_policy.rs`; no evaluator, config, or fixture changes.
  - Completed: 2026-12-30
  - Files changed: `cli/src/services/bash_policy.rs`; `context/plans/bash-policy-denial-composition-property.md` (task record)
  - Result: A deterministic Hegel property evaluates a custom `git commit` denial across generated harmless `echo` arguments, five separators, and both command orders. No bypass was found in the targeted run.
  - Context impact: Local test coverage of the existing shell-composition denial contract; no production behavior, architecture, or shared terminology changed.
  - Context synchronization: synced

## Open questions

None. The existing example tests cover particular compositions; this bounded property extends their coverage without a new dependency or production surface.

## Validation Report

**Status:** validated
**Date:** 2026-12-30

### Commands run

- `nix run .#pkl-check-generated` -> exit 0 (ephemeral generation passed, 181 files)
- `nix flake check` -> exit 0 (all x86_64-linux checks passed; 0 needed rebuilding; incompatible systems omitted)
- `nix develop -c sh -c './scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::bash_policy::tests::denial_survives_shell_composition -- --exact --nocapture'` -> exit 0 (1 property test passed; other test binaries ran 0 tests)
- `git status --porcelain=v1 -uall; git diff --check; git diff --cached --check; git diff HEAD -- cli/src/services/bash_policy.rs; git diff HEAD -- nix/flatpak/cargo-sources.nix packaging/flatpak/cargo-sources.json | head -80` -> exit 0 (inspected the test-only implementation and reconciled Flatpak hash/inventory; no leftover debug artifact)

### Success-criteria verification

- [x] AC1: For generated harmless `echo` arguments, each of `;`, newline, `&&`, `||`, and `|` blocks `git commit` on either side with the custom policy ID. -> The targeted Hegel test passed; inspected its five-way separator choice, both command orders, and exact custom-ID assertion.
- [x] AC2: A failed case is reproducible and shrinks to a small command without executing any generated command. -> Inspected `derandomize = true`, `database = None`, bounded generator, command-bearing assertion, and evaluator-only call.
- [x] AC3: A bypass leaves the property red and is reported as a counterexample rather than repaired in this plan. -> No bypass occurred; the assertion would fail with the command on an unexpected policy result. Diff inspection found no evaluator change.

### Failed checks and follow-ups

- None.

### Residual risks

- `nix flake check` covered the local x86_64-linux system only; incompatible systems were omitted.
