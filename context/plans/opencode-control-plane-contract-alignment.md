# Plan: opencode-control-plane-contract-alignment

## Change summary

This plan aligns the OpenCode execution observations of SCE-210 (SCE PR #393) with the ingestion contract that Control Plane PR #240 merged as commit `23b8c06b51a571c661ecb345cd3e47a9a79df354`. Today, the Control Plane transformer reduces OpenCode request and consumption rows to `{"type":"<type>"}` and does not know `session_usage_snapshot`. The plan changes three parts of the SCE contract. It keeps the turn and request correlation, the storage, and the other harnesses as they are.

1. The OpenCode request key becomes `{harness, session_id, source, native_id}`. `native_id` holds the native `assistantMessageID`.
2. The cumulative usage variant uses the supported type `session_usage_reported`. It keeps its native `snapshot` key and `source`.
3. All compactions stay `session_consumption_observed` locally. The remote export projects a manual compaction with a native `inputID` to `request_ended`. An automatic compaction has no `inputID` and is exported unchanged. The user approved this representation on 2026-12-24.

The capture is not released, so the changed OpenCode payloads need no migration.

### Contract evidence

Control Plane paths are at commit `23b8c06b`. OpenCode paths are relative to `packages/` at tags `v2.5.1` and `v2.6.7`.

| Fact | Source |
|---|---|
| The OpenCode request key requires `harness`, `session_id`, `source` (`assistant_message` or `compaction_input`), and `native_id`. | `apps/event-dwh-transformer/src/agent-observation-payload.ts` |
| Only Pi has a consumption key. An OpenCode `session_consumption_observed` row is stored as type only. | The same file; `context/event-warehouse/sce-execution-observation-contract.md` |
| `session_usage_reported` requires a `tokens` object. The transformer drops other top-level fields, so `snapshot` and `source` do not reach the approved payload. The raw payload keeps them. | `context/event-warehouse/sce-lifecycle-observation-contract.md` |
| `kind` is a free-form string, so `assistant_message` is accepted. | `context/event-warehouse/sce-execution-observation-contract.md` |
| `session.compaction.started` has `inputID` only for a manual compaction. `session.compaction.ended` never has it. A manual `session.compaction.failed` has it. | `schema/src/session-event.ts`; `core/src/session/compaction.ts`; OC-E20; OC-E39 |
| One session never runs two compactions at once. The event `tokens` are the total of all model calls of the compaction. | `core/src/session/compaction.ts` |

A planning run passed the current SCE fixture and the target payloads through the real classification and approval functions. Every current request and consumption row became type only. The target request rows and the manual compaction row were approved with all fields. The target usage rows kept all counters and lost only `snapshot` and `source`. A second run passed the target manual compaction row through the transform and gave the column values of the [Control Plane check](#control-plane-check).

### Payload changes

| Fact | Before | After, in the export |
|---|---|---|
| Request key | `{"harness":"opencode","session_id":"ses_…","assistant_message_id":"msg_…"}` | `{"harness":"opencode","session_id":"ses_…","source":"assistant_message","native_id":"msg_…"}` |
| Cumulative usage | `{"type":"session_usage_snapshot","snapshot":{…},"source":"session.usage.updated","tokens":{…}}` | `{"type":"session_usage_reported","snapshot":{…},"source":"session.usage.updated","tokens":{…}}` |
| Manual compaction | `{"type":"session_consumption_observed","consumption":{…},"kind":"compaction","model_id":"…","trigger":"manual","usage":{…}}` | `{"type":"request_ended","request":{"harness":"opencode","session_id":"ses_…","source":"compaction_input","native_id":"<inputID>"},"kind":"compaction","model_id":"…","outcome":"completed","usage":{…}}` |
| Automatic compaction | `session_consumption_observed` | `session_consumption_observed`, with its native `event_id` |

## Acceptance criteria

- [x] AC1: Every exported OpenCode request and link row has a request key with `harness`, `session_id`, `source`, and `native_id`. For a model step, `source` is `assistant_message` and `native_id` is the native `assistantMessageID`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace`; the same command with `services::hooks`
- [x] AC2: Each `session.usage.updated` event is stored and exported once as `session_usage_reported`, with its native `snapshot` key, its `source`, and unchanged cumulative counters. Equal totals of two events stay two rows with different observation IDs.
  - Validate: the commands of AC1; `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [x] AC3: Manual and automatic compactions with `tokens` are each stored locally as one `session_consumption_observed` row with the native `event_id`. No compaction creates a local request, link, or turn.
  - Validate: the commands of AC2
- [x] AC4: A manual compaction with a native `inputID` is exported as one `request_ended` row with `kind: "compaction"`, `source: "compaction_input"`, and the `inputID` as `native_id`. The row keeps its local `observation_id`. It has no `request_started` or `request_turn_linked` row.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace`
- [x] AC5: A compaction without a native `inputID` is exported as `session_consumption_observed`. No identity is derived, and the `event_id` is never used as a `native_id`.
  - Validate: the command of AC4; the plugin tests of AC2
- [x] AC6: The Control Plane transformer at `23b8c06b` approves every row of the exported `opencode.jsonl` fixture, with two named exceptions. The automatic compaction row becomes type only. The `session_usage_reported` rows lose only `snapshot` and `source`.
  - Validate: the [Control Plane check](#control-plane-check)
- [x] AC7: Codex, Claude, and Pi payloads, observation IDs, and fixtures are unchanged, and no migration is added.
  - Validate: `git diff origin/main -- cli/src/services/agent_trace_export/fixtures/execution_observations/{codex,claude,pi}.jsonl cli/src/services/agent_trace_export/fixtures/shared_contract_v1 cli/migrations` is empty; the command of AC4
- [x] AC8: The decision record and the fixture README state the remote compaction representation, the exclusion of `source: "compaction_input"` from ordinary model request counts, and the non-additive cumulative usage.
  - Validate: inspect `context/decisions/2026-12-23-opencode-keys-and-non-additive-session-usage-snapshots.md` and `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`
- [x] AC9: The installed plugin copy equals the plugin source.
  - Validate: `cmp config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`
- [x] AC10: The plugin holds at most one compaction `inputID` for each tracked session, inside the existing limit of 4,096 tracked sessions. It clears the `inputID` when the compaction ends or fails, with or without `tokens`, when a new compaction starts, and when the session is deleted or moved.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [x] AC11: The Control Plane transform at `23b8c06b` maps the exported manual compaction row to the warehouse columns that the [Control Plane check](#control-plane-check) lists.
  - Validate: step 6 of the [Control Plane check](#control-plane-check)

### Control Plane check

Run the check in a disposable copy. Do not run it in a Control Plane checkout, and do not change one.

1. Extract `gh api repos/crocoder-dev/control-plane/tarball/23b8c06b51a571c661ecb345cd3e47a9a79df354` into a new temporary directory.
2. In that directory, run `nix shell nixpkgs#nodejs nixpkgs#pnpm -c pnpm install --frozen-lockfile --ignore-scripts --filter '@repo/event-dwh-transformer...'`.
3. Run `nix shell nixpkgs#nodejs nixpkgs#pnpm -c pnpm --filter '@repo/event-dwh-transformer^...' run build`.
4. In `apps/event-dwh-transformer`, add a temporary script under `src/testing/`. For each row of the SCE `opencode.jsonl`, the script must pass `payload`, `harness`, and `agentId` to `classifyAgentObservationPayload`. It must then pass the result to `approveAgentObservationPayload` with `SecretSanitizerLive`, and compare the approved payload with the exported payload.
5. Run the script with `nix shell nixpkgs#nodejs -c node --import tsx <script> <fixture>`. The `tsx` command itself can fail when `TMPDIR` is long.
6. In the same directory, add a second temporary script. It must read the manual compaction row from the SCE `opencode.jsonl`, pass it to `sceObservationsBatch`, and pass the resulting record to `agentObservationRow`. Run it as in step 5. The script must fail unless the row has these column values:

   | Column | Expected value |
   |---|---|
   | `observation_type` | `request_ended` |
   | `request_key` | `{"harness":"opencode","native_id":"msg_2711085cb0010274HZULdS6Cfp","session_id":"ses_d8eef9d63ffeDHpBrz3NL7olXe","source":"compaction_input"}` |
   | `kind` | `compaction` |
   | `usage_state` | `final` |
   | `usage_input_tokens`, `usage_output_tokens` | `5017`, `200` |
   | `usage_cache_read_tokens`, `usage_cache_write_tokens` | `768`, `0` |
   | `usage_reasoning_tokens` | `0` |
   | `usage_total_tokens`, `turn_key`, `consumption_key` | `null` |

   This check covers the transform and the row for the ClickHouse insert. It does not run ClickHouse.

### Full validation

- `nix run .#pkl-check-generated`
- `nix flake check`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract`
- `git diff --check`

### Context sync

- T01 — `context/sce/agent-trace-execution-observations.md` and `context/sce/opencode-execution-observations.md`: the OpenCode request key with `source` and `native_id`.
- T02 — `context/sce/agent-trace-execution-observations.md`, `context/sce/opencode-execution-observations.md`, `context/sce/agent-trace-export-readers.md`, and the `context/context-map.md` entries that name `session_usage_snapshot`: the type `session_usage_reported`, its non-additive rule, and the fields that the warehouse drops.
- T03 — `context/sce/agent-trace-execution-observations.md`, `context/sce/opencode-execution-observations.md`, and `context/sce/opencode-agent-trace-plugin-runtime.md`: the `input_id` pairing and its clearing rules, the remote projection, and the request count rule.
- T03 — `context/sce/agent-trace-export-readers.md`: the accepted Control Plane contract in place of the requested SCE-212 support, and the type-only result for automatic compactions.
- T03 — `context/context-map.md`: the entry of the updated decision record.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** the OpenCode types in `cli/src/services/agent_trace_db/`, the OpenCode intake, the OpenCode plugin and its installed copy, the remote projection, `opencode.jsonl` and its README, the outbound contract test, the named tests, and the named decision record.
- **Out of scope:** Control Plane changes; new OpenCode lifecycle observations; an update of the vendored Control Plane contract in SCE; the deferred cross-directory event isolation defect of `opencode-turn-request-capture`.
- **Constraints:** Do not change the turn and request correlation. Do not add a table, a migration, or a dependency. Do not derive an identity or a token count. Do not commit or push.
- **Non-goal:** per-compaction usage in the warehouse for automatic compactions. Their tokens reach it only inside the cumulative session totals.

## Assumptions

- The OpenCode variants change in the stored payload, not only in the export. No SCE release contains them, and a second remote type for the same key would add code without a benefit. The IDs of OpenCode request, link, usage, and compaction rows therefore change.
- A development database can hold OpenCode rows with the earlier payloads. The export withholds such rows with its existing warning. The plan adds no conversion.
- The plugin fact kinds and `assistant_message_id` in the plugin payload stay unchanged. The intake maps them to the contract.
- The request `kind` stays `assistant_message`.
- The approval says to update the existing decision record. T03 therefore edits the 2026-12-23 record in place, although decision records are normally immutable. The record is part of the unmerged PR #393.
- `context/reports/harness-capabilities/fixtures/opencode/OC-E39/observations.jsonl` is evidence of a past run and stays unchanged.

## Task stack

- [x] T01: `Use source and native_id in the OpenCode request key` (status:done)
  - Task ID: T01
  - Scope: In — `RequestKey::OpenCode { session_id, source, native_id }`, with a source enum of `assistant_message` and `compaction_input`; the intake mapping; the affected tests; the request and link rows of `opencode.jsonl` and their observation IDs; the request key text in the fixture README. Out — the plugin, the usage variant, and the use of `compaction_input`.
  - Dependencies: none
  - Done when: OpenCode request and link rows serialize the key as `harness`, `session_id`, `source`, `native_id`, in this order. An empty `native_id` rejects the fact. An over-bound `native_id` withholds the row from the export. The fixture equals the export of the stored rows.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace`; the same command with `services::hooks` and with `outbound_contract`; the AC7 diff is empty
  - Completed: 2026-12-24
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl`, `cli/src/services/hooks/opencode_observation/mod.rs`, `cli/src/services/hooks/opencode_observation/tests.rs`, `context/plans/opencode-control-plane-contract-alignment.md`
  - Result: `RequestKey::OpenCode` is `{ session_id, source, native_id }`. The new `OpenCodeRequestSource` has `assistant_message` and `compaction_input`. The intake maps the unchanged plugin field `assistant_message_id` to `native_id` with `source: assistant_message`. Nothing emits `compaction_input`. The seven request and link rows of `opencode.jsonl` have the new key and new observation IDs. The other nine rows are unchanged.
  - Verify outcome: `agent_trace` passed (248 tests), `services::hooks` passed (346 tests), and `outbound_contract` passed (2 tests). The AC7 diff is empty. Clippy for all targets reported no warning. The format check and `git diff --check` passed. The full CLI suite and `nix flake check` were not run.
  - Done-check evidence: `native_facts_export_the_contract_rows_next_to_conversation_rows_once` compares exported rows, except `sourceRowId` and `observedAtMs`, with the fixture, whose IDs were computed outside the Rust code as the SHA-256 of each payload string, so it also proves the field order. `each_malformed_fact_is_skipped_without_its_siblings` covers an empty ID. The new `opencode_request_projection_withholds_invalid_native_ids_and_the_earlier_key` covers an empty and an over-bound `native_id`, an unknown `source`, the earlier key, and an ID at the bound. Test cleanup on 2026-12-28: at completion, a dedicated export mapping test gave the fixture evidence. It was removed as redundant, because the named integration test compares the same rows. The Codex, Claude, and Pi fixture tests cover the two excepted columns through the shared export reader.
  - Context impact: domain — the OpenCode request key of the execution observation contract has new fields.
  - Notes: The 2026-12-23 decision record still names `RequestKey::OpenCode { session_id, assistant_message_id }`. T03 must correct this key when it edits the record.
  - Context synchronization: synced

- [x] T02: `Report cumulative OpenCode usage as session_usage_reported` (status:done)
  - Task ID: T02
  - Scope: In — rename of the `session_usage_snapshot` variant to `session_usage_reported`, with unchanged `snapshot`, `source`, and `tokens`; the affected tests; the type list of the outbound contract test; the usage rows of `opencode.jsonl` and their observation IDs; the usage text in the fixture README. Out — the plugin fact `usage_snapshot`, and any calculation of differences.
  - Dependencies: T01
  - Done when: No Rust code or OpenCode fixture row uses the type `session_usage_snapshot`. A usage row keeps its native event ID, and equal totals of two events have different observation IDs. The README states that totals are cumulative and must not be added to other usage, and that the warehouse drops `snapshot` and `source`.
  - Verify: the commands of T01; `grep -rn session_usage_snapshot cli/src` finds nothing
  - Completed: 2026-12-24
  - Files changed: `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/hooks/claude_observation.rs`, `cli/src/services/hooks/opencode_observation/mod.rs`, `cli/src/services/sync/sync.rs`, `context/plans/opencode-control-plane-contract-alignment.md`
  - Result: The variant is `AgentObservationPayload::SessionUsageReported` and serializes as `session_usage_reported`. `snapshot`, `source`, and `tokens` are unchanged. The three usage rows of `opencode.jsonl` have the new type and new observation IDs. The README states the non-additive rule and the fields that the warehouse drops. The plugin fact `usage_snapshot` is unchanged.
  - Verify outcome: `agent_trace` passed (248 tests), `services::hooks` passed (346 tests), and `outbound_contract` passed (2 tests). The AC7 diff is empty. `grep -rn session_usage_snapshot cli/src` found nothing. Clippy for all targets, the format check, and `git diff --check` passed. The full CLI suite, `nix flake check`, and the Control Plane check were not run.
  - Done-check evidence: `native_facts_export_the_contract_rows_next_to_conversation_rows_once` compares exported rows, except `sourceRowId` and `observedAtMs`, with the fixture, whose new IDs were computed outside the Rust code as the SHA-256 of each payload string. `equal_opencode_usage_totals_stay_separate_per_session_and_event` stores equal totals of two events as separate rows and stores nothing on replay. The README text was inspected. Test cleanup on 2026-12-28: at completion, a dedicated export mapping test gave the fixture evidence. It was removed as redundant, because the named integration test compares the same rows. The Codex, Claude, and Pi fixture tests cover the two excepted columns through the shared export reader.
  - Context impact: domain — the cumulative usage type of the execution observation contract has a new name.
  - Notes: The 2026-12-23 decision record still names `session_usage_snapshot`, and it says that downstream storage must keep `snapshot` and `source`. T03 must correct both when it edits the record.
  - Context synchronization: synced

- [x] T03: `Export manual OpenCode compactions as compaction_input requests` (status:done)
  - Task ID: T03
  - Scope: In — the plugin keeps the `inputID` of a manual `session.compaction.started` as one optional field of the existing bounded session state, and sends it as `input_id`; the clearing rules of AC10; for a failed compaction, it uses the `inputID` of the event and sends the native `error`; optional `input_id` and `outcome` on the local consumption variant; the remote projection; plugin, intake, and export tests; the installed plugin copy; the compaction rows of `opencode.jsonl`; the fixture README; the 2026-12-23 decision record. Out — turn and request correlation, compaction lifecycle rows, and a `request_started` row.
  - Dependencies: T01, T02
  - Done when:
    - The local row of each compaction with `tokens` is `session_consumption_observed`. `outcome` is `completed` for an ended compaction, `cancelled` for a failed one with error type `aborted`, and otherwise `failed`. Pi consumption payloads are byte-identical.
    - The export projects an OpenCode compaction with `input_id` as AC4 states, with the native model, outcome, and usage. An over-bound `input_id` withholds the row. A compaction without `input_id` stays consumption.
    - The plugin clears the `inputID` as AC10 states. A new `session.compaction.started` replaces it, or clears it when the event has no `inputID`. The clearing does not depend on `tokens`. Tests cover an ended and a failed compaction without `tokens`, a new start without a terminal event, `session.deleted`, and `session.moved`. Each test shows that a later compaction does not get the earlier `inputID`.
    - An `inputID` is never used for another compaction. Tests cover a manual compaction, an automatic compaction, an automatic compaction after a manual one, a failed manual compaction, and an ended compaction without an observed start.
    - `opencode.jsonl` holds the OC-E20 manual compaction as `request_ended` and the OC-E39 automatic compaction as `session_consumption_observed`.
    - The decision record and the README state the rules of AC8. They also state that one compaction request can total several model calls, that the projection drops `trigger` and `event_id`, and that the local payload defines the `observation_id`. The record limits "A compaction never becomes a request" to local storage.
  - Verify: the commands of T01; `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`; the `cmp` command of AC9; all steps of the [Control Plane check](#control-plane-check)
  - Completed: 2026-12-24
  - Files changed: `.opencode/sce-plugins/sce-agent-trace/index.ts`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/hooks/opencode_observation/mod.rs`, `cli/src/services/hooks/opencode_observation/tests.rs`, `cli/src/services/hooks/pi_observation/mod.rs`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `context/decisions/2026-12-23-opencode-keys-and-non-additive-session-usage-snapshots.md`, `context/plans/opencode-control-plane-contract-alignment.md`
  - Result: The plugin keeps the `inputID` of a compaction start in the optional `compactionInputId` of the bounded session state, and takes it at the terminal event before it checks `tokens`. A failed compaction uses only its own `inputID`. The local consumption variant has optional `input_id` and `outcome`, after `trigger`. The export maps an OpenCode consumption row with `input_id` to `request_ended` with `source: compaction_input`. Row 12 of `opencode.jsonl` is this projection, and the new row 17 is the OC-E39 automatic compaction. The README and the decision record state the rules of AC8.
  - Verify outcome: `agent_trace`, `services::hooks`, and `outbound_contract` passed (591 tests in one run). The plugin tests passed (103 tests). The AC9 `cmp` and the empty AC7 diff passed. All six steps of the Control Plane check passed at `23b8c06b`: 13 rows kept all fields, the three usage rows lost only `snapshot` and `source`, the automatic compaction row became type only, and the manual compaction row had every listed column value. Clippy for all targets, the Rust format check, Biome, `tsc` for the plugin, and `git diff --check` passed. The full CLI suite, `nix flake check`, and `nix run .#pkl-check-generated` were not run.
  - Done-check evidence: `each_compaction_stores_one_consumption_row_with_its_input_and_outcome` covers the three outcomes in local storage. `opencode_compaction_projection_requires_a_valid_input_id_for_a_request` covers the kept observation ID, an empty, an at-bound, and an over-bound `input_id`, and a row without it. Fourteen plugin cases cover the pairing and the clearing rules, including `session.deleted` and `session.moved`. The Pi fixture test and the empty AC7 diff show unchanged Pi payloads. The new fixture IDs were computed outside the Rust code as the SHA-256 of each local payload string. `native_facts_export_the_contract_rows_next_to_conversation_rows_once` compares the export of the native facts with the fixture.
  - Context impact: domain — the compaction facts, the local consumption variant, and the remote compaction representation changed.
  - Notes: The plugin uses the kept `inputID` of an ended compaction only when its `reason` is `manual`. Without this check, an automatic compaction whose start was not observed could get the ID of an earlier compaction. A stored row with `input_id` but without `outcome` is exported with the outcome `unknown`. The intake never writes such a row. The error text of a failed compaction is not stored.
  - Context synchronization: synced

## Open questions

None. The user approved the compaction representation, and the planning run proved the target payloads against the Control Plane transformer.

## Validation Report

**Status:** validated

**Date:** 2026-12-24

### Commands run

- `nix run .#pkl-check-generated` -> exit 0 (181 generated files passed)
- `nix flake check` -> exit 0 (all checks passed, for x86_64-linux only)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract` -> exit 0 (2 passed)
- `git diff --check` and `git diff --cached --check` -> exit 0 (no whitespace errors)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace` -> exit 0 (249 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks` -> exit 0 (347 passed)
- `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin` -> exit 0 (103 passed)
- `cmp config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts` -> exit 0 (files are equal)
- `git diff origin/main` for the AC7 paths -> exit 0 (empty)
- Control Plane check at `23b8c06b`, step 5 script -> exit 0 (17 rows, 0 mismatches)
- Control Plane check at `23b8c06b`, step 6 script -> exit 0 (12 of 12 columns match)

### Success-criteria verification

- [x] AC1: Every exported OpenCode request and link row has a request key with `harness`, `session_id`, `source`, and `native_id`. For a model step, `source` is `assistant_message` and `native_id` is the native `assistantMessageID`. -> `agent_trace` and `services::hooks` tests passed; the seven request and link rows for model steps in `opencode.jsonl` have the four key fields, with `source: assistant_message`
- [x] AC2: Each `session.usage.updated` event is stored and exported once as `session_usage_reported`, with its native `snapshot` key, its `source`, and unchanged cumulative counters. Equal totals of two events stay two rows with different observation IDs. -> `agent_trace`, `services::hooks`, and plugin tests passed; `equal_opencode_usage_totals_stay_separate_per_session_and_event` covers equal totals; no `session_usage_snapshot` in `cli/src`
- [x] AC3: Manual and automatic compactions with `tokens` are each stored locally as one `session_consumption_observed` row with the native `event_id`. No compaction creates a local request, link, or turn. -> `services::hooks` and plugin tests passed; `each_compaction_stores_one_consumption_row_with_its_input_and_outcome` compares the complete stored rows
- [x] AC4: A manual compaction with a native `inputID` is exported as one `request_ended` row with `kind: "compaction"`, `source: "compaction_input"`, and the `inputID` as `native_id`. The row keeps its local `observation_id`. It has no `request_started` or `request_turn_linked` row. -> `agent_trace` tests passed; `opencode_compaction_projection_requires_a_valid_input_id_for_a_request` and fixture row 12 show one `request_ended` row with the local `observation_id`
- [x] AC5: A compaction without a native `inputID` is exported as `session_consumption_observed`. No identity is derived, and the `event_id` is never used as a `native_id`. -> `agent_trace` and plugin tests passed; fixture row 17 stays `session_consumption_observed` with its `event_id`
- [x] AC6: The Control Plane transformer at `23b8c06b` approves every row of the exported `opencode.jsonl` fixture, with two named exceptions. The automatic compaction row becomes type only. The `session_usage_reported` rows lose only `snapshot` and `source`. -> Control Plane check at `23b8c06b`: 17 rows, 0 mismatches; 13 rows kept all fields, 3 usage rows lost only `snapshot` and `source`, and the automatic compaction row became type only
- [x] AC7: Codex, Claude, and Pi payloads, observation IDs, and fixtures are unchanged, and no migration is added. -> the `git diff origin/main` of the named paths is empty; `agent_trace` tests passed
- [x] AC8: The decision record and the fixture README state the remote compaction representation, the exclusion of `source: "compaction_input"` from ordinary model request counts, and the non-additive cumulative usage. -> inspected the decision record and the fixture README; both state the three rules
- [x] AC9: The installed plugin copy equals the plugin source. -> `cmp` exit 0
- [x] AC10: The plugin holds at most one compaction `inputID` for each tracked session, inside the existing limit of 4,096 tracked sessions. It clears the `inputID` when the compaction ends or fails, with or without `tokens`, when a new compaction starts, and when the session is deleted or moved. -> plugin tests passed (103), including the pairing and clearing cases; inspected the plugin: one optional field in the bounded session map
- [x] AC11: The Control Plane transform at `23b8c06b` maps the exported manual compaction row to the warehouse columns that the [Control Plane check](#control-plane-check) lists. -> step 6 of the Control Plane check: all 12 columns have the expected values

### Failed checks and follow-ups

- None.

### Residual risks

- The Control Plane check covers the transform and the insert row. ClickHouse was not run.
- The validation used recorded native values and synthetic events. It did not run a live OpenCode session.
- The Control Plane contract at `23b8c06b` must be deployed before an SCE release ships OpenCode capture. The deployment was not checked.
- A manual compaction whose start SCE did not observe is exported as consumption, so the warehouse keeps only its type.
