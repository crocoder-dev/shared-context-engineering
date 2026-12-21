# Plan: sce-209-claude-turn-request-attribution

## Change summary

SCE-209 is PR 4/9 of the Harness Parity module. The GitHub PR title is "Implement Claude turn and request attribution". Branch: `feat/sce-209-claude-turn-request-attribution`. The branch is stacked on PR #386 (SCE-206, branch `fix/sce-206-claude-usage-capture`, head `36c83c15`). SCE-206 has not merged, and its fork-copy origin and `model_call` reader are prerequisites. The user approved stacking. The PR targets `fix/sce-206-claude-usage-capture` and is retargeted to `main` after #386 merges. SCE-208 (PR 3) is on `main`.

This plan extends existing behavior: Claude becomes a second producer of the SCE-208 execution observations, next to Codex. It adds no table, migration, sync path, or Claude-specific pipeline. The design rests on CL-E31, CL-E35, and CL-E36 for Claude Code 2.1.346 (`context/reports/harness-capabilities/execution-contract-validation.md` at `29a478a3`). Those findings are version-bound evidence. Legacy Claude usage and invocation-time capture stay unchanged.

T06 extends the `claude.jsonl` export contract fixture with one `request_ended` supersession scenario: a `provisional` row and a `final` row that share one `request` key. Downstream consumers (SCE-212, SCE-213) can then test the supersession rule against the contract fixture. The producer-side test `claude_execution_provisional_and_final_snapshots_share_one_request_key` already covers the producer behavior. No committed 2.1.346 transcript holds such a pair, so the user chose a synthetic pair that the README marks as illustrative.

T07 closes a gap in the T02 reader tests. `claude_request_attribution_native_timing_comes_from_the_referenced_api_request` writes an `api-request` record `api-2` with the timestamp `"not a time"`, but no assistant record references `api-2`. The test therefore never exercises an invalid timestamp. The reader already drops an unparseable `api-request` timestamp: `TranscriptChainIndex::observe` keeps an `api-request` only when `record_timestamp_ms` returns a value. T07 changes tests only.

T08 to T12 simplify the T02 request attribution and close two gaps. T08 fixes a regression: a wrongly typed attribution field now makes serde drop the whole transcript record, so the record also loses its usage snapshot. T09 replaces `RequestCollector`, `RequestRecordLinks`, and `ClaudeTurnAttribution` with one message-keyed map and a `Result<BTreeSet<String>, WalkError>`. T10 consolidates repeated tests into a table. T11 memoizes successful walks with their distance, so the walk is no longer quadratic in chain length and keeps the 10 000-record limit; a seeded property test compares it with the original walk. T12 checks execution rows against the vendored Control Plane contract instead of skipping them. The export contract and every `exec-` ID stay unchanged. The only behavior change: an unresolved message reports its first walk failure, not every walk end.

### Contract additions (implemented in T01)

- `TurnKey::Claude { prompt_id }`. The hook `prompt_id` equals the transcript `turnPromptId` (CL-E31). It is a UUID, so the key holds no session.
- `RequestKey::Claude { source: ClaudeRequestSource, native_id }`, with `ClaudeRequestSource` = `api_message` | `model_call`:
  - `api_message`: `native_id` is `message.id` (`msg_…`). Parallel-block records share it.
  - `model_call`: `native_id` is `came.requestId` (`req_…`). It has no `msg_` id, and SCE never generates one.
- `request_ended` gains three optional fields. Each is omitted when absent, so Codex payloads and their `exec-` IDs stay byte-identical:
  - `api_request_id`: the assistant record's `requestRef`, which is the Claude `api-request.id`.
  - `provider_request_id`: the assistant record's `requestId` (`req_…`). It is absent for `model_call`, because the key already holds `came.requestId`.
  - `started_at_ms`: the native `api-request.timestamp`, reached through the record's `requestRef`. It is absent when not linked. Transcript write time stays in the legacy `claude_model_invocation_time` row.

### Claude mapping (T02 and T03)

- Turn facts come from `sce hooks claude-observation`: `turn_started` on `UserPromptSubmit`, `turn_ended{completed}` on `Stop`, and `turn_ended{interrupted}` on `Interrupt`. Each is keyed by the hook `prompt_id`. CL-E31 runs C and H delivered `Interrupt` with `prompt_id`.
- Request-to-turn links come from the transcript. The reader walks `parentUuid` from an assistant record to the nearest `user` record with `turnPromptId`. For a sidechain, it uses the root record's `promptId`. The walk is bounded and reports a missing parent, a cycle, a chain root, or an exceeded bound explicitly. It never matches by timestamp or text.
- Claude `request_ended`:
  - `kind`: `assistant_message` for an API message (an SCE label, because Claude has no native kind), or the native `model_call` `source` string (`compact`). When `source` is absent, `kind` is `model_call`.
  - `usage`: `final` when `stop_reason` is present, otherwise `provisional`. A `model_call` with `isAborted: true` is `provisional`.
  - `outcome`: `completed` with a `stop_reason`, `cancelled` when `isAborted: true`, and `unknown` otherwise.
  - Counters: `input_tokens`, `output_tokens`, `cache_read_input_tokens` → `cache_read_tokens`, and `cache_creation_input_tokens` → `cache_write_tokens`. `reasoning_tokens` and `total_tokens` stay absent. The raw 5m/1h split and `iterations` stay in the legacy `claude_model_usage` row.
  - `response_id`: absent. For `api_message` the key already holds `message.id`.
- Fork copies (`requestSessionId != sessionId`) produce no request fact and no link fact.

### Legacy and new overlap for SCE-213

`claude_model_usage` and `request_ended{RequestKey::Claude{source: api_message}}` describe the same API message. The join key is `message_id` = `native_id`. A consumer must count usage once per message: `request_ended` carries the usage state and normalized counters, and the legacy row carries the raw cache TTL and iteration detail. Compaction has no legacy row.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the check that proves it. `/validate` runs these checks; no task in the stack performs final validation.

- [x] AC1: CL-E31 attribution holds on the rebuilt 2.1.346 transcript fixtures. Sequential and identical-text prompts link to their own `turnPromptId`. The parallel-block records of one message yield one request and one link. Fork copies yield no request or link. Background subagent messages link to the spawning prompt through the sidechain root `promptId`. A compact boundary, a missing parent, a cycle, and an over-bound walk stay unattributed. Every transcript prefix that ends at a prompt record yields the same links as the full file.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution`
- [x] AC2: Capture is replay-safe. Capturing the same transcript twice, or on several hooks, adds no execution row. A repeated `UserPromptSubmit` with the same `prompt_id` stores one `turn_started`. A provisional snapshot and its final snapshot remain two `request_ended` facts with one key. A turn without a delivered `Stop` or `Interrupt` has no `turn_ended`, and `StopFailure` writes no `turn_ended`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution`
- [x] AC3: The CL-E36 compaction call is stored as one `request_ended` with `source: model_call`, `native_id` `req_…`, `kind: compact`, final usage, the `sent` model, and no link. The CL-E36 fork capture stores no request fact for the copied interrupted message.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution`
- [x] AC4: Codex execution rows, their IDs, and the `codex.jsonl` export are unchanged. Claude legacy usage and invocation-time capture are unchanged. The export reader output for Claude execution rows equals `claude.jsonl`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`
- [x] AC5: One bounded real headless multi-prompt Claude run gives request counts and links that match its transcript, and a missing link or terminal event stays absent. The run takes at most 120 s, uses a scratch config with sync disabled and a freshly built SCE, and records the Claude Code and SCE versions. No raw transcript is committed.
  - Validate: manual run; inspect `agent_observations` execution rows against the transcript and record the result in the validation report.

- [x] AC6: The execution contract states how `request_ended` rows that share one `request` key resolve. A `final` row supersedes every `provisional` row with the same key, and a consumer counts one request and one usage per key. The rule for a key with only `provisional` rows is stated, and the decision is recorded as an ADR.
  - Validate: review `context/sce/agent-trace-execution-observations.md`, `context/sce/claude-execution-observations.md`, the `execution_observations` fixture README, and the new ADR under `context/decisions/`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution`
- [x] AC7: `claude.jsonl` holds exactly two `request_ended` rows with one synthetic `api_message` `request` key: one with `usage.state: provisional` and one with `usage.state: final`. The two rows have different `observationId` values, and each `observationId` is `exec-` plus the SHA-256 of its `payload`. The nine rows from T04 keep their `sourceRowId`, `observationId`, and `payload` values. The fixture README names the pair as a synthetic scenario, states that its values are not native, and states the expected consumer result: one request, with the `final` usage. The export reader output for the Claude rows equals `claude.jsonl`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation`; `git diff main -- cli/src/services/agent_trace_export/fixtures/execution_observations/claude.jsonl` shows only appended lines after the T04 rows; review the README scenario list and the synthetic-values note.
- [x] AC8: An assistant record whose `requestRef` names an `api-request` record with an unparseable `timestamp` yields a request entry with that `api_request_id` and no `started_at_ms`. The valid-reference and missing-reference cases of the same test keep their current assertions. No production code changes.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution_native_timing_comes_from_the_referenced_api_request`; `git diff -- cli/src` lists only `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`.
- [x] AC9: A transcript record with malformed attribution metadata keeps its usage capture. When `id`, `uuid`, `parentUuid`, `isSidechain`, `promptId`, `turnPromptId`, or `requestRef` has an unexpected JSON type, the reader returns the same usage snapshots and invocation times as for the record without that field. The malformed field is treated as absent for attribution.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution_malformed_metadata`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript`
- [x] AC10: Request collection uses one map keyed by message ID, and the reader returns the requests as an unordered `HashMap<String, ClaudeTranscriptRequest>` keyed by message ID. No caller depends on request order, and no `first_seen` index remains. `RequestCollector`, `RequestRecordLinks`, `ClaudeTurnAttribution`, and `message_attribution` no longer exist. `PendingRequest` remains. `ClaudeTranscriptRequest.attribution` is `Result<BTreeSet<String>, WalkError>`, built with `collect`, and it holds the first walk failure in record order when any record of the message does not resolve. Besides the first-failure attribution, the only behavior change is that `request_turn_linked` rows of one capture are inserted in map order, so their local `sourceRowId` order can vary. Their `observationId` values, the exported payloads, and `claude.jsonl` are unchanged.
  - Validate: `rg -n 'RequestCollector|RequestRecordLinks|ClaudeTurnAttribution|ClaudeTurnWalkEnd|message_attribution|first_seen' cli/src context/sce` returns no match; `rg -n 'struct PendingRequest' cli/src/services/hooks/claude_transcript/request_attribution.rs` returns one match; `rg -n 'requests: HashMap<String, ClaudeTranscriptRequest>' cli/src/services/hooks/claude_transcript.rs` returns one match; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation`
- [x] AC11: The turn walk memoizes each successful resolution with its prompt ID and its distance in records. One `read_usage_from` call owns the memo, and no state survives across hook executions. For random chain graphs with prompts, sidechain roots, missing parents, cycles, and chains near the step limit, and for random resolution orders, the memoized walk returns the same per-record result as the original unmemoized walk, including `BoundExceeded` at the same limit.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution_memoized_walk_matches_reference`
- [x] AC12: The request attribution tests have no repeated single-case tests. The synthetic walk cases (missing parent, cycle, chain root, walk bound, `turnPromptId` only on `user`, nearest prompt wins, combined records of one message) run as one table-driven test. Every case covered before T10 is still covered.
  - Validate: inspect `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`: each case listed above is a row of a table, and a diff against the T09 commit's version of the file shows no lost case; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution`
- [x] AC13: The sync outbound contract tests check every execution observation row against the vendored Control Plane contract. They do not skip a row by its `exec-` prefix. Each row passes every envelope rule, and the only accepted violations are the named, expected gaps of the vendored contract. Any other violation fails the test.
  - Validate: `rg -n 'starts_with\(EXECUTION_OBSERVATION_ID_PREFIX\)' cli/src/services/sync/sync.rs` returns no `continue` skip; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract`
- [x] AC14: The export contract and existing capture behavior are unchanged. `claude.jsonl` and `codex.jsonl` are byte-identical, and the Claude, Codex, usage, and invocation-time tests pass.
  - Validate: `git diff 9775a4aa6 -- cli/src/services/agent_trace_export/fixtures/` is empty; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_invocation`
- [x] AC15: Durable context describes the simplified reader without duplicated rules. `context/sce/claude-transcript-readers.md` states the lenient attribution fields, the `Result` attribution with the first failure, and the memoized walk. The glossary links to the walk rule instead of restating it. `context/sce/agent-trace-execution-observations.md` states how the contract tests check execution rows against the Control Plane contract.
  - Validate: inspect the three named files; `rg -n 'Unattributed|every walk end' context/sce` returns no match.


### Full validation

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- T01 — `context/sce/agent-trace-execution-observations.md`: the Claude keys, `ClaudeRequestSource`, the three optional `request_ended` fields, and their projection rules.
- T02 — `context/sce/claude-model-resolver.md`: the usage reader also returns per-message request attribution and native timing, the walk rule, its bound, and its unattributed results.
- T02 — `context/sce/agent-trace-capture-glossary.md`: the terms prompt record and request-to-turn attribution.
- T02 — `context/sce/claude-hook-payload-fixtures.md`: the rebuilt CL-E31 transcript fixtures and the marked bridge records.
- T03 — `context/sce/agent-trace-execution-observations.md`: Claude as a producer, the Claude mapping, and the SCE-213 overlap rule.
- T03 — `context/sce/agent-trace-hooks-command-routing.md`: `claude-observation` turn, request, and link capture, the `Interrupt` registration, and the `model_call` reader caller.
- T04 — `context/sce/agent-trace-execution-observations.md`: the `claude.jsonl` export contract fixture.
- T05 — `context/sce/agent-trace-execution-observations.md` and `context/sce/claude-execution-observations.md`: the `request_ended` supersession rule per `request` key, linked to its ADR.
- T06 — `context/sce/agent-trace-execution-observations.md`: `claude.jsonl` uses native CL-E31 and CL-E36 values, except one synthetic provisional-and-final pair that shows the supersession rule for consumer contract tests.
- T07 — `context/sce/claude-transcript-readers.md`: `started_at_ms` is also absent when the referenced `api-request` record has a missing, non-string, unparseable, or pre-1970 `timestamp`. The file now states only the case where the record is not in the file.
- T08 — `context/sce/claude-transcript-readers.md`: an attribution field with an unexpected JSON type is treated as absent, and the record still yields its usage snapshot and invocation time.
- T09 — `context/sce/claude-transcript-readers.md`: `attribution` is `Result<BTreeSet<String>, WalkError>`; a message holds every distinct prompt ID, or the first walk failure in record order. Remove the `Attributed`/`Unattributed` wording.
- T09 — `context/sce/agent-trace-capture-glossary.md`: the request-to-turn attribution entry defines the term and links to the walk rule in `claude-transcript-readers.md` instead of restating it.
- T11 — `context/sce/claude-transcript-readers.md`: the walk memoizes each successful resolution with its distance within one read, and the step limit applies to the full chain length.
- T12 — `context/sce/agent-trace-execution-observations.md` and `context/sce/agent-trace-export-readers.md`: the `outbound_contract` sync tests check execution rows against the vendored Control Plane contract and accept only the named expected gaps.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`. A completed task must be `synced` before another task can start or the plan can finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition** beside the status. Never infer `synced` from conversation history; write every lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/mod.rs` and `remote_observation.rs`; `cli/src/services/hooks/claude_transcript.rs`; `cli/src/services/hooks/claude_observation.rs`; `config/pkl/renderers/claude-content.pkl` (the `Interrupt` registration); transcript fixtures under `cli/src/services/hooks/fixtures/claude/2.1.346/` and their README; the export fixture `cli/src/services/agent_trace_export/fixtures/execution_observations/claude.jsonl` and its README; the tests of these modules.
- **Out of scope:**
  - Migrating the Claude legacy lifecycle variants to the shared lifecycle variants (SCE-215 coordination, to avoid duplicate lifecycle facts).
  - A `StopFailure` outcome: no payload evidence exists, and `TurnOutcome` has no `failed`. A failed turn therefore has no `turn_ended`.
  - `task_notification` classification: the contract has no field for it, and `turnOrigin` evidence exists only in the transcript.
  - An input observation for repeated prompts. Repeated inputs stay visible as legacy `claude_user_prompt_submit` rows.
  - Control Plane ingestion (SCE-212), accounting (SCE-213), and display (SCE-214).
  - Historical repair and cleanup of old rows.
- **Constraints:**
  - No new table, migration, or sync path.
  - No timestamp or text matching for attribution.
  - SCE must never invent an identifier, usage, attribution, or outcome.
  - The previous constraint applies to producers. A contract fixture row may use synthetic values only when the fixture README marks that row as synthetic (T06).
  - Legacy Claude usage serialization and pricing must not change.
  - The release must not ship before SCE-212 is deployed.
- **Non-goal:** a generic, harness-independent correlation engine. The walk is a Claude transcript rule inside the Claude reader.
- **Simplification follow-up (T08–T12):**
  - Constraints: no new dependency, no generic abstraction or trait, and no cache that survives one `read_usage_from` call. The walk memo lives on the stack of one read. The export contract, `claude.jsonl`, `codex.jsonl`, and every `exec-` ID stay unchanged. The only intended behavior change is that an unresolved message reports its first walk failure instead of every walk end.
  - Out of scope: the `model_call` reader walk, the Codex producer, the vendored Control Plane contract files, and any change to the execution payload.

## Assumptions

- A `user` record with `turnPromptId` is a prompt record. The rule follows `tooling/claude-request-attribution.py` (rule T, then the sidechain root rule).
- When the records of one message resolve to different turns, each distinct link is written and the consumer sees the ambiguity. When any record of the message is unresolved, no link is written.
- The parent walk is bounded at 10 000 steps. Beyond that bound, the request stays unattributed.
- A transcript record over the 1 MiB record cap is skipped by the reader. A chain through it ends in a missing parent and stays unattributed.
- The sanitized research transcripts dropped the records between each kept chain record and the next assistant record. The rebuilt 2.1.346 fixtures insert one `attachment` bridge per missing `parentUuid`, marked `"sceFixtureBridge": true`, and link it to the nearest preceding kept record of the same file. The rebuild without bridges reproduces the committed CL-E36 fixtures byte for byte. Expected attributions come from `CL-E31/correlation-matrix.json`, which the research computed on the raw transcripts.
- T06: the synthetic pair is appended after the nine T04 rows, so their `sourceRowId` values stay 1 to 9. The pair uses its own session ID and has no `request_turn_linked` row, so it does not change any T04 scenario. The `provisional` row is inserted before the `final` row, and the `final` counters are equal to or greater than the `provisional` counters, as a streamed message shows. The `msg_…`, `api_request_id`, `provider_request_id`, and session values use an obviously synthetic shape, following the `msg_streamed` example in `claude_execution_provisional_and_final_snapshots_share_one_request_key`.
- Automatic compaction and Claude retries are unverified. A `model_call` with a source other than `compact` is stored with its native source and no further claim.
- T08: before SCE-209, `UsageTranscriptRecord` had no attribution fields, so a record with, for example, `"parentUuid": 5` still yielded a usage snapshot. The typed `Option<String>`/`Option<bool>` fields that T02 added make serde reject the whole record. The fix reads these fields leniently (for example as `Option<Value>` and then `as_str`/`as_bool`), so a wrong type becomes an absent value. The usage fields keep their current parsing.
- T09: request order is not needed. Execution observation IDs are content hashes, and downstream readers treat request links as a set. `claude_observation/execution.rs` reads request details by message ID, so the reader returns a `HashMap<String, ClaudeTranscriptRequest>` and keeps no `first_seen` index (changed in `8cce0db5`; T09 first kept first-seen order). The `claude.jsonl` export test inserts its rows in its own order, so its `sourceRowId` values do not depend on the reader. No ordered-map crate is added.
- T09: the walk failure type is renamed from `ClaudeTurnWalkEnd` to `WalkError` with the same four variants. "Short-circuit on the first failure" means the first failing record in record order of the message; the remaining records of that message are not walked.
- T11: the memo maps a uuid to its prompt ID and its distance, where distance is the number of records from that uuid to the resolving record, both included. A walk that reaches a memoized uuid after `v` visited records succeeds when `v + distance <= CLAUDE_TURN_WALK_MAX_STEPS`, and otherwise ends with `BoundExceeded`, as the original walk does. Every uuid on a successful path is memoized. Failures are not memoized. A cycle cannot pass through a memoized suffix, because that suffix resolved.
- T11: the property test uses the existing `rand` dependency with fixed seeds (`StdRng::seed_from_u64`) and keeps the original walk as a test-only reference. The internal walk takes the step limit as an argument so the test can use small limits; production passes `CLAUDE_TURN_WALK_MAX_STEPS`.
- T12: the vendored Control Plane contract (`fixtures/control_plane/`, PR #224) lists no execution observation type, and a local `control-plane` checkout at `2bf387da` has none either. The expected gaps are therefore `UnknownObservationType` for the five execution types, and `harness` `UnexpectedValue` for Codex rows. The test names these gaps explicitly; every other envelope rule (row keys, `sourceRowId`, `observedAtMs`, `sessionId`, `agentId`, payload object) must pass.

## Task stack

- [x] T01: `Add Claude turn and request keys to the execution contract` (status:done)
  - Task ID: T01
  - Scope: In — `TurnKey::Claude`, `RequestKey::Claude`, `ClaudeRequestSource`, optional `api_request_id`, `provider_request_id`, and `started_at_ms` on `request_ended`, insert validation, and the remote projection. Out — any producer.
  - Dependencies: none
  - Done when: Claude keys serialize with `harness: claude`, insert as `claude` rows with `exec-` IDs, and reject an empty native ID; the projection withholds an empty or over-bound native ID and omits an invalid optional field; Codex payload IDs are unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml -- execution claude_subagent_lifecycle` passed (16 tests), including the unchanged `codex.jsonl` export test.
  - Completed: 2026-12-17
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/hooks/codex/execution.rs`, `context/sce/agent-trace-execution-observations.md`
  - Result: Commit `b04501f4`. Claude variants and the three optional fields exist; Codex payloads are byte-identical.
  - Context impact: `context/sce/agent-trace-execution-observations.md` keys, payload fields, and projection rules.
  - Context synchronization: synced

- [x] T02: `Resolve request-to-turn attribution and native timing in the Claude transcript reader` (status:done)
  - Task ID: T02
  - Scope: In — extend `read_usage_from` with a uuid index, a bounded typed turn walk, and the `requestRef` → `api-request.timestamp` lookup; return one request entry per native message with its distinct attributions, `api_request_id`, `provider_request_id`, and `started_at_ms`; rebuilt CL-E31 transcript fixtures (sessions A, B, B subagent, C, E fork, I) and bridges in the CL-E36 original and fork fixtures; the fixture README; reader tests named `claude_request_attribution_*`. Out — any database write or hook change.
  - Dependencies: T01
  - Done when: every CL-E31 and CL-E36 fixture message resolves to the prompt in `correlation-matrix.json`; S2 `rFUH19` stays unattributed; synthetic missing-parent, cycle, and over-bound chains return their explicit results; prefix rescans equal the full-file result; existing usage and invocation-time tests still pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution` passed (15 tests); `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript` passed (60 tests). Also passed: `claude_model_usage` (30), `claude_invocation` (5), `claude_observation` (52), `model_call` (12), and `fmt -- --check`. `clippy --all-targets -- -D warnings` is clean for this change. It still fails on the existing `clippy::large_enum_variant` at `cli/src/services/agent_trace_db/remote_observation.rs:17`, which comes from the T01 payload growth in a file this task does not touch. Final validation must resolve that error.
  - Completed: 2026-12-17
  - Files changed: `cli/src/services/hooks/claude_transcript.rs`, `cli/src/services/hooks/claude_transcript/request_attribution.rs` (new), `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs` (new), `cli/src/services/hooks/fixtures/claude/2.1.346/transcript-CL-E31-A.jsonl` (new), `transcript-CL-E31-B.jsonl` (new), `transcript-CL-E31-B-subagent.jsonl` (new), `transcript-CL-E31-C.jsonl` (new), `transcript-CL-E31-E-fork.jsonl` (new), `transcript-CL-E31-I.jsonl` (new), `transcript-CL-E36-original.jsonl`, `transcript-CL-E36-fork.jsonl`, `cli/src/services/hooks/fixtures/claude/README.md`
  - Result:
    - `ClaudeTranscriptUsage.requests` returns one `ClaudeTranscriptRequest` per native message. Each entry has `agent_id`, `origin`, `message_id`, `api_request_id` (`requestRef`), `provider_request_id` (`requestId`), `started_at_ms` (the timestamp of the referenced `api-request` record), and `ClaudeTurnAttribution`.
    - The attribution is `Attributed(prompt ids)` or `Unattributed(ClaudeTurnWalkEnd)`, where `ClaudeTurnWalkEnd` is `MissingParent`, `Cycle`, `ChainRoot`, or `BoundExceeded`.
    - The walk visits at most `CLAUDE_TURN_WALK_MAX_STEPS` = 10 000 records. It stops at the nearest `user` record with `turnPromptId`. When the walk reaches a sidechain root, the root's `promptId` is the fallback.
    - Fork copies keep their attribution in the reader and carry the `ForkCopy` origin, so T03 must drop them.
    - The new types live in the public module `claude_transcript::request_attribution`.
    - Fixtures are rebuilt from the research records, with bridge records marked `sceFixtureBridge`. Without bridges, the rebuild reproduces both CL-E36 fixtures byte for byte. With bridges, `claude-request-attribution.py --prefix-check` reproduces `correlation-matrix.json` for runs A, B, C, E, I, S1, and S2 with no prefix mismatches.
  - Context impact: `context/sce/claude-model-resolver.md` (the reader returns request entries, the walk rule, its bound, and its unattributed results); `context/sce/agent-trace-capture-glossary.md` (the terms prompt record and request-to-turn attribution); `context/sce/claude-hook-payload-fixtures.md` (the rebuilt CL-E31 fixtures and bridge records).
  - Context synchronization: synced

- [x] T03: `Write Claude turn, request, and link observations from hooks` (status:done)
  - Task ID: T03
  - Scope: In — turn facts on `UserPromptSubmit`, `Stop`, and `Interrupt`; the `Interrupt` registration for `claude-observation` in `config/pkl/renderers/claude-content.pkl`; `request_ended` and `request_turn_linked` facts on the existing usage captures; `model_call` `request_ended` facts on `PostCompact`, the main-transcript captures, and the `SessionEnd` sweep; removal of the SCE-206 `expect(dead_code)` attributes; DB-backed tests named `claude_execution_*`. Out — legacy observation changes and `StopFailure` outcomes.
  - Dependencies: T02
  - Done when: hook replays of CL-E31 and CL-E36 fixtures store the expected execution rows once; a repeated `prompt_id` stores one `turn_started`; fork copies store no request fact; the compaction call stores one unlinked `model_call` request; legacy usage rows are unchanged; generated Claude settings register `Interrupt` for `claude-observation`.
  - Verify:
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution` passed (10 tests: the 7 new `claude_execution_*` hook tests and 3 T01 tests).
    - `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_observation` passed (59 tests).
    - `nix run .#pkl-check-generated` passed (181 files).
    - Also passed: `claude_model_usage` (30), `claude_transcript` (60), `claude_request_attribution` (15), `execution_observation` (6), `model_call` (14), `config_merge` (24), and `fmt -- --check`.
    - A mutation check confirmed that the fixture tests fail when fork-copy links are not filtered.
    - `clippy --all-targets -- -D warnings` reports no new lint. It still fails on the existing `clippy::large_enum_variant` at `cli/src/services/agent_trace_db/remote_observation.rs:17`, which comes from T01. Final validation must resolve that error.
  - Completed: 2026-12-17
  - Files changed: `cli/src/services/hooks/claude_observation.rs`, `cli/src/services/hooks/claude_observation/execution.rs` (new), `cli/src/services/hooks/claude_observation/execution_tests.rs` (new), `cli/src/services/hooks/claude_observation/tests.rs`, `cli/src/services/hooks/claude_transcript.rs`, `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`, `cli/src/services/setup/config_merge.rs`, `config/pkl/renderers/claude-content.pkl`
  - Result:
    - `claude_observation::execution` builds the Claude execution facts:
      - Turn facts are keyed by the hook `prompt_id`: `turn_started` on `UserPromptSubmit`, `turn_ended{completed}` on `Stop`, and `turn_ended{interrupted}` on `Interrupt`. When the `prompt_id` is missing or blank, no turn fact is written. `StopFailure` and `SubagentStop` write no turn fact.
      - Each distinct native usage snapshot gives one `request_ended{api_message}`. The message's `ClaudeTranscriptRequest` supplies `api_request_id`, `provider_request_id`, and `started_at_ms`.
      - Each prompt of an `Attributed` request gives one `request_turn_linked`.
      - Fork copies and unattributed requests give no link. Fork copies also give no request fact.
      - Each `model_call` record with a `came.requestId` gives one `request_ended{model_call}` with no link. A record without `came.requestId` is skipped.
    - Captures:
      - API-message facts are written on every existing usage capture.
      - `model_call` facts are read from `<session>/subagents/model-calls/*.record` on `PostCompact` (the new `UsageCapture::ModelCalls`), on `Stop`, `StopFailure`, and `UserPromptSubmit`, and on the `SessionEnd` sweep.
      - `Interrupt` is execution-only and has no legacy observation.
    - Writes use `insert_execution_observations`. IDs hash only the payload, so replays and repeated captures add no row.
    - A failed turn write logs `sce.hooks.claude_observation.execution_observation_write_failed`. A failed request write is part of the usage-capture failure.
    - Both SCE-206 `expect(dead_code)` attributes are removed.
    - The `Interrupt` hook is registered for `claude-observation` with `timeout: 5`, like the other additional lifecycle hooks. The embedded-settings test asserts the registration.
    - Legacy tests now read only non-`exec-` rows. On an unlistable subagents directory, the `SessionEnd` sweep logs two usage-capture failures: model-call discovery and subagent discovery.
    - The T02 `CORRELATION_MATRIX` is now `pub(crate)`, so the hook tests share the research oracle.
  - Context impact: `context/sce/agent-trace-execution-observations.md` (Claude as a producer, the Claude mapping, and the SCE-213 overlap rule); `context/sce/agent-trace-hooks-command-routing.md` (`claude-observation` turn, request, and link capture, the `Interrupt` registration, the `PostCompact` model-call capture, and the `model_call` reader caller).
  - Context synchronization: synced

- [x] T04: `Publish the Claude execution export contract fixture` (status:done)
  - Task ID: T04
  - Scope: In — `execution_observations/claude.jsonl` with outbound rows built from the CL-E31 and CL-E36 values, the fixture README Claude keys and fields, and an export test that compares the reader output with `claude.jsonl`. Out — Control Plane changes.
  - Dependencies: T03
  - Done when: the export reader output for the Claude rows equals `claude.jsonl`, and the README documents the Claude keys, fields, and mapping.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation` passed (7 tests, including the new `every_claude_execution_shape_exports_exactly_the_claude_contract_fixture` and the unchanged Codex fixture test). `fmt -- --check` passed. `clippy --all-targets -- -D warnings` reports no new lint. It still fails on the existing `clippy::large_enum_variant` at `cli/src/services/agent_trace_db/remote_observation.rs:17`, which comes from T01. Final validation must resolve that error.
  - Completed: 2026-12-17
  - Files changed: `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/claude.jsonl` (new), `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`
  - Result:
    - `claude_rows()` in the `execution_observation_export` tests builds nine Claude execution inserts by hand, with native values from the committed 2.1.346 fixtures. This follows the `codex_rows()` pattern and does not depend on the producer:
      - CL-E31 A `turn_started`, a final `request_ended{api_message}` with `api_request_id`, `provider_request_id`, and `started_at_ms`, its link, and `turn_ended{completed}`.
      - A CL-E31 B subagent request with `agentId`, linked to the sidechain root `promptId`.
      - CL-E31 C `turn_ended{interrupted}`.
      - The CL-E36 provisional interrupted message `msg_…rFUH19` (`outcome: unknown`, no link).
      - The CL-E36 compaction `request_ended{model_call}` (`kind: compact`, final usage, no `provider_request_id`, no link).
    - `claude.jsonl` was generated from the reader output, and each line was checked by hand against the transcript values. Each `exec-` ID was checked as the SHA-256 of its `payload` string. Columns follow the `codex.jsonl` order.
    - The README now documents both harnesses: per-harness row columns, the Claude keys and `source` values, the three optional `request_ended` fields, a Claude mapping table, the SCE-213 overlap rule, and the Claude projection rules.
    - Deviation: no fixture holds a provisional and final snapshot pair for one message, so `claude.jsonl` has only the real provisional snapshot, and no counters were invented. The README states the pair rule.
  - Context impact: `context/sce/agent-trace-execution-observations.md` (the remote contract directory now holds `claude.jsonl`, and the export test checks it).
  - Context synchronization: synced

- [x] T05: `State request_ended supersession per request key` (status:done)
  - Task ID: T05
  - Scope: In — the supersession rule for `request_ended` rows that share one `request` key, in `context/sce/agent-trace-execution-observations.md`, `context/sce/claude-execution-observations.md`, and the `usage.state` and `provisional` rows of `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`; an ADR through task context synchronization; a test that pins the rule's producer-side precondition (a provisional and a final snapshot of one message share one key and differ in `usage.state`). Out — emitting one row per message (AC2 keeps both snapshots), any payload field or ID change, Control Plane and SCE-213 consumer changes.
  - Dependencies: T04
  - Decision (2026-12-17, option a): for a `request` key with `provisional` rows and no `final` row, no ordering among the provisional rows is guaranteed; the consumer counts one request whose usage is an estimate. Rejected: (b) highest counters win, because no evidence shows that snapshots of one message only grow; (c) a new ordering field, because it changes the payload contract and the content-addressed IDs.
  - Done when: the three documents state the same rule: a `final` row supersedes every `provisional` row with the same key; a consumer counts one request and one usage per key; and for a key with only `provisional` rows, no ordering is guaranteed and the consumer counts one request whose usage is an estimate. The ADR records the rule and refines `context/decisions/2026-12-15-typed-execution-observations-with-content-addressed-identity.md` (which allows several rows per key but does not say which row wins). AC2 and the `claude.jsonl` fixture are unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution` passed (12 tests, including the new `claude_execution_provisional_and_final_snapshots_share_one_request_key`). `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation` passed (7 tests, including the unchanged `claude.jsonl` and `codex.jsonl` fixture tests). `fmt -- --check` passed.
  - Completed: 2026-12-17
  - Files changed: `context/sce/agent-trace-execution-observations.md`, `context/sce/claude-execution-observations.md`, `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `cli/src/services/hooks/claude_observation/execution_tests.rs`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - `context/sce/agent-trace-execution-observations.md` has the new subsection "`request_ended` rows per request key". A consumer counts one request and one usage per key. A `final` row supersedes every `provisional` row with the same key. When a key has only `provisional` rows, no order is guaranteed, and the consumer counts one request whose usage is an estimate. The rule does not choose between several `final` rows with one key, and it makes no claim about `unreported` rows.
    - `context/sce/claude-execution-observations.md` links its snapshot bullet to that subsection. The fixture README `provisional` and `usage.state` rows state the same rule.
    - The new test captures a provisional snapshot on `UserPromptSubmit`, then the final snapshot on two `Stop` hooks. It asserts two `request_ended` rows with an equal `request` key, `kind`, and `model_id`, the states `provisional` then `final`, and one link.
    - No producer code, payload field, or ID changed. `claude.jsonl` is unchanged. The ADR is written by task context synchronization.
    - Recorded decision: option (a) for the provisional-only rule (see the Decision line above).
  - Context impact: `context/sce/agent-trace-execution-observations.md` and `context/sce/claude-execution-observations.md` (the `request_ended` supersession rule per `request` key); a new ADR under `context/decisions/` that refines `2026-12-15-typed-execution-observations-with-content-addressed-identity.md`.
  - Context synchronization: synced

- [x] T06: `Add a provisional-and-final request_ended pair to the Claude export contract fixture` (status:done)
  - Task ID: T06
  - Scope: In — two synthetic Claude `request_ended{api_message}` inserts appended to `claude_rows()` in the `execution_observation_export` tests of `cli/src/services/agent_trace_export/mod.rs`: one with `RequestUsage::Provisional` and one with `RequestUsage::Final`, both with the same `RequestKey::Claude`, `kind: assistant_message`, and `model_id`; the two matching lines appended to `execution_observations/claude.jsonl`; the README `claude.jsonl` scenario list, which must name the pair, mark its values as synthetic, and state that a consumer counts one request with the `final` usage. Out — any change to the nine T04 rows; producer code; payload fields or ID derivation; `codex.jsonl`; the vendored `fixtures/control_plane/` contract; a new native capture; Control Plane and SCE-213 consumer code.
  - Dependencies: T05
  - Done when: the export reader output for the Claude rows equals the extended `claude.jsonl`; the file has eleven rows, and rows 1 to 9 are byte-identical to T04; rows 10 and 11 share one `request` key and differ in `usage.state` and `observationId`; each new `observationId` is the SHA-256 of its `payload` string; the README marks the pair as synthetic and states the expected consumer result.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation` passed (7 tests, including `every_claude_execution_shape_exports_exactly_the_claude_contract_fixture` against the eleven-row `claude.jsonl` and the unchanged Codex fixture test). `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` passed. `git diff -- cli/src/services/agent_trace_export/fixtures/execution_observations/claude.jsonl` shows only two added lines (rows 10 and 11) and no changed line.
  - Completed: 2026-12-18
  - Files changed: `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/claude.jsonl`, `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - `claude_rows()` appends two synthetic `request_ended{api_message}` inserts after the nine T04 rows. They use session `synthetic-supersession-session` and the key `msg_synthetic_supersession`, with `kind: assistant_message`, `model_id` `claude-haiku-5-5`, `api_request_id` `synthetic-api-request`, `provider_request_id` `req_synthetic_supersession`, and `started_at_ms` 1797343700000. The `provisional` row (`outcome: unknown`, counters 3/1/12000/40) is inserted before the `final` row (`outcome: completed`, counters 3/214/12000/40). The pair has no link row.
    - `claude.jsonl` rows 10 and 11 were generated from the reader output and reordered to the fixture column order. The `observationId` values are `exec-d77d9604…3029` and `exec-9954249a…58e2`. An independent `sha256sum` of each `payload` string confirmed both IDs.
    - The README `claude.jsonl` scenario list names rows 10 and 11 as a synthetic supersession scenario, states that their values are not native, and states that a consumer counts one request with the `final` usage.
  - Context impact: `context/sce/agent-trace-execution-observations.md` (`claude.jsonl` uses native CL-E31 and CL-E36 values, except one synthetic provisional-and-final pair that shows the supersession rule for consumer contract tests).
  - Context synchronization: synced

- [x] T07: `Cover an invalid api-request timestamp in the native timing attribution test` (status:done)
  - Task ID: T07
  - Scope: In — `claude_request_attribution_native_timing_comes_from_the_referenced_api_request` in `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`: add a third assistant record (for example uuid `c`, parent `p`, message `msg_3`) whose `requestRef` is `api-2`, and assert that its request entry has `api_request_id` `api-2` and `started_at_ms` `None`. Keep the existing `api-1` (valid) and `api-absent` (missing) records and assertions. Out — production code, including `request_attribution.rs` and `claude_transcript.rs`; other tests; fixtures.
  - Dependencies: T06
  - Done when: an assistant record in the test references `api-2`; the test asserts its preserved `api_request_id` and its absent `started_at_ms`; the `api-1` and `api-absent` assertions are unchanged; no file under `cli/src` other than the test file changes.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution` passed (15 tests, including the extended `claude_request_attribution_native_timing_comes_from_the_referenced_api_request`). `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` passed. `git diff --stat -- cli/src` lists only `request_attribution_tests.rs` (6 added lines).
  - Completed: 2026-12-18
  - Files changed: `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - The test adds the assistant record `c` (parent `p`, message `msg_3`) with `requestRef` `api-2`. It asserts that the `msg_3` request entry keeps `api_request_id` `api-2` and has `started_at_ms` `None`.
    - The `api-1` and `api-absent` records and assertions are unchanged. The test passed with no production change, so the reader already drops an unparseable `api-request` timestamp and keeps the reference.
  - Context impact: `context/sce/claude-transcript-readers.md` (`started_at_ms` is also absent when the referenced `api-request` record has an invalid `timestamp`); no behavior change.
  - Context synchronization: synced

- [x] T08: `Keep Claude usage capture when attribution metadata is malformed` (status:done)
  - Task ID: T08
  - Scope: In — `UsageTranscriptRecord` in `cli/src/services/hooks/claude_transcript.rs`: read `id`, `uuid`, `parentUuid`, `isSidechain`, `promptId`, `turnPromptId`, and `requestRef` leniently so that a wrong JSON type becomes absent; the matching reads in `TranscriptChainIndex::observe` and the request collection; one test `claude_request_attribution_malformed_metadata_keeps_usage_capture`. Out — the usage and message fields; the collector refactor (T09); the walk (T11).
  - Dependencies: T07
  - Done when: for each listed field with a number, object, or array value, the reader returns the same snapshots and invocation times as for the record without that field; the request entry exists and treats the field as absent; existing tests pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript` passed (61 tests, including `claude_request_attribution_malformed_metadata_keeps_usage_capture`). `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage` passed (30 tests). `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` and `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` passed. With the `HEAD` version of `claude_transcript.rs`, the new test failed at `record 0, id = 7`.
  - Completed: 2026-12-21
  - Files changed: `cli/src/services/hooks/claude_transcript.rs`, `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - `UsageTranscriptRecord` reads `id`, `uuid`, `parentUuid`, `promptId`, `turnPromptId`, and `requestRef` through `lenient_string`, and `isSidechain` through `lenient_bool`. Both read the field as a `Value` and keep it only when it has the expected JSON type, so a wrongly typed value is absent and the record still parses. The field types are unchanged, so `TranscriptChainIndex::observe` and request collection did not change.
    - `claude_request_attribution_malformed_metadata_keeps_usage_capture` sets each of the seven fields to a number, an object, and an array on the prompt, `api-request`, and assistant records. Each read equals the full `ClaudeTranscriptUsage` read with that field removed, and the baseline has one snapshot, one invocation time, and one request.
    - Per user instruction, the change adds no code comments.
  - Context impact: `context/sce/claude-transcript-readers.md` (an attribution field with an unexpected JSON type is treated as absent, and the record still yields its usage snapshot and invocation time).
  - Context synchronization: synced

- [x] T09: `Collect Claude requests in one message-keyed map with a Result attribution` (status:done)
  - Task ID: T09
  - Scope: In — `request_attribution.rs`: replace `RequestCollector` (`Vec` plus index `HashMap`) with one `HashMap<String, PendingRequest>` that keeps first-seen order through a `first_seen` index; remove `RequestRecordLinks` and `message_attribution`; keep `PendingRequest`; rename `ClaudeTurnWalkEnd` to `WalkError`; make `ClaudeTranscriptRequest.attribution` a `Result<BTreeSet<String>, WalkError>` built with `collect`, which stops at the first failing record; the call site in `claude_transcript.rs`; the consumer in `claude_observation/execution.rs`; the minimum test updates for the new type. Out — memoization (T11); test consolidation (T10); comments that restate the code, which are removed here.
  - Dependencies: T08
  - Done when: AC10 holds; requests keep first-seen order; a message with several failing records reports the first failure; `claude.jsonl` and `codex.jsonl` exports are unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution` passed (17 tests). `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution` passed (12 tests). `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation` passed (7 tests, including the `claude.jsonl` and `codex.jsonl` export fixture tests). `claude_transcript` passed (62 tests) and `claude_model_usage` passed (30 tests). The `fmt --check` and `clippy --all-targets -D warnings` runs passed. As a mutation check, sorting by a constant key made `claude_request_attribution_requests_keep_first_seen_order` fail.
  - Completed: 2026-12-21
  - Files changed: `cli/src/services/hooks/claude_transcript/request_attribution.rs`, `cli/src/services/hooks/claude_transcript.rs`, `cli/src/services/hooks/claude_observation/execution.rs`, `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - `read_usage_from` collects into one `HashMap<String, PendingRequest>` through `record_request`, which sets `first_seen` to the map size at the first insert of each message ID. `resolve_requests` sorts by `first_seen` and builds `attribution` by collecting the per-record walks into `Result<BTreeSet<String>, WalkError>`, which stops at the first failing record.
    - `RequestCollector`, `RequestRecordLinks`, `ClaudeTurnAttribution`, and `message_attribution` were removed, and `ClaudeTurnWalkEnd` became `WalkError` with the same four variants. The call site reads `parentUuid` and `requestRef` before the snapshot consumes the record. `execution.rs` writes links from `Ok` prompt IDs only.
    - Tests: the helpers now build `Ok` and `Err` values. `records_of_one_message_combine_their_results` adds cycle-then-missing and missing-then-cycle messages, which report `Cycle` and `MissingParent`. The new test `claude_request_attribution_requests_keep_first_seen_order` interleaves 8 message IDs and checks first-seen order.
    - The export fixtures did not change.
  - Context impact: `context/sce/claude-transcript-readers.md` (`attribution` is a `Result` that holds every distinct prompt ID or the first walk failure in record order; the `Attributed`/`Unattributed` wording is removed). `context/sce/agent-trace-capture-glossary.md` (the request-to-turn attribution entry links to the walk rule).
  - Context synchronization: synced

- [x] T10: `Consolidate the synthetic request attribution tests into a table` (status:done)
  - Task ID: T10
  - Scope: In — `request_attribution_tests.rs`: merge `missing_parent_is_reported`, `cycle_is_reported`, `root_without_prompt_record_is_a_chain_root`, `walk_bound_is_inclusive_and_reported_when_exceeded`, `turn_prompt_id_counts_only_on_user_records`, `nearest_prompt_record_wins_over_earlier_ones`, and `records_of_one_message_combine_their_results` into one table-driven test with one named row per case; merge fixture-only single-case tests into the correlation-matrix test when that test already asserts the same message. Out — production code; the prefix-rescan, timing, and malformed-metadata tests; new cases.
  - Dependencies: T09
  - Done when: AC12 holds; the test count drops; no assertion is lost.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution` passed (6 tests, down from 17). `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` and `fmt -- --check` passed. As a mutation check, moving the inclusive walk-bound row to `CLAUDE_TURN_WALK_MAX_STEPS` links made `claude_request_attribution_synthetic_walk_cases` fail on the row `walk bound is inclusive`.
  - Completed: 2026-12-21
  - Files changed: `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - `claude_request_attribution_synthetic_walk_cases` runs the table rows of `single_record_walk_cases` and `one_message_walk_cases`. There is one named `WalkCase` row per former case: missing parent, oversized chain record, cycle, chain root, inclusive walk bound, exceeded walk bound, `turnPromptId` only on `user`, nearest prompt wins, two prompts for one message, one unresolved record, and both first-failure orders. Each row asserts the full ordered list of `(message_id, attribution)`. The table has two functions because clippy `too_many_lines` rejects one.
    - `oversized_chain_record_ends_in_missing_parent` was also a single-case synthetic walk test, so it became a table row. `requests_keep_first_seen_order` tests order, not a walk result, so it stays a separate test.
    - The fixture-only tests `compact_boundary_in_fork…`, `parallel_blocks…`, `identical_prompt_texts…`, and `background_subagent…` were removed, together with `only_attribution`, `PARALLEL_BLOCK_MESSAGE`, and `INTERRUPTED_MESSAGE`. `fixtures_match_the_research_correlation_matrix` already asserts each of their messages: the prompt ID or `ChainRoot`, `started_at_ms`, and exactly one request per message ID.
    - No production code changed.
  - Context impact: none. The test structure is not described in durable context.
  - Context synchronization: synced

- [x] T11: `Memoize successful turn walks with their distance` (status:done)
  - Task ID: T11
  - Scope: In — `TranscriptChainIndex::resolve_turn` and `PendingRequest` resolution in `request_attribution.rs`: a per-read memo from uuid to prompt ID and distance, applied as stated in the T11 assumptions; a test-only reference copy of the original walk; the property test `claude_request_attribution_memoized_walk_matches_reference` over seeded random graphs and shuffled resolution orders. Out — memoizing failures; any cache outside one read; the `model_call` walk.
  - Dependencies: T10
  - Done when: AC11 holds; the table-driven and fixture tests pass unchanged; a chain of `CLAUDE_TURN_WALK_MAX_STEPS` records still resolves and one more record still ends with `BoundExceeded`, whether or not a suffix is memoized.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution` passed (8 tests, including `claude_request_attribution_memoized_walk_matches_reference` and `claude_request_attribution_memoized_walk_keeps_the_step_limit`). `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` and `fmt -- --check` passed. `claude_transcript` (53), `claude_execution` (12), `execution_observation` (7, including the `claude.jsonl` and `codex.jsonl` export fixture tests), and `claude_model_usage` (30) passed. As mutation checks, changing the memo bound check from `>` to `>=` or reducing each memoized distance by one made both new tests fail.
  - Completed: 2026-12-21
  - Files changed: `cli/src/services/hooks/claude_transcript/request_attribution.rs`, `cli/src/services/hooks/claude_transcript/request_attribution_tests.rs`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - `TranscriptChainIndex::resolve_turn` takes a `TurnWalkMemo` (`HashMap<&str, (&str, usize)>` that maps a uuid to its prompt ID and distance) and a `max_steps` limit. When the walk reaches a memoized uuid after `v` visited records, it succeeds if `v + distance <= max_steps` and otherwise returns `BoundExceeded`. After a success, every uuid on the visited path is memoized with its distance to the resolving record. Failures are not memoized. `resolve_requests` creates one memo per call and passes `CLAUDE_TURN_WALK_MAX_STEPS`.
    - The original walk stays as the `#[cfg(test)]` reference `resolve_turn_unmemoized`, with a step-limit argument.
    - `claude_request_attribution_memoized_walk_matches_reference` builds 500 seeded random chain indexes. They contain prompts, non-`user` records with `turnPromptId`, sidechain roots with and without `promptId`, missing parents, and cycles, with step limits from 1 to 12. The test resolves every node twice, in shuffled order, with one shared memo, and compares each result with the reference walk. It also asserts that the run covers every outcome, including `Ok` and `BoundExceeded` through a memoized suffix.
    - `claude_request_attribution_memoized_walk_keeps_the_step_limit` checks a chain of `CLAUDE_TURN_WALK_MAX_STEPS + 1` records in four memo states: cold, a middle suffix memoized, the full in-bound chain memoized, and an over-bound walk first. The limit chain resolves and one more record ends with `BoundExceeded`. A failed walk leaves the memo empty.
    - Per user instruction, the change adds no code comments.
  - Context impact: `context/sce/claude-transcript-readers.md` (the walk memoizes each successful resolution with its distance within one read, and the step limit applies to the full chain length).
  - Context synchronization: synced

- [x] T12: `Check execution observations against the Control Plane contract in sync tests` (status:done)
  - Task ID: T12
  - Scope: In — the observation loop in `cli/src/services/sync/sync.rs` `outbound_contract` helpers: remove the `exec-` prefix skip; run `check_observation_row` on every execution row; accept only the expected gaps named in the T12 assumption and report every other violation. Out — `control_plane_contract.rs` rules and the vendored contract files; the `execution_observation_export` fixture tests.
  - Dependencies: T11
  - Done when: AC13 holds; a test row with a broken envelope field (for example a missing `sessionId`) on an execution row fails the check.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract` passed (2 tests). `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml sync` passed (42 tests, 1 ignored smoke test), including `execution_rows_conform_to_the_control_plane_contract_except_the_named_gaps`. `clippy --all-targets -- -D warnings` and `fmt -- --check` passed. `execution_observation` (7), `claude` (251), and `codex` (67) passed. `claude.jsonl` and `codex.jsonl` are unchanged. As a mutation check, accepting the Codex-only gaps for every execution row made the new test fail on the case of a Claude row with an unprefixed `sessionId`.
  - Completed: 2026-12-21
  - Files changed: `cli/src/services/sync/sync.rs`, `context/plans/sce-209-claude-turn-request-attribution.md`
  - Result:
    - `check_rows` no longer skips observations by the `exec-` prefix. Every observation goes through `observation_violations`, which runs `check_observation_row` and removes only the named gaps: `payload.type` `UnknownObservationType` for the five execution types (`turn_started`, `turn_ended`, `request_started`, `request_ended`, `request_turn_linked`), and, for a Codex execution row only, `harness` `UnexpectedValue` and `sessionId` `UnmatchedIdentity`. Every other violation is reported.
    - The seeded `outbound_contract` tests now check the captured Claude `turn_started` and `turn_ended` rows against every envelope rule, with no Claude-specific gap.
    - `execution_rows_conform_to_the_control_plane_contract_except_the_named_gaps` checks every row of `claude.jsonl` (with the `cc_` session prefix that production capture writes) and `codex.jsonl`, and runs a table of broken rows: a missing `sessionId` on Claude and Codex rows, an unprefixed Claude `sessionId`, a string `observedAtMs`, a non-object payload, an unknown type, and a Codex row with a non-execution type. Each broken row keeps its violations.
    - Deviation from the T12 assumption: the vendored contract requires the `cc_` session prefix, so a Codex row (`cx_…`) always fails the `sessionId` identity rule. The Codex `sessionId` identity gap is named next to the Codex `harness` gap; a missing or non-string Codex `sessionId` still fails.
    - Finding (out of scope, not changed): `claude.jsonl` rows carry the raw hook session ID, and its README states that Claude `sessionId` is the hook `session_id` unchanged. Production capture (`claude_observation.rs`, `prefixed_session_id`) writes `cc_<session_id>`. The fixture and README differ from the producer on this field.
    - Per user instruction, the change adds no code comments.
  - Context impact: `context/sce/agent-trace-execution-observations.md` and `context/sce/agent-trace-export-readers.md` (the `outbound_contract` sync tests check execution rows against the vendored Control Plane contract and accept only the named gaps, including the Codex `sessionId` identity gap).
  - Context synchronization: synced

## Open questions

- `Interrupt` is not known to every Claude Code version. On 2.1.337, an unknown registered event shows a startup warning in the interactive TUI. The event is present in 2.1.346 and 2.1.351. If that warning is not acceptable for users on older versions, the smaller alternative is to leave `Interrupt` unregistered; an interrupted turn then has no `turn_ended`, which the contract already treats as unknown.
- T12: the vendored Control Plane contract accepts only `harness = claude` and lists no execution type, so Codex execution rows are incompatible with it today. The plan records that as an expected gap. If Codex execution rows must not be exported until the Control Plane accepts them, that is a production change outside this plan.

## Validation Report

**Status:** failed  
**Date:** 2026-12-21

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (formatting clean)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (1160 passed, 0 failed, 1 ignored; plus 2 and 1 passed in the other test targets)
- `nix run .#pkl-check-generated` -> exit 0 (181 files)
- `nix flake check` -> exit 0 (all checks passed for x86_64-linux)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution` -> exit 0 (7 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution` -> exit 0 (12 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation` -> exit 0 (7 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage` -> exit 0 (30 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution_native_timing_comes_from_the_referenced_api_request` -> exit 0 (1 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution_malformed_metadata` -> exit 0 (1 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_transcript` -> exit 0 (52 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution_memoized_walk_matches_reference` -> exit 0 (1 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_invocation` -> exit 0 (5 passed)
- `git diff 9775a4aa6 -- cli/src/services/agent_trace_export/fixtures/` -> exit 0 (empty)
- `rg -n 'RequestCollector|RequestRecordLinks|ClaudeTurnAttribution|ClaudeTurnWalkEnd|message_attribution|first_seen' cli/src context/sce` -> exit 1 (no match)
- `rg -n 'struct PendingRequest' cli/src/services/hooks/claude_transcript/request_attribution.rs` -> exit 0 (one match, line 152)
- `rg -n 'requests: HashMap<String, ClaudeTranscriptRequest>' cli/src/services/hooks/claude_transcript.rs` -> exit 0 (one match, line 138)
- `rg -n 'starts_with\(EXECUTION_OBSERVATION_ID_PREFIX\)' cli/src/services/sync/sync.rs` -> exit 1 (no match, so no prefix skip)
- `rg -n 'Unattributed|every walk end' context/sce` -> exit 1 (no match)
- `git status --short` -> exit 0 (two untracked `context/tmp` log directories; see failed checks)

### Success-criteria verification

- [x] AC1: CL-E31 attribution on rebuilt 2.1.346 fixtures -> `claude_request_attribution` passed 7 tests, including the correlation matrix and the table of synthetic walk cases.
- [x] AC2: Replay-safe capture -> `claude_execution` passed 12 tests.
- [x] AC3: CL-E36 compaction and fork -> covered within the passing `claude_execution` run.
- [x] AC4: Codex and legacy capture unchanged -> `execution_observation` (7) and `claude_model_usage` (30) passed.
- [x] AC5: Bounded real headless run -> not rerun; carried forward from the 2026-12-17 live run (Claude Code 2.1.351, SCE `0.4.0-pre-alpha-v19`, 3 prompts, 4 requests and 4 links matching the transcript). Later tasks changed no payload field, ID derivation, or export fixture.
- [x] AC6: Supersession rule and ADR -> unchanged since the 2026-12-18 inspection; `claude_execution` passed.
- [x] AC7: Synthetic supersession pair -> rows 10 and 11 follow the nine T04 rows; fixtures unchanged since `9775a4aa6`; `execution_observation` passed.
- [x] AC8: Invalid `api-request` timestamp -> the named test passed; the T07 commit touched only `request_attribution_tests.rs` under `cli/src`.
- [x] AC9: Malformed attribution metadata keeps usage capture -> `claude_request_attribution_malformed_metadata` passed (1); `claude_transcript` passed (52).
- [x] AC10: One message-keyed map, unordered `HashMap` result, `Result` attribution -> removed type names and `first_seen` have no match; `PendingRequest` has one match; `requests: HashMap<String, ClaudeTranscriptRequest>` at claude_transcript.rs:138; `claude_request_attribution` (7) and `execution_observation` (7) passed.
- [x] AC11: Memoized walk -> `TurnWalkMemo` is created once per `resolve_requests` call; `claude_request_attribution_memoized_walk_matches_reference` passed.
- [x] AC12: Table-driven attribution tests -> the table of named walk cases is unchanged since the 2026-12-21 inspection; `8cce0db5` removed only the first-seen order test. `claude_request_attribution` passed.
- [x] AC13: Execution rows checked against the Control Plane contract -> no `exec-` prefix skip in `sync.rs`; `outbound_contract` passed 2 tests; the full suite passed, including `codex_execution_session_id_gap_admits_only_valid_cx_identities`.
- [x] AC14: Export contract and capture unchanged -> fixture diff against `9775a4aa6` is empty; `execution_observation`, `claude_execution`, `claude_model_usage`, and `claude_invocation` passed.
- [x] AC15: Durable context -> `context/sce/claude-transcript-readers.md` states the lenient fields, the `Result` attribution with the first failure in record order, and the per-read memo; `Unattributed|every walk end` has no match.

### Failed checks and follow-ups

- Leftover temporary files: untracked SCE hook logs at `context/plans/context/tmp/sce-18_12_2026-cc_7fa2d5c1-b501-4525-9f42-c3623fb9e7f0.log` and `.claude/skills/sce-change-to-plan/context/tmp/sce-18_12_2026.log` (2026-12-18); evidence: `git status --short` lists both directories as untracked; required: delete them outside validation, or ignore these `context/tmp/` paths in `.gitignore`.

### Residual risks

- The live run delivered every `Stop`, so absent terminal events and missing links are confirmed only by fixture tests. No compaction or fork case was exercised live.
- `claude.jsonl` and its README use the raw hook `session_id`, while production capture writes `cc_<session_id>`.
- The vendored Control Plane contract rejects Codex execution rows (`harness` and `sessionId` identity); the tests accept these as named gaps. Release still depends on SCE-212.
- The open question about registering `Interrupt` on Claude Code versions before 2.1.346 remains open.
- The AC10 amendment to the plan is not committed.

### Retry

After repairs, rerun:

`/validate context/plans/sce-209-claude-turn-request-attribution.md`
