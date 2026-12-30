# Plan: bearer-in-json-redaction

## Change summary

Close the residual risk in `context/plans/security-tests.md`: the shared text redactor currently consumes JSON string terminators after `Bearer <token>`, which can turn a JSON log record into invalid JSON. Redact bearer tokens inside JSON string values without changing unrelated content or the existing plain-text bearer behavior. Verify the fix at the persisted JSON-log boundary.

## Acceptance criteria

- [x] AC1: A bearer token in a JSON string value is replaced with `[REDACTED]`; the output parses as JSON, retains the same non-secret fields and surrounding string text, and does not contain the token. Cover string termination, punctuation, escaped quotes/backslashes, multiple tokens, and a sensitive-key value containing a bearer token.
  - Validate: Focused `cli/src/services/security.rs` tests compare parsed values and unchanged text outside replacements.
- [x] AC2: Existing standalone bearer headers, authorization assignments, and sensitive-key redaction continue to work without changing their public API.
  - Validate: Existing `security.rs` regressions and the focused CLI test check pass.
- [x] AC3: A JSON logger record with a bearer token in an ordinary message or non-sensitive field persists without the token and remains valid JSON.
  - Validate: A `cli/src/services/observability.rs` test reads the log file, parses the record, and checks its redacted and unaffected fields.

### Full validation

Repository-wide checks `/validate` runs after the last task:

- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- Verify or update `context/architecture.md` and `context/patterns.md` for the shared redaction boundary.
- Verify or update `context/sce/cli-observability-contract.md` for the JSON-log persistence guarantee.

## Task context synchronization lifecycle

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/security.rs` bearer redaction and tests, one persisted JSON-log regression in `cli/src/services/observability.rs`, and affected durable context.
- **Out of scope:** directory write probes, changing logger routing/schema, arbitrary secret discovery, and the unrelated architecture checks omitted for unsupported platforms in the previous plan.
- **Constraints:** Keep `redact_sensitive_text(&str) -> String` and its callers intact. Preserve byte-safe UTF-8 indexing, existing supported redaction forms, and JSON syntax including escaped string delimiters. Use existing test and JSON dependencies; do not reserialize otherwise-unrelated diagnostic text.
- **Non-goal:** Do not build a general-purpose JSON parser for mixed diagnostic input.

## Assumptions

- This follow-up addresses bearer tokens in JSON string **values**, including messages and non-sensitive fields, rather than redefining JSON object keys as secret-bearing fields.
- The surrounding JSON and text should be preserved byte-for-byte except for redacted token spans; existing plain-text delimiter behavior remains supported.

## Task stack

- [x] T01: `Redact bearer tokens inside JSON strings safely` (status:done)
  - Task ID: T01
  - Scope: In — focused bearer-in-JSON regressions, the smallest shared-redactor correction, a persisted JSON logger regression, and affected context synchronization. Out — new public API or unrelated formats.
  - Dependencies: none
  - Done when: AC1–AC3 are covered; valid JSON remains valid; the supplied tokens do not reach disk; existing redaction cases pass.
  - Verify: `nix build .#checks.x86_64-linux.cli-tests --no-link` — passed; `nix build .#checks.x86_64-linux.cli-fmt --no-link` — passed; `nix build .#checks.x86_64-linux.cli-clippy --no-link` — passed. `git diff --check` — passed.
  - Completed: 2026-12-30
  - Files changed: `cli/src/services/security.rs`, `cli/src/services/observability.rs`, `context/plans/bearer-in-json-redaction.md`
  - Result: Bearer scanning now stops before JSON string quotes and escape backslashes. Tests assert valid JSON, removal of multiple bearer tokens, preservation of adjacent text, and a valid persisted JSON log record without supplied tokens.
  - Context impact: Shared secret-redaction behavior now preserves JSON string structure for bearer tokens across diagnostics and persisted logs; architecture, security pattern, and observability context require verification or update.
  - Context synchronization: synced

## Open questions

None. The previous plan explicitly deferred this bearer-in-JSON case.

## Validation Report

**Status:** validated  
**Date:** 2026-12-30

### Commands run

- `nix run .#pkl-check-generated` -> exit 0 (ephemeral generation passed: 181 files)
- `nix flake check` -> exit 0 (all checks passed on x86_64-linux)
- `git diff --check` -> exit 0 (no whitespace errors)

### Success-criteria verification

- [x] AC1: A bearer token in a JSON string value is replaced with `[REDACTED]`; the output parses as JSON, retains the same non-secret fields and surrounding string text, and does not contain the token. Cover string termination, punctuation, escaped quotes/backslashes, multiple tokens, and a sensitive-key value containing a bearer token. -> Inspected `redacts_bearer_tokens_in_json_strings_without_changing_other_content` in `cli/src/services/security.rs`; four cases assert exact output, parseability, secret absence, and unchanged surrounding content.
- [x] AC2: Existing standalone bearer headers, authorization assignments, and sensitive-key redaction continue to work without changing their public API. -> `nix flake check` passed CLI tests; inspected `redacts_supported_formats_without_changing_other_text`, `redacts_auth_credentials_without_changing_other_json_fields`, and the unchanged `redact_sensitive_text` signature.
- [x] AC3: A JSON logger record with a bearer token in an ordinary message or non-sensitive field persists without the token and remains valid JSON. -> Inspected `json_log_redacts_bearer_in_message_and_ordinary_field_before_writing_to_disk` in `cli/src/services/observability.rs`; it reads the persisted line, excludes both tokens, parses JSON, and checks unchanged fields.

### Failed checks and follow-ups

- None.

### Residual risks

- `nix flake check` omitted incompatible aarch64-darwin, aarch64-linux, and x86_64-darwin systems.
