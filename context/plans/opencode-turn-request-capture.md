# Plan: opencode-turn-request-capture

## Change summary

SCE-210 makes OpenCode the fourth producer of the typed execution observations in `agent_observations`. The existing OpenCode agent-trace plugin sends turn, request, link, input, compaction, and cumulative-usage facts through the existing `sce hooks conversation-trace` intake.

The plan adds no table, migration, hook command, queue, or service. The existing definitions in `context/sce/agent-trace-execution-observations.md` stay unchanged. `TurnOutcome` stays `completed` or `interrupted`.

The revision of 2026-12-23 adds T06 to T08 after a review of T04 against the native source. T06 corrects the attribution of late reports in child sessions. T07 corrects the turn end after a failed `subagent` call. T08 removes the background shell correlation of T04, because SCE-210 does not require it. The delegation proof and the lifecycles of the remaining state stay unchanged. The revision of 2026-12-24 adds T09, which keeps the turn of a prompt that follows a user-run shell command, and T10, which records the state invalidation at `session.moved`. It also defers the cross-directory event isolation defect. See [Deferred issue](#deferred-issue-cross-directory-event-isolation).

The second revision of 2026-12-24 adds T11. A review found that SCE-210 requires bounded state, but the limit of 4,096 does not apply to the collections that a map entry references. T11 applies the existing limit to them. It discards uncertain correlation instead of keeping it. See [Bounded state correction](#bounded-state-correction).

The third revision of 2026-12-24 adds T12. It resolves the open question about a wrong link after a child session moves.

[`opencode-control-plane-contract-alignment`](opencode-control-plane-contract-alignment.md) supersedes the request key, the cumulative usage type, and the export of compactions in this plan. The rule that a compaction is never a request now applies only to local storage.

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
| A shell notice is a `synthetic` item with `source: "shell"`. It holds no turn and no call ID. A background shell notice has a `jobID`, also after a restart. The notice of a user-run shell has none, and it is admitted with `resume: false`, so it starts no execution. `v2.5.1` and `v2.6.7` agree. | `core/src/shell/result.ts` `notification`, `userNotification`; `core/src/tool/plugin/shell.ts` `notify`; `core/src/session/execution/restart.ts` `restartMessage`; `core/src/session/session.ts` `shell` |
| A report is admitted as `steer`. The runner delivers a `steer` item between two steps of a running execution, so a child execution can receive the report of a nested child during work of another turn. | `core/src/session/execution/subagent-report.ts:113`; `core/src/session/runner/llm.ts:219-222` |
| The admission of a prompt cannot be interrupted. An interruption after it publishes `tool.failed`, although the child input is enqueued and the child can run. | `core/src/session/session.ts:171-207`; `core/src/session/runner/step.ts:119-130`, `:369` |
| `experimental.idle` lists running background jobs, but it cannot replace turn attribution. A completed job can leave the list before its notice is admitted, the hook does not run after a failure or an interruption, and an entry does not identify its originating turn. | `core/src/session/background.ts:35-84`; `core/src/session/runner/llm.ts:201-214` |
| `ctx.session.get` returns the stored session, including `parentID`. | `plugin/src/promise/adapter.ts:707` |
| Compaction events hold the summed `tokens` of that compaction. | `core/src/session/compaction.ts:924-988`; OC-E20 |
| `session.usage.updated` holds the cumulative totals of one session, with its own `evt_` ID and `sessionID`. Title usage appears only there. | `schema/src/session-event.ts:172-180`; OC-E20; OC-E36 |

`v2.6.7` keeps these events and this order. With its optional subagent join mode, one report can cover several child executions.

### Turn rules

- **One execution serves at most one turn.** The first delivered item that opens or carries a turn decides it. This matches the Pi definition, where one execution is one turn and `followUp` inputs are absorbed.
- **Open.** A delivered `user` item opens a turn when the execution has no turn, the session is a confirmed root, and the origin of the execution is not unknown. The origin is unknown when a delivered item has no observed enqueue, when a `user` item is delivered while the root status is unknown, or when a request starts before any delivery. A delivered background shell notice also makes it unknown. The notice of a user-run shell does not change it. A known compaction item or another known synthetic item does not.
- **Absorb.** Every later `user` item in that execution, `steer` or `queue`, stores `input_observed` with its current delivery mode. The opening input also stores `input_observed`.
- **Carry.** An inbox item carries a turn when it is delegated child input or a subagent report. A shell notice never carries or opens a turn.
- **Open work.** A turn holds the set of native IDs of its unfinished background work: `subagent` calls by call `id` until their input is proven, and delegated child inputs and reports by `inboxID`. A shell is never open work. A failed `subagent` call leaves the set only when no input was enqueued in its child during the call. An `inboxID` leaves the set only when the report that covers it is delivered or cancelled.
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

- **Delegation.** The plugin records a call at `tool.input.started` when the tool is `subagent`, with the turn of that execution. `tool.progress` establishes a delegation only when its session, `assistantMessageID`, and call `id` match a recorded `subagent` call. `metadata.sessionID` alone establishes nothing.
- **Delegated input.** The plugin collects the `user` items enqueued in the child from the matching `tool.progress` to the `tool.success` of the same call. Exactly one item is proof that it is the delegated input, and it then carries the turn. With no item or with several items, or after `tool.failed`, no item carries the turn.
- **Requests before the proof.** A child request that starts before `tool.success` is stored at once without a link. The link is stored when the proof arrives. Without proof, no link is stored.
- **Ambiguous delegation.** The turn keeps the call as open work, because its child work cannot be identified. It therefore gets no `turn_ended`.
- **Nested.** A child execution serves the turn of its input, so its own calls carry the root turn.
- **Reused child.** The turn belongs to the input item, not to the child session. A later delegation cannot change earlier requests. If input of another turn, or input without a turn, joins a running child execution, later requests of that execution are stored without a link. A report in a child session is such an input, in any delivery order.
- **Report.** A child terminal event moves the inputs of that execution to the unreported list of the child. The next report with that `childID` covers exactly that list. It carries a turn only when all covered inputs have the same turn.
- **Late report.** A report delivered into a root execution that already serves another turn does not change that turn. The older turn gets no `turn_ended`.
- **Shell notice.** The plugin does not correlate a notice with the shell call or its turn. The delivery of a user-run shell notice, which has no `jobID`, is ignored. A background shell notice makes the origin of its execution unknown. The requests of the execution are still stored. In a child execution, later requests have no link. A root execution that already serves a turn keeps that turn.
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

The alignment of the Control Plane contract is a separate follow-up. Its deployment is a requirement for remote activation, not an acceptance criterion of this plan. This plan holds no evidence that SCE-212 is deployed, and no run of this plan sent an OpenCode row to the Control Plane.

### Deferred issue: cross-directory event isolation

This defect is confirmed, pre-existing, unresolved, and deferred to a separate task. SCE-210 neither introduces nor corrects it.

**Scope decision of 2026-12-24, approved by the user:** multi-directory event isolation is excluded from the acceptance and validation scope of SCE-210. The multi-directory check ran and failed. The exclusion does not change that result.

- **Defect.** When one OpenCode server hosts several directories, each plugin instance receives the session events of all of them. The plugin does not filter these events, so each instance stores them in the DB of its own repository.
- **Pre-existing.** The plugin on `origin/main` (`ca01a509`) reads the same unfiltered subscription. It already stores assistant text and reasoning in the wrong DB, and stores such parts twice.
- **Effect on SCE-210.** The new execution facts use the same event loop, so the defect also affects them: an unrelated repository can store turns, requests, and usage, and one request can have two `request_ended` rows. A server with one directory is not affected.
- **Required correction, as separate work.** Process only the events of sessions that belong to the location of the plugin, and add a test with two locations. Some session events arrive without an event location, so the filter must track the location of each session, including a move.
- **Reproduction.** Start one OpenCode v2.6.7 server with three directories. Two of them share a Git remote, and the third has another remote. Start a session with a long shell command in the first directory. During that step, start sessions in the other two. Compare the events that each plugin instance receives with the rows in each Agent Trace DB.
- **Evidence.** `~/.local/share/sce-validation-evidence/sce-210-cross-directory-2026-12-24/`, on the machine that ran the validation. It is local, outside the repository, and not shared. `README.md` holds the full reproduction steps, observed behavior, and risks. The directory also holds sanitized events and rows, the scripts, the tested plugin diff, and checksums. It holds no conversation text and no credentials.

The Validation Report records the failed check. The result stays failed until the separate task corrects the defect and repeats the check.

### Replay and ordering assumptions

Added on 2026-12-24 as documentation only. [Replay assumptions](../sce/opencode-agent-trace-plugin-runtime.md#replay-assumptions) holds the evidence from the source of OpenCode `v2.6.7` ([`plugin/host.ts`](https://github.com/anomalyco/opencode/blob/v2.6.7/packages/core/src/plugin/host.ts), [`bus.ts`](https://github.com/anomalyco/opencode/blob/v2.6.7/packages/core/src/bus.ts)).

1. **Native behavior.** `ctx.event.subscribe()` is a volatile live subscription. Initialization, a restart, or a new subscription replays no earlier events. The event log and `bus.replay` are separate mechanisms, and `bus.replay` does not republish an event that is already committed.
2. **Injected events.** A test that delivers an already processed request event during a later turn shows a plugin reaction, not a production failure. No native path to that delivery was found in `v2.6.7`.
3. **Sequence requirement: satisfied through native durable ordering.** SCE-210 asks for "durable aggregate sequence", and in its implementation prompt for "durable per-session sequence/order", to relate steps. It does not require the plugin to read, store, or compare sequence numbers. In `v2.6.7`, OpenCode delivers the durable events of one session in `durable.seq` order, and the plugin processes them one at a time. A check of `durable.seq` would solve no demonstrated problem. This replaces the earlier classification as a specification gap. See [The SCE-210 sequence requirement](../sce/opencode-agent-trace-plugin-runtime.md#3-the-sce-210-sequence-requirement).
4. **Replay criterion.** "Replay does not inflate request or turn counts" is a separate criterion of the issue. AC2 covers it for identical facts. The other evidence is source inspection and a scratch probe, not a live replay run.

This does not claim exactly-once delivery or absolute replay safety. Check it again on an OpenCode upgrade or a change of the subscription mechanism. The [cross-directory defect](#deferred-issue-cross-directory-event-isolation) is separate and stays confirmed.

### Correlation state

| State | Why it is necessary | Removed | When missing |
|---|---|---|---|
| Pending items for each session: type, delivery, carried turn | `delivered` holds only `inboxID` | `delivered` or `cancelled` | No turn is opened or carried |
| Current execution for each session: origin, turn, open step, requests that wait for proof | Steps and terminals hold no turn. `step.ended` holds no model or start time. | Execution terminal | Request stored without link, model, or start time |
| Recorded `subagent` calls, with the collected child inputs | Only `tool.input.started` names the tool. Only the call interval proves the delegated input. | `tool.success` or `tool.failed` | No delegation |
| Unreported inputs for each child | A report holds only `childID` | Next report of that child | Continuation has no turn |

Open work belongs to the turn object and needs no map. Lifecycle events remove all state in normal operation. `session.deleted` and `session.moved` remove the session entry. After a move that discards an execution or unreported inputs, the new entry starts with one lost input. Each map also has the existing limit of 4,096 entries, as protection against lost events. Lost state can only remove a link or a `turn_ended`. It never moves a request to another turn and never ends a turn early, except in the resumed execution limitation below.

### Bounded state correction

T11 applies `MAX_TRACKED_ENTRIES` to each nested collection. Lost evidence can only remove a link, a turn, or a `turn_ended`.

| Loss | Required result |
|---|---|
| `turnSources` of a child execution exceeds the limit | The origin of the execution becomes unknown, and the list is released. The existing lost input rule then applies to its report. |
| `openWork` of a turn exceeds the limit | The turn gets the outcome `unknown`, and the set is released. The turn never gets a `turn_ended`. |
| `onSettled` of an item exceeds the limit | The item itself is settled without a turn, its origin is lost, and all its callbacks are released. A later proof does not change it. |
| `childInputs` of a call exceeds the limit, or the call is evicted | The call is removed. Its unsettled inputs lose their origin, and `settleDelegation()` handles them as inputs of a failed call. The call stays open work of its turn. |
| A session is evicted | A session that is tracked later without an observed `session.created` starts with one lost input. |

- `reportableInputs` is removed. In a child execution it holds the same items as `turnSources`, and a root execution does not use it.
- `coveredWork` needs no separate check. It is built from `unreportedInputs`, which already has the limit.
- The overflow of `onSettled` must not resolve only the newest callback. In a scratch probe, that variant stored `completed` while a nested child still ran.
- A report must take over a lost origin that one of its inputs gets after the report was enqueued.
- The session rule closes a reproduced wrong link in the optional subagent join mode: after the eviction of a child, a report that covered two turns was linked to the newer turn.

The limit applies to each collection. It is not a limit for the sum of all collections.

### Other limitations

- After a restart, OpenCode can resume earlier work in a new execution. If a known item is delivered before its first request, the plugin cannot identify the resumed work. A `user` item of that execution can then open a turn, and requests that continue the earlier work link to it. SCE has no restart recovery.
- A turn with background work has no `turn_ended` when a newer turn receives the report.
- A failure before the first step stores no failure fact.
- A turn can store `completed` while a Code Mode, image, or video job still runs. The later continuation has no turn, so no second terminal row exists.
- Provider attempts that reuse one `assistantMessageID` are one request.
- OpenCode converts unreported counters to `0` before it publishes `tokens`. SCE cannot detect this.
- When another user prompt is enqueued in a child during the delegation call, the affected child requests have no link. When two calls prompt one child at the same time, a call with exactly one input in its interval still proves that input. The inputs of an interval with several inputs have no link, unless another call proves them.
- The limit of 4,096 applies to each map and to each nested collection that an entry references, such as inputs, callbacks, and open work. It does not apply to the sum of all collections, so it is not a limit for the total memory. See [Bounded state correction](#bounded-state-correction).
- A turn gets no `turn_ended` when a `subagent` call fails after an input was enqueued in its child.
- **Background shell continuation.** SCE does not attribute the work that follows a background shell. When its notice starts a root execution, its requests have no link, and a user input that joins this execution opens no turn. The requests and the conversation rows are still stored.
- **Background shell and turn end.** A turn can store `completed` or `interrupted` while its background shell still runs. The later continuation has no turn and writes no second `turn_ended`.
- **Background shell notice before a prompt.** A background shell notice can wait in the inbox without starting an execution, for example after a restart. The next prompt is delivered with it and opens no turn, because the event does not state whether the notice started the execution. A user-run shell notice that waits during a restart has the same effect, because the new plugin instance did not observe its enqueue.
- **Shell notice metadata.** The `jobID` distinction holds for the notices of OpenCode itself. A plugin or an API client can send a notice with other metadata.
- **Shell notice and turn end during delegated work.** A shell is never open work, but a turn gets no `turn_ended` when a background shell notice makes the origin unknown for an execution that must prove or receive a report of that turn. This occurs in three cases:
  - **A.** The notice joins a child execution that serves delegated input. The report of that child then carries no turn. The requests after the notice, and the requests that follow the report, have no link.
  - **B.** The notice starts an execution, and a subagent report joins it. In a root execution, the report carries the turn, but the execution cannot serve it, so the requests of that execution have no link. In a child execution that receives a nested report, the next report of that child carries no turn.
  - **C.** In the optional subagent join mode, the notice starts another child execution before the single report of the child. That report also covers the execution of unknown origin, so it carries no turn.
- **Move during an execution.** After `session.moved`, the remaining requests of the running execution have no link, and their `request_ended` rows have no `model_id` and no `started_at_ms`. The turn gets no `turn_ended`. When a child moves during an execution, or before the report of an earlier execution, its next report carries no turn.
- **Several directories in one server.** Rows can be duplicated or stored in the DB of another repository. See [Deferred issue](#deferred-issue-cross-directory-event-isolation).
- Fail-open intake returns exit status 0 without proof of persistence.

## Acceptance criteria

- [x] AC1: OpenCode rows use the shared contract, and existing fixtures, IDs, and definitions are unchanged.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace`; the same command with `outbound_contract`; `git diff origin/main -- cli/src/services/agent_trace_export/fixtures/execution_observations/{codex,claude,pi}.jsonl` is empty
- [x] AC2: The intake stores conversation and execution facts together, keeps null usage `unreported`, stores no duplicate execution row on replay, and skips one malformed fact without losing its siblings.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks`
- [x] AC3: Each turn has at most one `turn_ended`, and only as the outcome table permits. Queued inputs of one execution share one turn and keep their input rows.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [x] AC4: Parallel, nested, reused, and background child requests link to the originating turn or have no link. They never link to a newer turn and never add a turn.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [x] AC5: Compaction is stored once as consumption and never as a request. Equal cumulative totals of two sessions stay two rows with their own session and event IDs.
  - Validate: the commands of AC2 and AC3
- [x] AC6: Conversation capture, part deduplication, timeout, and warnings are unchanged.
  - Validate: the existing tests in `config/lib/agent-trace-plugin` pass; inspect the diff of their assertions
- [x] AC7: Real standalone and `serve` sessions keep the final turn, request, and conversation rows.
  - Validate: the T05 runs
- [x] AC8: After an input or a report of another turn or without a turn joins a child execution, in any order, later requests of that execution have no link. A report of the same turn keeps the link. Root executions keep the late report rule.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [x] AC9: A turn gets no `turn_ended` when a `subagent` call fails after an input was enqueued in its child. A call that fails before any child input does not prevent `turn_ended`.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [x] AC10: A shell notice opens no turn, carries no turn, and adds no open work. All requests of an execution that a background shell notice starts are stored without a link. The notice of a user-run shell, which has no `jobID`, does not change the origin of an execution, so a prompt that is delivered with it opens a turn. A running background shell does not prevent `turn_ended`. Its notice prevents it only in the three cases of delegated work in Other limitations, and never causes a wrong `turn_ended` or link. The plugin contains no shell-specific correlation state.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`; inspect the plugin source: the only remaining shell reference is the check of the notice source and its `jobID`
- [x] AC11: The installed plugin copy equals the plugin source.
  - Validate: `cmp config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`

- [x] AC12: Each correlation collection holds at most 4,096 entries after an event is processed. The existing `MAX_TRACKED_ENTRIES` is the only limit, and `reportableInputs` does not exist.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`; inspect each `push`, `add`, and `set` on a correlation collection in the plugin source
- [x] AC13: After an overflow or an eviction, SCE still stores the request, usage, and conversation facts. The affected requests have no link that depends on lost evidence, and the affected turn gets no `turn_ended`.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`
- [x] AC14: At or below the limit, links and turn ends are unchanged.
  - Validate: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`; the diff changes no assertion of an existing test

### Full validation

- `nix develop -c tsc -p config/lib/tsconfig.json` reports no error in `agent-trace-plugin`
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
- T06 — `context/sce/opencode-execution-observations.md`: a report counts as an input of a child execution, and the late report rule applies to root executions only.
- T07 — `context/sce/opencode-execution-observations.md`: the open work of a failed `subagent` call, in place of the limitation that the turn can end while the child runs. Also the guarantee and the limits of the delegation proof for overlapping calls.
- T08 — `context/sce/opencode-execution-observations.md`: removal of the shell rules, and the two background shell limitations.
- T08 — `context/sce/opencode-agent-trace-plugin-runtime.md`: the remaining correlation state, including what the 4,096 limit does and does not bound, and the reason that `experimental.idle` is not used.
- T08 — `context/glossary.md` (`OpenCode open work`) and the `context/context-map.md` entry of `opencode-execution-observations.md`: removal of shell work.
- T10 — `context/sce/opencode-agent-trace-plugin-runtime.md`: the state removal at `session.moved`, the observed event delivery in place of the native location filter, and the limitation for several locations in one server. `context/sce/opencode-execution-observations.md`: a reference to that limitation.
- T11 — `context/sce/opencode-agent-trace-plugin-runtime.md`: the limit of each nested collection, the result of each overflow and eviction, and the removal of the statements that the limit is not a memory bound for nested collections and that an evicted child can cause a wrong link.
- T11 — `context/sce/opencode-execution-observations.md`: the overflow and eviction cases in which a request has no link or a turn has no `turn_ended`.
- T12 — `context/sce/opencode-agent-trace-plugin-runtime.md` and `context/sce/opencode-execution-observations.md`: the lost input after a move, and the remaining case of an instance that did not observe an earlier child execution.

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
- **Out of scope:** SCE-215 lifecycle mapping; tool and agent metadata; normalization, accounting, and pricing; Control Plane changes; a failed turn outcome; the correction of the pre-existing cross-directory event isolation defect.
- **Constraints:** Implementation starts after user approval, on the new branch `feat/sce-210-turn-request-opencode-capture` from `origin/main`. The pull request title is "Implement OpenCode turn and request capture". Bus events keep synchronous persistence and the 2,000 ms timeout. Rust uses typed errors and no `dyn Trait`.
- **Sources:** The implementation uses only `main`, SCE-210, the research evidence, and native OpenCode source code.
- **T06 to T08:** These tasks change only `config/lib/agent-trace-plugin/` and the regenerated `.opencode/sce-plugins/sce-agent-trace/index.ts`. They keep `settleDelegation()`, `pendingCalls`, `recordUnreportedInputs()`, and the limit of 4,096 unchanged. They add no replacement correlation mechanism, no `experimental.idle` hook, no background flag, no new abstraction, and no unrelated refactoring. The fact kinds, the shared contract, the consumption facts, conversation capture, and synchronous persistence stay unchanged.
- **T11:** This task changes only `config/lib/agent-trace-plugin/` and the regenerated `.opencode/sce-plugins/sce-agent-trace/index.ts`. It adds no limit, configuration option, LRU cache, timer, memory budget, dependency, or tracking framework. Sequence handling, the shared contract, the Rust intake, and the export stay unchanged. The tracker does not become an export of the plugin module.
- **Tests:** Each test verifies one distinct requirement in the layer that owns it: Rust for mapping, identity, and export; TypeScript for correlation. A scenario is not repeated across layers. No new validation infrastructure is added.
- **Non-goal:** native recovery, an event-ordering engine, a watermark, or an exactly-once claim.

## Assumptions

- SCE-207, SCE-208, and SCE-215 are Done in Plane, and their code is on `origin/main` at `ca01a509`.
- Rows of child sessions keep `agent_id` null. Agent metadata belongs to the SCE-215 follow-up.
- `error` holds the native error `type` and `message`, never the provider response body.
- The Validation Report below covers T01 to T09 and the implementation of T10, which was in the tested diff before the plan recorded it.
- The Validation Report below does not cover T11. AC3, AC4, AC6, AC8 to AC11, and the full validation must run again after T11.
- T08 supersedes the shell parts of the completed T04. The T04 record stays unchanged as evidence.
- A background shell notice keeps the existing lost origin rule of T04 for an unobserved shell. Without it, a later user input could open a turn for a continuation that it did not start. T09 limits this rule to notices with a `jobID`.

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
  - Done-check evidence: `native_facts_export_the_contract_rows_next_to_conversation_rows_once` compares exported rows, except `sourceRowId` and `observedAtMs`, with the fixture. `equal_opencode_usage_totals_stay_separate_per_session_and_event` stores separate rows for equal totals and none on replay. The fixture diff is empty. Test cleanup on 2026-12-28: at completion, a dedicated export mapping test gave the fixture evidence. It was removed as redundant, because the named integration test compares the same rows. The Codex, Claude, and Pi fixture tests cover the two excepted columns through the shared export reader.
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
  - Verify outcome: The AC3 command passed (58 tests, 22 of them new). Biome passed. `tsc` reports no error in `agent-trace-plugin`; it reports errors in `pi-plugin`, which this task did not change. `nix run .#pkl-check-generated` passed. `nix flake check` was not run.
  - Done-check evidence: OC-E38 (OpenCode v2.6.7) agrees with the evidence table for a steer, a queued prompt, a reused child, and a late report. AC5: one test proves that a compaction is one consumption fact without a request or turn, and one test keeps equal totals of two sessions separate. AC6: the diff removes no existing assertion; the `items()` test helper now returns only conversation items, because the step envelope also holds execution facts. AC3 without background work: the outcome table and the shared turn of steered and queued input are tested. One live `--standalone` run with a stub `sce` sent the turn start, linked requests, usage, and the final `turn_ended`.
  - Context impact: domain — new capture behavior and correlation state in the OpenCode agent-trace plugin.
  - Notes: Until T04, a turn whose `subagent` call or shell moves to the background (`tool.success` with `metadata.status: "running"` and a `sessionID` or `shellID`) gets no `turn_ended`. T04 replaces this flag with the open-work set. Until T04, a user input that joins an execution started by a report opens its own turn. The tests transcribe fixture values, because the Nix test sandbox does not contain `context/`. A review after completion added the execution origin: an unobserved enqueue, a failed root lookup, or resumed work let a later steer open a turn for work that it did not start. T04 must keep this rule. A report whose covered inputs were lost must also set the origin to unknown. A known child input that waits for proof must not. The resumed execution limitation also applies to T04: carried items that arrive before the first request of a resumed execution can link its requests to the carried turn.
  - Context synchronization: synced

- [x] T04: `Attribute OpenCode delegated work and end turns after it completes` (status:done)
  - Task ID: T04
  - Scope: In — recorded calls, carried turns, reports, shell notices, and open work. Tests: parallel and nested children; a reused child across two turns; a follow-up that joins a running child; a late report; an interrupted parent with a running child; progress from another tool with a session ID; an unrelated child prompt during the delegation call; a child request before `tool.success`. Out — other background job kinds.
  - Dependencies: T03
  - Done when: AC3 and AC4 hold.
  - Verify: the AC3 command
  - Completed: 2026-12-23
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `context/plans/opencode-turn-request-capture.md`
  - Result: Each turn holds a set of open work IDs, which replaces the T03 background flag. The plugin records `subagent` and `shell` calls at `tool.input.started`. The only input enqueued in the child between the matching `tool.progress` and `tool.success` carries the turn of the call. A child request that starts before the proof is stored at once, and its link is sent when the proof arrives. A report carries a turn only when all covered inputs have the same turn. A shell notice carries the turn of its shell. A turn ends at a root terminal event only when its open work is empty and all its root executions have the same known outcome.
  - Verify outcome: The AC3 command passed (75 tests, 17 more than after T03). Biome passed. `tsc` reports no error in `agent-trace-plugin`; it reports errors in `pi-plugin`, which this task did not change. `nix run .#pkl-check-generated` passed. `nix flake check` was not run.
  - Done-check evidence: AC3: tests cover the end after the last continuation, the interrupted parent with both later outcomes, the late report, and the background shell. AC4: tests cover parallel, nested, and reused children, a follow-up of the same turn and of a newer turn, an unrelated prompt, another tool, another assistant message, a failed call, and requests before `tool.success`. In a scratch copy, nine separate faults in the attribution and end rules each made at least one test fail.
  - Context impact: domain — new attribution and turn end behavior in the OpenCode agent-trace plugin.
  - Notes: Three rules are more exact than the plan text. A recorded `shell` call is also open work by its call ID until it ends. A report or notice delivered in a child session is open work until the next report of that child covers it. A cancelled report or notice releases its own ID and the work that it covers. The turn does not end when a delegated input is cancelled. The two T03 tests with background work now contain the native `tool.input.started` and `tool.progress` events. The late report test now also expects the child request link. No live run was done; T05 covers it.
  - Context synchronization: synced

- [x] T05: `Record live OpenCode validation in standalone and serve modes` (status:done)
  - Task ID: T05
  - Scope: In — bounded runs with the existing `context/reports/harness-capabilities/tooling/` scripts and a freshly built `sce`, and their recorded result. Standalone: a multi-step turn with a background child. Serve: two turns, a manual compaction, and an interruption. One bounded attempt at automatic compaction with a small model context limit. Out — a new smoke lane, CI wiring, and the durability catalog.
  - Dependencies: T04
  - Done when: AC7 holds, or a quota or authentication limit is recorded. Automatic compaction is recorded as verified or unverified.
  - Verify: query the scratch Agent Trace DB; use an isolated `HOME`, `XDG_*`, and repository, disabled remote sync, at most 120 seconds for each run, and recorded versions
  - Completed: 2026-12-23
  - Files changed: `context/reports/harness-capabilities/opencode.md`, `context/reports/harness-capabilities/fixtures/opencode/ENVIRONMENT.md`, `context/reports/harness-capabilities/fixtures/opencode/OC-E39/README.md` (new), `context/reports/harness-capabilities/fixtures/opencode/OC-E39/events.jsonl` (new), `context/reports/harness-capabilities/fixtures/opencode/OC-E39/observations.jsonl` (new), `context/plans/opencode-turn-request-capture.md`
  - Result: Five live sessions ran on OpenCode v2.6.7 with `sce` 0.4.0-pre-alpha-v19, built from the working tree. The runs were one standalone turn with a background child, one `serve` session with two turns and a manual compaction, one interrupted `serve` session, and one standalone turn with automatic compaction. Every native event had its matching row in the scratch Agent Trace DB. No quota or authentication limit occurred. Automatic compaction is verified.
  - Verify outcome: The scratch DB queries passed: 15 of 15 model steps, 19 of 19 usage events, and 2 of 2 compactions had one matching row, all with equal tokens. The five root turns had one `turn_ended` each: four `completed` and one `interrupted`. `HOME`, `XDG_*`, and the repositories were isolated, automatic sync and authentication were disabled, and no run reached the 120-second limit. The `auth.json` hash was unchanged.
  - Done-check evidence: AC7: the final assistant text, `request_ended`, and `turn_ended` are stored in the standalone and `serve` runs (OC-E39). Automatic compaction: one `session_consumption_observed` row with trigger `auto` and the native tokens. As a control, the same comparison against the DB of a different run reported the native events as missing.
  - Context impact: domain — live evidence for the OpenCode capture, with no behavior change.
  - Notes: The run script has a fixed 180-second limit and a placeholder path, so a scratch copy with a 120-second limit was used. A scratch script drove the `serve` API. Each scenario ran once. A child that outlives the standalone process was not tested.
  - Context synchronization: synced

- [x] T06: `Remove the turn link after a report of another turn joins a child execution` (status:done)
  - Task ID: T06
  - Scope: In — the report branch of `deliverInput()`: in a session that is not a confirmed root, each covered item joins `turnSources`; tests; the regenerated installed copy. Out — root executions, `reportableInputs`, and the delegation proof.
  - Dependencies: T04
  - Done when: AC8 holds for a report before and after the child input, for a report without a single turn, and for a report of the same turn. A report that waits for proof delays the link and does not lose it.
  - Verify: the AC8 command; the AC11 command; `nix run .#pkl-check-generated`
  - Completed: 2026-12-23
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `context/plans/opencode-turn-request-capture.md`
  - Result: In a session that is not a confirmed root, every delivered report now joins `turnSources`, as a delegated input does. A report of another turn or without a single turn removes the link of later requests, in any delivery order. A report of the same turn keeps the link. A report that waits for proof delays the link. The rule for root executions is unchanged.
  - Verify outcome: The AC8 command passed (81 tests, 6 of them new). The AC11 `cmp` command passed. `nix run .#pkl-check-generated` passed (181 files). Biome passed. `nix flake check` was not run.
  - Done-check evidence: Five cases cover a report of an older turn and a report without a single turn, each before and after the child input, and a report of the same turn. One test covers a report that waits for proof. Before the change, four of the six new tests failed. The case of an older turn before the child input and the case of the same turn already passed. The existing late report test covers root executions and passed without a change.
  - Context impact: domain — changed attribution of reports in child executions of the OpenCode agent-trace plugin.
  - Notes: A shell notice in a child session also joins `turnSources` until T08, because it uses the same branch.
  - Context synchronization: synced

- [x] T07: `Keep a failed subagent call open after its child received an input` (status:done)
  - Task ID: T07
  - Scope: In — the release condition for a failed `subagent` call in `endCall()`; tests; the regenerated installed copy. Out — `settleDelegation()`, and a link for the input of a failed call.
  - Dependencies: T06
  - Done when: AC9 holds, and the child requests of the failed call still have no link.
  - Verify: the AC9 command; the AC11 command; `nix run .#pkl-check-generated`
  - Completed: 2026-12-23
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `context/plans/opencode-turn-request-capture.md`
  - Result: A failed `subagent` call now leaves the open work of its turn only when no input was enqueued in its child during the call. Otherwise the call stays open work, and the turn gets no `turn_ended`. `settleDelegation()` is unchanged, so the input of a failed call still carries no turn. The rule for shell calls is unchanged.
  - Verify outcome: The AC9 command passed (82 tests, 1 of them new). The AC11 `cmp` command passed. `nix run .#pkl-check-generated` passed (181 files). Biome passed. `nix flake check` was not run.
  - Done-check evidence: One case covers a call that fails after a child input: no link and no `turn_ended`. It failed before the change. One new case covers a call that fails before any child input: the turn ends as `completed`, although another prompt is enqueued in the child after the failure. The existing test of requests before `tool.failed` still finds no link.
  - Context impact: domain — changed turn end rule for failed `subagent` calls in the OpenCode agent-trace plugin.
  - Notes: The existing case of a failed call expected `completed`. AC9 requires the opposite, so its expected end was changed. An input of another client or of an overlapping call also counts as a child input.
  - Context synchronization: synced

- [x] T08: `Remove background shell correlation from the agent-trace plugin` (status:done)
  - Task ID: T08
  - Scope: In — removal of the `shells` map, the recorded `shell` calls, the shell work IDs, and the `tool` field of a recorded call that is then unnecessary; a shell notice that only makes the origin of its execution unknown; removal of the obsolete shell tests, and one test for the remaining notice behavior; the regenerated installed copy. Out — `subagent` attribution, other synthetic items, shell aliases, and any replacement mechanism.
  - Dependencies: T07
  - Done when: AC10 holds, the `subagent` tests pass without changed assertions, and an execution that a shell notice starts stores its requests without a link.
  - Verify: the AC10 command; the AC11 command; `nix run .#pkl-check-generated`
  - Completed: 2026-12-23
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `context/plans/opencode-turn-request-capture.md`
  - Result: The plugin records only `subagent` calls. The `shells` map, the shell work IDs, and the `tool` field of a recorded call are removed. A shell notice only makes the origin of its execution unknown. It opens no turn, carries no turn, and adds no open work. `settleDelegation()`, `pendingCalls`, `recordUnreportedInputs()`, and the limit of 4,096 are unchanged.
  - Verify outcome: The AC10 command passed (80 tests). The AC11 `cmp` command passed. `nix run .#pkl-check-generated` passed (181 files). Biome passed. `tsc` reports no error in `agent-trace-plugin`; it reports errors in `pi-plugin`, which this task did not change. `nix flake check` was not run.
  - Done-check evidence: One new test covers a turn that ends while its shell runs, a root execution that a notice starts and a user input joins, a notice that joins a root execution with a turn, and a notice that joins a child execution. It failed in a scratch copy without the origin check. The only shell references in the plugin source are the check of the notice source and its comment. No assertion of a `subagent` test changed.
  - Context impact: domain — removed shell attribution and changed turn end behavior in the OpenCode agent-trace plugin.
  - Notes: The four shell tests are removed. The cancelled notice test also covered the release of cancelled work, so a cancelled `subagent` report test replaces it. The helper that tracks reports lost its shell parameters and is now `trackReport()`. A shell notice that joins a child execution during delegated work also makes the origin of that execution unknown. The report of that child then carries no turn, and the root turn gets no `turn_ended`. This follows from the origin rule and the unchanged `recordUnreportedInputs()`. It is an exception to the general statement in AC10 that a background shell does not prevent `turn_ended`.
  - Context synchronization: synced

- [x] T09: `Keep the turn of a prompt that follows a user-run shell command` (status:done)
  - Task ID: T09
  - Scope: In — the `jobID` check of a shell notice, the `isPassive` flag of an inbox item, one table-driven test, and the regenerated installed copy. Out — background shell attribution, restart recovery, and new correlation state.
  - Dependencies: T08
  - Done when: a prompt that follows a user-run shell command opens and ends its turn; a background shell notice and a forced execution keep the unknown origin.
  - Verify: the AC10 command; the AC11 command; `nix run .#pkl-check-generated`
  - Completed: 2026-12-24
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `context/sce/opencode-execution-observations.md`, `context/sce/opencode-agent-trace-plugin-runtime.md`, `context/plans/opencode-turn-request-capture.md`
  - Result: A shell notice with a `jobID` keeps the unknown origin rule. The delivery of a shell notice without a `jobID` is ignored. This task also corrects the AC10 limitation to cases A, B, and C, and adds a test of cases A and B.
  - Verify outcome: The AC10 command passed (88 tests). The AC11 `cmp` command passed against the generated copy. `nix run .#pkl-check-generated` passed (181 files). `nix flake check` passed on x86_64-linux. No live run was done.
  - Done-check evidence: In scratch copies, three separate faults each made the matching cases fail: the old rule for all shell notices, a user-run notice that counts as an observed origin, and a background notice that is ignored.
  - Context impact: domain — changed turn opening after a user-run shell command.
  - Notes: The notice must not count as an observed origin. A skill or a resume can start an execution without an inbox item, and a later prompt could then open a turn for work that it did not start.
  - Context synchronization: synced

- [x] T10: `Remove the correlation state of a session that moves` (status:done)
  - Task ID: T10
  - Scope: In — `session.moved` removes the tracked session, as `session.deleted` does; one test; the regenerated installed copy. Out — a location filter, the transfer of state between plugin instances, and the deferred cross-directory defect.
  - Dependencies: T04
  - Done when: a session that moves away and returns during another execution does not continue its earlier turn.
  - Verify: the AC3 command; the AC11 command; `nix run .#pkl-check-generated`
  - Completed: 2026-12-24
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `context/sce/opencode-agent-trace-plugin-runtime.md`, `context/sce/opencode-execution-observations.md`, `context/context-map.md`, `context/plans/opencode-turn-request-capture.md`
  - Result: `session.moved` removes the session entry with its root status, pending items, unreported inputs, and execution. Later requests of the running execution are stored without a link, and its turn gets no `turn_ended`.
  - Verify outcome: The three commands passed in the final validation run (88 plugin tests, equal copies, 181 generated files).
  - Done-check evidence: The test `a session that moves away and returns during another execution does not continue its earlier turn` passes. In a scratch copy without the `session.moved` case, only this test failed (87 passed, 1 failed). One live run on OpenCode v2.6.7 moved a session away and back, each time during an execution.
  - Context impact: domain — a new removal rule for the correlation state, and corrected statements about event delivery.
  - Notes: This record was added after the implementation, because the final validation found the change without a task. No acceptance criterion names it. The change does not isolate locations: in the live run, both plugin instances received the events of the session before and after each move.
  - Context synchronization: synced

- [x] T11: `Bound the nested correlation state of the agent-trace plugin` (status:done)
  - Task ID: T11
  - Scope: In — the rules of [Bounded state correction](#bounded-state-correction); removal of `reportableInputs`; focused regression tests; the regenerated installed copy. Out — the limits of other plugin state (`observedModelBySessionId`, `contentBeforeByCallId`), `session.moved`, lost terminal events, and the cross-directory defect.
  - Dependencies: T10
  - Done when: AC12 to AC14 hold. Tests cover these cases:
    - The inputs of one child execution exceed the limit. Later requests are stored without a link, and the root turn gets no `turn_ended`.
    - The open work of one turn exceeds the limit. The turn gets no `turn_ended` after all reports.
    - The requests that wait for one delegation proof exceed the limit. All requests are stored, and the later proof stores no link, which shows that the callbacks were released.
    - The same overflow occurs while a nested child runs. The root turn gets no `turn_ended`.
    - A call is evicted before its proof. Its child requests get no link, and the turn gets no `turn_ended`.
    - A child session is evicted between two unreported executions. The joint report gives no link and no `turn_ended`.
    - Usage and text events after an overflow are stored.
  - Verify: `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin`; `nix develop -c tsc -p config/lib/tsconfig.json` reports no error in `agent-trace-plugin`; `nix develop -c biome check config/lib/agent-trace-plugin`; the AC11 command; `nix run .#pkl-check-generated`. For each new test, record whether it fails against the plugin before the change. A test that also passes there is a safety guard and must be named as such.
  - Completed: 2026-12-24
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `context/plans/opencode-turn-request-capture.md`
  - Result: `turnSources`, `openWork`, `onSettled`, and `childInputs` now have the limit of 4,096, with the results of the Bounded state correction table. An evicted call is handled like a call with too many child inputs. `reportableInputs` is removed. A settled item no longer changes, so a late proof has no effect. A report takes over an origin that one of its inputs loses later.
  - Verify outcome: The plugin tests passed (113 tests, 10 of them new). `tsc` exits with status 1: it reports no error in `agent-trace-plugin`, and 36 errors in `pi-plugin`, which this task did not change. Biome passed. The AC11 `cmp` command passed. `nix run .#pkl-check-generated` passed (181 files). `nix flake check` was not run.
  - Done-check evidence: AC12: each `push`, `add`, and `set` on a correlation collection was inspected. A randomized scratch comparison ran the plugin with limits of 2, 3, and 5 against no limit (20,000 event sequences, and 3,000 more with steered prompts). No collection exceeded its limit after an event, and no link, turn, or turn end was added. The plugin before the change exceeded the limits in the 3,000 sequences. AC13: the seven listed cases are tested. AC14: the test diff removes no line, and three tests cover the last count that keeps its links or its `turn_ended`.
  - New tests that fail against the plugin before the change: 4,097 inputs of one child execution, which also covers the usage and text events; 4,097 pieces of open work; 4,097 requests that wait for one proof; a child evicted between two executions; a root evicted during an execution.
  - Safety guards, which also pass before the change: a nested child during a callback overflow; a call evicted before its proof; the three tests at or below the limit (4,096 inputs, 4,095 pieces of open work, 4,096 requests). In scratch copies, nine separate faults each made at least one test fail, including the variant that resolves only the newest callback.
  - Context impact: domain — bounded nested correlation state, and new overflow and eviction results, in the OpenCode agent-trace plugin.
  - Notes: Two rules are more exact than the plan text. The lost input rule applies only after the plugin evicted a session, because AC14 requires unchanged results below the limit. When a session is evicted during an execution, the turn of that execution gets the outcome `unknown`; before, a root that failed after its eviction could store `completed`. The overflow of `childInputs` has no committed test, because it changes no link; the scratch comparison covers it. A call that is evicted before its child input is enqueued has no input to mark. Its child then has no turn, as for direct user input in a child. The randomized comparison did not model the subagent join mode or a move. T11 supersedes the statement in Other limitations that the limit does not apply to nested collections.
  - Context synchronization: synced

- [x] T12: `Keep the evidence of a lost child input after a session moves` (status:done)
  - Task ID: T12
  - Scope: In — the `session.moved` case of the plugin; three regression tests; the regenerated installed copy. Out — a location filter, restart recovery, a transfer of state between plugin instances, and an ambiguous report that a steering input follows, which a review classified as correct behavior.
  - Dependencies: T10, T11
  - Done when: a joint report gives no link and no `turn_ended` after its child moved during or after an unreported execution, and a child that moves after its report was delivered keeps the attribution of its next delegation.
  - Verify: the commands of T11; `nix flake check`
  - Completed: 2026-12-24
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `context/sce/opencode-agent-trace-plugin-runtime.md`, `context/sce/opencode-execution-observations.md`, `context/plans/opencode-turn-request-capture.md`
  - Result: When `session.moved` discards an execution or unreported inputs, the new state of the session starts with `lostInput()`, as after an eviction. The next report of that child then has a lost origin.
  - Verify outcome: See [T12 validation](#t12-validation).
  - Done-check evidence: Against the plugin of `dee32b17`, the two tests of a discarded execution fail. The test of a child that moves after its report also passes there and is a safety guard.
  - Context impact: domain — a changed removal rule for the correlation state in the OpenCode agent-trace plugin.
  - Notes: A plugin instance that did not observe the earlier child execution, for example because it started later, can still link a joined report to the newer turn. Its correction needs state recovery, which is out of scope.
  - Context synchronization: synced

## Open questions

- None. T12 resolved the question about a wrong link after `session.moved`.

## Validation Report

**Status:** validated  
**Date:** 2026-12-24

Tested: `888d8594` plus the uncommitted T11 change; `origin/main` at `ca01a509`, fetched in this run. This run covers T01 to T11 and replaces the earlier report. It made no live run.

### Commands run

- `nix develop -c tsc -p config/lib/tsconfig.json` -> exit 1 (no error in `agent-trace-plugin`, as required; 36 errors in `pi-plugin`, which this branch does not change)
- `nix run .#pkl-check-generated` -> exit 0 (181 generated files)
- `nix flake check` -> exit 0 (all 11 checks passed, x86_64-linux only)
- `git diff origin/main -- cli/migrations` -> exit 0 (empty)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace` -> exit 0 (249 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml outbound_contract` -> exit 0 (2 passed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml services::hooks` -> exit 0
- `git diff origin/main -- cli/src/services/agent_trace_export/fixtures/execution_observations/{codex,claude,pi}.jsonl` -> exit 0 (empty)
- `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin` -> exit 0 (113 passed)
- `cmp config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts` -> exit 0 (equal)

A search of the added code found no debug output and no focused or skipped test. There is no untracked file.

### Success-criteria verification

- [x] AC1: OpenCode rows use the shared contract, and existing fixtures, IDs, and definitions are unchanged. -> `agent_trace` (249) and `outbound_contract` (2) passed; the `codex`, `claude`, and `pi` fixture diff is empty
- [x] AC2: The intake stores conversation and execution facts together, keeps null usage `unreported`, stores no duplicate execution row on replay, and skips one malformed fact without losing its siblings. -> `services::hooks` passed
- [x] AC3: Each turn has at most one `turn_ended`, and only as the outcome table permits. Queued inputs of one execution share one turn and keep their input rows. -> plugin tests passed (113), including the outcome table and the shared turn of steered and queued prompts
- [x] AC4: Parallel, nested, reused, and background child requests link to the originating turn or have no link. They never link to a newer turn and never add a turn. -> plugin tests passed (113), including parallel, nested, reused, and background children and a late report. See Residual risks for a continuation request of a root after a child moved
- [x] AC5: Compaction is stored once as consumption and never as a request. Equal cumulative totals of two sessions stay two rows with their own session and event IDs. -> the AC2 and AC3 commands passed, including equal totals of two sessions
- [x] AC6: Conversation capture, part deduplication, timeout, and warnings are unchanged. -> the existing plugin tests passed; the test diff against `origin/main` removes only two helper signatures (`setupPlugin`, `items`) and no assertion
- [x] AC7: Real standalone and `serve` sessions keep the final turn, request, and conversation rows. -> inspected the T05 runs (OC-E39) and recomputed the comparison: 15 of 15 step ends and 19 of 19 usage events have one row with equal tokens, and 5 turns have one `turn_ended` each (4 `completed`, 1 `interrupted`). OC-E39 omits conversation rows, so their match (15 of 15 parts) comes from its README
- [x] AC8: After an input or a report of another turn or without a turn joins a child execution, in any order, later requests of that execution have no link. A report of the same turn keeps the link. Root executions keep the late report rule. -> plugin tests passed (113), including reports of another turn, of no single turn, and of the same turn
- [x] AC9: A turn gets no `turn_ended` when a `subagent` call fails after an input was enqueued in its child. A call that fails before any child input does not prevent `turn_ended`. -> plugin tests passed (113), including calls that fail before and after a child input
- [x] AC10: A shell notice opens no turn, carries no turn, and adds no open work. All requests of an execution that a background shell notice starts are stored without a link. The notice of a user-run shell, which has no `jobID`, does not change the origin of an execution, so a prompt that is delivered with it opens a turn. A running background shell does not prevent `turn_ended`. Its notice prevents it only in the three cases of delegated work in Other limitations, and never causes a wrong `turn_ended` or link. The plugin contains no shell-specific correlation state. -> plugin tests passed (113); inspected the plugin source: the only shell reference is the check of the notice source and its `jobID`, with its comment
- [x] AC11: The installed plugin copy equals the plugin source. -> `cmp` found no difference
- [x] AC12: Each correlation collection holds at most 4,096 entries after an event is processed. The existing `MAX_TRACKED_ENTRIES` is the only limit, and `reportableInputs` does not exist. -> plugin tests passed (113); inspected each `push`, `add`, and `set` on a correlation collection: `sessions`, `calls`, `pendingInbox`, `turnSources`, `openWork`, `onSettled`, `childInputs`, and `unreportedInputs` are each limited by `MAX_TRACKED_ENTRIES` before the event ends, and `coveredWork` is built from a limited list. `reportableInputs` does not exist
- [x] AC13: After an overflow or an eviction, SCE still stores the request, usage, and conversation facts. The affected requests have no link that depends on lost evidence, and the affected turn gets no `turn_ended`. -> plugin tests passed (113), including the seven cases of T11. Against the plugin of `888d8594`, five of the new tests fail, so they detect the earlier behavior
- [x] AC14: At or below the limit, links and turn ends are unchanged. -> plugin tests passed (113), including the three tests at or below the limit, which also pass against the plugin of `888d8594`; the test diff against `888d8594` removes no line

### Failed checks and follow-ups

- None.

The multi-directory check is outside the approved scope and keeps its **failed** result from an earlier run. See Residual risks.

### Residual risks

- **Resolved by T12: wrong link after a child moves.** One case remains: an instance that did not observe the earlier child execution. See [T12 validation](#t12-validation).
- **Failed, excluded from the scope, deferred.** With several directories in one server, each plugin instance stores the session events of all of them. Sync can export such rows under the wrong repository. The defect has no task ID in this plan. See [Deferred issue](#deferred-issue-cross-directory-event-isolation).
- SCE-212 must be deployed before an SCE release ships this capture, because the sync cursor moves past exported rows. Remote acceptance of OpenCode rows was not tested.
- The T05 live runs used the plugin before T06 to T11. No live run used the current plugin source.
- After a move during an execution, later `request_ended` rows have no `model_id` and no `started_at_ms`.
- The step correlation depends on the native event order of OpenCode `v2.6.7`. An upgrade can change it. See [Replay and ordering assumptions](#replay-and-ordering-assumptions).
- A child that outlives the standalone process was not tested.
- `nix flake check` did not cover aarch64-darwin, aarch64-linux, or x86_64-darwin.
- Two statements in this plan are outdated: Other limitations still says that the limit does not apply to nested collections, and Assumptions still says that the Validation Report does not cover T11.

### T12 validation

Date: 2026-12-24. Tested: `dee32b17` plus the uncommitted T12 change.

- `nix run nixpkgs#bun -- test config/lib/agent-trace-plugin` -> exit 0 (116 passed, 3 of them new)
- `nix develop -c tsc -p config/lib/tsconfig.json` -> exit 1 (no error in `agent-trace-plugin`; the same 36 errors in `pi-plugin`)
- `nix develop -c biome check config/lib/agent-trace-plugin` -> exit 0
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml` with `agent_trace`, `services::hooks`, and `outbound_contract` -> exit 0 (249, 347, and 2 passed)
- `nix run .#pkl-check-generated` -> exit 0 (181 files); the AC11 `cmp` command -> exit 0
- `nix flake check` -> exit 0 (x86_64-linux only)

Live runs used OpenCode `v2.6.7` with a freshly built `sce`, isolated `HOME` and `XDG_*` directories, and disabled authentication and synchronization. The free model returned `provider.free-limit`, so a scripted model server on localhost gave the model responses. The events are native, but no real model was used.

- **`serve` with `subagent_join`, child moved while its report was held.** The plugin of `dee32b17` linked the continuation to the newer turn and stored `completed`. The T12 plugin stored the continuation without a link and no `turn_ended`.
- **`serve`, child moved after its report.** Both plugins stored the correct links and two `completed` turns.
- **`--standalone` with a background child.** One turn, four linked requests, and one `completed`.
- Every step had one `request_started` and one `request_ended` row, and every assistant text part was stored.
