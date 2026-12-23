# Plan: opencode-turn-request-capture

## Change summary

SCE-210 makes OpenCode the fourth producer of the typed execution observations in `agent_observations`. The existing OpenCode agent-trace plugin sends turn, request, link, input, compaction, and cumulative-usage facts through the existing `sce hooks conversation-trace` intake.

The plan adds no table, migration, hook command, queue, or service. The existing definitions in `context/sce/agent-trace-execution-observations.md` stay unchanged. `TurnOutcome` stays `completed` or `interrupted`.

Evidence: Plane SCE-210; `context/reports/harness-capabilities/execution-contract-validation.md`; fixtures OC-E18, OC-E20, OC-E21, OC-E23, OC-E27, OC-E33, OC-E35, OC-E36; OpenCode source tags `v2.5.1` and `v2.6.7`. OpenCode paths below are relative to `packages/` at `v2.5.1`.

### Native evidence

| Fact | Source |
|---|---|
| One execution is one busy period with one terminal event. It can deliver several `steer` and `queue` inputs. No public event marks a boundary between queued prompts. | `core/src/session/run-coordinator.ts:77-128`; `core/src/session/runner/llm.ts:105-237` |
| `inbox.enqueued` holds type, delivery, and metadata. `inbox.delivered` holds only `inboxID`. `delivery.changed` replaces the delivery of a pending item. `cancelled` removes it. | `schema/src/session-event.ts:208-242`; `core/src/session/inbox.ts:265-295` |
| `tool.input.started` is the only tool event with the tool name. All events of one call share `assistantMessageID` and call `id`. | `schema/src/session-event.ts:491-570` |
| The `subagent` call publishes `tool.progress` with the child session ID, and then prompts the child. A follow-up reuses the child session with a new call ID. | `core/src/tool/plugin/subagent.ts:143-187`; OC-E18 |
| Another client can enqueue a user prompt in the child between `tool.progress` and the delegated prompt. The delegated prompt first waits for all `prompt` hooks, no lock covers the child, and the enqueued item holds no call ID. | `core/src/session/prompt.ts:35-53`; `core/src/session/inbox.ts:193-226` |
| The delegated prompt is enqueued before the `subagent` call publishes `tool.success`. | `core/src/tool/plugin/subagent.ts:163-188` |
| A child terminal event is published first. Its report is then enqueued in the parent. Both happen before the child can start another execution. | `core/src/session/execution.ts` `settled`; `run-coordinator.ts:109-114` |
| A report holds `childID`, but no call ID. A follow-up to a running child joins its job, so one report covers both. | `core/src/session/subagent-completion.ts:84-93`; `core/src/job.ts:388-393` |
| A user interruption of a parent does not stop its children. Their reports can still wake the parent. | `execution.ts` `settled` cancels only the job of the same session |
| A `shutdown` interruption keeps the native claim. The next server start resumes the same work. | `execution.ts` `settled`; `core/src/session/execution/restart.ts:1393` |
| A background shell returns `shellID` and `status: "running"` in `tool.success`. Its notice holds `source: "shell"` and the same `shellID`. | `core/src/tool/plugin/shell.ts:290-312`; `core/src/shell/result.ts:79-100` |
| `ctx.session.get` returns the stored session, including `parentID`. | `plugin/src/promise/adapter.ts:707` |
| Compaction events hold the summed `tokens` of that compaction. | `core/src/session/compaction.ts:924-988`; OC-E20 |
| `session.usage.updated` holds the cumulative totals of one session, with its own `evt_` ID and `sessionID`. Title usage appears only there. | `schema/src/session-event.ts:172-180`; OC-E20; OC-E36 |

`v2.6.7` keeps these events and this order. With its optional subagent join mode, one report can cover several child executions.

### Turn rules

- **One execution serves at most one turn.** The first delivered item that opens or carries a turn decides it. This matches the Pi definition, where one execution is one turn and `followUp` inputs are absorbed.
- **Open.** A delivered `user` item opens a turn when the execution has no turn and the session is a confirmed root.
- **Absorb.** Every later `user` item in that execution, `steer` or `queue`, stores `input_observed` with its current delivery mode. The opening input also stores `input_observed`.
- **Carry.** An inbox item carries a turn when it is delegated child input, a subagent report, or a shell notice with a known origin.
- **Open work.** A turn holds the set of native IDs of its unfinished background work: `subagent` calls by call `id` until their input is proven, delegated child inputs and reports by `inboxID`, and shells by `shellID`. A failed call leaves the set. An `inboxID` or `shellID` leaves the set only when the report or notice that covers it is delivered or cancelled.
- **End.** A turn can end only at a terminal event of an execution that serves it in its root session, and only when its open work is empty. SCE writes at most one `turn_ended` for each turn.

| Root executions that served the turn | `turn_ended` |
|---|---|
| All `succeeded` | `completed` |
| All `interrupted`, with a reason other than `shutdown` | `interrupted` |
| Any `failed`, any `shutdown`, or mixed outcomes | none |
| Open work never reported, or reported into another turn | none |
| No terminal event | none |

No row means that the end is unknown. A failed step keeps its failure in `request_ended{failed}`. This is the existing rule for Claude, Codex, and Pi.

### Limitation: queued inputs share one turn

OpenCode can process several queued user prompts in one execution. It publishes one terminal event for all of them and no boundary between them. SCE therefore stores them as one turn, keyed by the first user message.

- The turn count can be lower than the number of user prompts. Each prompt stays visible as one `input_observed` row with its `entry_id` and `delivery`.
- All requests of the execution link to that one turn. SCE cannot state which prompt caused a request.
- The grouping depends on timing. The same prompt opens its own turn when it arrives after the execution ends.
- SCE does not split the turn, because an earlier part would need an invented terminal observation.

The runtime context document must state this limitation.

### Attribution rules

- **Delegation.** The plugin records a call at `tool.input.started` when the tool is `subagent` or `shell`, with the turn of that execution. `tool.progress` establishes a delegation only when its session, `assistantMessageID`, and call `id` match a recorded `subagent` call. `metadata.sessionID` alone establishes nothing.
- **Delegated input.** The plugin collects the `user` items enqueued in the child from the matching `tool.progress` to the `tool.success` of the same call. Exactly one item is proof that it is the delegated input, and it then carries the turn. With no item or with several items, or after `tool.failed`, no item carries the turn.
- **Requests before the proof.** A child request that starts before `tool.success` is stored at once without a link. The link is stored when the proof arrives. Without proof, no link is stored.
- **Ambiguous delegation.** The turn keeps the call as open work, because its child work cannot be identified. It therefore gets no `turn_ended`.
- **Nested.** A child execution serves the turn of its input, so its own calls carry the root turn.
- **Reused child.** The turn belongs to the input item, not to the child session. A later delegation cannot change earlier requests. If input of another turn, or input without a turn, joins a running child execution, later requests of that execution are stored without a link.
- **Report.** A child terminal event moves the inputs of that execution to the unreported list of the child. The next report with that `childID` covers exactly that list. It carries a turn only when all covered inputs have the same turn.
- **Late report.** A report delivered into an execution that already serves another turn does not change that turn. The older turn gets no `turn_ended`.
- **Root identity.** A session is a root only when `session.created` was observed without `parentID`, or `ctx.session.get` returned it without `parentID`. When the lookup fails, the session is unknown: requests are stored, and no turn is opened.
- **Unknown origin.** Automation runs, subagent commands, Code Mode agents, other background jobs, direct user input in a child session, and work resumed after a restart have no turn. Their requests are stored without a link.

### Request rules

- `step.started` stores `request_started` and the link. `step.ended` stores `completed`. `step.failed` stores `cancelled` for `error.type` `aborted`, else `failed`.
- `kind` is `assistant_message`. Present `tokens` are `final`. Absent or null `tokens` are `unreported`.

### Session-level usage rules

Three different facts hold token counters. They are never merged.

| Fact | Type | Meaning | Additive |
|---|---|---|---|
| Model step | `request_ended` | Usage of one request | Yes, once for each request key |
| Compaction | `session_consumption_observed` | Usage of one compaction, outside any request | Yes, once for each consumption key |
| Session total | `session_usage_snapshot` (new) | Cumulative native total at one time | **No** |

- **Compaction.** An ended or failed compaction with `tokens` stores one consumption row. A result without `tokens` stores nothing. A compaction never stores a request, a request link, or a turn.
- **Snapshot scope and provenance.** `session_usage_snapshot` holds a typed key with `harness`, native `session_id`, and native `event_id`; `source`, which is `session.usage.updated`; and the reported `tokens`.
- **Snapshot identity.** The content-addressed ID covers the whole payload. Equal totals in two sessions, or in two events of one session, are different rows. A replay of one event stores no second row.
- **Snapshot use.** The type has its own key type and no `RequestUsage` state, so it cannot pass as consumption or as a request. A consumer must not add snapshots to each other or to the other two facts, because the totals already include them. SCE computes no difference between snapshots.

### Wire contract

| Item | Fields | Basis |
|---|---|---|
| `TurnKey::OpenCode` | `session_id`, `first_user_message_id` | Execution contract research, section 10 |
| `RequestKey::OpenCode` | `session_id`, `assistant_message_id` | Execution contract research, section 10 |
| `ConsumptionKey::OpenCode` | `session_id`, `event_id` | Native compaction event ID |
| `UsageSnapshotKey::OpenCode` | `session_id`, `event_id` | Native usage event ID |

### Release dependency: SCE-212

SCE exports valid rows immediately, and the sync cursor moves past them. Before an SCE release ships this capture, SCE-212 must be deployed with support for these items. This plan does not implement them.

- `ConsumptionKey::OpenCode` on `session_consumption_observed`. OpenCode compaction must be accepted as consumption, not as a request.
- `TurnKey::OpenCode` and `RequestKey::OpenCode` with the fields above.
- `session_usage_snapshot`, with its key and `source` preserved, and excluded from additive consumption.

The `opencode.jsonl` export fixture is the contract input for that work.

### Correlation state

| State | Why it is necessary | Removed | When missing |
|---|---|---|---|
| Pending items for each session: type, delivery, carried turn | `delivered` holds only `inboxID` | `delivered` or `cancelled` | No turn is opened or carried |
| Current execution for each session: turn, open step, requests that wait for proof | Steps and terminals hold no turn. `step.ended` holds no model or start time. | Execution terminal | Request stored without link, model, or start time |
| Recorded `subagent` and `shell` calls, with the collected child inputs | Only `tool.input.started` names the tool. Only the call interval proves the delegated input. | `tool.success` or `tool.failed` | No delegation |
| Unreported inputs for each child | A report holds only `childID` | Next report of that child | Continuation has no turn |
| Background shells: `shellID` to turn | A notice holds only `shellID` | Notice enqueued | Continuation has no turn |

Open work belongs to the turn object and needs no map. Lifecycle events remove all state in normal operation. `session.deleted` removes the session entry. Each map also has the existing limit of 4,096 entries, as protection against lost events. Lost state can only remove a link or a `turn_ended`. It never moves a request to another turn and never ends a turn early.

### Other limitations

- A turn with background work has no `turn_ended` when a newer turn receives the report.
- A failure before the first step stores no failure fact.
- A turn can store `completed` while a Code Mode, image, or video job still runs. The later continuation has no turn, so no second terminal row exists.
- Provider attempts that reuse one `assistantMessageID` are one request.
- OpenCode converts unreported counters to `0` before it publishes `tokens`. SCE cannot detect this.
- When another user prompt is enqueued in a child during the delegation call, or two calls prompt one child at the same time, the affected child requests have no link.
- Fail-open intake returns exit status 0 without proof of persistence.

## Acceptance criteria

- [ ] AC1: OpenCode rows use the shared contract, and existing fixtures, IDs, and definitions are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace`; the same command with `outbound_contract`; `git diff origin/main -- cli/src/services/agent_trace_export/fixtures/execution_observations/{codex,claude,pi}.jsonl` is empty
- [ ] AC2: The intake stores conversation and execution facts together, keeps null usage `unreported`, stores no duplicate execution row on replay, and skips one malformed fact without losing its siblings.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks`
- [ ] AC3: Each turn has at most one `turn_ended`, and only as the outcome table permits. Queued inputs of one execution share one turn and keep their input rows.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [ ] AC4: Parallel, nested, reused, and background child requests link to the originating turn or have no link. They never link to a newer turn and never add a turn.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [ ] AC5: Compaction is stored once as consumption and never as a request. Equal cumulative totals of two sessions stay two rows with their own session and event IDs.
  - Validate: the commands of AC2 and AC3
- [ ] AC6: Conversation capture, part deduplication, timeout, and warnings are unchanged.
  - Validate: the existing tests in `config/lib/agent-trace-plugin` pass; inspect the diff of their assertions
- [ ] AC7: Real standalone and `serve` sessions keep the final turn, request, and conversation rows.
  - Validate: the T05 runs

### Full validation

- `nix run .#pkl-check-generated`
- `nix flake check`
- `git diff origin/main -- cli/migrations` is empty

### Context sync

- T01 — `context/sce/agent-trace-execution-observations.md`: OpenCode keys and `session_usage_snapshot`, as additions only.
- T01 — `context/sce/agent-trace-export-readers.md`: `opencode.jsonl`, the named gaps, and the SCE-212 release dependency.
- T02 — `context/sce/opencode-execution-observations.md` (new): envelope, mapping, and failure behavior.
- T03 — `context/sce/opencode-agent-trace-plugin-runtime.md`: turn and request capture, state, and the queued-input limitation.
- T04 — `context/sce/opencode-execution-observations.md`: attribution, end rules, and limitations.
- T05 — `context/reports/harness-capabilities/opencode.md`: compaction `tokens`, and live results.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`.
  A completed task must be `synced` before another task can start or the plan can
  finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition**
  beside the status. Never infer `synced` from conversation history; write every
  lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/`; `cli/src/services/agent_trace_export/`; test-only gaps in `cli/src/services/sync/sync.rs`; `cli/src/services/hooks/conversation_trace.rs` and one OpenCode mapping module; `config/lib/agent-trace-plugin/`; one research fixture.
- **Out of scope:** SCE-215 lifecycle mapping; tool and agent metadata; normalization, accounting, and pricing; Control Plane changes; a failed turn outcome.
- **Constraints:** Implementation starts after user approval, on the new branch `feat/sce-210-turn-request-opencode-capture` from `origin/main`. The pull request title is "Implement OpenCode turn and request capture". Bus events keep synchronous persistence and the 2,000 ms timeout. Rust uses typed errors and no `dyn Trait`.
- **Sources:** The implementation uses only `main`, SCE-210, the research evidence, and native OpenCode source code.
- **Tests:** Each test verifies one distinct requirement in the layer that owns it: Rust for mapping, identity, and export; TypeScript for correlation. A scenario is not repeated across layers. No new validation infrastructure is added.
- **Non-goal:** native recovery, an event-ordering engine, a watermark, or an exactly-once claim.

## Assumptions

- SCE-207, SCE-208, and SCE-215 are Done in Plane, and their code is on `origin/main` at `ca01a509`.
- Rows of child sessions keep `agent_id` null. Agent metadata belongs to the SCE-215 follow-up.
- `error` holds the native error `type` and `message`, never the provider response body.

## Task stack

- [x] T01: `Add OpenCode keys and usage snapshots to the execution contract` (status:done)
  - Task ID: T01
  - Scope: In — four OpenCode key variants; `session_usage_snapshot`; projection; `opencode.jsonl` from OC-E18, OC-E20, and OC-E21 values; named contract gaps. Out — producers and `TurnOutcome`.
  - Dependencies: none
  - Done when: exported rows equal the fixture, equal totals of two sessions store two rows, and existing fixtures are byte-identical.
  - Verify: the AC1 commands
  - Completed: 2026-12-23
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl` (new), `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `cli/src/services/hooks/claude_observation.rs`, `cli/src/services/sync/sync.rs`, `context/plans/opencode-turn-request-capture.md`
  - Result: Added `RequestKey::OpenCode`, `TurnKey::OpenCode`, `ConsumptionKey::OpenCode`, and `UsageSnapshotKey::OpenCode` with harness tag `opencode`. Added `session_usage_snapshot { snapshot, source, tokens }`, whose typed `source` accepts only `session.usage.updated`. The projection withholds a row with an invalid key identifier and omits an unsafe counter. `opencode.jsonl` holds 16 rows with OC-E18, OC-E20, and OC-E21 values. The outbound contract tests accept only the named OpenCode gaps: `harness`, an `oc_` session ID, and the new type. No producer was added.
  - Verify outcome: `agent_trace` passed (247 tests). `outbound_contract` passed (2 tests). That filter does not match the two named-gap tests in `services::sync`, so the full CLI suite was also run and passed (1,186 passed, 1 ignored). `git diff origin/main` is empty for `codex.jsonl`, `claude.jsonl`, `pi.jsonl`, and `cli/migrations`. Clippy with `-D warnings`, the format check, and `nix run .#pkl-check-generated` passed. `nix flake check` was not run.
  - Done-check evidence: `opencode_execution_rows_export_exactly_the_opencode_contract_fixture` compares exported rows with the fixture. `equal_opencode_usage_totals_stay_separate_per_session_and_event` stores separate rows for equal totals and none on replay. The fixture diff is empty.
  - Context impact: root — a new variant and new key family in the shared observation contract, and new terminology.
  - Notes: The fixture stores `error` as `type: message`, such as `aborted: Step interrupted`. T02 must use this form.
  - Context synchronization: synced

- [x] T02: `Accept OpenCode observation facts in the conversation-trace intake` (status:done)
  - Task ID: T02
  - Scope: In — one typed item kind accepted only for `tool_name: "opencode"`; mapping; insertion through `insert_execution_observations`; failure logging. Out — plugin changes.
  - Dependencies: T01
  - Done when: AC2 holds, and envelopes of other tools reject the item kind.
  - Verify: the AC2 command
  - Completed: 2026-12-23
  - Files changed: `cli/src/services/hooks/conversation_trace.rs`, `cli/src/services/hooks/mod.rs`, `cli/src/services/hooks/opencode_observation/mod.rs` (new), `cli/src/services/hooks/opencode_observation/tests.rs` (new), `context/plans/opencode-turn-request-capture.md`
  - Result: The normalized conversation-trace envelope accepts `type: "execution"` items from `tool_name: "opencode"` only. Each item has a `session_id` and a `kind`: `turn_started`, `input`, `turn_ended`, `step_started`, `step_linked`, `step_ended`, `step_failed`, `compaction`, or `usage_snapshot`. One item maps to at most one observation row. Valid rows go through one `insert_execution_observations` call, separate from the message and part inserts. A malformed fact is skipped and logged as `payload_skipped`. A `turn_started` or `turn_ended` fact is malformed when `turn.session_id` differs from the item `session_id`. A failed insert is logged as `agent_trace_db_batch_failed` with `event_type` `execution`. The success output ends with a new `persisted_executions` count.
  - Verify outcome: `services::hooks` passed (346 tests, run as two disjoint filters of 253 and 93). `services::sync` passed (21 passed, 1 ignored) and `services::agent_trace` passed (212 tests). Clippy with `-D warnings` and the format check passed. `nix flake check` was not run.
  - Done-check evidence: `native_facts_store_the_contract_rows_next_to_conversation_rows_once` compares stored rows with `opencode.jsonl` and finds no new row on replay. `missing_usage_is_unreported_and_reported_zero_stays_zero` covers absent and null `tokens`. `each_malformed_fact_is_skipped_without_its_siblings` covers 13 malformed facts. `pi_envelopes_reject_execution_facts_and_keep_their_messages` covers other tools. `execution_write_failure_is_logged_and_keeps_conversation_rows` covers a failed insert.
  - Context impact: domain — a new item kind in the conversation-trace intake and a new OpenCode fact mapping.
  - Notes: The link is a separate `step_linked` fact, so T04 can send it after the proof arrives. T03 must send `model`, `tokens`, and `error` in their native shape, and it must send the native `started` value as `started_at_ms`. A compaction without `tokens` is valid and stores no row. The two duplicate message and part insert functions are now one generic function with unchanged behavior.
  - Context synchronization: synced

- [x] T03: `Capture OpenCode turns, requests, and usage in the agent-trace plugin` (status:done)
  - Task ID: T03
  - Scope: In — inbox, execution, step, compaction, and usage events; root confirmation; per-session state. Research fixtures OC-E18, OC-E20, OC-E21, and OC-E27 drive the tests. One new sanitized capture holds only the missing wire evidence: `session.inbox.*` and `tool.input.started` for a steer, a queued prompt, a reused child, and a report that arrives during a newer turn. Out — child attribution.
  - Dependencies: T02
  - Done when: AC5 and AC6 hold, and AC3 holds for turns without background work. If the capture contradicts the evidence table, the task stops for a plan revision before plugin changes.
  - Verify: the AC3 command
  - Completed: 2026-12-23
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `context/reports/harness-capabilities/fixtures/opencode/OC-E38/events.jsonl` (new), `context/reports/harness-capabilities/fixtures/opencode/OC-E38/README.md` (new), `context/reports/harness-capabilities/fixtures/opencode/ENVIRONMENT.md`, `context/plans/opencode-turn-request-capture.md`
  - Result: The plugin sends all nine fact kinds of the T02 intake. A delivered `user` item opens a turn only in a confirmed root session with an observed execution start. Later `user` items of the same execution are stored as inputs of that turn. The step facts share the envelope of the assistant message. Every other fact group is one synchronous call with the 2,000 ms timeout. The root is confirmed by `session.created`, or by `ctx.session.get` in the awaited `prompt` hook, which ends before OpenCode enqueues the input. A failed lookup is silent and opens no turn. A compaction without `tokens` sends nothing.
  - Verify outcome: The AC3 command passed (54 tests, 18 of them new). Biome passed. `tsc` reports no error in `agent-trace-plugin`; it reports errors in `pi-plugin`, which this task did not change. `nix run .#pkl-check-generated` passed. `nix flake check` was not run.
  - Done-check evidence: OC-E38 (OpenCode v2.6.7) agrees with the evidence table for a steer, a queued prompt, a reused child, and a late report. AC5: one test proves that a compaction is one consumption fact without a request or turn, and one test keeps equal totals of two sessions separate. AC6: the diff removes no existing assertion; the `items()` test helper now returns only conversation items, because the step envelope also holds execution facts. AC3 without background work: the outcome table and the shared turn of steered and queued input are tested. One live `--standalone` run with a stub `sce` sent the turn start, linked requests, usage, and the final `turn_ended`.
  - Context impact: domain — new capture behavior and correlation state in the OpenCode agent-trace plugin.
  - Notes: Until T04, a turn whose `subagent` call or shell moves to the background (`tool.success` with `metadata.status: "running"` and a `sessionID` or `shellID`) gets no `turn_ended`. T04 replaces this flag with the open-work set. Until T04, a user input that joins an execution started by a report opens its own turn. The tests transcribe fixture values, because the Nix test sandbox does not contain `context/`.
  - Context synchronization: synced

- [ ] T04: `Attribute OpenCode delegated work and end turns after it completes` (status:todo)
  - Task ID: T04
  - Scope: In — recorded calls, carried turns, reports, shell notices, and open work. Tests: parallel and nested children; a reused child across two turns; a follow-up that joins a running child; a late report; an interrupted parent with a running child; progress from another tool with a session ID; an unrelated child prompt during the delegation call; a child request before `tool.success`. Out — other background job kinds.
  - Dependencies: T03
  - Done when: AC3 and AC4 hold.
  - Verify: the AC3 command
  - Context synchronization: pending

- [ ] T05: `Record live OpenCode validation in standalone and serve modes` (status:todo)
  - Task ID: T05
  - Scope: In — bounded runs with the existing `context/reports/harness-capabilities/tooling/` scripts and a freshly built `sce`, and their recorded result. Standalone: a multi-step turn with a background child. Serve: two turns, a manual compaction, and an interruption. One bounded attempt at automatic compaction with a small model context limit. Out — a new smoke lane, CI wiring, and the durability catalog.
  - Dependencies: T04
  - Done when: AC7 holds, or a quota or authentication limit is recorded. Automatic compaction is recorded as verified or unverified.
  - Verify: query the scratch Agent Trace DB; use an isolated `HOME`, `XDG_*`, and repository, disabled remote sync, at most 120 seconds for each run, and recorded versions
  - Context synchronization: pending

## Open questions

- None.
