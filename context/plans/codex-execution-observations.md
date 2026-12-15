# Plan: codex-execution-observations

## Change summary

This plan extends the existing `agent_observations` capture with typed execution facts: turn start, turn end, request-attempt start, request-attempt end, and request-to-turn links. Codex is the first and only producer in this plan. Claude, OpenCode, and Pi adapters are later plans. The change extends `AgentObservationPayload`, the content-addressed observation insert path, the `to_remote()` projection, the `sce hooks codex` dispatcher, and the generated `.codex/hooks.json` registrations. It adds no table, migration, repository, queue, state machine, or reconciliation step. SCE records each native hook delivery as an independent fact. The downstream consumer resolves the facts and computes aggregates.

The design rests on the CX-E34, CX-E35, and CX-E36 research for Codex `0.177.4` at commit `29a478a3` (`context/reports/harness-capabilities/execution-contract-validation.md`, sections 5–10). Those findings are version-bound evidence. Branch: `feat/sce-208-execution-contract-codex`. PR title: `Introduce typed turn and request observations with Codex support`.

## Proposed contract

This section is the reviewable contract. T01 implements it; T02 produces it from Codex hooks.

### Rust types (in `cli/src/services/agent_trace_db/mod.rs`)

```rust
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum RequestKey {
    Codex { thread_id: String, request_id: String, attempt_number: u32 },
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum TurnKey {
    Codex { thread_id: String, turn_id: String },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestOutcome { Completed, Failed, Cancelled, Unknown }

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome { Completed, Interrupted }

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RequestUsage {
    Final(TokenCounters),
    Provisional(TokenCounters),
    Unreported,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TokenCounters {
    // every field: #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_write_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
}
```

- `RequestKey` identifies one attempt. The logical request is the key without `attempt_number`. No separate logical-request type exists; a consumer groups by `(harness, thread_id, request_id)`.
- Derived `Eq`/`Hash` cover only the native identifiers. Response ID, model, kind, usage, and timestamps are fields of the observation, not of the key.
- The request `kind` is the native Codex string (`sampling`, `foreground_compaction`, or any other value), stored unchanged as `String`. SCE does not enumerate kinds.
- Codex counter mapping is a rename only: `input_tokens`, `output_tokens`, `cached_input_tokens` → `cache_read_tokens`, `cache_write_input_tokens` → `cache_write_tokens`, `reasoning_output_tokens` → `reasoning_tokens`, `total_tokens`. Codex inclusion semantics stay native and are recorded once in context, not per row: `input_tokens` includes `cache_read_tokens`, `reasoning_tokens` is a subset of `output_tokens`, and `total_tokens` is `input + output`. An absent counter stays absent. A reported `0` stays `Some(0)`.
- A reported counter is a native observation, not an authoritative accounting value. Codex reported `cache_write_input_tokens: 0` in every CX-E34/CX-E35 run, and the research classifies those zeros as Unknown, not as measured zero. SCE stores the value as reported and does not normalize, correct, or reinterpret any counter.
- `RequestUsage::Provisional` is part of the shared contract. Codex never emits it, because CX-E35 observed no provisional Codex usage. Later adapters, such as Claude stream-json or interrupted transcript records, may emit it.

### Observation variants (new `AgentObservationPayload` variants)

The `type` tag uses snake_case like existing variants. These variants are harness-neutral by name; the harness lives in the typed key.

| `type` | Fields | Codex source |
|---|---|---|
| `turn_started` | `turn: TurnKey` | `UserPromptSubmit` |
| `turn_ended` | `turn: TurnKey`, `outcome: TurnOutcome` | `Stop` → `completed`; `Interrupt` → `interrupted` |
| `request_started` | `request: RequestKey`, `kind: String`, `model_id?: String` | `PreModelRequest` |
| `request_ended` | `request: RequestKey`, `kind: String`, `model_id?`, `outcome: RequestOutcome`, `response_id?`, `error?`, `usage: RequestUsage` | `PostModelRequest` |
| `request_turn_linked` | `request: RequestKey`, `turn: TurnKey` | `PreModelRequest` and `PostModelRequest` when `turn_id` is present |

- Row columns stay as they are. `harness` is `codex`. `session_id` is `cx_<session_id>`, using the existing Codex prefix. `agent_id` is the native `agent_id` for child execution, otherwise `NULL`. `observed_at_ms` is SCE capture time; it is never native execution time. The contract documents `observed_at_ms` as capture time for every execution variant.
- `request_ended.outcome` maps the native `status`: `completed`, `failed`, `cancelled`. A missing or unrecognized status maps to `unknown`. A `request_started` with no matching `request_ended` means the attempt started and its end is unknown. SCE never writes a synthetic end.
- `request_ended.usage` is `final` when `token_usage` is an object, and `unreported` when it is `null` or absent. `unreported` makes no claim that the attempt was free.

### Identity and replay semantics

- Execution identity is the typed key in the payload. Observation identity is the row's `observation_id`.
- Every execution variant gets a content-addressed `observation_id`: `exec-<sha256 hex of the serialized payload>`, through the existing `ContentAddressedObservationRow` path with `ON CONFLICT (observation_id) DO NOTHING`. The payload contains no capture timestamp, so a replayed native event writes no new row. The first insert keeps its `observed_at_ms`.
- Pre-request and post-request facts about one attempt share one `RequestKey` but have different payloads, so they are different observations.
- `request_turn_linked` is written from both request hooks. Both payloads are identical, so one link row exists per attempt.
- Enrichment, such as a later delivery with a `response_id` or `model_id`, produces a different `observation_id` but the same `RequestKey`. Canonical identity does not change.
- The `type` value is part of the hashed payload, so two variants cannot collide.
- A missing required native identifier rejects the observation. SCE does not generate a substitute.

### Codex hook mapping

| Hook | Observations | Notes |
|---|---|---|
| `UserPromptSubmit` | `turn_started` | Existing message/part capture stays. The observation is written even when the conversation write rejects the payload, for example a missing `prompt`. |
| `PreModelRequest` | `request_started`, `request_turn_linked` | New dispatcher arm and new registration. |
| `PostModelRequest` | `request_ended`, `request_turn_linked` | New dispatcher arm and new registration. |
| `Stop` | `turn_ended{completed}` | Existing assistant capture stays. The observation is written when `last_assistant_message` is `null` or missing, which today skips or rejects the conversation write. |
| `Interrupt` | `turn_ended{interrupted}` | New `sce hooks codex` registration beside the existing mutation-scope `Interrupt` registration. |

- Turn observations are independent of conversation persistence. In the `UserPromptSubmit` and `Stop` arms, the turn observation needs only valid `session_id` and `turn_id`. It does not depend on `prompt` or `last_assistant_message`. Each arm opens the repository database once and uses that connection for the observation insert and for the existing conversation write. The arm writes the observation first. An observation insert failure is logged as `sce.hooks.codex.observation_write_failed` and does not stop the conversation write. The existing conversation validation, persistence, and error behavior stays unchanged. When the database cannot be opened, both writes fail together, exactly as the conversation write fails today.
- `TurnKey.thread_id` comes from the native `thread_id` when the hook carries it (request hooks). Turn hooks carry no `thread_id`; for them SCE uses `agent_id` when present, otherwise `session_id`. CX-E34 shows that the root thread ID equals `session_id` and the child thread ID equals `agent_id`.
- Child execution: child request hooks carry the child `thread_id`, `agent_id`, and child `turn_id`. Child turns emit no `UserPromptSubmit`, so they produce no `turn_started`. They appear only through `request_turn_linked` with the child `TurnKey` and a non-null row `agent_id`. A consumer counts top-level turns from `turn_started` rows with a `NULL` `agent_id`. SCE does not read the child rollout. Context records that the child rollout `task_started.turn_attribution.parent_turn_id` is the evidence for future parent-turn attribution.
- Compaction keeps `kind: "foreground_compaction"` in `request_started` and `request_ended`. No other compaction logic exists.
- A failed Codex turn emits no `Stop`. SCE writes no `turn_ended` for it.
- Codex `turn.completed.usage` is thread-cumulative and is not captured.

### Representative outbound rows

Values come from CX-E34. `payload` is a JSON string in the real row; it is shown expanded here.

```json
{"sourceRowId":41,"observationId":"exec-<sha256>","sessionId":"cx_01a27a12-49b7-7b02-907f-5969e746c4df","agentId":null,"harness":"codex","observedAtMs":1797344353056,
 "payload":{"type":"turn_started","turn":{"harness":"codex","thread_id":"01a27a12-49b7-7b02-907f-5969e746c4df","turn_id":"01a27a12-5305-74f1-8a28-4a1e51296e4e"}}}

{"payload":{"type":"request_started","request":{"harness":"codex","thread_id":"01a27a12-49b7-7b02-907f-5969e746c4df","request_id":"9dcea7d9-f143-4dcd-ae13-a1a9446f3ed5","attempt_number":1},"kind":"sampling","model_id":"gpt-6-luna"}}

{"payload":{"type":"request_turn_linked","request":{"harness":"codex","thread_id":"01a27a12-49b7-7b02-907f-5969e746c4df","request_id":"9dcea7d9-f143-4dcd-ae13-a1a9446f3ed5","attempt_number":1},"turn":{"harness":"codex","thread_id":"01a27a12-49b7-7b02-907f-5969e746c4df","turn_id":"01a27a12-5305-74f1-8a28-4a1e51296e4e"}}}

{"payload":{"type":"request_ended","request":{"harness":"codex","thread_id":"01a27a12-49b7-7b02-907f-5969e746c4df","request_id":"9dcea7d9-f143-4dcd-ae13-a1a9446f3ed5","attempt_number":1},"kind":"sampling","model_id":"gpt-6-luna","outcome":"completed","response_id":"resp_03265e198db223ac016b214c61689087d29391803e840fc47c",
 "usage":{"state":"final","input_tokens":12010,"output_tokens":82,"cache_read_tokens":9472,"cache_write_tokens":0,"reasoning_tokens":0,"total_tokens":12092}}}

{"payload":{"type":"request_ended","request":{"harness":"codex","thread_id":"01a27a14-a7e9-79a2-9e33-9726d39b062a","request_id":"8dc53416-00cd-4828-9675-26de996089da","attempt_number":2},"kind":"sampling","model_id":"gpt-6-luna","outcome":"failed","error":"stream disconnected before completion: idle timeout waiting for SSE","usage":{"state":"unreported"}}}

{"payload":{"type":"request_ended","request":{"harness":"codex","thread_id":"01a27a12-b576-78e2-9032-2d1ea3c11bb6","request_id":"60912408-3304-47e8-8b42-d4a1491aab64","attempt_number":1},"kind":"sampling","model_id":"gpt-6-luna","outcome":"cancelled","usage":{"state":"unreported"}}}

{"sessionId":"cx_01a27a12-b573-7830-9d6b-26d834be3287","agentId":"01a27a12-da21-7172-b278-a19320f430d9","harness":"codex",
 "payload":{"type":"request_turn_linked","request":{"harness":"codex","thread_id":"01a27a12-da21-7172-b278-a19320f430d9","request_id":"59f3e7fb-df15-4216-bcdc-a67f98e0c9f0","attempt_number":1},"turn":{"harness":"codex","thread_id":"01a27a12-da21-7172-b278-a19320f430d9","turn_id":"01a27a12-da39-7113-80f0-f36a1f84578a"}}}

{"payload":{"type":"turn_ended","turn":{"harness":"codex","thread_id":"01a27a12-b576-78e2-9032-2d1ea3c11bb6","turn_id":"01a27a12-bc00-76a3-9f30-4eb23c91f1d9"},"outcome":"interrupted"}}
```

### Remote projection rules

- `to_remote()` gets one arm for the five variants. Every required native identifier (`thread_id`, `request_id`, `turn_id`) and `kind` must be non-empty and within the existing ID bound (`ID_BOUND_BYTES`). An empty or over-bound required identifier withholds the row through the existing logged withhold path. SCE never truncates or rewrites an identifier.
- Withholding applies only to permanently invalid rows: rows that no SCE or Control Plane version can export faithfully, such as an empty or over-bound required identifier, or a stored payload that fails the round-trip check. A valid row of a type that the Control Plane does not support yet is not invalid. `to_remote()` exports it, and SCE never uses withholding, a SQL filter, or a prefix to defer it. The cursor then advances only over rows that were exported or that are permanently invalid.
- Activation uses release coordination only. No released `sce` binary includes this producer until a compatible Control Plane accepts `harness = codex` and the five types. No feature flag is added.
- `response_id` and `model_id` are optional metadata, not request identity. Each uses the ID bound and is omitted when it is empty or over the bound; it never rejects or withholds the observation. `error` uses the Long bound and is omitted when it is over the bound. Counters must satisfy the existing non-negative safe-integer rule; an invalid counter is omitted, never replaced by `0`.
- The round-trip check in `remote_observation_row` stays in force.
- The vendored Control Plane contract under `agent_trace_export/fixtures/control_plane/` stays byte-identical. The SCE-proposed contract for these variants lives in a new `agent_trace_export/fixtures/execution_observations/` directory: a README with the field tables above and `codex.jsonl` with outbound rows.

### Files to modify

- `cli/src/services/agent_trace_db/mod.rs`: key, outcome, usage, and counter types; five variants; harness-parameterized `ContentAddressedObservationRow` (it hardcodes `CLAUDE_HARNESS` today); one `insert_execution_observations` batch function.
- `cli/src/services/agent_trace_db/repository.rs`: the `RepositoryAgentTraceDb` delegate for that function.
- `cli/src/services/agent_trace_db/remote_observation.rs`: the `to_remote()` arm and the `project_existing_variant`/`project_new_variant` match arms.
- `cli/src/services/agent_trace_db/agent_observation_tests.rs`: identity, replay, and compatibility tests.
- `cli/src/services/agent_trace_export/fixtures/execution_observations/`: new contract README and `codex.jsonl`.
- `cli/src/services/hooks/codex/mod.rs`: `CodexHookEvent` fields `thread_id`, `agent_id`, `request_id`, `attempt_number`, `kind`, `status`, `error`, `response_id`, `token_usage`; dispatch arms `PreModelRequest`, `PostModelRequest`, `Interrupt`.
- `cli/src/services/hooks/codex/user_prompt_submit.rs`, `stop.rs`, and a new `cli/src/services/hooks/codex/execution.rs` holding the direct payload-to-observation mapping functions.
- `cli/src/services/codex_hook_config.rs`: `REQUIRED_EVENTS` from 10 to 13 entries, typed `PreModelRequest`/`PostModelRequest` groups, `hook_event_key_label`.
- `cli/src/services/codex_hook_trust.rs`: lifecycle-event timeout handling for the new events, if its event list requires it.
- `config/pkl/renderers/codex-content.pkl` and `config/pkl/renderers/generation-contract-check.pkl`: three new `sce hooks codex` registrations (seven in total), and the regenerated `config/.codex/hooks.json`.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [ ] AC1: Replaying the CX-E34 X7b hook payloads through the Codex dispatcher stores one logical request (`8dc53416-…`) with three distinct `request_ended{failed}` attempts (`attempt_number` 1, 2, 3), each with `usage.state = unreported` and no `response_id`. Replaying the same payloads a second time leaves the row count, the logical-request count, and the attempt count unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::codex::execution` (the CX-E34 retry replay test).
- [ ] AC2: One real multi-request Codex session, run with the freshly built `sce` binary, stores one `turn_started` row with a `NULL` `agent_id`, at least two logical requests, and one `request_turn_linked` row per attempt that names that turn.
  - Validate: a bounded live run recorded in the validation report: isolated scratch `CODEX_HOME` and repository, `agent_trace.auto_sync` disabled and no `sce sync`, `codex --version` and `sce version` recorded, `timeout 120 codex exec …` with a prompt that runs two shell commands, then a `SELECT` over `agent_observations` that shows the counts. Authentication, quota, or execution failures are recorded as limitations, not retried repeatedly. No transcript, credential, or scratch data is committed.
- [ ] AC3: Incomplete evidence stays incomplete. A `request_started` with no `request_ended` stores no end row. `token_usage: null` stores `usage.state = unreported`, not zero counters. `failed` and `cancelled` attempts store different `outcome` values. A turn without `Stop` or `Interrupt` stores no `turn_ended`.
  - Validate: the CX-E34 replay tests for X4 (cancelled), X7b (failed), and a truncated X1 (pre without post) in `services::hooks::codex::execution`.
- [ ] AC9: Turn observations do not depend on conversation persistence. A `UserPromptSubmit` without `prompt` stores `turn_started`. A `Stop` with `last_assistant_message: null` or with the field missing stores `turn_ended{completed}`. A failed observation insert still lets the existing conversation write store its message and part.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::codex` (the turn-independence dispatch tests).
- [ ] AC4: Adding `response_id` or `model_id` to an otherwise identical request observation keeps an equal `RequestKey` and changes only the `observation_id`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation` (the enrichment identity test).
- [ ] AC5: The CX-E34 X6 compaction request stores `kind = "foreground_compaction"`. The CX-E34 X3 child request stores the child `thread_id`, `turn_id`, and row `agent_id`, and produces no `turn_started` row.
  - Validate: the X6 and X3 replay tests in `services::hooks::codex::execution`.
- [ ] AC6: Existing Claude observations keep their stored JSON, observation IDs, and remote projection. All existing observation and export tests pass unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml control_plane`; `git diff main -- cli/src/services/agent_trace_export/fixtures/control_plane/` is empty.
- [ ] AC7: `agent_trace_export/fixtures/execution_observations/codex.jsonl` equals the outbound rows that the export reader produces for the five variants, including key scope, an absent `model_id`, `final` and `unreported` usage, and child `agentId`. An empty or over-bound identifier withholds the row instead of truncating it. A valid row of every execution type is exported, never withheld.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export` (the execution contract fixture test).
- [ ] AC8: The generated `.codex/hooks.json` registers `sce hooks codex` for `UserPromptSubmit`, `Stop`, `Interrupt`, `PreToolUse(Bash)`, `PostToolUse(apply_patch)`, `PreModelRequest`, and `PostModelRequest`, keeps all six mutation-scope registrations, and `sce setup`/`sce doctor` treat the new registrations as required.
  - Validate: `nix run .#pkl-check-generated`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::codex_hook_config`.

### Full validation

- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix run .#pkl-check-generated`
- `nix flake check`
- `git diff main -- cli/migrations/` is empty.

### Context sync

- T01 — `context/sce/agent-trace-db.md`: the execution variants, `RequestKey`/`TurnKey` scope, `RequestUsage`, and the `exec-<sha256>` replay-safe identity; the harness-parameterized content-addressed insert.
- T01 — `context/sce/agent-trace-export-readers.md`: the remote projection rules for the execution variants and the SCE-proposed contract fixture directory.
- T01 — `context/glossary.md`: `RequestKey` (attempt identity), logical request, `TurnKey`.
- T02 — `context/sce/codex-integration-runtime.md`: the hook-to-observation mapping, the turn-hook `thread_id` rule, child execution, compaction, missing `Stop` on failed turns, capture-time timestamps, the Codex counter inclusion semantics, and `parent_turn_id` as future parent-attribution evidence.
- T02 — `context/reports/harness-capabilities/sce-coverage-matrix.md`: Codex request, attempt, and turn capture moves from "none" to captured.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/`, `cli/src/services/agent_trace_export/` (projection and new fixture directory only), `cli/src/services/hooks/codex/`, `cli/src/services/codex_hook_config.rs`, `cli/src/services/codex_hook_trust.rs`, the Codex Pkl renderer and its generation contract check, the regenerated `config/.codex/hooks.json`, and test fixtures under `cli/src/services/hooks/fixtures/codex/`.
- **Out of scope:** Claude, OpenCode, and Pi execution adapters; child rollout parsing and parent-turn reconstruction; `SessionConsumptionObserved`; aggregation, pricing, and token normalization; Control Plane ingestion; dashboards; backfills.
- **Constraints:** no new table, migration, repository, queue, or feature flag. Existing Claude variants, stored JSON, and observation IDs must not change. Existing Codex conversation capture, `apply_patch` capture, bash policy, mutation-scope registrations, and fail-open behavior must not change. Static dispatch and typed enums follow `AGENTS.md`. Code comments only explain constraints.
- **Non-goal:** a harness-independent execution model, a pending-request registry, or a mutable request lifecycle. A pre-request fact and a post-request fact stay two rows.

## Assumptions

- The research commit `29a478a3` is not on `main`. T03 copies the needed CX-E34 hook payload lines into `cli/src/services/hooks/fixtures/codex/cx-e34.jsonl` instead of depending on the research branch. The copied lines are already sanitized.
- CX-E34 payloads are reduced: `UserPromptSubmit` lacks `prompt`. The replay tests therefore also prove that the turn observation does not depend on the conversation write.
- Activation uses the existing release mechanism (decided in plan review). No released `sce` binary includes this branch until the Control Plane accepts `harness = codex` and the five types. The vendored Control Plane contract accepts only `harness = claude` today (`control_plane_contract.rs`), and the sync cursor is one monotonic row ID per stream. A local filter that holds back these rows would let later rows advance the cursor past them and lose them permanently, so the plan does not add one.
- No `InputObserved` variant is added for Codex. This is a limitation of the current Codex evidence, not a guarantee that one input equals one turn. CX-E34 observed one `UserPromptSubmit` with a new `turn_id` per accepted input. Codex inputs merged into a running turn were not tested (research §6). Codex exposes no input ID separate from `turn_id`, so an input fact would duplicate `turn_started`, and content addressing would merge two merged inputs into one row. Other harnesses absorb inputs into running turns (counterexample C1), so a later adapter must add `InputObserved` where native evidence supports it.
- T03 is a validation task by explicit user decision in plan review, overriding the template's no-validation-task default. It owns the fixture replay tests, the bounded live Codex run, and the repository-wide checks. `/validate` still runs the acceptance criteria afterward.
- `observed_at_ms` already means capture time for every observation row. No separate capture-time field is added.
- Variant names are harness-neutral (`turn_started`, not `codex_turn_started`), unlike the existing `claude_*` variants, because the harness is carried in the typed key.

## Task stack

- [x] T01: `Add typed execution observations with replay-safe identity and remote projection` (status:done)
  - Task ID: T01
  - Scope: In — `RequestKey`, `TurnKey`, `RequestOutcome`, `TurnOutcome`, `RequestUsage`, `TokenCounters`; the five `AgentObservationPayload` variants; a harness-parameterized `ContentAddressedObservationRow` and an `insert_execution_observations` batch function with the `exec-` prefix plus its repository delegate; the `to_remote()` arm with ID-bound withholding; the `execution_observations/` contract README and `codex.jsonl` fixture; identity, replay, enrichment, compatibility, and fixture-equality tests. Out — any hook, dispatcher, or generated-config change.
  - Dependencies: none
  - Done when: the five variants round-trip through storage and export, including `final`, `provisional`, and `unreported` usage; a repeated insert of the same payloads inserts zero rows; enrichment keeps an equal `RequestKey`; the export reader output for seeded rows equals `codex.jsonl`; an empty or over-bound identifier withholds the row; existing Claude observation tests and the vendored contract fixtures are unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml remote_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`; `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`.
  - Completed: 2026-12-15
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/repository.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `cli/src/services/agent_trace_export/fixtures/execution_observations/codex.jsonl`, `cli/src/services/hooks/claude_observation.rs`
  - Result: Added `RequestKey`, `TurnKey`, `RequestOutcome`, `TurnOutcome`, `RequestUsage`, `TokenCounters`, and the `turn_started`, `turn_ended`, `request_started`, `request_ended`, and `request_turn_linked` payload variants. `ContentAddressedObservationRow` now carries its harness; the Claude callers pass `claude`, so their rows and IDs are unchanged. `insert_execution_observations(Vec<ExecutionObservationInsert>)` derives the harness from the typed key, rejects non-execution payloads and empty required native identifiers or `kind` before writing anything, and stores `exec-<sha256>` IDs with `ON CONFLICT DO NOTHING`. `response_id` is optional metadata and never rejects an observation. `to_remote()` withholds rows with an empty or over-ID-bound required identifier or `kind`, omits empty or over-bound `response_id` and `model_id` (ID) and over-bound `error` (Long), and omits counters that are not safe integers. The new `execution_observations/` README and `codex.jsonl` (9 rows covering all five types) describe the proposed contract. Tests cover content-addressed identity with replay (identical link facts store one row, a replay inserts 0 rows, and the first `observed_at_ms` is kept), enrichment identity, required-identifier rejection with an empty optional `response_id` accepted, absent-versus-zero counters, fixture equality, and one remote projection test for required-identifier withholding and optional-field omission at and over the bounds.
  - Deviations: `hooks/claude_observation.rs` gained the five new variants in its exhaustive `model_state_for` match (compile-only; no behavior change). `RepositoryAgentTraceDb::insert_execution_observations` carries `#[allow(dead_code)]` with a reason until T02 adds the production caller.
  - Follow-up correction: `response_id` was removed from required-identifier validation, because it is optional metadata, not request identity. The T01 tests were consolidated at the same time.
  - Verify: `test agent_observation` passed (29); `test remote_observation` passed (22); `test agent_trace_export` passed (47, including `control_plane_contract` tests); `clippy --all-targets -- -D warnings` passed; `fmt -- --check` passed; `git diff main -- cli/src/services/agent_trace_export/fixtures/control_plane/` empty.
  - Context impact: important — new observation variants, a new identity prefix, and remote projection rules; affects `context/sce/agent-trace-db.md`, `context/sce/agent-trace-export-readers.md`, and `context/glossary.md`.
  - Context synchronization: synced

- [x] T02: `Capture Codex turn and request observations from native hooks` (status:done)
  - Task ID: T02
  - Scope: In — `CodexHookEvent` request fields; `PreModelRequest`, `PostModelRequest`, and `Interrupt` dispatch arms; direct mapping functions in `hooks/codex/execution.rs`; `turn_started` from `UserPromptSubmit` and `turn_ended` from `Stop`, written first on the arm's single database connection and independently of `prompt` and `last_assistant_message`, with observation insert failures logged and not propagated to the conversation write; `codex_hook_config.rs` required registrations and typed groups; `codex_hook_trust.rs` event handling; the Pkl renderer, its generation contract check, and the regenerated `config/.codex/hooks.json`; one dispatch test per new arm; the AC9 turn-independence tests. Out — fixture replay suites and repository-wide validation (T03), rollout parsing, `SubagentStart`/`SubagentStop` capture.
  - Dependencies: T01
  - Done when: each listed hook writes the observations in the mapping table through `insert_execution_observations`; a payload missing a required identifier writes no observation and follows the existing fail-open logging; a `Stop` with a `null` or missing `last_assistant_message` still writes `turn_ended`; an observation insert failure does not prevent the conversation write; each arm opens the database once; existing Codex message, part, diff-trace, and bash-policy behavior is unchanged; generated config contains seven `sce hooks codex` and six mutation-scope registrations; `sce doctor` reports a document without the new registrations as incomplete.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::codex`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::codex_hook_config`; `nix run .#pkl-check-generated`.
  - Completed: 2026-12-15
  - Files changed: `cli/src/services/hooks/codex/mod.rs`, `cli/src/services/hooks/codex/execution.rs` (new), `cli/src/services/hooks/codex/tests.rs` (new), `cli/src/services/hooks/codex/user_prompt_submit.rs`, `cli/src/services/hooks/codex/stop.rs`, `cli/src/services/agent_trace_db/repository.rs`, `cli/src/services/codex_hook_config.rs`, `config/pkl/renderers/codex-content.pkl`, `config/pkl/renderers/generation-contract-check.pkl`, `.codex/hooks.json`
  - Result: `CodexHookEvent` now carries `thread_id`, `agent_id`, `request_id`, `attempt_number`, `kind`, `status`, `error`, `response_id`, and `token_usage`. The dispatcher has `Interrupt`, `PreModelRequest`, and `PostModelRequest` arms. It takes an injected clock and an `AsyncFnOnce` database opener, so each arm can open the database at most once. `hooks/codex/execution.rs` maps payloads directly to observations:
    - `turn_started` and `turn_ended`: a turn `thread_id` is `agent_id` when present, else `session_id`.
    - `request_started` and `request_ended`: a missing or unrecognized `status` maps to `unknown`. A `token_usage` object maps to `final` with renamed counters; `null` or an absent value maps to `unreported`.
    - `request_turn_linked`: written only when `turn_id` is present.
    - A blank or missing required identifier returns an error before the database opens, so the arm writes nothing and the existing `sce.hooks.codex.error` fail-open log applies.
    - The `UserPromptSubmit` and `Stop` arms write the turn observation first, on the arm's one connection, then run the existing conversation validation and persistence unchanged. An insert failure is logged as `sce.hooks.codex.observation_write_failed` and is not propagated.
    - `codex_hook_config.rs` requires 13 registrations, types the `PreModelRequest`/`PostModelRequest` groups, and labels them `pre_model_request`/`post_model_request`.
    - The renderer adds `sce hooks codex` for `Interrupt`, `PreModelRequest`, and `PostModelRequest`, which makes seven `sce hooks codex` registrations beside the six mutation-scope ones. The two request hooks set `"timeout": 5`. The contract check asserts the new counts and timeouts.
    - The tracked `.codex/hooks.json` got the same three registrations, in the setup-merge layout.
  - Deviations: `codex_hook_trust.rs` was not changed. Its hash already handles any event with a key label, and the request hooks use an explicit timeout. The `Stop` and `UserPromptSubmit` arms now open the database before the conversation validation runs. A `Stop` with a `null` message therefore opens the database, which it previously skipped. A missing `last_assistant_message` or `prompt` still returns the same conversation-validation error, after the turn observation is written.
  - Assumptions: Codex's trust-state key labels for the new events are `pre_model_request`/`post_model_request`. The 5-second request-hook timeout is a local choice; the T03 live run should check latency.
  - Verify: `test services::hooks::codex` passed (8). `test services::codex_hook_config` passed (2 new tests, run in the `services::codex_hook` filter, 31 passed). `nix run .#pkl-check-generated` passed (181 files). Also passed: `test services::hooks` (269), `test services::doctor` (27), `test services::setup` (93), `clippy --all-targets -- -D warnings`, and `fmt`.
  - Context impact: important. Adds the Codex hook-to-observation mapping, three new required Codex hook registrations, and the request-hook timeout. Affects `context/sce/codex-integration-runtime.md` and `context/reports/harness-capabilities/sce-coverage-matrix.md`.
  - Context synchronization: synced

- [ ] T03: `Validate Codex execution capture with fixture replay, a live run, and repository checks` (status:todo)
  - Task ID: T03
  - Scope: In — `cli/src/services/hooks/fixtures/codex/cx-e34.jsonl` with the X1, X3, X4, X6, and X7b hook payload lines from research commit `29a478a3`; a test-only loader; behavioral replay tests through the production dispatcher into a scratch repository database for retry identity and double replay (X7b), multi-request turn attribution (X1), cancelled versus failed (X4, X7b), pre-request without post-request (truncated X1), compaction kind (X6), and child identity (X3); one bounded live Codex run with the freshly built `sce` binary as described in AC2; the repository-wide checks under `Full validation`; a record of exact commands, versions, and results in the plan. Out — new test frameworks, mocks of the database, tests that duplicate T01 or T02 checks, committed transcripts, credentials, or scratch data.
  - Dependencies: T02
  - Done when: the replay tests prove AC1, AC3, and AC5 against stored rows, counting logical requests as distinct `(thread_id, request_id)` and attempts as distinct `RequestKey` values; the live run result for AC2 is recorded with the `codex --version` and `sce version` output, or the authentication, quota, or execution limitation that stopped it is recorded without repeated attempts; every `Full validation` command was run and its exact result is recorded; no unrun check is reported as passed.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::codex::execution`; the AC2 live run; every command under `Full validation`.
  - Context synchronization: pending

## Open questions

- Simplification taken: no `RequestTimingObserved` variant. `request_started` and `request_ended` are separate rows, and each row's `observed_at_ms` is already the capture time. A timing variant would duplicate that column. Add it back only if a reviewer needs timing as a separate fact.
- `request_turn_linked` is kept separate as requested, although Codex carries `turn_id` inline on every request hook. The justification is a single place for link facts once Claude and Pi resolve links after the fact. Dropping it for now would remove one row per attempt; confirm the separate fact is wanted.
- No link row is written when a request hook lacks `turn_id`; absence means "unattributed". The research recommendation has an explicit `Unattributed { reason }` link. No CX-E34 request lacked `turn_id`, so the plan adds no such variant.
- The turn-hook `thread_id` rule (`agent_id`, else `session_id`) rests on CX-E34 only. If a reviewer prefers no mapping at all, `TurnKey::Codex` could hold `session_id`, optional `agent_id`, and `turn_id`, which every Codex hook carries directly. That shape would no longer match `RequestKey`'s `thread_id`.
- `PreModelRequest` and `PostModelRequest` run before and after every model attempt, so each attempt now pays one repository database open and one insert on the request path. T02 must choose the registration timeout for these two events; `codex_hook_trust.rs` gives a 1-second default only to `SessionEnd` and `Interrupt` today. The live run in AC2 should note any visible latency.
