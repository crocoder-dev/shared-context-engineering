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

- [x] AC1: Authorized hooks export one lifecycle record and one usage record per new transcript record with usage. Every record carries `session.id`, `sce.repository.id`, and `sce.observation.id`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_telemetry::tests::authorized`.
- [x] AC2: Unauthorized hooks (gate failure or a different binding) export nothing, discard collection state, and never export records from before authorization. Every hook, lifecycle-only included, removes a checkpoint whose binding differs from its authorized binding. Authorization, invalidation, checkpoint transitions, and export are serialized under the session lock, so a denial racing the first checkpoint removes it, an older authorization cannot restore state after a denial, and a denial cannot interleave between an authorization and its lifecycle export.
  - Validate: `... claude_telemetry::tests::unauthorized`, `... claude_telemetry::tests::a_different_repository`, `... claude_telemetry::tests::a_denial_racing`, `... claude_telemetry::tests::authorization_is_serialized`, `... claude_telemetry::tests::a_denial_cannot_interleave`, and `... claude_telemetry::tests::a_lifecycle_hook_with_a_different_binding`.
- [x] AC3: No prompt, response, tool input or output, path, or credential reaches a request body or the state file. State is `0600` in a `0700` directory.
  - Validate: `... claude_telemetry::tests::sensitive_content`.
- [x] AC4: Token fields keep raw semantics (missing versus zero, cache split, iterations, per-record identity), and partial or malformed records are handled.
  - Validate: `... claude_telemetry::tests::token_fields` and `... claude_telemetry::tests::partial_and_malformed`.
- [x] AC5: Replaying the eight real Claude sessions with hook-time transcript lengths exports every usage record exactly once, including late flushes and both parallel subagents. The reference backend reduction equals the native token totals.
  - Validate: `... claude_telemetry::tests::real_sessions`.
- [x] AC6: Rejected or stalled exports keep checkpoints, and the next hook retransmits the same identities. Concurrent hooks keep state valid and lose no records. A hook that cannot get the session lock is dropped entirely, lifecycle record included (changed in T08: correctness over lifecycle delivery). An observation that cannot fit beside the lifecycle record is skipped and never blocks later observations.
  - Validate: `... claude_telemetry::tests::failed_or_partially_accepted`, `... claude_telemetry::tests::concurrent`, `... claude_telemetry::tests::a_held_lock`, `... claude_telemetry::tests::a_record_that_cannot_fit`.
- [x] AC7: Mutation-scope outputs and seam effects are identical with telemetry off, exporting, unauthorized, rejected, unreachable, and rebinding on every hook.
  - Validate: `... claude_mutation_scope::lifecycle::tests::telemetry_golden::hook_outputs_and_seam_effects`.
- [x] AC8: No legacy integration remains. `grep -rn 'telemetry-headers\|otelHeadersHelper\|SCE_CLAUDE_TELEMETRY_HOOK' cli/src config` returns nothing. Generated assets match their sources, and `SubagentStart` is registered on the mutation-scope command.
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

- [x] T08: `Lock-serialized authorization, budget skip fix, and overhead measurement` (status:done)
  - Task ID: T08
  - Completed: 2026-11-30
  - Result:
    - Authorization now runs under the session lock for every observed hook, followed by the load, save, or removal it governs. Invalidation removes the state file. The `invalidated` tombstone, its timestamp comparison, the 4 s invalidation lock timeout, and `TelemetryError::Invalidated` were deleted. This fixes a denial skipping a checkpoint being created concurrently (the old pre-lock `has_state` check), an older authorization acting after a denial, and lifecycle-only hooks exporting without synchronizing with invalidation.
    - While no lock file exists, a hook authorizes once without the lock. A denial returns without touching the disk unless a lock file appeared meanwhile. An approval creates the lock and authorizes again under it. Unconsented repositories still get no files, and only the first authorized hook of a session pays a second authorization.
    - Intentional behavior change: a hook that cannot get the lock within 1 s is dropped, lifecycle record included. AC6 was updated accordingly.
    - Transcript observations that cannot fit in a request holding only the lifecycle record are skipped. Observations that do not fit beside records already collected are deferred. Previously, an observation between the two limits blocked its cursor permanently.
    - Production code: +35 / -62 lines across `hook.rs`, `checkpoint.rs`, `transcript.rs`, and `error.rs`.
  - Verify outcomes: four new regression tests (`a_denial_racing`, `authorization_is_serialized`, `a_record_that_cannot_fit`, and the reworked `a_held_lock`) fail on the PR head `23415fb6` and pass after the fix. Full `cargo test` 923 + 3 passed. `clippy --all-targets -D warnings` and `cargo fmt --check` are clean. `nix run .#pkl-check-generated` and `nix flake check` (x86_64-linux) passed. The legacy grep matches nothing. `SubagentStart` is registered on `sce hooks claude-mutation-scope` in `config/pkl/renderers/claude-content.pkl`. The AC7 filter previously matched no test and now names the `telemetry_golden` module.
  - Overhead (release build, full `run_claude_mutation_scope_observed` in process, git repository resolution included; 50 iterations for fast scenarios, 5 for stalled ones). Extra median over telemetry off, PR head versus T08:
    - `PreToolUse`: responsive +0.23 / +0.26 ms, rejected +0.33 / +0.37 ms, unreachable (connection refused) +0.12 / +0.17 ms, stalled +3011 / +3011 ms.
    - `Stop` with 0, 100, and 500 pending records, responsive: +1.49 / +1.52, +1.98 / +2.03, +4.06 / +4.05 ms. Rejected and unreachable are within 0.5 ms of responsive. Stalled is +3012 ms in both.
    - 8 concurrent hooks against a responsive receiver: the same medians and p95 in both, with 400 of 400 lifecycle records delivered.
    - Regression: a `PreToolUse` that runs while a stalled `Stop` holds the lock took 14 ms and exported on the PR head. With T08 it takes 1021 ms and is dropped.
    - Excluded: process startup, the real authorization (policy, repository identity, and credential database lookup are replaced by a stub), the Agent Trace DB-backed mutation-scope seam and model resolver (stubbed), and TLS. "Unreachable" means connection refused, not a black-holed address, which behaves like the stalled case.
  - Deviations and assumptions:
    - No real Claude session against a local receiver was run. The logs endpoint is a compile-time constant and authorization needs an enrolled credential, so a local run would require weakening endpoint pinning or authorization.
    - The measurement harness was temporary and is not committed.
  - Context synchronization: synced

- [x] T09: `Lifecycle export under the session lock and binding check for every hook` (status:done)
  - Task ID: T09
  - Completed: 2026-11-30
  - Result:
    - The checkpoint is loaded and its binding checked right after a successful authorization, before the hook branches into lifecycle-only or drain handling. A checkpoint with a different binding is removed. Before, lifecycle-only hooks returned without checking it, so a rebinding by a tool hook left the old checkpoint in place for the next drain.
    - The two `drop(lock)` calls were removed, so every authorized hook holds the session lock through its export. Before, lifecycle-only hooks released the lock after authorization and then exported, so a concurrent denial could run between authorization and export.
    - Production code: +8 / -8 lines in `hook.rs`.
  - Verify outcomes: two new regression tests (`a_denial_cannot_interleave_between_authorization_and_lifecycle_export` and `a_lifecycle_hook_with_a_different_binding_invalidates_the_checkpoint`) fail on `e208689c` and pass after the fix. The mutation-scope golden now also drives a collector whose authorization alternates repositories on every call, so lifecycle-only invalidation runs inside it, and its outputs and seam effects are unchanged. Full `cargo test` 925 + 2 + 1 passed. `clippy --all-targets -D warnings` and `cargo fmt --check` are clean.
  - Overhead, same methodology as T08 (release build, full `run_claude_mutation_scope_observed` in process with a `Write` tool payload, stubbed authorization, seam, and model resolver; 50 iterations for fast scenarios, 5 for stalled ones; two runs per version). `e208689c` versus T09:
    - Single hooks are unchanged within noise: `PreToolUse` responsive +0.35–0.39 / +0.32 ms, rejected +0.29–0.40 / +0.18–0.25 ms, unreachable +0.13–0.20 / +0.13 ms, stalled +3011 / +3010–3011 ms. `Stop` with 0, 100, and 500 pending records, responsive: +1.4–1.6, +1.8–1.9, +3.2–3.6 ms in both. `Stop` stalled +3011 ms in both.
    - Regression, 8 concurrent `PreToolUse` against a responsive receiver (absolute per-hook time, including a thread and runtime per hook): median 5.4–5.5 / 15.4–16.0 ms, p95 45 / 46–55 ms, 400 of 400 lifecycle records delivered in both. Exports of one session are now serialized, and waiting hooks poll the lock every 10 ms.
    - Regression, 8 concurrent `PreToolUse` against a stalled receiver: median 3027 / 1033 ms, p95 3067 / 3011–3015 ms. Lifecycle records delivered drop from 40 of 40 to 5 of 40: one hook per round holds the lock for the 3 s export, and the other seven are dropped after the 1 s lock timeout.
    - Regression, a `PreToolUse` that runs while a stalled `PreToolUse` holds the lock: 6–7 ms and exported on `e208689c`, 1012–1013 ms and dropped with T09. Behind a stalled `Stop` it was already 1018 ms and dropped, and still is.
    - Excluded: as in T08.
  - Deviations and assumptions:
    - The regressions are accepted as the cost of the invariant that authorization, checkpoint transitions, and export run under one session lock. No asynchronous export, queue, or extra synchronization was added.
    - The measurement harness was temporary and is not committed.
  - Context synchronization: synced

## Open questions

None for this repository. Backend ingestion and derivation are tracked in the backend requirements file.
