# Plan: claude-telemetry-observation-enrichment

## Change summary

This plan adds raw observations to the SCE-owned Claude telemetry collector in `cli/src/services/hooks/claude_telemetry/`. The new observations cover session lifecycle, Claude version, API failures, permission metadata, model switches, effort, context compaction, turn duration, and pricing-related usage metadata. The plan also makes `SessionEnd` cleanup correct when the transcript path is missing, and it bounds the telemetry timeouts by measurement.

The architecture stays the same: the CLI collects raw observations, the backend interprets them, and the warehouse aggregates them. The plan reuses the existing transcript reader, authorization, session lock, checkpoint, observation identity, budgets, and OTLP/HTTP export. It does not restore native Claude OpenTelemetry. It adds no dependency, persistent state, exporter, queue, retry, background work, pricing, or aggregation.

The baseline is PR #365 (`a4db3f3c`).

## Acceptance criteria

`/validate` runs these checks. No task performs final validation.

- [ ] AC1: An authorized `SessionStart` exports a `claude_code.hook` record with `source` and the model when present, and it creates the collection baseline. A repeated `SessionStart` keeps a valid checkpoint and its pending observations. `SessionEnd` exports `reason` and removes the checkpoint under the session lock, also when the transcript path is missing. Transcript observations carry a valid record `version` and omit an invalid or missing one. `StopFailure` carries `error`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::session_lifecycle`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::claude_version`; `rg -n 'Command::new\("claude"\)' cli/src/services/hooks/claude_telemetry` returns no match.
- [ ] AC2: Lifecycle records carry `permission_mode`, `prompt_id`, and `effort.level` when present. `PermissionDenied` records carry only allowlisted metadata. User records carry `permissionDecision.decision`, `.source`, `.reasonType`, and `toolDenialKind` when present. No `PermissionRequest` hook is registered.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::permission`; `rg -n PermissionRequest config/pkl/renderers/claude-content.pkl .claude/settings.json` returns no match.
- [ ] AC3: `PostModelSwitch` records carry the previous, new, and requested models and the switch `source`. Model usage records keep `message.model` as the served model and add `requestedModel` and `effort`. Every model attribute accepts at most one `/` and rejects ARNs.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::model_switch`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::export`
- [ ] AC4: `PreCompact` and `PostCompact` records carry `trigger`. A `compact_boundary` transcript record exports as `claude_code.compaction`. A `turn_duration` transcript record exports as `claude_code.turn_duration` with `durationMs` and `messageCount`. Compaction does not reset the baseline, duplicate exported observations, or drop pending observations.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::compaction`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::turn_duration`
- [ ] AC5: Model usage records carry the verified usage metadata, and `SessionStart` and `PostModelSwitch` carry the documented context metadata, when present. A missing value stays absent and never becomes zero or false. Production code has no price table, cost estimate, currency, or aggregation.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::pricing_metadata`; `rg -n -i 'usd|price|pricing|cost' cli/src/services/hooks/claude_telemetry --glob '!tests.rs' --glob '!fixtures/**'` returns no match.
- [ ] AC6: Exported request bodies and the checkpoint contain no prohibited field and no sentinel content placed in a prohibited source field. Fixtures contain no prohibited field. Legitimate metadata such as `promptId` passes.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::privacy`
- [ ] AC7: The new registrations (`SessionStart`, `PostModelSwitch`, `PreCompact`, and `PostCompact` on `sce hooks claude-mutation-scope`) exit 0 with empty stdout in every telemetry outcome. Mutation-scope outputs, seam effects, and `claude-model-state` behavior are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_mutation_scope`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`
- [ ] AC8: The lock timeout plus the export timeout fits within the `SessionEnd` hook timeout, and the chosen values and their measurements are recorded. Observation identity, retransmission, read, record, and request budgets, and endpoint pinning are unchanged. No automated test contacts the production collector.
  - Validate: inspect the T04 `Result` field; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry`; `rg -n 'otel.crocoderlab.dev' cli/src/services/hooks/claude_telemetry/tests.rs` returns no match.

### Full validation

- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- `context/cli/claude-telemetry.md` describes every observed event and every new attribute with its source, evidence level, type, units, and missing-value behavior. It also lists the timeouts, the identity caveat, and the known limitations.
- `context/cli/claude-telemetry-backend-requirements.md` states the backend interpretation and deduplication rules for every new event and attribute.
- `context/cli/claude-mutation-scope-integration.md` states that the adapter returns empty output for `PostModelSwitch`, `PreCompact`, and `PostCompact`, and only runs telemetry for them.
- `context/context-map.md` keeps an accurate one-line description of each changed file.

## Task context synchronization lifecycle

Every plan keeps this field. It is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history. Write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/hooks/claude_telemetry/` (`hook.rs`, `transcript.rs`, `export.rs`, `checkpoint.rs`, `error.rs`, `tests.rs`, `fixtures/`), no-op arms in `cli/src/services/hooks/claude_mutation_scope/events.rs` and `lifecycle.rs` and their tests, `config/pkl/renderers/claude-content.pkl`, the generated `.claude/settings.json`, and the files listed under `Context sync`.
- **Out of scope:** backend, collector, loader, and warehouse implementation. Native Claude OpenTelemetry. `claude_model_state.rs`, `claude_model_resolver.rs`, and mutation attribution. Legacy checkpoint migration. A `PermissionRequest` registration.
- **Constraints:**
  - No new dependency, persistent state, exporter, queue, retry, background worker, asynchronous export, or generic harness abstraction. Do not increase Claude's hook timeout.
  - Static dispatch, concrete types, typed errors, and no `anyhow` in `claude_telemetry`. No new Rust comments.
  - Every new attribute key is a compile-time constant. Every value comes from explicit field extraction with a bounded validator. No generic payload serialization.
  - Enumerated Claude values are exported verbatim through `token_field`. The CLI does not map, derive, aggregate, or reconstruct them. The backend owns interpretation.
  - Never export prompt or assistant content, reasoning text, tool inputs or outputs (except the existing Skill name), shell commands, paths, session titles, credentials, raw error text (`error_details`, `last_assistant_message`), permission explanations or suggestions (`PermissionDenied` `reason`), compaction instructions or summaries, `estimated_cache_write_usd`, or `pricing`.
  - New registrations exit 0 with empty stdout. They emit no permission decision, `additionalContext`, compaction instruction, `decision: "block"`, or `retry`, and they do not set `onFailure`.
  - Automated tests use the existing fixtures and loopback OTLP receiver. Production authorization and endpoint pinning are never weakened for validation.

## Assumptions

- **Evidence hierarchy.** Each field follows exactly one rule, and no task waits on a real capture:
  - *Verified transcript field:* implement and test with scrubbed fixtures.
  - *Documented hook field:* implement with synthetic fixtures. T04 checks it against one real capture where practical.
  - *Undocumented and unverified field:* omit it and record the limitation.
  - A rare condition that cannot be safely reproduced (API failure, permission denial, model switch, or cache state) is covered by synthetic fixtures only.
- "Documented" means the hooks reference at `https://code.claude.com/docs/en/hooks` (read 2026-11-30). "Verified" means observed in local Claude Code 2.1.309 transcripts (key names and enumerated values only).
- **Verified transcript fields:** the record `version`, assistant `requestedModel` and `effort`, and assistant `message.usage` `service_tier`, `speed`, `inference_geo`, `server_tool_use.web_search_requests`, `server_tool_use.web_fetch_requests`, `output_tokens_details.thinking_tokens`, and each `iterations[].cache_creation`. Also user `permissionDecision.decision`, `.source`, `.reasonType`, and `toolDenialKind`. Also `system` records with `subtype = compact_boundary` (`compactMetadata.trigger`, `.preTokens`, `.durationMs`; appended, not truncated) and with `subtype = turn_duration` (`durationMs`, `messageCount`).
- **Documented hook fields:** `SessionStart.source`, `model` (sometimes omitted), and, on `resume` or `fork`, `seconds_since_last_response`, `context_tokens`, and `prompt_cache_likely_expired`. Also `SessionEnd.reason`, `StopFailure.error`, `permission_mode`, `prompt_id`, and `effort.level` (not on every event). Also `PermissionDenied` `tool_name` and `tool_use_id`, `PreCompact.trigger`, and `PostCompact.trigger`. Also `PostModelSwitch` `from_model`, `to_model`, `requested_model` (nullable), `source`, `context_tokens`, and `prompt_cache_warm`.
- **Omitted:** `cache_ttl` (type and units undocumented), `fallback_credit` (meaning undocumented), provider identity (no reliable source), and Claude version on lifecycle records (absent from hook payloads).
- `PermissionDenied` fires only on auto-mode classifier denials. Permission requests that end without a recorded decision cannot be counted reliably. User decisions come from the transcript `permissionDecision` fields.
- `turn_duration.durationMs` is not active time. The backend owns its interpretation.
- `sce hooks claude-mutation-scope` exits 3 for an unknown `hook_event_name`, so each new registration needs an explicit no-op arm. The existing `SessionStart` arm already returns empty output.
- `SessionStart` telemetry uses a second `claude-mutation-scope` registration beside the unchanged `claude-model-state` registration.
- `SessionEnd` has a default hook timeout of 1.5 s. The current budgets allow 1 s for the lock (`checkpoint.rs` `LOCK_TIMEOUT`) and 3 s for export (`export.rs` `EXPORT_BUDGET`).
- At `a4db3f3c`, `hook.rs` returns before it removes the checkpoint when `SessionEnd` has no transcript path, so the state file is left behind.
- **Observation identity.** The algorithm is unchanged. Attributes are hashed into the id, so a transcript record re-exported by a newer CLI version gets a different id. This affects model usage, user records, compaction, and turn duration observations. Re-export across versions happens only when a newer CLI drains records that an older CLI did not commit to the checkpoint. The backend can dedupe model usage by message id, and other transcript observations by session id plus record `uuid`. Records without a stable key can be counted twice across an upgrade, and the backend must tolerate this. There is no migration, version negotiation, or client-side state for this case.
- A task may rename a test group inside `claude_telemetry::tests` if it updates the matching `Validate` line in the same change.

## Task stack

- [ ] T01: `Session lifecycle, Claude version, API failures, and SessionEnd correctness` (status:todo)
  - Task ID: T01
  - Scope: In — Register `sce hooks claude-mutation-scope` on `SessionStart` in `claude-content.pkl` and regenerate `.claude/settings.json`. Observe `SessionStart` as a baseline event. If no valid checkpoint exists, it creates the baseline (`not_before` = now, main cursor = `end_cursor(transcript_path)`). If one exists, it keeps it. It never reads transcript records. Export `claude_code.session.source` and `claude_code.model` on `SessionStart`, `claude_code.session.end_reason` on `SessionEnd`, and `claude_code.error.type` on `StopFailure`. Add `claude_code.version` to transcript observations through a new `version_field` (1–64 bytes, a leading ASCII digit, then ASCII alphanumerics, `.`, `-`, or `+`). After authorization and binding validation, `SessionEnd` removes the checkpoint under the held lock in every path, including when the transcript path is missing. Add `session_lifecycle` and `claude_version` test groups and `privacy` sentinels for `error_details` and `last_assistant_message`. Out — Version on lifecycle records, `claude --version`, `permission_mode`, session context metadata, and timeout values.
  - Dependencies: none
  - Done when: A fresh session (with a missing transcript), a resumed transcript, and a forked transcript export only records written after `SessionStart`. A repeated `SessionStart` leaves the checkpoint byte-identical. An unauthorized `SessionStart` creates no files. `SessionEnd` without a prompt drains from the baseline and removes the state file. `SessionEnd` without a transcript path removes the state file (regression test). Version is present, missing, or rejected as specified.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_mutation_scope`; `nix run .#pkl-check-generated`
  - Context synchronization: pending. Update `context/cli/claude-telemetry.md` (observed events, baseline and `SessionEnd` cleanup semantics, new attributes, and the version source).

- [ ] T02: `Permission metadata, model switching, and effort` (status:todo)
  - Task ID: T02
  - Scope: In — On lifecycle records, export `claude_code.permission_mode`, `claude_code.prompt.id`, and `claude_code.effort.level` when present. Observe the already registered `PermissionDenied` as lifecycle-only, with only `claude_code.tool.name`, `claude_code.tool.use_id`, `claude_code.agent.id`, `claude_code.agent.type`, `claude_code.permission_mode`, and `claude_code.prompt.id`. On user records, export `claude_code.permission.decision`, `.source`, `.reason_type`, and `claude_code.tool.denial_kind`. Register `sce hooks claude-mutation-scope` on `PostModelSwitch`, add parse and dispatcher arms that return empty output, and export `claude_code.model_switch.from_model`, `.to_model`, `.requested_model`, and `.source`. On model usage, export `claude_code.requested_model` and `claude_code.effort`, and keep `claude_code.model` from `message.model`. Add `model_field` (the `name_field` alphabet plus at most one `/`, non-empty segments, at most 200 bytes, `arn:` prefix rejected case-insensitively). Apply it to every model attribute and to nothing else. Add `privacy` sentinels for the `PermissionDenied` `reason`, `permission_suggestions`, and `tool_input`. Out — A `PermissionRequest` registration, `permissionDecision.reasonCode`, `ruleSource`, `grantScope`, `mcp_server`, `PostModelSwitch` context metadata, and changes to `handle_tool_terminal` or `claude_model_state.rs`.
  - Dependencies: T01
  - Done when: Permission records contain only allowlisted attributes, and a missing `tool_use_id` is omitted. `PermissionDenied` mutation-scope behavior is unchanged. Switch records carry the verbatim `source`, and a null `requested_model` is omitted. `model_field` accepts `anthropic/claude-sonnet-4-5` and `us.anthropic.claude-sonnet-4-5-20250929-v1:0`, and rejects ARNs, `a/b/c`, a leading or trailing `/`, whitespace, and quotes. Existing `claude_code.model` values and the `claude-model-state` output are unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_mutation_scope`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_state`; `nix run .#pkl-check-generated`
  - Context synchronization: pending. Update `context/cli/claude-telemetry.md` (attributes, `model_field`, served versus requested model, and the limit on permission request counting) and `context/cli/claude-mutation-scope-integration.md` (`PostModelSwitch` no-op arm).

- [ ] T03: `Compaction, turn duration, pricing-related metadata, and session context metadata` (status:todo)
  - Task ID: T03
  - Scope: In — Register `sce hooks claude-mutation-scope` on `PreCompact` and `PostCompact`, add parse and dispatcher arms that return empty output, and export `claude_code.compaction.trigger` on both. `PreCompact` is lifecycle-only, and `PostCompact` drains. In `transcript.rs`, export `compact_boundary` as `claude_code.compaction` (`trigger`, `pre_tokens`, and `duration_ms`). Export `turn_duration` as `claude_code.turn_duration` (`claude_code.turn.duration_ms` and `claude_code.turn.message_count`). Both observations carry the existing record identity, correlation, timestamp, version, and source attributes, and both use the existing `not_before` filter and budgets. On model usage, export `claude_code.usage.service_tier`, `.speed`, `.inference_geo`, `.server_tool_use.web_search_requests`, `.server_tool_use.web_fetch_requests`, and `.output_tokens_details.thinking_tokens`, and add `ephemeral_5m_input_tokens` and `ephemeral_1h_input_tokens` to each iteration. On `SessionStart`, export `claude_code.session.seconds_since_last_response`, `claude_code.context.tokens`, and `claude_code.prompt_cache.likely_expired`. On `PostModelSwitch`, export `claude_code.context.tokens` and `claude_code.prompt_cache.warm`. Add scrubbed fixtures from the verified record shapes. Add `privacy` sentinels for `custom_instructions`, `compact_summary`, and compaction `content`. Out — `cache_ttl`, `fallback_credit`, `estimated_cache_write_usd`, `pricing`, `cost-state` records, preserved segments, active-time derivation, client-side duration or cost calculation, and any checkpoint reset on compaction.
  - Dependencies: T01, T02
  - Done when: Manual and automatic triggers are distinguishable. `PostCompact` exports pending usage and the boundary observation exactly once across repeated drains. An appended transcript keeps its cursors. A truncated transcript restarts at offset 0 under `not_before`. Turn duration values are exported raw. In every new field, a missing value stays absent, a zero stays zero, and a wrong type is omitted. Existing token and cache attributes are unchanged for every fixture.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_mutation_scope`; `nix run .#pkl-check-generated`; `rg -n -i 'usd|price|pricing|cost' cli/src/services/hooks/claude_telemetry --glob '!tests.rs' --glob '!fixtures/**'`
  - Context synchronization: pending. Update `context/cli/claude-telemetry.md` (compaction events and cursor semantics, the two new observations, usage and context attributes with units, the statement that turn duration is not active time, and the limitations) and `context/cli/claude-mutation-scope-integration.md` (compaction no-op arms).

- [ ] T04: `Cross-event regressions, timeout and overhead measurement, real-session evidence, and backend rules` (status:todo)
  - Task ID: T04
  - Scope: In — Add the cross-event regressions: concurrent `SessionStart`, `PreCompact`, `PostCompact`, and drain hooks on one session; malformed types for every new field; unauthorized sessions for every new event; retransmission identity; and the existing budgets with the larger observations. Make `privacy` the single privacy check. It replaces the substring scans with explicit prohibited-field checks on request bodies, the checkpoint, and every fixture (absent, or holding the scrub placeholder), plus the sentinel tests that T01–T03 added. Then measure the telemetry path with the earlier overhead methodology (release build, in-process `run_claude_mutation_scope_observed`, stubbed authorization, seam, and model resolver, two runs per version) at `a4db3f3c` and at the plan head. Use the loopback receiver in responsive, rejected, unreachable, and stalled modes, and measure lock hold times under concurrent hooks. Only with the user's explicit authorization at execution time, also measure against a real receiver with TLS and real credential resolution. Choose the simplest `LOCK_TIMEOUT` and `EXPORT_BUDGET` values that fit within the `SessionEnd` timeout with margin and that the measurements support. 100 ms and 1000 ms are candidates. Where practical and authorized, run one isolated real session (`env -i`, scratchpad `--settings`, a key-only recorder, no production telemetry) to check the documented hook fields. Add a scrubbed fixture only for a new shape, and fix or omit any field that the capture contradicts. Rewrite `context/cli/claude-telemetry-backend-requirements.md`. Out — A committed measurement harness, other production changes except fixes for defects that the regressions expose (recorded in `Result`), and any weakening of authorization or endpoint pinning.
  - Dependencies: T01, T02, T03
  - Done when: All regressions pass, and the privacy test accepts `promptId`. `Result` records the timeout medians and tail latencies per scenario, the chosen values, and whether the real-receiver measurement and real-session check ran. Lock plus export fits within the `SessionEnd` timeout. The backend requirements cover each new attribute. They state that turn duration is not active time, that permission requests without decisions are not countable, how to derive compaction frequency and duration, that the session version is the earliest transcript `version`, that `speed` and `service_tier` are raw transcript values, that `thinking_tokens` is not added to `output_tokens` unverified, the per-observation deduplication keys and the cross-version id caveat, and that a final drain can still be lost.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_mutation_scope`; `rg -n 'otel.crocoderlab.dev' cli/src/services/hooks/claude_telemetry/tests.rs` returns no match.
  - Context synchronization: pending. Update `context/cli/claude-telemetry-backend-requirements.md`, the timeouts and test evidence in `context/cli/claude-telemetry.md`, and the `context/context-map.md` entries.

## Open questions

- The real-receiver measurement and the real-session check in T04 each need the user's explicit authorization when T04 runs. Without it, T04 chooses the timeouts from loopback measurements and records the gap.
