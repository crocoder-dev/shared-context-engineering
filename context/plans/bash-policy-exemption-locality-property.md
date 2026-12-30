# Plan: bash-policy-exemption-locality-property

## Change summary

Add one Hegel property to the existing `cli/src/services/bash_policy.rs` tests. The `satisfied_by` wrapper for a custom `rg` policy must exempt only its own invocation, never an unwrapped sibling command in the same shell input. Existing `bash_policy_skips_policies_satisfied_by_the_wrapping_command` and `follows_static_cd_and_preserves_earliest_denial` cover individual examples; generated separators, arguments, and command order add coverage of exemption scope. Stack this work on PR #397, which supplies the Hegel dependency and initial property.

## Acceptance criteria

- [ ] AC1: A generated harmless `rg` argument and each separator (`;`, newline, `&&`, `||`, `|`) leave a sibling bare `rg` blocked by the custom policy ID in either order. The wrapped invocation alone remains allowed.
  - Validate: Run the targeted property by exact test name; inspect its generator and assertions.
- [ ] AC2: Failures reproduce and shrink to a command string, without executing generated commands.
  - Validate: Use `derandomize = true`, `database = None`, a bounded safe argument generator, and include the evaluated command in the failure message. Call the evaluator only.
- [ ] AC3: A bypass stays red and its smallest counterexample is reported; this plan does not change the evaluator.
  - Validate: Inspect the targeted test outcome and the diff.

## Constraints and non-goals

- **In scope:** One new test in `cli/src/services/bash_policy.rs`, reusing the existing test helpers and the Hegel dependency from #397.
- **Out of scope:** Production behavior, configuration, fixtures, wrapper parsing changes, literal-text false positives, and additional properties.
- **Risk:** An exemption leaking across sibling commands would allow a policy violation; the property is regression evidence, not a repair.

## Task stack

- [ ] T01: Add and run the exemption-locality property (status:pending)
  - Scope: Construct a custom `rg` rule satisfied by `nix shell nixpkgs#ripgrep`; generate a safe argument, five separators, and both command orders. Assert that the wrapped command alone is allowed and the combined command is blocked with the custom ID.
  - Dependencies: PR #397.
  - Verify: `nix develop -c sh -c './scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::bash_policy::tests::satisfying_wrapper_does_not_exempt_sibling_command -- --exact --nocapture'`; inspect the test diff and `git diff --check`.
  - Context synchronization: pending

## Validation

After T01, run `nix run .#pkl-check-generated` and `nix flake check`. Review `context/sce/bash-tool-policy-enforcement-contract.md` for any durable contract change; do not restate test-only coverage there.

## Planning evidence

A temporary single-test spike using the proposed generator and assertion passed (1 property test, 0 failures); it was removed before this plan-only change. The spike does not replace T01 validation.
