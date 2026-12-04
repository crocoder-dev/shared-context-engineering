# Claude observation multiprocess report

Branch: `agent-observations-init` at `76817ec9` ("hooks: Record Claude lifecycle observations"). No product code changed. For review.

## Summary

The Claude observation hook (`sce hooks claude-observation`) behaves correctly. Every functional case stored exactly the expected row. No raw hook data leaked, migrations stay out of hooks, and model-state ordering and commit attribution are preserved.

The Agent Trace DB is not safe under concurrent short-lived SCE processes. The cause is Turso 0.8.1's experimental multiprocess WAL (`experimental_multiprocess_wal(true)`), not SCE code:

1. **Silent loss, duplicates and corruption.** Under concurrent SCE hook processes, committed rows disappear while the hook exits 0 and logs nothing. Sometimes a `UNIQUE` constraint is violated (duplicate rows). Sometimes the index no longer matches the table (`integrity_check` fails). Some processes panic inside `turso_core`. This affects every Agent Trace DB writer: observations, conversation trace, diff trace and post-commit.
2. **Low concurrency is not safe either.** Failures are frequent at 96 processes in flight. They still occur at 8 and 16: 2 of 8 SCE runs at those levels lost rows.
3. **It reproduces without SCE.** Plain `turso` shell processes, each inserting one row, reproduce the same panics, silent losses, duplicates and index corruption.
4. **Mechanism observed.** Tracing shows the shared WAL high-water mark (`max_frame`) going backwards within one WAL generation. Committed frames then drop out of the shared view, so later writers overwrite them and readers see stale pages. A likely code path has been identified but not yet proven (see [Root cause](#root-cause)).

There are also three secondary findings:

- **`SessionEnd` latency budget.** The plain-`execute` retry policy can take about 5.3 s per write, or about 10.6 s for `SessionStart` and `PostModelSwitch`, which write twice. That exceeds the 1.5 s `SessionEnd` hook timeout.
- **Retries are invisible.** Retry and contention events never reach the log files.
- **Stray empty database.** In a repository that was never set up, a recognized event creates an empty database file.

Recommended direction:

- **Now:** serialize Agent Trace DB access across SCE processes with a cross-process lock held from open to close.
- **Before choosing a long-term fix:** confirm the Turso root cause with an instrumented build (step 1 below), test a Turso-side fix, and report upstream.

## Environment

| Item | Value |
|---|---|
| CPU | AMD Ryzen 9 5900X, 12 cores / 24 threads |
| RAM | 46 GiB |
| OS | Linux 6.18.37 (NixOS) |
| Rust | rustc 1.95.0 |
| Turso crates | `turso` / `turso_core` 0.8.1 (`cli/Cargo.lock`); `turso_core` 0.8.3 is byte-identical in `storage/wal.rs` and `storage/shared_wal_coordination.rs` |
| Turso shell | `turso` 0.8.1, `--experimental-multiprocess-wal` |
| Binary under test | `cli/target/release/sce` built from `76817ec9` |
| Pre-009 binary (upgrade tests) | `/nix/store/n851204s2jzr4mhcvsv6aq9ydh89gjca-sce-0.4.0-pre-alpha-v15/bin/sce` |
| Lock backend | Linux OFD byte-range locks on `agent-trace.db-tshm` |

## Method

- **Real stack.** Everything ran through the real CLI and the hook command written by `sce setup --claude`: `bash "$CLAUDE_PROJECT_DIR/.claude/hooks/run-sce-or-show-install-guidance.sh" sce hooks claude-observation`. That reaches the real Turso DB at `$XDG_STATE_HOME/sce/repos/<repo-id>/agent-trace.db` through the existing adapter, connection lifecycle, busy timeout and retry policies. There was no SQLite substitute and no in-memory database.
- **Separate processes.** Every hook invocation is a separate OS process.
- **Verified from the database.** Exit codes were not taken as proof, because hooks fail open. After each phase the database was read with the Turso shell. Every row was matched to the attempt that sent it by a unique token in a stored field, and checked for:
  - payload, session ID, agent ID, harness and UUIDv7;
  - `observed_at_ms` within the writing process's lifetime.
- **Whole-database checks.** `PRAGMA integrity_check`, a TRUNCATE checkpoint with recount, and an open-file-descriptor check.

Harness: `scripts/stress-test-claude-observations.sh` (new, uncommitted). It reuses the style and helpers of `scripts/stress-test-conversation-trace-firehose-mixed.sh` and `scripts/test-setup-schema-upgrade.sh`.

```
./scripts/stress-test-claude-observations.sh --sce-bin cli/target/release/sce \
  --old-sce-bin /nix/store/n851204s2jzr4mhcvsv6aq9ydh89gjca-sce-0.4.0-pre-alpha-v15/bin/sce \
  -n 4000 --upgraded-attempts 2000 -s 24 -j 96 [--seed N] [--sce-only] [--keep]
```

Phases:

1. **Generated settings.** `claude-observation` is registered exactly once on each of the nine events, and `claude-model-state` is not registered.
2. **Functional matrix.** 30 cases:
   - all nine events;
   - optional, missing, empty and invalid fields;
   - real Claude payload fixtures;
   - sentinel strings planted in `tool_input`, prompts, summaries, paths and suggestions;
   - the legacy `claude-model-state` alias;
   - an intentional replay;
   - unrecognized events;
   - the conversation-trace → diff-trace → commit attribution chain.
3. **Hooks never migrate.**
   - An unconfigured repository.
   - A real migration-008 database created and populated by the pre-009 binary, then hit by the new binary through stale settings, then upgraded by the new `sce setup`.
4. **Concurrent workload**, run on both a fresh and an upgraded database:
   - Mixed hook processes over 24 sessions: 9 observation event types, 20% sent through the alias, a subagent pool, intentional replays, conversation-trace and diff-trace hooks.
   - A git committer every 0.7 s.
   - External Turso processes (all omitted with `--sce-only`):
     - a long-lived reader;
     - a snapshot reader;
     - short-lived readers;
     - a passive-checkpoint loop.
5. **Write-lock contention.** An independent Turso process holds `BEGIN IMMEDIATE` for 0.4 s, 3 s or 13 s while all nine hooks fire.

## What works

All of the following were verified from database contents:

| Area | Result |
|---|---|
| Nine observation types | Every functional case stored exactly the expected payload, `cc_` session ID, `agent_id`, `harness` and a UUIDv7, with `observed_at_ms` inside the process window. 30 cases appended exactly 21 rows. |
| Optional, missing and invalid fields | Optional fields are omitted or stored as specified. Invalid events (for example a subagent event with no or an empty `agent_id`) store nothing and log `sce.hooks.claude_observation.error`. Unrecognized events store nothing, log nothing and never open the database. |
| No raw data stored | No sentinel from `tool_input`, prompts, summaries, paths or suggestions reached `agent_observations` or `claude_model_state`. Stored payload keys are limited to the typed fields. |
| Legacy alias | `claude-model-state` and `claude-observation` produce identical rows. Re-running setup replaces a stale alias registration. |
| Intentional replay | A replayed payload stores a second row with a new `observation_id`. Accidental duplication by a database retry is impossible because the UUIDv7 is generated once, outside the retry loop; a retried insert hits `UNIQUE` instead. |
| `claude_model_state` | Matches the ordering winner in every verifiable session (24 of 24 per run). Ties go to `post_model_switch` over `session_start`, then `model_id`, then `source`. `observed_at_ms` equals the winning observation's. Subagent events never write it. |
| Conversation capture and attribution | Prompt and patch persisted; the diff trace resolved the model from `claude_model_state`; post-commit attributed all three lines to `claude/claude-sonnet-5-5` and added the trailer. |
| Hooks never migrate | Unconfigured repo: the hook fails open, logs `agent_trace_db_open_failed` and creates no tables. Pre-009 database: hooks fail open and leave the database untouched. The new `sce setup` applies 009 with existing data byte-identical (sha256 snapshot). |
| Workload on an upgraded database | Ran against the 009-upgraded database (results in the [tables below](#concurrent-workload-results)). |
| Lock contention follows policy | 0.4 s lock: all 9 hooks persist, max 650 ms. 3 s lock: all persist after about 3 s. 13 s lock: every hook exits 0 with empty stdout after 5 attempts (about 5.3 s; 10.6 s for two-write events), logs `agent_observation_write_failed` (plus `agent_trace_db_write_failed` for model-bearing events) and stores nothing. The lock holder's own rows are intact. |
| Low concurrency, fixed seed | At 8 and 16 in flight with seed 20261204, every check passed (table below). |

## Concurrent workload results

### Fresh database, 4,000 processes, 96 in flight, seed 20261204

| | Mixed load (external readers and checkpointer) | SCE processes only (`--sce-only`) |
|---|---|---|
| Observation attempts | 3,371 | 3,371 |
| Expected rows (attempts minus logged failures) | 3,355 | 3,355 |
| Persisted | 3,348 | 3,348 |
| **Silently lost** (exit 0, no log, row missing) | **7** (2 more belong to panicked processes) | **7** |
| Logged write failures (fail-open) | 16 | 16 |
| Unexpected duplicates | 0 | 0 |
| Wrong payload, identity or UUID | 0 | 0 |
| Raw-field leaks | 0 | 0 |
| Model-state mismatches | 0 | 0 |
| Panicked processes (exit 101) | 3 | 3 |
| `integrity_check` | **failed**: rows missing from `sqlite_autoindex_agent_observations_1` | **failed**: rows 230, 233, 247, 1842 missing from the index |
| Conversation prompts / diff traces missing | 46 / 6 | 49 / 3 |
| Long-lived reader saw the row count decrease | yes (2,966 → 2,943) | n/a |
| `SessionEnd` hooks over 1.5 s | 42 | n/a |
| Observation hook latency p50 / p95 / p99 / max | 819 / 3,717 / 5,889 / 7,951 ms | n/a |

Table rowids were contiguous (1–3,371), but the `observation_id` index held only 3,347 entries.

Panic sites seen in SCE processes:

- `shared_wal_coordination.rs:2154` "reader slot released by non-owner"
- `wal.rs:2430` "shared WAL frame ids must increase monotonically"
- `wal.rs:3590` "end_write_tx called while write lock not held"

Upgraded (009) database, mixed load, 2,000 processes, 96 in flight:

- 1,689 attempts, 1,678 expected, 1,675 persisted;
- 3 missing, 11 logged failures, 0 duplicates;
- 1 panic;
- `integrity_check` ok.

### SCE only, 4,000 processes, lower concurrency

| In flight | Seed | Expected / persisted | Missing | Non-zero exits | `integrity_check` | Latency p50 / p95 / max |
|---|---|---|---|---|---|---|
| 8 | 20261204 | 3,371 / 3,371 | 0 | 0 | ok | 18 / 27 / 124 ms |
| 8 | 656285863 | 3,359 / 3,358 | **1** | **1** | ok | 18 / 27 / 196 ms |
| 8 | 367480827 | 3,384 / 3,384 | 0 | 0 | ok | 18 / 27 / 148 ms |
| 8 | 867013203 | 3,381 / 3,381 | 0 | 0 | ok | 18 / 27 / 148 ms |
| 16 | 20261204 | 3,371 / 3,371 | 0 | 0 | ok | 28 / 128 / 1,058 ms |
| 16 | 622502996 | 3,362 / 3,362 | 0 | 0 | ok | 28 / 117 / 1,135 ms |
| 16 | 1032505367 | 3,360 / 3,360 | 0 | 0 | ok | 27 / 110 / 1,054 ms |
| 16 | 601123817 | 3,347 / 3,345 | **2** | **1** | ok | 29 / 126 / 1,076 ms |

- **Failure rate.** At 8–16 in flight, about 1 observation in 13,000 was lost. No corruption or conversation/diff-trace loss was seen.
- **Seed-656285863 run (8 in flight).** The missing row is probably the crashed process's own write.
- **Seed-601123817 run (16 in flight).** There are 2 missing rows but only 1 crashed process, so at least one row was silently lost.
- **Missing evidence.** These runs did not use `--keep`, so their panic messages and directories were not retained.

## Turso-only reproduction

`context/reports/turso-multiprocess-wal-race.sh` starts N `turso` shell processes, up to J at a time. Each runs `PRAGMA busy_timeout=1000; INSERT INTO obs(uid, payload) VALUES('u<i>', 'p<i>')` against a database whose `uid` column is `UNIQUE`.

- **Clean process:** exit 0, empty stdout and stderr.
- **Silently lost:** clean but the row is missing.
- Most errors at high concurrency are `database is busy`. That is expected: the shell does not retry, and those failures are reported.

5 runs per level, 4,000 processes per run:

| In flight | Panics | Silently lost | Index corrupted | Other |
|---|---|---|---|---|
| 8 | 0 | 0 | 0 of 5 runs | |
| 16 | 0 | 0 | 0 of 5 runs | |
| 32 | 1 (`shared_wal_coordination.rs:2154`) | 0 | 0 of 5 runs | |
| 96 | 3 (`shared_wal_coordination.rs:2154`, `wal.rs:2000` "durable backfill proof requires nbackfills within the authoritative WAL range") | 9 | 1 of 5 runs (`row 173 missing from index ... wrong # of entries`) | 8 opens failed with "Database is already open without experimental multiprocess WAL in another process", although every process used it |

With debug tracing enabled, each process runs slower, which widens the timing windows. In 7 traced runs at 96 in flight:

| Run | Silently lost | Duplicate rows (`UNIQUE` violated) | `integrity_check` | Panics |
|---|---|---|---|---|
| A (`-t` tracing) | 15 | 32 | failed | 1 |
| B (`-t` tracing) | 8 | 0 | failed | 0 |
| C (`-t` tracing) | 2 | 0 | failed | 0 |
| D (`-t` tracing) | 1 | 0 | failed | 0 (one "Corrupt database: shared WAL coordination…") |
| E (stderr tracing) | 3 | 0 | failed | 1 |
| F (stderr tracing) | 6 | 0 | ok | 2 |
| G (stderr tracing) | 102 | 39 | failed | 2 (`wal.rs:4156`, `wal.rs:2000`) |

Conclusions:

- The defect is in `turso_core` alone.
- The SCE hit rate at 8–16 in flight is higher than the plain shell's. An SCE hook does more work per open: schema readiness checks, repository metadata and several statements.

## Root cause

### Background: how multiprocess WAL coordinates

Each process maps `agent-trace.db-tshm`, a shared coordination file that holds:

- the published WAL state (`max_frame`, `nbackfills`, `checkpoint_seq`, checksums);
- a frame index (page → latest WAL frame);
- reader slots;
- writer and checkpoint owners.

Linux OFD byte-range locks provide:

- a per-process lifetime lock (byte 0);
- the writer lock;
- the checkpoint lock;
- per-slot reader locks.

Within one WAL generation (`checkpoint_seq`), `max_frame` must only grow. It is published at commit, and a restart starts a new generation.

### What was observed

Tracing to stderr gives complete traces; the shell's `-t` file writer drops its tail on exit. Using those traces and `context/reports/turso-multiprocess-wal-find-rollbacks.sh`:

1. **Almost every open rebuilds from disk.** About 95% of processes (3,769–3,832 of 4,000) logged "rebuilding WAL state from disk", almost always with `reason=WalLengthMismatch`, and occasionally "persisted tshm backfill proof is not valid for the current database header". The recovery path therefore runs on nearly every open, not just after crashes.
2. **The shared `max_frame` goes backwards.** Each traced run had 6–8 distinct events in which a process read a lower `shared_max` than another process had already read in the same `checkpoint_seq`. Each event drops 2–7 frames, which is one to a few commits. Later reads saw the lowered value too: 82–139 reads per run.

Consequences of a lowered `max_frame`:

- **Lost commits.** Committed frames beyond the lowered `max_frame` become invisible, and the next writer appends at the lower position, overwriting them. The hook already returned success, so the loss is silent.
- **Index corruption.** Pages can be read in older versions. A table page and its index page can come from different points in time. That gives "row N missing from index".
- **Duplicates.** A stale index page lets the same `UNIQUE` value be inserted twice.
- **Panics.** Processes holding a newer view hit Turso's internal assertions, for example frame ids must increase monotonically (`wal.rs:2430`) and reader slot released by non-owner (`shared_wal_coordination.rs:2154`).

### Likely code path (not yet proven)

When a process's local WAL view came from a disk scan, `seed_or_sync_authority` (`turso_core-0.8.1/storage/wal.rs:1810`) runs these steps:

1. Takes a snapshot of the shared state: `let snapshot = self.authority.snapshot()`.
2. Checks `!self.authority.writer_or_checkpoint_lock_active()`. On Linux this probes the writer and checkpoint byte locks by acquiring and immediately releasing them (`byte_lock_is_held`, `shared_wal_coordination.rs:1786`). It does not keep them.
3. Calls `repair_or_reseed_authority_from_local_disk_scan(snapshot)` (`wal.rs:1609`), which can write shared state back:
   - `install_snapshot(authority_snapshot)` with the step-1 snapshot whenever `nbackfills != 0` (`wal.rs:1620`); this is common once checkpoints have run;
   - or `sync_authority_from_local()`, which publishes this process's own disk scan (`wal.rs:1679`);
   - or a frame-index discard and rebuild.

The writer lock is never held across these steps. A writer that commits between step 1 or 2 and step 3 has its published `max_frame` and frame-index entries overwritten by older state.

This fits everything observed so far:

- it needs only two processes;
- it gets more likely as opens become more frequent;
- slowing processes down makes it much worse;
- it is independent of SCE.

### Evidence status

| Claim | Status |
|---|---|
| Defect is in `turso_core` 0.8.1, not SCE | **Shown**: reproduced with `turso` shell processes only |
| Shared `max_frame` is lowered within a WAL generation | **Shown**: traced in every failing traced run |
| Lowered `max_frame` explains the silent loss, duplicates and index corruption | Strongly supported by the mechanism; consistent with every symptom |
| The lowering comes from the unlocked repair in `seed_or_sync_authority` | **Not proven.** All 21 rollback events were first seen by a process that had rebuilt from disk, but about 95% of processes rebuild, so this attribution carries little weight. 13 of 21 were that process's first read after opening, which is suggestive. |
| Earlier hypothesis: a race in exclusive-open detection (`detect_open_mode` probe-then-lock, `is_last_process_mapping` unlock-probe-relock) | Code race exists; **no evidence it contributes**. Not needed to explain the observations. |

Turso 0.8.3 has identical code in both files. `turso_core` 0.9.0-pre.4 is in the local registry and has not been checked.

## Secondary findings

1. **The retry budget exceeds the `SessionEnd` timeout.**
   - The observation insert and the model-state upsert use plain `TursoDb::execute`, which retries under `QUERY_RETRY_POLICY` (5 attempts) with a 1 s busy timeout each. That gives about 5.3 s per write in the worst case, about 10.6 s for two-write events.
   - The diff-trace insert shares this path. The bounded write-contention policy (2 attempts, 2.25 s deadline) is only used by `execute_idempotent_write`, the insert-pair helper and the CAS batch.
   - Under the mixed 96-in-flight load, 42 `SessionEnd` hooks exceeded 1.5 s. Claude would kill them before they log, which is silent loss independent of the Turso bug.
2. **Retries are invisible.** `sce.resilience.retry` and `sce.agent_trace_db.contention_exhausted` tracing events have no production sink. Only the final failure is logged.
3. **Error logs lose the cause.** Conversation-trace failure log entries do not include the cause chain.
4. **A recognized event in an unconfigured repository creates an empty database file.** `open_for_hooks_without_migrations_at` uses `CreateIfMissing`. The hook fails open correctly but leaves a zero-table `agent-trace.db` behind.

## Next steps

### 1. Confirm the Turso root cause (instrumented build)

1. Copy `turso_core` 0.8.1 locally and point a scratch build of the `turso` shell at it with `[patch.crates-io]`. Building SCE against the copy also works.
2. In `MappedSharedWalCoordination::install_snapshot` (and anything else that stores `max_frame`), log at debug level whenever the new `max_frame` is lower than the current one within the same `checkpoint_seq`. Include the caller (`std::panic::Location` via `#[track_caller]`, or a backtrace) and the PID.
3. Add a debug log of the chosen open mode and of entry into `repair_or_reseed_authority_from_local_disk_scan`, including which branch it takes.
4. Run `context/reports/turso-multiprocess-wal-race.sh <dir> 4000 96 1` until a rollback appears in `turso-multiprocess-wal-find-rollbacks.sh`.

Success criterion: every rollback event names its caller. If it is not the repair path, re-examine `sync_authority_from_local` in `prepare_wal_header` (`wal.rs:2412`, `:2419`) and the restart path (`wal.rs:1891`).

### 2. Test a Turso-side fix

Candidates, in order of preference:

- **Hold the locks across the repair.** Hold the writer lock, and the checkpoint lock if needed, from the snapshot through `repair_or_reseed_authority_from_local_disk_scan`, instead of probing and releasing. If the lock is busy, skip the repair and sync from the shared state, which is what the existing `else` branch does.
- **Compare-and-swap the write-back.** Make `install_snapshot` conditional: apply it only if the shared header still matches the snapshot it was derived from (compare `max_frame`, `transaction_count` and `checkpoint_seq`); otherwise re-read and retry.
- **Find out why `WalLengthMismatch` happens on almost every open.** That check sends nearly every open down the recovery path. A WAL file longer than the published `max_frame`, because of pre-allocated or orphaned tail frames, should probably not require a disk rebuild in multiprocess mode.

Validation, with the current behavior as baseline:

- `turso-multiprocess-wal-race.sh` at 96 in flight, 20 runs traced and 20 untraced.
- Pass means:
  - zero `max_frame` rollbacks;
  - zero silent losses;
  - zero duplicates;
  - zero panics;
  - `integrity_check` ok in every run.

### 3. Check newer Turso and report upstream

- Diff `storage/wal.rs` and `storage/shared_wal_coordination.rs` between 0.8.1 and 0.9.0-pre.4 (in the local registry) for changes to `seed_or_sync_authority`, `repair_or_reseed_authority_from_local_disk_scan` and `install_snapshot`. If a 0.9 shell can be built, rerun the Turso-only sweep against it.
- File an upstream issue. Include:
  - the Turso-only reproduction script;
  - the sweep table and traced rollback evidence;
  - the suspected code path, plus the instrumented confirmation once step 1 is done;
  - a patch if step 2 succeeds.

### 4. SCE mitigation that does not depend on upstream (decision needed)

The data-loss risk exists today for every Agent Trace DB writer. Options:

- **A. Cross-process lock around the whole hook database lifecycle (recommended).**
  - Hold an exclusive advisory lock on a sibling file (for example `agent-trace.db.lock`) from before `TursoDb` open until after close/drop in every hook and post-commit path.
  - `cli/src/services/db/open_lock.rs` (`lock_cold_open`, introduced in `e6d23f4b` for the encrypted auth DB) is the existing pattern. It currently covers only the open, so it must be extended to cover open → write → close, including the close-time checkpoint.
  - Hooks take about 20 ms each at low concurrency, so queuing is short.
  - Bound the lock wait so hooks fail open with a logged error instead of blocking Claude. Use a deadline inside the `SessionEnd` budget, for example ≤1 s.
  - Long-lived readers (`sce` read commands) need to follow the same rule, or be shown to be safe.
- **B. Drop multiprocess WAL and rely on the lock alone.** Without the flag, Turso refuses concurrent opens ("Database is already open without experimental multiprocess WAL in another process"). So this also needs A, and it affects any concurrent `sce` read command.
- **C. Single writer process.** Hooks hand writes to a long-lived local writer. Much larger change; out of scope unless A is insufficient.

Validate whichever is chosen with `scripts/stress-test-claude-observations.sh --sce-only`:

- 20 random seeds each at 8, 16 and 96 in flight;
- plus the mixed-load run with the pre-009 binary for the upgrade phases.

Pass means, in every run:

- zero missing rows and zero duplicates;
- zero non-zero exits;
- `integrity_check` ok;
- no conversation-trace or diff-trace losses;
- no `SessionEnd` over 1.5 s.

### 5. Bound hook write latency

Move the hook writes to a deadline-bounded policy that fits the 1.5 s `SessionEnd` budget for the whole hook, including two-write events:

- the observation insert;
- the model-state upsert;
- the diff-trace insert.

The existing write-contention policy (`AGENT_TRACE_DB_CONTENTION_DEADLINE_MS`) is the natural candidate. Rerun phase 5 to confirm the long-hold case logs within budget.

### 6. Observability and small fixes

- Route `sce.resilience.retry` and `sce.agent_trace_db.contention_exhausted` to the log file, at least at warn level when retries are exhausted.
- Include the error cause chain in conversation-trace failure logs.
- Open the Agent Trace DB in hooks without creating it (no `CreateIfMissing`) so an unconfigured repository is left untouched.

### 7. Harness follow-ups

- Decide whether to commit `scripts/stress-test-claude-observations.sh`.
- Rerun it end to end. Two harness fixes made after the last full run have not been exercised end to end:
  - classifying a busy PASSIVE checkpoint result (`1||`) as busy rather than as an error;
  - the `--sce-only` summary crash on an empty snapshot-reader file.
- Keep the run directory automatically when any check fails. The random-seed failures above lost their panic messages because `--keep` was not set.
- Run the prepared negative control: delete a row, forge a duplicate with a valid UUIDv7 and tamper with model state, and confirm each reconciliation check fails. The real failures above already show that missing rows and corruption are detected.

## Artifacts

| Path | Purpose |
|---|---|
| `scripts/stress-test-claude-observations.sh` | End-to-end SCE hook harness (uncommitted) |
| `context/reports/turso-multiprocess-wal-race.sh` | Turso-only reproduction: `<dir> <processes> <in-flight> [trace:0\|1]` |
| `context/reports/turso-multiprocess-wal-find-rollbacks.sh` | Builds a global timeline from complete traces and reports `max_frame` rollbacks |
| `context/reports/turso-multiprocess-wal-attribute-rollbacks.sh` | Relates each rollback to processes that rebuilt from disk (needs the timeline) |

Run directories from this investigation are in the session scratchpad, which is temporary and may not survive the session.
