# Plan: remove-post-commit-patch-intersections

## Change summary

This plan removes the redundant `post_commit_patch_intersections` persistence pipeline from the repository-scoped Agent Trace database. It also simplifies post-commit attribution orchestration. The change replaces existing behavior by deletion. It does not add a replacement.

The current post-commit hook calculates a direct-evidence intersection patch, serializes it, and persists it. The hook then calculates the final Agent Trace attribution independently from the original direct diff evidence and mutation lineage. Final attribution does not consume the intersection. Agent Trace synchronization does not export it. The Control Plane does not read it. The intersection is an intermediate direct-evidence projection, not the final attribution decision.

The change must preserve the attribution algorithm, evidence eligibility, mutation lineage, the final Agent Trace representation, and synchronization behavior. Historical intersection rows are intentionally discarded.

### Current implementation findings

Verified against `main` at commit `7063d348dd92c5a32683653635404e48192d9cb6`.

- `cli/src/services/hooks/commit_hooks.rs` runs post-commit processing as `run_post_commit_intersection_flow()` followed by `run_post_commit_agent_trace_flow()`, wired through `run_post_commit_subcommand_with()`.
- `run_post_commit_intersection_flow_with()` captures the committed patch and commit OID, computes `direct_evidence_cutoff_ms()` and `trusted_commit_time_cutoff()`, queries recent `diff_traces` evidence, calls `direct_evidence_patch()`, serializes the result, persists it through the `persist_intersection` callback, and returns `PostCommitIntersectionFlowResult`.
- `run_post_commit_agent_trace_flow()` opens a second hook-runtime DB handle. It consumes `direct_traces`, `post_commit_data`, `repository_root`, and `attribution_cutoff`. It does not read `intersection_patch`.
- `intersection_patch` has one production consumer outside persistence: the success message `post-commit hook processed intersection: commit=..., intersection_files=...`.
- `direct_evidence_patch()` (`cli/src/services/agent_trace/evidence.rs`) has one production caller (the intersection flow). It has one test caller: the `accepted_line_count()` helper in `cli/src/services/agent_trace/tests.rs`. `accepted_direct_evidence()`, `direct_line_evidence()`, and `has_direct_evidence()` remain required by attribution and staged co-author detection. `patch_for_locations_with_provenance()` remains required by mutation attribution.
- `current_unix_time_ms()` in `cli/src/services/hooks/runtime.rs` carries the intersection-specific error message `Current time exceeds i64 range for post-commit intersection.`
- Persistence symbols: `PostCommitPatchIntersectionInsert`, `INSERT_POST_COMMIT_PATCH_INTERSECTION_SQL`, and `insert_post_commit_patch_intersection_with()` in `cli/src/services/agent_trace_db/mod.rs`; `RepositoryAgentTraceDb::insert_post_commit_patch_intersection()` in `cli/src/services/agent_trace_db/repository.rs`.
- `REQUIRED_REPOSITORY_SCHEMA_TABLES` in `repository.rs` lists `post_commit_patch_intersections`. `repair_missing_repository_schema_migration_metadata()` uses this list. Both `open_repository_db_concurrently_safe()` and `open_repository_db_for_hook_runtime()` in `cli/src/services/agent_trace_storage/mod.rs` call the repair when the readiness check fails.
- `cli/migrations/agent-trace-repository/` contains migrations `001` through `007_commit_patch_id.sql`. `cli/src/services/agent_trace_storage/mod.rs` tests already define a `Pre007RepositoryAgentTraceDbSpec` fixture that slices `AGENT_TRACE_REPOSITORY_MIGRATIONS` before a named migration. This is the pattern for the pre-removal fixture.
- Test references: `commit_hooks/attribution_tests.rs` (about 51 references, including the `intersection_flow()` helper and direct `SELECT ... FROM post_commit_patch_intersections` assertions) and `commit_hooks/path_identity_tests.rs` (about 7 references).
- Agent Trace sync exports exactly three streams: `messages`, `parts`, and `agent_traces`. No stream exports intersections. No Control Plane consumer exists.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the check that proves it. `/validate` runs these checks; no task in the stack performs final validation.

- [x] AC1: Fresh repository Agent Trace databases initialize successfully without `post_commit_patch_intersections`.
  - Validate: A fresh database initialization test applies all embedded migrations, queries `sqlite_master`, and asserts that the table does not exist. The test also asserts that the remaining repository Agent Trace schema is ready.
- [x] AC2: Existing repository Agent Trace databases upgrade through the existing setup initialization path. The upgrade must not lose unrelated data or change repository identity.
  - Validate: A test creates a populated database with migrations through `007_commit_patch_id`, including an intersection row and representative retained data. The test upgrades it through the existing repository database initialization path. It asserts that the intersection table no longer exists, all unrelated seeded rows are unchanged, repository and source instance identities are preserved, and the migration ledger matches the current embedded migrations.
- [x] AC3: Migration execution is idempotent and follows the existing setup-owned migration lifecycle.
  - Validate: A test repeats initialization against an upgraded database and asserts that the schema, migration ledger, retained rows, and identities are unchanged. A test verifies that hook-runtime opening does not apply the new migration and returns the existing setup guidance for a pre-upgrade database.
- [x] AC4: Post-commit processing does not calculate, serialize, or persist a standalone direct-evidence intersection.
  - Validate: Inspect the production call graph. `grep -rn "intersection" cli/src` returns no production reference to the removed persistence symbols, intersection flow structures, SQL statements, serialization, or callbacks. Permitted references: historical migration definitions, the new removal migration, migration fixtures, and historical context records.
- [x] AC5: Post-commit processing builds and persists the final Agent Trace from the original eligible direct evidence and mutation lineage, without the removed table.
  - Validate: The existing post-commit integration regressions pass against the current migrated schema. Their assertions confirm that persisted Agent Trace JSON contains the expected classifications, ranges, provenance, counters, and content hashes.
- [x] AC6: Direct evidence eligibility and attribution semantics are unchanged.
  - Validate: Existing regression coverage passes for stale evidence, parent-commit evidence windows, untrusted commit timestamps, late observations, exact touched-line matching, conflicting sessions, repository path identity, and Claude structured patch reconstruction.
- [x] AC7: Mutation lineage attribution and precedence are unchanged.
  - Validate: Existing regressions pass for AI-exclusive mutation lineage, non-exclusive lineage overriding direct evidence, direct evidence fallback, mutation-only attribution, historical changes, deletion-only commits, and session and model provenance.
- [x] AC8: Commit-msg co-author eligibility is unchanged.
  - Validate: Existing staged-diff AI-overlap and commit-msg policy regressions pass. The diff does not change `has_direct_evidence()` or the mutation lineage evaluation used by staged attribution.
- [x] AC9: Final Agent Trace output is semantically equivalent for identical evidence.
  - Validate: Existing fixture and integration assertions establish equivalent attribution decisions, file identities, attributed ranges, content hashes, contributor metadata, related sessions, model identifiers, accepted-source tool metadata, and line-change counters. Nondeterministic trace identifiers are not compared.
- [x] AC10: Commit patch ID behavior is unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml commit_patch_id` passes, including successful fingerprints, unavailable fingerprints, empty and merge commits, and failure handling. The fingerprint uses the captured commit OID and the full canonical Git patch.
- [x] AC11: Agent Trace synchronization is unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync` passes. Inspect the diff: it contains no change to exported row schemas, remote stream definitions, cursor handling, ingestion contracts, or synchronization retry behavior.
- [x] AC12: Post-commit checkpoint, auto-sync, and operational observability behavior are unchanged, except that intersection-specific status output is removed.
  - Validate: Hook lifecycle and synchronization regressions pass. Inspect `run_post_commit_subcommand_with()`: successful Agent Trace persistence precedes the passive checkpoint and auto-sync launch, and failures keep their existing handling.
- [x] AC13: The change introduces no replacement persistence mechanism or unnecessary abstraction.
  - Validate: Inspect the implementation diff. It adds no replacement intersection table, observation type, compatibility view, dual-write mechanism, feature flag, new dependency, trait, or general database abstraction.
- [x] AC14: Active durable context accurately describes the remaining attribution pipeline and the current database schema.
  - Validate: `grep -rn "intersection" context --include=*.md` outside `context/plans/`, `context/handovers/`, and `context/decisions/` returns no current-state claim that the removed table is required or populated. Historical records are intact. A decision record states that intermediate direct-evidence projections are not persisted when their source evidence and final attribution results are already retained and no production consumer requires the projection.

### Full validation

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix flake check`
- `git diff --check`

### Context sync

Each task must synchronize the current-state context it affects. Inspect and update where applicable:

- `context/sce/agent-trace-db.md`
- `context/sce/agent-trace-db-schema.md`
- `context/sce/agent-trace-hooks-command-routing.md`
- `context/sce/agent-trace-minimal-generator.md`
- `context/sce/agent-trace-export-readers.md`
- `context/sce/agent-trace-post-commit-dual-write.md`
- `context/sce/shared-turso-db.md`
- `context/cli/agent-trace-storage.md`
- `context/cli/agent-trace-sync-command.md`
- `context/cli/cli-command-surface.md`
- `context/cli/mutation-trace-agent-attribution.md`
- `context/cli/mutation-trace-store.md`
- `context/cli/mutation-scope-hook-ingress.md`
- `context/cli/codex-mutation-scope-integration.md`
- `context/overview.md`
- `context/architecture.md`
- `context/patterns.md`
- `context/glossary.md`
- `context/context-map.md`

Update only affected current-state descriptions. Preserve completed plans, historical handovers, and historical decision records, including `context/plans/post_commit_patch_intersection_db.md` and `context/plans/post_commit_intersection_regression_and_context_drift.md`.

Record one decision under `context/decisions/`: intermediate direct-evidence projections are not persisted when their source evidence and final attribution results are already retained and no production consumer requires the projection.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** Post-commit evidence collection and orchestration in `cli/src/services/hooks/commit_hooks.rs` and `cli/src/services/hooks/runtime.rs`. Removal of standalone direct intersection computation (`direct_evidence_patch()`). Removal of intersection persistence types, methods, and SQL in `cli/src/services/agent_trace_db/`. Removal of the table through the next sequential repository migration. Repository schema readiness and metadata repair requirements affected by the removal. Existing tests and fixtures that reference intersection persistence. Focused migration regression coverage in `cli/src/services/agent_trace_storage/` tests. Affected durable context.
- **Out of scope:** Introducing `agent_observations`. Removing or redesigning `diff_traces`. Redesigning mutation tracing or attribution. Changing conversation capture. Changing Claude, Codex, Pi, or OpenCode evidence capture semantics. Changing Control Plane ingestion. Changing ClickHouse or the event warehouse. Changing Agent Trace export contracts. Changing synchronization protocols. Changing SCE-owned operational OpenTelemetry. General database maintenance and storage optimization. Unrelated refactoring.
- **Constraints — attribution invariants:** The change must preserve the immutable captured commit OID, committed patch interpretation, trusted commit-time cutoff, parent-commit and recent-evidence window calculations, database insertion-time eligibility, exact repository file identity, exact touched-line matching, conflicting-session rejection, mutation lineage precedence, AI-exclusive / non-exclusive / unknown classifications, session and model provenance, accepted-source tool metadata, attributed ranges and content hashes, final Agent Trace validation, commit patch ID behavior, and staged co-author detection. The removal must not weaken attribution correctness or introduce a different attribution algorithm.
- **Constraints — database migration:** The new migration must be the next sequential repository migration, expected to be `cli/migrations/agent-trace-repository/008_remove_post_commit_patch_intersections.sql`, containing `DROP TABLE IF EXISTS post_commit_patch_intersections;`. Historical migrations must not change. All remaining tables, indexes, triggers, migration records, repository metadata, source instance identities, retained row identifiers, and synchronization state must be preserved. The change must not reset or rebuild existing databases. The change must not run `VACUUM`.
- **Constraints — schema lifecycle:** The exact migration-ledger readiness contract must not change. New databases initialize with the complete migration chain. Existing databases upgrade through the setup initialization path. Hooks must not execute migrations. Outdated databases must continue to produce the existing setup guidance. Older binaries may reject databases that contain the new migration. The change must not add a downgrade compatibility mechanism.
- **Constraints — implementation simplicity:** Prefer removing code to replacing it. Do not add traits, services, repositories, generic pipelines, or persistence abstractions to support the removal. The implementation may reuse one hook-runtime DB handle for evidence collection and final attribution when this does not change locking, transaction, contention, or failure behavior. Do not combine independent operations into a new transaction. Follow `AGENTS.md` Rust conventions: prefer static dispatch and avoid unnecessary comments.
- **Constraints — testing:** Reuse existing integration tests, temporary Git repositories, database fixtures, and attribution assertions. Remove tests whose only purpose is the retired persistence contract. Where a test proves attribution behavior through intersection assertions, move the assertion to the underlying evidence calculation or to the final Agent Trace result. Do not remove meaningful coverage to reduce test count. Do not keep production helpers only for tests.
- **Non-goal:** Any generalized evidence or observation persistence layer.

## Assumptions

- Historical intersection rows are disposable. No requirement exists to preserve or export them before removal.
- No production consumer requires intersection persistence. Implementation must recheck repository-wide references.
- `008` is the next available migration number. If `main` advances before implementation, use the actual next sequential number.
- The post-commit intersection status message is not a stable machine-readable contract. The replacement message reports the committed OID.
- Release, installation of the updated binary, and running setup against existing repository databases are operational follow-up work, not implementation tasks.
- The existing migration infrastructure and generated migration manifest support a table drop without new migration machinery.
- The `accepted_line_count()` test helper in `cli/src/services/agent_trace/tests.rs` can count lines through `accepted_direct_evidence()` after `direct_evidence_patch()` is removed, with no loss of coverage.

## Task stack

- [x] T01: `Remove redundant post-commit intersection computation and persistence` (status:done)
  - Task ID: T01
  - Scope: In — remove the runtime intersection pipeline. The existing table and its historical rows stay in the schema until T02.
    - Inspect the full call graph for `run_post_commit_intersection_flow()`, `run_post_commit_intersection_flow_with()`, `PostCommitIntersectionFlowResult`, `direct_evidence_patch()`, and `insert_post_commit_patch_intersection()`.
    - Remove intersection calculation, serialization, and persistence from post-commit processing.
    - Remove `PostCommitPatchIntersectionInsert`, `INSERT_POST_COMMIT_PATCH_INTERSECTION_SQL`, `insert_post_commit_patch_intersection_with()`, and `RepositoryAgentTraceDb::insert_post_commit_patch_intersection()`.
    - Remove the `persist_intersection` callback and its generic type parameter from the evidence collection flow.
    - Remove the loaded/skipped counters and `window_end_ms` calculation that exist only to populate the removed record. Keep every calculation that evidence eligibility or another active consumer requires.
    - Replace `PostCommitIntersectionFlowResult` with a simpler evidence structure if an intermediate structure is still necessary, equivalent to `PostCommitEvidence { repository_root: PathBuf, direct_traces: Vec<ParsedDiffTracePatch>, post_commit_data: PostCommitPatchData, attribution_cutoff: Option<CommitTimeCutoff> }`.
    - Rename intersection-specific functions, types, variables, and error messages so they describe evidence collection or attribution. This includes the `current_unix_time_ms()` error message in `cli/src/services/hooks/runtime.rs` and the `Failed to build Agent Trace payload from post-commit intersection flow result.` context message.
    - Remove `direct_evidence_patch()` and its re-export and imports when no production consumer remains. Rewrite the `accepted_line_count()` test helper against `accepted_direct_evidence()`. Keep `direct_line_evidence()`, `accepted_direct_evidence()`, `has_direct_evidence()`, `patch_for_locations_with_provenance()`, and every helper that attribution and staged co-author detection require.
    - Simplify orchestration without changing commit capture, mutation lineage resolution, commit patch ID calculation, Agent Trace validation, final persistence, passive checkpointing, or auto-sync.
    - Replace the intersection-specific success message with one that reports the committed OID.
    - Update affected tests: `commit_hooks/attribution_tests.rs`, `commit_hooks/path_identity_tests.rs`, `agent_trace/tests.rs`, and any harness integration test found by repository-wide search. Replace intersection persistence assertions with final Agent Trace or evidence-calculation assertions where they protect real behavior.
    - Verify that post-commit execution no longer writes rows to the existing table.
    - Synchronize affected context to describe the inactive table and the simplified attribution flow.
    - Out — dropping the table, adding a schema migration, changing `REQUIRED_REPOSITORY_SCHEMA_TABLES`, changing evidence capture or attribution semantics, and changing export or synchronization contracts.
  - Dependencies: none
  - Done when: Post-commit processing builds, validates, and persists the final Agent Trace without calculating or writing a standalone direct-evidence intersection. The table remains only because T02 owns its removal. Attribution regressions pass. Production code contains no intersection persistence API.
  - Verify:
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks`
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::agent_trace`
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml commit_patch_id`
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync`
    - `grep -rn "intersection" cli/src` shows no reference to the retired persistence symbols, flow structures, or callbacks.
    - Each targeted filter selects a non-zero number of tests. A zero-test run is not successful verification.
  - Completed: 2026-12-03
  - Files changed:
    - `cli/src/services/agent_trace.rs`
    - `cli/src/services/agent_trace/evidence.rs`
    - `cli/src/services/agent_trace/tests.rs`
    - `cli/src/services/agent_trace_db/mod.rs`
    - `cli/src/services/agent_trace_db/repository.rs`
    - `cli/src/services/hooks/commit_hooks.rs`
    - `cli/src/services/hooks/commit_hooks/attribution_tests.rs`
    - `cli/src/services/hooks/commit_hooks/path_identity_tests.rs`
    - `cli/src/services/hooks/runtime.rs`
    - `context/plans/remove-post-commit-patch-intersections.md`
  - Result: Post-commit processing now runs `collect_post_commit_evidence()` → `run_post_commit_agent_trace_flow()`. `collect_post_commit_evidence_with()` captures the commit, computes `direct_evidence_cutoff_ms()` and `trusted_commit_time_cutoff()`, and queries eligible `diff_traces` only when the cutoff is trusted. It returns `PostCommitEvidence { repository_root, direct_traces, post_commit_data, attribution_cutoff }` and no longer computes, serializes, or persists an intersection. Removed `PostCommitIntersectionFlowResult`, the `persist_intersection` callback, `window_end_ms`, loaded/skipped counters, `RecentDiffTracePatches::{loaded_count, skipped_count}`, `direct_evidence_patch()`, `PostCommitPatchIntersectionInsert`, `INSERT_POST_COMMIT_PATCH_INTERSECTION_SQL`, `insert_post_commit_patch_intersection_with()`, and `RepositoryAgentTraceDb::insert_post_commit_patch_intersection()`. Success output is now `post-commit hook processed commit: commit=<oid>`. Error messages describe evidence collection. Two DB handles are retained (no locking or failure-behavior change). Tests assert accepted direct evidence through `accepted_direct_evidence()` (exported to tests only via `#[cfg(test)]`) and loaded `direct_traces`, instead of persisted intersection rows. `persist_trace()` asserts that `post_commit_patch_intersections` holds zero rows after post-commit. The table and `REQUIRED_REPOSITORY_SCHEMA_TABLES` entry remain for T02.
  - Verify:
    - `services::hooks`: passed (153 tests).
    - `services::agent_trace`: passed (109 tests).
    - `commit_patch_id`: passed (21 tests).
    - `services::sync`: passed (12 tests).
    - `clippy --all-targets -- -D warnings`: passed. `fmt`: applied. `git diff --check`: passed.
    - `grep -rn "intersection" cli/src`: only `REQUIRED_REPOSITORY_SCHEMA_TABLES` (T02-owned) and the test assertion that the retired table stays empty.
  - Deviation: The untrusted-commit-time test no longer asserts `recent_window_cutoff_ms == recent_window_end_ms`; that field existed only on the removed record. The test still asserts that no evidence query runs, `direct_traces` is empty, and zero accepted direct lines.
  - Context impact: Current-state context describing the intersection flow, persistence API, and post-commit status output is stale: `context/sce/agent-trace-hooks-command-routing.md`, `context/sce/agent-trace-db.md`, and possibly other Agent Trace DB/schema/storage files listed under `Context sync`. The table is now inactive (no writer) until T02 drops it.
  - Context synchronization: synced

- [x] T02: `Drop the retired intersection table from the repository Agent Trace schema` (status:done)
  - Task ID: T02
  - Scope: In — remove the unused table through the existing migration infrastructure.
    - Add `cli/migrations/agent-trace-repository/008_remove_post_commit_patch_intersections.sql`, or the actual next sequential migration, containing `DROP TABLE IF EXISTS post_commit_patch_intersections;`. Do not modify historical migrations.
    - Remove `post_commit_patch_intersections` from `REQUIRED_REPOSITORY_SCHEMA_TABLES` and from any other active readiness or repair expectation.
    - Confirm that the generated migration manifest (`AGENT_TRACE_REPOSITORY_MIGRATIONS`) includes the new migration through the existing build process.
    - Add a pre-removal fixture DB spec in the `cli/src/services/agent_trace_storage/mod.rs` tests, following the `Pre007RepositoryAgentTraceDbSpec` pattern, that slices the embedded migrations before the new migration.
    - Create a populated pre-removal database with an intersection row, repository metadata, source instance identity, and representative retained Agent Trace data.
    - Upgrade the database through the existing setup initialization path. Assert that the table is gone and that unrelated data, row identifiers, and identities are unchanged.
    - Assert that fresh initialization produces the expected schema without the removed table.
    - Assert that repeated setup initialization is idempotent.
    - Assert that the hook-runtime and doctor readiness paths report a pre-upgrade database as incompatible without executing migrations.
    - Remove remaining active tests or schema assumptions that require the retired table. Keep historical migration fixtures that must establish the pre-removal schema.
    - Update active database context and document the expected upgrade and downgrade behavior. Record the decision named in `Context sync`.
    - Out — resetting databases, compatibility views, archiving historical intersections, automatic database compaction, and changes to migration infrastructure.
  - Dependencies: T01
  - Done when: Fresh and upgraded repository Agent Trace databases do not contain `post_commit_patch_intersections`. Setup-owned migration behavior is intact. Unrelated data and identities are preserved. No active runtime code or current-state context requires the retired table.
  - Verify:
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::agent_trace_storage`
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::agent_trace_db`
    - The focused removal migration regression tests pass.
    - The migration ledger includes the new migration.
    - `sqlite_master` does not contain the removed table.
    - `git diff -- cli/migrations/agent-trace-repository/00[1-7]*` is empty.
    - Each targeted filter selects a non-zero number of tests.
  - Completed: 2026-12-03
  - Files changed:
    - `cli/migrations/agent-trace-repository/008_remove_post_commit_patch_intersections.sql`
    - `cli/src/services/agent_trace_db/repository.rs`
    - `cli/src/services/agent_trace_storage/mod.rs`
    - `cli/src/services/hooks/commit_hooks/attribution_tests.rs`
    - `context/plans/remove-post-commit-patch-intersections.md`
  - Result: Added repository migration `008_remove_post_commit_patch_intersections` (`DROP TABLE IF EXISTS post_commit_patch_intersections;`), embedded through the existing build-generated `AGENT_TRACE_REPOSITORY_MIGRATIONS` manifest with no infrastructure change. Removed `post_commit_patch_intersections` from `REQUIRED_REPOSITORY_SCHEMA_TABLES`, so legacy-ledger repair no longer requires it. Storage tests add a `Pre008RepositoryAgentTraceDbSpec` fixture (sharing a `migrations_before()` slice helper with `Pre007RepositoryAgentTraceDbSpec`) seeded with repository metadata, a `diff_traces` row, an `agent_traces` row with `commit_patch_id`, and an intersection row. New tests: `intersection_removal_fresh_database_has_no_retired_table`, `intersection_removal_setup_upgrades_pre_008_database_and_preserves_rows` (two setup opens: table gone, rows and identities unchanged, ledger equals embedded migrations, hook-ready), and `intersection_removal_hook_runtime_and_doctor_refuse_pre_008_database` (setup guidance names `008`, doctor returns `IncompatibleSchema`, table and ledger untouched). Removed the post-commit attribution test assertion that counted rows in the dropped table.
  - Verify:
    - `services::agent_trace_storage`: passed (7 tests, including 3 new removal-migration regressions).
    - `services::agent_trace_db`: passed (10 tests).
    - `services::hooks`: passed (153 tests). `services::sync`: passed (12 tests). `commit_patch_id`: passed (21 tests).
    - Migration ledger includes `008_remove_post_commit_patch_intersections`: asserted by the fresh and upgrade tests.
    - `sqlite_master` lacks the removed table: asserted for fresh and upgraded databases.
    - `git diff -- cli/migrations/agent-trace-repository/00[1-7]*`: empty.
    - `fmt --check`, `clippy --all-targets -- -D warnings`, `git diff --check`: passed.
    - `grep -rn "intersection" cli/src`: only the removal-migration test fixtures in `agent_trace_storage/mod.rs`.
  - Context impact: domain. Current-state schema and storage context that lists `post_commit_patch_intersections` or describes it as inactive is stale (`context/sce/agent-trace-db.md`, `context/sce/agent-trace-db-schema.md`, `context/cli/agent-trace-storage.md`, and related files under `Context sync`). Upgrade and downgrade behavior must be documented, and the plan's decision record must be written.
  - Context synchronization: synced

## Open questions

None. No production consumer of intersection persistence exists, and loss of historical intersection rows is an accepted consequence. The retained direct evidence and the final Agent Trace attribution satisfy the existing runtime and synchronization contracts.

## Validation Report

**Status:** validated  
**Date:** 2026-12-03

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (no formatting changes needed)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (930 + 2 + 1 tests passed)
- `nix flake check` -> exit 0 (all checks passed, including `sce-cli-tests` and `setup-schema-upgrade-check`)
- `git diff --check` -> exit 0 (clean)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml commit_patch_id` -> exit 0 (21 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::sync` -> exit 0 (12 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::agent_trace_storage` -> exit 0 (7 passed, including 3 removal-migration tests)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks` -> exit 0 (153 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::agent_trace_db` -> exit 0 (10 passed)
- `grep -rn "intersection" cli/src` -> exit 0 (only removal-migration test fixtures in `agent_trace_storage/mod.rs` tests)
- `git diff main -- 'cli/migrations/agent-trace-repository/00[1-7]*'` -> exit 0 (empty)
- `grep -rn "intersection" context --include=*.md` (excluding plans/handovers/decisions) -> exit 0 (only historical migration `001` descriptions, the `008` drop and upgrade/downgrade notes, and unrelated set-intersection wording)

### Success-criteria verification

- [x] AC1: Fresh DBs initialize without `post_commit_patch_intersections` -> `intersection_removal_fresh_database_has_no_retired_table` passes in cargo and in hermetic `nix flake check`.
- [x] AC2: Existing DBs upgrade through setup without data/identity loss -> `intersection_removal_setup_upgrades_pre_008_database_and_preserves_rows` passes; `008` migration is now tracked in git and embedded in the flake build.
- [x] AC3: Idempotent setup-owned migration; hooks do not migrate -> upgrade test opens twice with unchanged results; `intersection_removal_hook_runtime_and_doctor_refuse_pre_008_database` passes (setup guidance, doctor `IncompatibleSchema`, untouched ledger/table).
- [x] AC4: No standalone intersection computation or persistence -> `grep -rn "intersection" cli/src` hits only test fixtures; `direct_evidence_patch()` and all persistence symbols removed.
- [x] AC5: Final Agent Trace built from direct evidence and mutation lineage -> `services::hooks` post-commit attribution regressions pass (153).
- [x] AC6: Direct evidence eligibility and attribution semantics unchanged -> attribution and path-identity regressions pass; diff does not change `accepted_direct_evidence()` or `direct_line_evidence()`.
- [x] AC7: Mutation lineage attribution and precedence unchanged -> mutation lineage regressions pass; `evidence.rs` diff only removes `direct_evidence_patch()` and its import.
- [x] AC8: Commit-msg co-author eligibility unchanged -> staged-diff and commit-msg regressions pass; `has_direct_evidence()` body unchanged (re-export only).
- [x] AC9: Final Agent Trace output semantically equivalent -> existing fixture and integration assertions pass in the full cargo run and flake check.
- [x] AC10: Commit patch ID behavior unchanged -> `commit_patch_id` filter: 21 passed.
- [x] AC11: Agent Trace sync unchanged -> `services::sync` filter: 12 passed; diff contains no sync module changes.
- [x] AC12: Checkpoint, auto-sync, and observability unchanged -> inspected `run_post_commit_subcommand_with()`: evidence collection → Agent Trace flow (`?` propagates failure) → passive checkpoint (warn on failure) → hook config → auto-sync launch; hook regressions pass.
- [x] AC13: No replacement persistence or abstraction -> diff adds no table, view, trait, dependency, or feature flag; only a test-only `Pre008` fixture spec.
- [x] AC14: Context accurate; decision recorded -> remaining context hits are historical/drop descriptions; `context/decisions/2026-12-03-do-not-persist-intermediate-direct-evidence-projections.md` is tracked and records the decision; historical plans and handovers unchanged.

### Failed checks and follow-ups

- None.

### Residual risks

- Existing repositories must rerun `sce setup` after upgrading the binary; hooks fail with setup guidance until then (documented, intended behavior).
