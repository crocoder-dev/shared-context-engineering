# Plan: claude-sce-owned-telemetry

## Change summary

SCE stops configuring Claude Code's native OpenTelemetry export. The SCE CLI collects Claude observations from the hooks it already receives and exports them as OTLP log records through the existing pinned, bearer-authenticated managed logs exporter.

The architectural rule is: **the CLI collects observations, the backend interprets them, and the warehouse aggregates them.**

T01–T05 first built a client-side reconstruction: transcript accounting, a price table, spans and metrics, an authorization fingerprint, a legacy-settings preflight, stopped-process migration, and doctor repair. T06 replaced that with raw observation collection and deleted the legacy native integration outright. SCE is in beta, so backward compatibility, migration, and native telemetry parity are not requirements.

Current contract: [Claude telemetry collection](../cli/claude-telemetry.md). Backend work (unverified, separate from this repository): [Claude telemetry backend requirements](../cli/claude-telemetry-backend-requirements.md). Decision: [ADR 2026-11-29](../decisions/2026-11-29-claude-telemetry-sce-owned-export.md).

## Scope boundary

- Self-contained within this repository. No task modifies, tests, or deploys the backend, collector, or warehouse. No acceptance criterion depends on backend support.
- Production release coordination is separate.
- No automated test or validation run contacts `otel.crocoderlab.dev` or uses production credentials.

## Constraints and non-goals

- One Rust executable. Reuse the existing configuration, repository-identity, credential, and managed-export services. No new transport, endpoint, service, daemon, queue, database, or consent system.
- Static dispatch, concrete types, typed errors, and no `anyhow` in the module. No code comments except meaningful rustdoc.
- Non-goals: pricing, cost, aggregation, deduplication, turn, tool, or subagent reconstruction, traces, metrics, active time, native parity, legacy migration, and exporting conversation content.

## Acceptance criteria

`/validate` runs these checks. Every check runs inside this repository.

- [ ] AC1: Authorized hooks export one lifecycle record and one usage record per new transcript record with usage. Every record carries `session.id`, `sce.repository.id`, and `sce.observation.id`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::authorized`.
- [ ] AC2: Unauthorized hooks (gate failure or a different binding) export nothing, discard collection state, and never export records from before authorization.
  - Validate: `... claude_telemetry::tests::unauthorized` and `... claude_telemetry::tests::a_different_repository`.
- [ ] AC3: No prompt, response, tool input or output, path, or credential reaches a request body or the state file. State is `0600` in a `0700` directory.
  - Validate: `... claude_telemetry::tests::sensitive_content`.
- [ ] AC4: Token fields keep raw semantics (missing versus zero, cache split, iterations, per-record identity), and partial or malformed records are handled.
  - Validate: `... claude_telemetry::tests::token_fields` and `... claude_telemetry::tests::partial_and_malformed`.
- [ ] AC5: Replaying the eight real Claude sessions with hook-time transcript lengths exports every usage record exactly once, including late flushes and both parallel subagents. The reference backend reduction equals the native token totals.
  - Validate: `... claude_telemetry::tests::real_sessions`.
- [ ] AC6: Rejected or stalled exports keep checkpoints, and the next hook retransmits the same identities. Concurrent hooks keep state valid and lose no records. A held lock still exports the lifecycle record.
  - Validate: `... claude_telemetry::tests::failed_or_partially_accepted`, `... claude_telemetry::tests::concurrent`, `... claude_telemetry::tests::a_held_lock`.
- [ ] AC7: Mutation-scope outputs and seam effects are identical with telemetry off, exporting, unauthorized, rejected, and unreachable.
  - Validate: `... claude_mutation_scope::lifecycle::tests::hook_outputs_and_seam_effects`.
- [ ] AC8: No legacy integration remains. `grep -rn 'telemetry-headers\|otelHeadersHelper\|SCE_CLAUDE_TELEMETRY_HOOK' cli/src config` returns nothing. Generated assets match their sources, and `SubagentStart` is registered on the mutation-scope command.
  - Validate: the grep; `nix run .#pkl-check-generated`.

### Full validation

- `nix flake check`
- `nix run .#pkl-check-generated`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`

## Task context synchronization lifecycle

- **Task context synchronization:** every task carries `pending | synced | blocked`. A completed task must be `synced` before another task can start or the plan can finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition** beside the status. Never infer `synced` from conversation history; write every lifecycle transition to the plan file.

## Task stack

- [x] T01–T05: `Client-side reconstruction and native cutover` (status:superseded)
  - Built transcript accounting, pricing, spans and metrics, gate and fingerprint, a legacy preflight, setup and doctor migration, and recorded real-session evidence with Claude 2.1.329. T06 superseded all of it except the scrubbed real-session fixtures in `cli/src/services/hooks/claude_telemetry/fixtures/real/`, which remain as the evidence base.
  - Context synchronization: synced

- [x] T06: `Simplify to raw observation collection` (status:done)
  - Task ID: T06
  - Completed: 2026-11-29
  - Result:
    - Deleted the legacy native integration: `setup/claude_telemetry.rs`, `setup/claude_telemetry_migration.rs`, `doctor/legacy_claude_telemetry.rs`, the Claude telemetry merge code in `setup/config_merge.rs`, the setup migration report, the doctor readiness row and fix, the `SCE_CLAUDE_TELEMETRY_HOOK` activation marker, and the leftover `telemetry-headers` parser test.
    - Deleted the reconstruction modules: `pricing`, `observe`, `otlp`, `preflight`, `production`, `sender`, `gate`, `state`, `usage`, and their test-only modules (`accounting`, `attribution`, `cutover`, `fail_open`, `gating`, `hook_support`, `metrics`, `parity`, `privacy`, `real_process_shim`, `spans`, `test_support`), plus the cutover fixtures and the pricing- and aggregation-only synthetic fixtures.
    - The module is now `hook`, `transcript`, `checkpoint`, `export`, `error`, and one `tests` module. Export goes through the new `trace_export::pinned_log_exporter`, which the CLI's own log bridge now shares.
    - `opentelemetry-proto` and `prost` moved from dependencies to dev-dependencies, where they decode requests in tests only.
  - Verify outcomes: full `cargo test` passed (915). `clippy --all-targets -D warnings` and `cargo fmt` are clean. `nix run .#pkl-check-generated` and `nix flake check` passed. `flake.nix` now includes `claude_telemetry/fixtures` in the test source fileset. The legacy grep matches nothing in `cli/src` or `config`.
  - Deviations and assumptions:
    - No real Claude session against a local receiver was run in this task. Late-write handling was validated by replaying the recorded T04 hook-time transcript lengths.
    - Backend ingestion of the log records is not verified.
  - Context synchronization: synced

- [x] T07: `Correctness and simplification pass` (status:done)
  - Task ID: T07
  - Completed: 2026-11-29
  - Result:
    - Locking: the lock file is never unlinked. Load, save, invalidation, and removal all run under it. Unauthorized hooks write an `invalidated` tombstone under the lock, and authorized hooks whose authorization started before the tombstone collect nothing.
    - Identity: transcript observation ids are UUIDv8 digests of the trusted binding, session, source, record uuid or offset, and sanitized attributes.
    - Correlation: added `parent_uuid`, `stop_reason`, `tool_uses` (id, name, Skill `skill`), lifecycle `skill.name`, and the `claude_code.user_record` event (prompt id, uuids, meta flag, tool result ids).
    - Draining runs only on `UserPromptSubmit`, `Stop`, `StopFailure`, `SubagentStop`, and `SessionEnd`. Tool and `SubagentStart` hooks only track subagents.
    - Budgets per invocation: 8 MiB read across sources, 512 records, 1 MiB exact protobuf request. Export posts the protobuf request directly and treats OTLP partial success as failure. `trace_export::pinned_log_exporter` and `PinnedExporterError` were removed. `opentelemetry-proto` and `prost` are runtime dependencies again (already in the lock through `opentelemetry-otlp`).
    - Cursors carry a fingerprint of the 64 bytes before the offset to detect replaced or rewritten transcripts. Baselines start after the last complete record. Oversized unterminated lines cannot stall a source.
    - Field-specific validators (UUID, token, name) replace the generic identifier filter.
    - Removed all ordinary and doc comments from touched Rust files, except the fixture license attribution.
    - Backend findings and the rollout dependency are recorded in the backend requirements file.
  - Verify outcomes: `cargo test` 921 passed. `clippy --all-targets -D warnings` and `cargo fmt --check` are clean. `nix run .#pkl-check-generated` and `nix flake check` (x86_64-linux) passed.
  - Deviations and assumptions:
    - No live Claude session was run against a local receiver, because the endpoint is pinned and authorization needs an enrolled credential.
    - The real fixtures carry no record uuids, so uuid-anchored identity is covered by synthetic records.
  - Context synchronization: synced

## Open questions

None for this repository. Backend ingestion and derivation are tracked in the backend requirements file.
