# Plan: security-tests

## Change summary

Preserve the three new regression tests in `cli/src/services/security.rs`. Expand focused redaction coverage and fix the leaks those tests expose. Verify that JSON-formatted logs do not persist a secret.

The existing tests in `security.rs` are uncommitted user work. Keep their intended assertions. Make the property test vary inputs that exercise byte-offset handling rather than only adding random ASCII after a fixed Unicode character.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the check that proves it. `/validate` runs these checks; no task in the stack performs final validation.

- [x] AC1: Sensitive values in assignments, standalone bearer headers, compact JSON, and pretty JSON are replaced without leaking the original value or corrupting unrelated text in those covered forms.
  - Validate: Run `nix flake check` and inspect the redaction assertions in `cli/src/services/security.rs` for each listed form.
- [x] AC2: Redaction handles an expanding Unicode lowercase mapping before a secret, escaped quotes inside JSON strings, and multiple secrets in one input.
  - Validate: Run `nix flake check` and inspect the named regression and property tests in `cli/src/services/security.rs` for these cases.
- [x] AC3: A JSON-formatted logger record containing a sensitive field does not write that field's raw value to disk.
  - Validate: Run `nix flake check` and inspect the JSON-log persistence assertion in `cli/src/services/observability.rs`.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of which criterion they map to.

- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- T01 — Verify or update `context/architecture.md` and `context/patterns.md` for the shared redaction behavior and security boundary.
- T02 — Verify or update `context/sce/cli-observability-contract.md` for JSON-log redaction and its regression coverage.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/security.rs` redaction logic and tests; `cli/src/services/observability.rs` JSON-log regression test; affected durable context.
- **Out of scope:** `ensure_directory_is_writable` behavior, permission-dependent filesystem tests, and bearer tokens embedded inside JSON string values. Bearer-in-JSON handling may corrupt JSON and needs a separate follow-up task.
- **Constraints:** Preserve the user's uncommitted tests and their intent. Use the existing `hegeltest` and `serde_json` dependencies. Keep the existing caller API and repository verification commands.
- **Non-goal:** Do not build a general-purpose JSON parser for arbitrary diagnostic text or promise redaction of every possible secret format.

## Assumptions

- The request refers to the security-test work discussed in this session, including fixes for the failures the new tests reveal.
- The directory write probe is a separate concern. This plan covers redaction and one caller-level regression.

## Task stack

- [x] T01: `Cover and fix shared text redaction` (status:done)
  - Task ID: T01
  - Scope: In — preserve the three uncommitted regressions; add a small baseline for supported formats, multiple secrets, and unchanged text; make the property test vary Unicode placement and safe generated content; fix byte-offset handling, escaped JSON quotes, and JSON key whitespace; redact the CLI-owned `access_token`, `refresh_token`, and `device_code` names. Out — directory probes, new redaction formats, and bearer tokens inside JSON strings.
  - Dependencies: none
  - Done when: All security redaction tests pass; no regression leaks the supplied secret; unrelated input remains unchanged.
  - Verify: `nix build .#checks.x86_64-linux.cli-tests --no-link` — passed; 1214 unit tests, 2 commit-hook tests, 11 lifecycle tests, and 1 plan-status test. `nix build .#checks.x86_64-linux.cli-fmt --no-link` and `nix build .#checks.x86_64-linux.cli-clippy --no-link` — passed.
  - Completed: 2026-12-30
  - Files changed: `cli/src/services/security.rs`
  - Result: The prior uncommitted offset and JSON regressions remain passing. The redactor now covers `access_token`, `refresh_token`, and `device_code` in JSON and assignments; a focused test verifies those keys and preserves `token_type`.
  - Context impact: Shared secret-redaction behavior now covers three CLI auth credential names across logging and diagnostic callers.
  - Context synchronization: synced

- [x] T02: `Verify JSON log redaction at the file boundary` (status:done)
  - Task ID: T02
  - Scope: In — add one `observability.rs` test with JSON log format, a secret-bearing field, and a persisted-file assertion. Out — logger routing or schema changes.
  - Dependencies: T01
  - Done when: The persisted JSON log record contains `[REDACTED]` and not the original secret.
  - Verify: `nix build .#checks.x86_64-linux.cli-tests --no-link` — passed; 1215 unit tests, 2 commit-hook tests, 11 lifecycle tests, and 1 plan-status test. `nix build .#checks.x86_64-linux.cli-fmt --no-link` — passed.
  - Completed: 2026-12-30
  - Files changed: `cli/src/services/observability.rs`
  - Result: A JSON-format logger regression checks that an escaped-quote auth field reaches disk as `[REDACTED]`, the raw secret is absent, and the persisted record remains valid JSON.
  - Context impact: No new logging behavior; the test verifies the existing JSON-log redaction boundary.
  - Context synchronization: synced

## Open questions

None. The existing regressions and current logging boundary make the outcome concrete.

## Validation Report

**Status:** validated  
**Date:** 2026-12-30

### Commands run

- `nix run .#pkl-check-generated` -> exit 0 (ephemeral generation passed: 181 files)
- `nix flake check` -> exit 0 (all checks passed on x86_64-linux)

### Success-criteria verification

- [x] AC1: Sensitive values in assignments, standalone bearer headers, compact JSON, and pretty JSON are replaced without leaking the original value or corrupting unrelated text in those covered forms. -> Inspected `redacts_supported_formats_without_changing_other_text`, `redacts_pretty_printed_json_values`, and `redacts_auth_credentials_without_changing_other_json_fields` in `cli/src/services/security.rs`; assertions cover redaction, unchanged status fields, and valid JSON.
- [x] AC2: Redaction handles an expanding Unicode lowercase mapping before a secret, escaped quotes inside JSON strings, and multiple secrets in one input. -> Inspected `unicode_before_assignment_does_not_shift_redaction`, `redacts_json_values_with_escaped_quotes`, and the two-secret case in `redacts_supported_formats_without_changing_other_text`; byte offsets, secret removal, and parsed JSON are asserted.
- [x] AC3: A JSON-formatted logger record containing a sensitive field does not write that field's raw value to disk. -> Inspected `json_log_redacts_auth_field_before_writing_to_disk` in `cli/src/services/observability.rs`; it reads the persisted line, excludes the raw secret, and parses the redacted field as JSON.

### Failed checks and follow-ups

- None.

### Residual risks

- Bearer tokens embedded inside JSON strings remain out of scope and may corrupt JSON.
- `nix flake check` omitted incompatible aarch64-darwin, aarch64-linux, and x86_64-darwin systems.
