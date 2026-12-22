# Plan: pi-execution-observations

## Change summary

Make Pi the third producer of the typed execution observations that Codex and
Claude already write to the `agent_observations` table. Pi turns, requests,
request-to-turn links, inputs, compaction consumption, and supported lifecycle
facts go through the existing `insert_execution_observations` and
`insert_agent_observation` paths, the existing export readers, and the existing
`agent_observations` sync stream. Separately, Pi tool calls are persisted as
conversation tool parts under the existing conversation metadata contract.

No table, migration, queue, background service, delivery mechanism, or export
gate is added. Existing Pi conversation, diff, Bash policy, mutation-scope, and
guarded user Bash behavior stays unchanged. Codex, Claude, and OpenCode stored
JSON, observation IDs, and projections stay unchanged.

Evidence: PI-E32, PI-E35, PI-E36, and PI-E20 for Pi `1.10.0`, which is the
installed version. Its extension types declare every event and field this plan
uses. Pi `1.10.0` has no permission event, no working-directory event, and no
native subagent. The repository pins Pi types at `0.80.6`.

### Rules

- **Turn.** One SCE turn is one Pi execution: from the first `input`, or the
  first `agent_start` when no `input` precedes it, to `agent_settled`.
  `TurnKey::Pi { session_id, entry_id }` uses the raw Pi session ID and the
  first persisted `user` or `custom_message` entry of the execution. A
  continuation `agent_start` with `turnIndex` 0 stays in the same turn.
- **Input membership.** The execution lifecycle decides membership. An `input`
  that arrives while an execution is active belongs to that execution. Matching
  uses native evidence, not position: a new `user` or `custom_message` entry
  gets the native `streamingBehavior` of the one pending `input` whose `text`
  equals the entry's text, as `delivery`. An entry with no matching `input`,
  or with more than one, stores no `delivery`.
- **Entry resolution.** The parent walk only resolves persisted entry IDs. At
  each `turn_end`, the walk starts at `messageEntryId` and follows `parentId`
  through `ctx.sessionManager.getEntry`. For the first `turn_end`, it stops at
  the first `user` or `custom_message` entry. For a later `turn_end`, it stops
  at the previous successfully resolved `messageEntryId` of the same
  execution. Every walk stops after a fixed step bound. A walk that hits the
  bound or a missing entry resolves nothing for that `turn_end`, and the
  boundary stays at the last resolved request. The extension keeps no set of
  walked entries.
- **Request.** `RequestKey::Pi { session_id, entry_id }` uses
  `turn_end.messageEntryId`. `responseId` is an observation field. Every
  `turn_end` with a `messageEntryId` stores its request, whether or not the
  turn is known. A request has one `request_turn_linked` to its execution's
  turn key only when that turn key is known.
- **Usage.** `stopReason` `stop`, `length`, or `toolUse` with a `usage` object
  stores `final` counters. `aborted` or `error` with a `usage` object stores
  the raw counters as `provisional`; a zero there is not confirmed zero
  consumption. No `usage` object stores `unreported`. Absent counters stay
  absent.
- **Unobserved executions.** An execution interrupted before its first
  `turn_end` has no anchor. It stays unobserved: no turn, request, link, or
  input row. When the first walk fails, the turn stays unknown: the
  execution's requests are still stored, without links, and it stores no
  turn, input, or terminal row. SCE writes no synthetic identity for it.
- **Terminal.** `agent_settled{aborted: false}` stores `turn_ended{completed}`,
  and `aborted: true` stores `turn_ended{interrupted}`. Only an explicit
  boolean `aborted` produces a terminal row. A missing or non-boolean
  `aborted`, a missing `agent_settled`, or a last
  `agent_before_settle.outcome` of `error` stores no `turn_ended`.
- **Reset.** `session_before_switch`, `session_shutdown`, and `session_start`
  discard the active execution and its unpaired inputs.
- **Forks.** In PI-E32 P6 (CLI fork) and P7 (RPC fork), each fork process
  delivered exactly one `turn_end`. Its `messageEntryId` (`e52c3262`, `efd87bf8`)
  is a new entry that is absent from the parent file. None of the copied
  requests produced a `turn_end`. Copied history therefore never reaches the
  producer. This rests on the live-delivery behavior, not on session-scoped
  keys. T03 tests it, and T06 checks it on the installed Pi.
- **Compaction.** A `compactionEntry` with `usage` stores one
  `session_consumption_observed` keyed by
  `ConsumptionKey::Pi { session_id, entry_id }`. It has no request key.
- **Tool parts.** Pi `tool_call` stores a `tool_call/requested` part.
  `tool_result` stores `tool_result/success`, or `tool_failure/error` when
  `isError` is true. Each part has `tool_call_id` = native `toolCallId` and no
  `agent_id` or `agent_type`. Tool parts do not depend on execution
  attribution.
- **Delivery.** The extension reuses its existing fire-and-forget `sce hooks`
  spawn helper, which `conversation-trace` already uses. It sends one batch per
  `turn_end` and one at `agent_settled`. Pi has no evidence of lost async
  deliveries. T06 checks a single-prompt `--mode json` exit. If rows are lost
  there, the loss is recorded as a limitation and no new mechanism is added in
  this plan.
- **Activation.** Release coordination. Every valid Pi row is exported. Compatible
  Control Plane ingestion for Pi rows must be deployed before an SCE release
  ships Pi capture.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the
check that proves it. `/validate` runs these checks; no task in the stack
performs final validation.

- [x] AC1: The Rust intake maps native Pi facts to the shared contract: requests with raw counters, `model_id` `provider/model`, `response_id`, `started_at_ms`, outcome, and the `final`/`provisional`/`unreported` usage rule; turns; links; inputs; compaction consumption; and `session_started`, `session_ended`, `model_changed`, and `compaction_ended` with native fields only. A replayed batch adds no content-addressed `exec-` row. Lifecycle rows keep the existing Codex and Claude behavior: UUIDv7 IDs, so a replayed lifecycle fact adds a row. A malformed batch writes nothing and fails open.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::pi_observation`
- [x] AC2: The extension groups PI-E32 sequences correctly. Multi-request, steering, follow-up, and continuation runs each produce one turn. Abort produces `interrupted`. SIGINT before the first `turn_end` produces no execution facts.Switch and resume reset state. A fork produces only its new request. Requests are sent when the turn is unknown. Input delivery is matched by native text and is absent when ambiguous. Pending inputs are bounded, each walk stops at the last resolved request, and a missing or non-boolean `aborted` produces no terminal fact.
  - Validate: `nix run nixpkgs#bun -- test config/lib/pi-plugin`
- [x] AC3: Pi tool calls store `tool_call/requested` and `tool_result/success` or `tool_failure/error` parts that share the native `toolCallId`, with no agent fields. The normalized intake still rejects tool part types from `opencode`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::conversation_trace`; `nix run nixpkgs#bun -- test config/lib/pi-plugin`
- [x] AC4: The export reader output for Pi rows equals `fixtures/execution_observations/pi.jsonl`. Pi rows pass the `outbound_contract` checks with only named Pi gaps. Existing fixtures are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export`; `... test ... outbound_contract`; `git diff main -- cli/src/services/agent_trace_export/fixtures/control_plane/ cli/src/services/agent_trace_export/fixtures/shared_contract_v1/ cli/src/services/agent_trace_export/fixtures/execution_observations/codex.jsonl cli/src/services/agent_trace_export/fixtures/execution_observations/claude.jsonl` is empty.
- [x] AC5: Usage is counted once. `message_end` conversation batches are unchanged and carry no usage. No Pi code reads cumulative session statistics.
  - Validate: `nix run nixpkgs#bun -- test config/lib/pi-plugin`, including `message_end sends the exact conversation batch without usage` in `sce-pi-extension.test.ts`; `rg -n "getSessionStats|get_session_stats" config/lib/pi-plugin cli/src/services/hooks/pi_observation` returns nothing.
- [x] AC6: Real Pi sessions produce the rows end to end. One RPC session with one multi-request prompt that uses a tool and receives one steer stores: one turn; at least two linked requests; one steering input; and matching tool parts. One aborted prompt stores `turn_ended{interrupted}` and a `cancelled` request with `provisional` usage. One fork stores only the fork's new request. One `--mode json` prompt stores its turn and request rows.
  - Validate: the T06 lane of `config/lib/pi-plugin/real-pi-runtime-smoke/run.sh`, with isolated `PI_CODING_AGENT_DIR`, `XDG_STATE_HOME`, and scratch repository, `agent_trace.auto_sync` disabled, no `sce sync`, and `pi --version` and `sce version` recorded in the validation report. Provider failures are recorded as limitations. No scratch data is committed.

### Full validation

- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix run nixpkgs#bun -- test config/lib/pi-plugin`
- `nix run .#pkl-check-generated`
- `nix flake check`
- `git diff main -- cli/migrations/` is empty; the full `git diff main` is inspected and unnecessary code or tests are removed.

### Context sync

- T01 — `context/sce/agent-trace-execution-observations.md`: Pi keys, `input_observed`, `session_consumption_observed`, projection, and `pi.jsonl`.
- T01 — `context/sce/agent-trace-export-readers.md`: named Pi gaps in the `outbound_contract` tests.
- T01 — `context/glossary.md`: SCE turn as one Pi execution; session consumption.
- T02 — `context/sce/pi-execution-observations.md` (new): intake envelope, field mapping, usage rule, lifecycle mapping, unsupported Pi events.
- T03 — `context/sce/pi-execution-observations.md`: execution grouping, input membership, bounded entry resolution, unobserved executions, reset, fork evidence, delivery.
- T03 — `context/sce/pi-extension-runtime.md`: the execution slice, the Pi `1.10.0` type baseline, and the stale `0.80.6` statements.
- T04 — `context/reports/harness-capabilities/sce-coverage-matrix.md`: Pi execution and lifecycle capture.
- T05 — `context/sce/pi-extension-runtime.md` and `context/sce/agent-trace-export-readers.md`: Pi tool parts.
- T06 — `context/sce/pi-execution-observations.md`: the smoke lane and the versions it ran against.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/` (keys, two variants, projection); `cli/src/services/agent_trace_export/` (Pi fixture, named gaps); new `cli/src/services/hooks/pi_observation/` and hidden `sce hooks pi-observation` routing; `cli/src/services/hooks/conversation_trace.rs` and `tool_call_part.rs` (Pi tool parts); `config/lib/pi-plugin/` (extension, tests, smoke); `config/lib/package.json` and `bun.lock` if the type baseline must move to `1.10.0`.
- **Out of scope:** Pi subagents and agent IDs; permission and working-directory mappings; tool stages that Pi does not expose; historical reconstruction; other harnesses; Control Plane accounting or pricing; the vendored `control_plane` contract.
- **Constraints:** native identifiers only, with no synthetic IDs, origins, outcomes, or counters; Pi interpretation stays in the extension and `pi_observation`; typed Rust errors without `anyhow` in the new intake; no `dyn Trait`; delivery fails open; each behavior is tested once, at the layer that owns it.
- **Non-goal:** a shared execution state machine; fact merging in SCE; export gating.

## Assumptions

- Two contract additions are needed. No existing variant represents an input absorbed into a running turn. No existing variant represents consumption that has no request. `compaction_ended` uses UUIDv7 IDs and is not replay-safe for usage.
- Pi request `kind` is `assistant_message`, as for Claude. `outcome` maps `stop`, `length`, and `toolUse` to `completed`, `aborted` to `cancelled`, `error` to `failed`, and any other value to `unknown`.
- `TurnOutcome` is not extended. An `error` settle writes no `turn_ended`, as Claude `StopFailure` does.
- `/validate` runs the acceptance criteria after T06, which keeps validation last.

## Task stack

- [x] T01: `Add Pi keys and input and consumption variants to the execution contract` (status:done)
  - Task ID: T01
  - Scope: In — `RequestKey::Pi`, `TurnKey::Pi`, `ConsumptionKey::Pi`; `input_observed { turn, entry_id, delivery? }` and `session_consumption_observed { consumption, kind, model_id?, trigger?, usage }` as `exec-` variants; projection; `pi.jsonl` and README with unsupported Pi events and the release prerequisite; named Pi gaps. Out — producers.
  - Dependencies: none
  - Done when: AC4 holds for the contract rows; existing rows and IDs are byte-identical.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace`; `... test ... outbound_contract`.
  - Completed: 2026-12-22
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/pi.jsonl` (new), `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `cli/src/services/sync/sync.rs`, `cli/src/services/hooks/claude_observation.rs` (exhaustive match arms only).
  - Result: Added `RequestKey::Pi` and `TurnKey::Pi` (`session_id`, `entry_id`), a new `harness`-tagged `ConsumptionKey` with `Pi`, and the `InputObserved` and `SessionConsumptionObserved` payload variants. Both variants go through `insert_execution_observations` with `exec-` content-addressed IDs and the empty-identifier rejection. The projection withholds rows with invalid `session_id`, `entry_id`, or `kind`, and omits invalid `delivery`, `model_id`, `trigger`, and counters. `pi.jsonl` holds 21 rows from native PI-E32, PI-E35, and PI-E20 values: the steered execution, the aborted execution, the P6 fork request, and the manual compaction consumption. It was generated independently in Python and equals the export reader output. The README covers the Pi keys, the Pi mapping, unsupported Pi events, and the release prerequisite. The `outbound_contract` sync checks accept the two new types as unknown types. For Pi execution rows they also accept `harness` `UnexpectedValue` and `sessionId` `UnmatchedIdentity` when the ID is a valid `pi_` identity.
  - Verify outcome: `... test ... agent_trace` passed (244 passed); `... test ... outbound_contract` passed (2 passed); the `services::sync` contract tests passed (21 passed, 1 ignored smoke); the full CLI test suite passed (1163 passed); `clippy --all-targets -D warnings` and `fmt --check` are clean. `git diff main` on the existing `control_plane/`, `shared_contract_v1/`, `codex.jsonl`, and `claude.jsonl` fixtures is empty.
  - Deviations/assumptions: `delivery` and `trigger` are stored as native strings. `session_consumption_observed.usage` reuses `RequestUsage`. The PI-E32 capture does not keep `streamingBehavior`, so the fixture's `delivery: steer` comes from the Pi `1.10.0` `InputEvent` type for the RPC `steer` command; the README states this. The unchanged Codex session-ID gap test was generalized to cover the `pi_` prefix.
  - Context impact: Shared execution contract and export conformance: new Pi keys and two new `exec-` variants with their projection; a new `pi.jsonl` contract fixture; named Pi gaps in the `outbound_contract` tests. Affects `context/sce/agent-trace-execution-observations.md`, `context/sce/agent-trace-export-readers.md`, and `context/glossary.md`.
  - Context synchronization: synced

- [x] T02: `Add the sce hooks pi-observation intake` (status:done)
  - Task ID: T02
  - Scope: In — hidden command routing; a `kind`-tagged envelope of native Pi facts; mapping in `cli/src/services/hooks/pi_observation/`; `pi_` session prefix; typed `PiObservationError`; one mapping test per fact kind from fixture values, plus replay. Out — extension.
  - Dependencies: T01
  - Done when: AC1 holds.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::pi_observation`.
  - Completed: 2026-12-22
  - Files changed: `cli/src/services/hooks/pi_observation/mod.rs` (new), `cli/src/services/hooks/pi_observation/tests.rs` (new), `cli/src/services/hooks/mod.rs`, `cli/src/services/hooks/commit_hooks.rs`, `cli/src/cli_schema.rs`, `cli/src/services/parse/command_runtime.rs`.
  - Result: Added a hidden `sce hooks pi-observation` command. It reads a batch `{sessionId, facts[]}` from STDIN. Each fact is tagged by `kind`: `execution_started`, `input`, `turn_end`, `agent_settled`, `session_compact`, `session_start`, `session_shutdown`, or `model_select`, and the fields use native Pi names.
    - The command parses and maps the whole batch before it opens the DB. Invalid JSON, an unknown `kind`, a missing field, a blank identifier, or a non-integer counter fails the batch. A failed batch is logged as `sce.hooks.pi_observation.error`, writes nothing, and the command returns empty output. An empty batch does not open the DB.
    - `turn_end` stores `request_ended` with `kind: assistant_message`, `model_id` `provider/model` (only when both are present), `response_id` when not blank, `started_at_ms` from `timestamp`, the stop-reason outcome, and the `final`/`provisional`/`unreported` usage rule with raw counters. It also stores `request_turn_linked`.
    - `execution_started` stores `turn_started`, `input` stores `input_observed` with `streamingBehavior` as `delivery`, and `agent_settled` stores `turn_ended` (`completed` or `interrupted`).
    - `session_compact` stores `session_consumption_observed` when the entry has `usage`, and always stores `compaction_ended{trigger}`.
    - `session_start`, `session_shutdown`, and `model_select` store `session_started{source}`, `session_ended{reason}`, and `model_changed{from_model, to_model, source}`.
    - Execution rows go through `insert_execution_observations`, and lifecycle rows go through `insert_agent_observation` on the `pi_` session with `harness = pi`. The two write paths fail independently.
  - Verify outcome: `... test ... services::hooks::pi_observation` passed (7 passed). The native PI-E32/PI-E20 batches store exactly the 21 `pi.jsonl` rows, with equal `observationId`, `sessionId`, `harness`, and `payload`, and a replay adds no row. The routing test `pi_observation_hook_parses_to_hook_subcommand_and_is_hidden` passed. The full CLI suite passed (1171 passed, 1 ignored). `clippy --all-targets -D warnings` and `fmt --check` are clean.
  - Deviations/assumptions: The replay guarantee covers the content-addressed `exec-` rows. Lifecycle rows use the shared lifecycle path with UUIDv7 IDs, as root Codex and Claude lifecycle rows do, so a replayed lifecycle fact adds a row. `session_started` has no `model_id`, because Pi `session_start` carries no model. A stop reason outside the known set stores `unknown` with `provisional` usage. Unknown fields inside facts, such as `cost` or `contextWindow`, are ignored.
  - Context impact: New Pi producer of execution and lifecycle observations: the intake envelope, the field mapping, the usage rule, the lifecycle mapping, and the fail-open behavior. Affects the new `context/sce/pi-execution-observations.md` and the producer list in `context/sce/agent-trace-execution-observations.md`.
  - Context synchronization: synced

- [x] T03: `Group Pi executions and forward turn, request, and input facts` (status:done)
  - Task ID: T03
  - Scope: In — one active execution per session; input membership, bounded entry resolution, terminal, reset, and fork rules; delivery through the existing spawn helper; PI-E32 sequence tests; the type baseline when needed. Out — lifecycle events; `message_end`.
  - Dependencies: T02
  - Done when: AC2 and AC5 hold.
  - Verify: `nix run nixpkgs#bun -- test config/lib/pi-plugin`; `nix run .#pkl-check-generated`.
  - Completed: 2026-12-22
  - Files changed: `config/lib/pi-plugin/sce-pi-extension.ts`, `config/lib/pi-plugin/sce-pi-extension.test.ts`; correction: `cli/src/services/hooks/pi_observation/mod.rs`, `cli/src/services/hooks/pi_observation/tests.rs`.
  - Result: Added `createPiExecutionTracker` to the extension. It has handlers for `input`, `agent_start`, `turn_end`, `agent_before_settle`, `agent_settled`, `session_before_switch`, `session_shutdown`, and `session_start`.
    - There is one active execution at a time. It opens at the first `input`, or at `agent_start` when no execution is active. It closes at `agent_settled`. An event with a different session ID discards the active execution, and so do the three reset events.
    - At each `turn_end`, the tracker walks `parentId` from `messageEntryId` through `ctx.sessionManager.getEntry`. The walk is bounded to 64 steps. On the first `turn_end`, it stops at the first `user` or `custom_message` entry, which becomes the turn entry. On a later `turn_end`, it stops at the previous successfully resolved `messageEntryId`; a failed walk leaves that boundary unchanged.
    - Each new input entry takes the `streamingBehavior` of the one pending input whose `text` equals the entry text, and that input is removed. No match, or more than one, sends no `streamingBehavior`. At most 16 inputs are pending; later inputs are not kept.
    - Every `turn_end` with a `messageEntryId` sends `turn_end`, also without an active execution. When the turn is known, the first `turn_end` adds `execution_started` and its `input` fact, and a later `turn_end` adds its new `input` facts. When the turn is unknown, `turn_end` has no `turnEntryId`, and the Rust intake then stores `request_ended` without `request_turn_linked`.
    - `agent_settled` sends `agent_settled{aborted}` only for a known turn, a boolean `aborted`, and a last `agent_before_settle.outcome` other than `error`.
    - `turn_end` forwards only `provider`, `model`, `responseId`, `stopReason`, `timestamp`, and the six usage counters. Message content and cost are not sent.
    - Delivery goes through the shared fire-and-forget `runSceHook`. `conversation-trace` and `diff-trace` now use it too; their payloads are unchanged.
  - Verify outcome: `nix run nixpkgs#bun -- test config/lib/pi-plugin` passed (48 passed, 0 failed). `nix run .#pkl-check-generated` passed (181 files). `rg -n "getSessionStats|get_session_stats" config/lib/pi-plugin cli/src/services/hooks/pi_observation` returns nothing. `tsc -p config/lib` against the pinned `0.80.6` types and `biome check pi-plugin` are clean.
    - The new tests replay the PI-E32 entry chains and event orders: P1 multi-request, steer, follow-up, and abort; P2 continuation; an `error` settle; P3 SIGINT followed by the P4 resume; reset by each of the three events in the same session; a session ID change; the P6 CLI fork; the P7 RPC fork; the input bound; and the step bound on a first and on a later `turn_end`.
    - Removing the reset, or raising the input bound, makes the matching tests fail.
    - Correction (2026-12-22): requests are sent without a known turn, input delivery is matched by native text, the walk boundary is the last resolved request, and a missing or non-boolean `aborted` sends no terminal fact. `nix run nixpkgs#bun -- test config/lib/pi-plugin` passed (55 passed). The new regression tests cover: a request with no active execution; a first-walk failure that still sends both requests; an input without an entry that no longer shifts a later delivery; an ambiguous text match; recovery after a failed walk; and `aborted` absent, `"true"`, or `1`. Moving the boundary on a failed walk, or dropping the boolean check, fails these tests. `... test ... services::hooks::pi_observation` passed (8 passed, including `turn_end_without_turn_entry_stores_the_request_without_a_link`). `... test ... agent_trace_export` passed (53 passed). `clippy --all-targets -D warnings`, `fmt --check`, `tsc`, `biome check`, and `nix run .#pkl-check-generated` are clean.
  - Deviations/assumptions:
    - The type pin stays at `0.80.6`. Moving it would need new platform-specific `outputHash` values for `configLibBashPolicyDeps`, and the darwin value cannot be computed here.
    - The `0.80.6` types already declare `input.streamingBehavior` and `sessionManager.getEntry`. Three Pi `1.10.0` additions are read through narrow local types: `turn_end.messageEntryId`, `agent_settled.aborted`, and the `agent_before_settle` event with its `outcome`.
    - The extension has no `message_end` tests. `message_end` handling is unchanged except that it calls the shared spawn helper.
  - Context impact: The Pi extension now produces execution observations: grouping, input membership, bounded entry resolution, unobserved executions, reset, fork behavior, and delivery. Affects `context/sce/pi-execution-observations.md`, which still says the extension sends no batches, and `context/sce/pi-extension-runtime.md`, which needs a new slice and the type-baseline statements.
  - Context synchronization: synced

- [x] T04: `Forward Pi lifecycle and compaction facts` (status:done)
  - Task ID: T04
  - Scope: In — `session_start`, `session_shutdown`, `model_select`, and `session_compact` forwarding with native fields only. Out — `session_before_compact`, `session_compact_failed`, permissions, working directory.
  - Dependencies: T03
  - Done when: the extension sends these facts and nothing for unsupported events.
  - Verify: `nix run nixpkgs#bun -- test config/lib/pi-plugin`.
  - Completed: 2026-12-22
  - Files changed: `config/lib/pi-plugin/sce-pi-extension.ts`, `config/lib/pi-plugin/sce-pi-extension.test.ts`.
  - Result: The extension sends one single-fact batch for each `session_start`, `session_shutdown`, `model_select`, and `session_compact` event, through the shared fire-and-forget `runSceHook`. These facts do not depend on an active execution.
    - `session_start` and `session_shutdown` send `reason`. They also still discard the active execution.
    - `model_select` sends `provider` and `id` of `model` and `previousModel`, and `source`.
    - `session_compact` sends `reason`, the compaction entry `id`, and the six usage counters when the entry has `usage`. The summary, cost, session file paths, and model configuration are not sent.
    - `session_before_compact` and `session_compact_failed` have no handler. `session_before_switch` only resets the execution.
  - Verify outcome: `nix run nixpkgs#bun -- test config/lib/pi-plugin` passed (64 passed, 0 failed). The new tests cover each fact's exact payload, the session ID across a fork, an unchanged turn when a compaction or model change occurs during an execution, and no batch for five unsupported or reset-only events. `tsc` against the pinned `0.80.6` types, `biome check pi-plugin`, and `nix run .#pkl-check-generated` (181 files) are clean.
  - Deviations/assumptions: `compactionEntry.usage` is a Pi `1.10.0` field that the pinned types do not declare, so it is read through a narrow local type. The execution-sequence test helper now ignores lifecycle batches, because `session_start` and `session_shutdown` send their own. No real Pi run was made; T06 owns it.
  - Context impact: Domain. The Pi extension now produces lifecycle and compaction facts. Affects `context/reports/harness-capabilities/sce-coverage-matrix.md`, `context/sce/pi-execution-observations.md`, which says these facts are not sent, and `context/sce/pi-extension-runtime.md`.
  - Context synchronization: synced

- [x] T05: `Persist Pi tool-call parts with native IDs and stages` (status:done)
  - Task ID: T05
  - Scope: In — accept `tool_call`, `tool_result`, and `tool_failure` parts from the `pi` producer through the existing `tool_call_part` builders; send them from the existing Pi `tool_call` and `tool_result` handlers. Out — execution observations; agent fields; `opencode` tool parts.
  - Dependencies: none
  - Done when: AC3 holds; existing conversation-trace and extension tests pass unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks::conversation_trace`; `nix run nixpkgs#bun -- test config/lib/pi-plugin`.
  - Completed: 2026-12-22
  - Files changed: `cli/src/services/hooks/tool_call_part.rs`, `cli/src/services/hooks/conversation_trace.rs`, `cli/src/services/hooks/claude_transforms.rs`, `config/lib/pi-plugin/sce-pi-extension.ts`, `config/lib/pi-plugin/sce-pi-extension.test.ts`.
  - Result: Pi tool calls are persisted as conversation tool parts.
    - The first `tool_call` handler sends a `tool_call` part for every tool, before the Bash policy and the mutation-scope gate. A call that SCE blocks therefore still has its `requested` part.
    - The first `tool_result` handler sends a `tool_result` part, or a `tool_failure` part when `isError` is true. The response is the native `content`. The error is the joined text of `content`. `details` is not sent.
    - `pi_tool_call_event` builds one assistant message and one part from each item, through the shared `ToolCallPart` builder. The message IDs are `pi:attempt:<toolCallId>`, `pi:result:<toolCallId>`, and `pi:tool:<toolCallId>`. The builder does not read agent fields for Pi.
    - `ConversationEvent::for_harness` sets the session prefix from the harness. Claude events use it through `ConversationEvent::new`, with unchanged output.
    - The normalized intake accepts the three part types only from the `pi` producer.
  - Verify outcome: `... test ... services::hooks::conversation_trace` passed (28 passed). `nix run nixpkgs#bun -- test config/lib/pi-plugin` passed (67 passed). The full CLI suite passed (1174 passed, 1 ignored). `clippy --all-targets -D warnings`, `fmt --check`, `tsc` against the pinned `0.80.6` types, `biome check pi-plugin`, and `nix run .#pkl-check-generated` (181 files) are clean.
    - Done checks: `stages_share_the_native_call_id_and_store_no_agent_fields` covers the statuses, the shared `toolCallId`, the absent agent fields, and an unchanged export projection. `other_producers_and_unidentified_calls_store_nothing` covers the `opencode` rejection. Three extension tests cover a success, a failure, and a blocked call.
  - Deviations/assumptions: Existing extension tests count every spawned `sce` process. The shared fake-process recorder in the test file now keeps tool-part batches in a separate list. No existing test body or assertion changed. A repeated delivery adds a second part row, because the normalized path does not deduplicate parts. No real Pi run was made; T06 owns it.
  - Context impact: Domain. Pi is a second producer of `tool_call`, `tool_result`, and `tool_failure` parts, with `pi:` message IDs. Affects `context/sce/pi-extension-runtime.md`, `context/sce/agent-trace-export-readers.md`, `context/sce/agent-trace-hooks-command-routing.md`, `context/reports/harness-capabilities/sce-coverage-matrix.md`, and the `parts table` entry in `context/glossary.md`.
  - Context synchronization: synced

- [x] T06: `Add a Pi execution-observation lane to the real-runtime smoke` (status:done)
  - Task ID: T06
  - Scope: In — an RPC and `--mode json` lane in `config/lib/pi-plugin/real-pi-runtime-smoke/` that covers the AC6 scenarios and asserts `agent_observations` and part counts. Out — committed session data; CI wiring that needs credentials.
  - Dependencies: T04, T05
  - Done when: the lane fails on a missing AC6 count, prints the versions and counts on success, and reports missing credentials as a limitation.
  - Verify: `bash -n config/lib/pi-plugin/real-pi-runtime-smoke/run.sh`; one local run.
  - Completed: 2026-12-22
  - Files changed: `config/lib/pi-plugin/real-pi-runtime-smoke/run.sh`, `config/lib/pi-plugin/real-pi-runtime-smoke/observation-driver.mjs` (new), `config/lib/pi-plugin/real-pi-runtime-smoke/observation-check.mjs` (new).
  - Result: `run.sh execution-observations` runs the new lane. `run.sh` without an argument still runs the mutation-attribution lane, with unchanged assertions.
    - The lane builds the branch `sce`, runs the real `sce setup --pi` in a scratch repository, and starts the installed `pi`. `PI_CODING_AGENT_DIR` and `XDG_STATE_HOME` are isolated, `agent_trace.auto_sync` is `false`, and it never runs `sce sync`.
    - `observation-driver.mjs` runs one RPC session with a steered tool prompt and an aborted tool prompt, one `--mode json --fork` of that session, and one single-prompt `--mode json` session.
    - `observation-check.mjs` compares the stored rows with Pi's own session files: exact entry IDs for turns, inputs, requests, and links; outcomes and usage states; and the two parts of each native `toolCallId`. It retries for late rows, because the extension does not wait for its hook processes.
    - The lane exits 1 on a mismatch. It exits 77 with a `LIMITATION` line when `pi` or its credentials are missing, or when a provider request fails.
    - The model is `openai-codex/gpt-5.6-luna`, or `SCE_PI_SMOKE_MODEL`. The scratch `auth.json` holds only that provider's entry, without the OAuth refresh token, and is deleted when the lane ends.
  - Verify outcome: `bash -n config/lib/pi-plugin/real-pi-runtime-smoke/run.sh` passed. The local run passed with Pi `1.10.0`, `sce` `0.4.0-pre-alpha-v19`, and `openai-codex/gpt-5.6-luna`: RPC session with 2 turns, 1 steering input, 2 linked requests per turn, 1 cancelled request with provisional usage, outcomes `completed` and `interrupted`, and 4 tool parts; fork with 1 request; `--mode json` prompt with 1 turn and 1 request.
    - Removing any single turn, input, request, link, terminal, or tool-part row from stored output makes the check fail.
    - An empty agent directory gives `LIMITATION` and exit 77. One earlier run hit a provider overload and also gave `LIMITATION` and exit 77.
    - The mutation-attribution lane passed. `biome check config/lib/pi-plugin` is clean.
  - Deviations/assumptions: Commit `1b84a0b1f` removed the `.#turso` flake app that `run.sh` used, so the mutation lane could not query its DB either. Both lanes now use `turso` from the flake's pinned nixpkgs. No rows were lost at the `--mode json` exit, so no delivery limitation is recorded. The mutation lane needs the `config/lib` dependencies installed; the new lane does not. The checker does not assert `session_started` or `session_ended`, because AC6 does not name them.
  - Context impact: Domain. The real-runtime smoke has a second, credentialed lane, and both lanes query through nixpkgs `turso`. Affects `context/sce/pi-execution-observations.md` and the smoke description in `context/cli/pi-mutation-scope-integration.md`.
  - Context synchronization: synced

## Open questions

None. The update request resolves every earlier question.

## Validation Report

**Status:** validated  
**Date:** 2026-12-22

### Commands run

- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` -> exit 0 (1174 passed, 1 ignored; two further test binaries passed 2 and 1)
- `... test ... services::hooks::pi_observation` -> exit 0 (8 passed)
- `... test ... services::hooks::conversation_trace` -> exit 0 (28 passed)
- `... test ... agent_trace_export` -> exit 0 (53 passed)
- `... test ... outbound_contract` -> exit 0 (2 passed)
- `... clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (clean)
- `... fmt --manifest-path cli/Cargo.toml -- --check` -> exit 0 (clean)
- `nix run nixpkgs#bun -- test config/lib/pi-plugin` -> exit 0 (68 passed, 0 failed)
- `nix run .#pkl-check-generated` -> exit 0 (passed)
- `nix flake check` -> exit 0 (all checks passed on this system; aarch64-darwin, aarch64-linux, and x86_64-darwin omitted)
- `git diff --exit-code main -- cli/migrations/` -> exit 0 (empty)
- `git diff --exit-code main -- <the AC4 control_plane/, shared_contract_v1/, codex.jsonl, and claude.jsonl paths>` -> exit 0 (empty)
- `nix run nixpkgs#ripgrep -- -n "getSessionStats|get_session_stats" config/lib/pi-plugin cli/src/services/hooks/pi_observation` -> exit 1 (no matches, as required)
- `config/lib/pi-plugin/real-pi-runtime-smoke/run.sh execution-observations` -> exit 0 (PASS; Pi `1.10.0`, `sce` `0.4.0-pre-alpha-v19`, model `openai-codex/gpt-5.6-luna`)

### Success-criteria verification

- [x] AC1: Rust intake maps native Pi facts; a replayed batch adds no `exec-` row; a malformed batch writes nothing -> 8 tests pass, including the replay and malformed-batch tests. Lifecycle rows keep UUIDv7 IDs, as the criterion states.
- [x] AC2: The extension groups PI-E32 sequences correctly -> 68 extension tests pass, including the sequence, reset, fork, matching, and bound tests.
- [x] AC3: Pi tool calls store staged parts with the native `toolCallId` and no agent fields; `opencode` is rejected -> both named test commands pass.
- [x] AC4: Pi export equals `pi.jsonl` with only named gaps; existing fixtures unchanged -> both test commands pass and the fixture diff is empty.
- [x] AC5: Usage is counted once; `message_end` batches are unchanged and carry no usage; no cumulative statistics are read -> `message_end sends the exact conversation batch without usage` passes, and the statistics search has no matches.
- [x] AC6: Real Pi sessions produce the rows end to end -> the smoke lane passed: RPC with 2 turns, 1 steering input, 2 linked requests per turn, 1 cancelled request with provisional usage, `completed` and `interrupted` outcomes, and 4 tool parts; the fork stored 1 request; the `--mode json` prompt stored 1 turn and 1 request.

### Failed checks and follow-ups

- None.

### Residual risks

- `nix run nixpkgs#bun -- test config/lib` is no longer in this plan's validation. In the previous run, four `config/lib/sce-info/tests/` files failed because `claude-code/testing` does not resolve. This branch does not change those files.
- Compatible Control Plane ingestion for Pi rows must be deployed before a release ships Pi capture.
