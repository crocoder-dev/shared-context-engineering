# Plan: sce-210-opencode-turn-request-capture

## Change summary

This plan makes OpenCode the third producer of the harness-neutral execution observations (`turn_started`, `turn_ended`, `request_started`, `request_ended`, `request_turn_linked`). It extends the existing shared `TurnKey` and `RequestKey` enums with `OpenCode` variants, extends the existing OpenCode agent-trace plugin (`config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`) to observe the turn and step bus events, and extends the existing `sce hooks conversation-trace` intake to persist the resulting facts through `insert_execution_observations()`. SCE-215 is merged, so this plan also owns the OpenCode mapping onto the SCE-215 shared lifecycle variants and part metadata, wherever native OpenCode 2.5.1 evidence supports them. The raw OC-E20 and OC-E27 payloads show that `session.compaction.ended` carries native `tokens`, `cost`, and `model`, so a compaction is one request with its own usage, like Codex `foreground_compaction` and SCE-209 Claude model-call requests. Title generation has no such event, so the plan preserves its native session-level token evidence as raw cumulative snapshots, without normalization, derivation, or pricing.

The plan extends existing behavior. It preserves the SCE-207 synchronous bus-event persistence, the 2 000 ms timeout, fail-open error handling, the bounded text and reasoning replay deduplication, and every existing conversation row. It introduces no table, migration, queue, background service, or generic harness abstraction. From the unmerged SCE-209 branch it takes only the shared `request_ended.started_at_ms` field, with the same name, serde attributes, and remote projection, so that the later merge stays mechanical. It adds one additive shared contract change for session-level evidence: a `session_usage_reported` variant.

The plan also corrects recorded research. `context/reports/harness-capabilities/fixtures/opencode/OC-E36/README.md` and `execution-contract-validation.md` (§1, §4 E36, §8, C10) state that OpenCode reports compaction only as a session-level delta with no per-request usage. The raw `compaction.ended` payloads contradict that statement.

Definitions used in this plan:

- **Turn:** one interaction from the user submitting a message until the agent finishes responding. One OpenCode turn starts at the first `session.execution.started` that consumes a pending user prompt. It can span several executions of the same session, because OpenCode ends an execution while a background subagent still runs and then starts a continuation execution without a prompt. It ends at the first execution end after which no background job remains, or at `session.execution.interrupted`.
- **Request:** one LLM invocation. One OpenCode request is either one model step, identified by `assistantMessageID` within its session, or one compaction, identified by the `compaction.started.inputID` within its session.
- Tool calls, messages, text parts, title generation, usage snapshots, and lifecycle facts never add a request. Compaction lifecycle facts do not add a request beside the compaction request.

### Native evidence (OpenCode 2.5.1, version-specific)

| Fact | Evidence |
|---|---|
| `session.prompt` hook carries `sessionID`, `messageID`, `delivery: "steer"`. Every captured prompt (37/37), including the first prompt of a session, has `delivery: "steer"`. OpenCode awaits the hook before it publishes `session.execution.started`. | OC-E18, OC-E21, OC-E27; plugin runtime context |
| `session.execution.started/succeeded/interrupted` carry only `sessionID`; `interrupted` adds `reason`. No execution id exists. | OC-E18, OC-E21, OC-E27, OC-E29 |
| Every bus event has a unique `id` (`evt_…`). `execution.*`, `step.*`, `compaction.*`, and `model.selected` also carry `durable{aggregateID = sessionID, seq}`, and `seq` increases per session in every fixture. `session.usage.updated`, `permission.*`, and hooks carry no `durable`. | OC-E18, OC-E20, OC-E27, OC-E28 |
| `session.step.started` carries `assistantMessageID`, `agent`, `model{id, providerID}`, native `started` ms. | OC-E18, OC-E29 |
| `session.step.ended` carries `assistantMessageID`, `finish`, `rawFinish`, `cost`, `tokens{input, output, reasoning, cache{read, write}}`. | OC-E29, OC-E35 |
| `session.step.failed` carries `assistantMessageID`, `error{type, message}`, `rawFinish`, `tokens`. An interrupt gives `error.type: "aborted"`, followed by `execution.interrupted{reason: "user"}`. | OC-E21, OC-E27 |
| `input` excludes cache reads. `reasoning` is separate from `output`. No native per-step total. `cache.write` and `cost` were always 0 (unknown, not measured zero). A 429 step has `tokens: null`. | OC-E35 |
| A background subagent: the parent `subagent` tool `execute.after` (event 40) carries the parent assistant `messageID` and `result.output.sessionID` = child session, before the child `execution.started` (event 48). `session.created{parentID, agent}` follows at event 41. The child `session.prompt` (event 39) arrives before both. | OC-E18 (one run) |
| The parent `session.experimental.idle` hook lists `background: [{kind: "subagent", childSessionID}]` (event 80) before the parent's first `step.ended` and `execution.succeeded` (durable seq 25). After the child ends, the parent runs a second execution (durable seq 27) with no `session.prompt`; its `idle` hook reports `background: []` (event 147) before its `execution.succeeded`. Durable seq 26 is absent from the sanitized fixture. | OC-E18 (one run) |
| Manual compaction: the `session.compaction` hook (OC-E20 event 59, OC-E27 event 70) arrives before the compaction `execution.started`. Then `session.compaction.started{sessionID, reason, inputID}`, one cumulative `session.usage.updated`, `session.compaction.ended`, and `execution.succeeded` follow, with no `step.*` events. `inputID` (`msg_…`) appears on no other event, and `compaction.ended` carries no `inputID`. | OC-E20, OC-E27 (raw JSONL) |
| The raw `session.compaction.ended` data has exactly the keys `sessionID`, `reason`, `model{id, providerID, variant}`, `cost`, `tokens{input, output, reasoning, cache{read, write}}`, and `text`. OC-E20 (plugin and SSE copies): `tokens{input: 5017, output: 200, reasoning: 0, cache{read: 768, write: 0}}`, `cost: 0`, model `opencode/big-pickle`. OC-E27: `tokens{input: 672, output: 118, reasoning: 0, cache{read: 5120, write: 0}}`, `cost: 0`, model `opencode/deepseek-v4.1-flash-free`. | OC-E20 event 112 and its SSE copy, OC-E27 event 105 (raw JSONL) |
| The compaction `tokens` equal the jump in the cumulative `session.usage.updated` just before `compaction.ended`: OC-E20 input 4 588 + 5 017 = 9 605, output 107 + 200 = 307; OC-E27 input 4 585 + 672 = 5 257, output 61 + 118 = 179. The OC-E36 README and `execution-contract-validation.md` missed the `tokens` field. | OC-E20, OC-E27 (raw JSONL) |
| Title generation emits no step, message, or id. In OC-E27 a `session.usage.updated` (input 92, output 7) arrives before the first `step.started`. `session_v2` totals exceed the step sum in 26/26 titled sessions. | OC-E27, OC-E35, OC-E36 |
| `session.model.selected` carries `model{id, providerID}` and `previous{id, providerID}`. | OC-E20, OC-E23 |
| `permission.asked` carries `id` (`per_…`), `sessionID`, `action`, and `source{messageID, id}` (the tool call). `permission.replied` carries `sessionID`, `requestID`, `reply` (`reject`, `once`). | OC-E28 |
| A SIGKILL of the plugin host or the CLI emits no `execution.interrupted`; the turn has no outcome anywhere. | OC-E33 |
| Synchronous per-record persistence keeps every delivered record across standalone and serve modes. | OC-E33, OC-E37 |

### Proposed contract

Shared changes in `cli/src/services/agent_trace_db/mod.rs`:

| Change | Shape |
|---|---|
| `TurnKey::OpenCode` | `session_id` (native `ses_…`), `first_user_message_id` (native user `msg_…`) |
| `RequestKey::OpenCode` | `session_id` (native `ses_…`), `source` (`OpenCodeRequestSource`), `native_id` (native `msg_…`) |
| `OpenCodeRequestSource` | `assistant_message` (`native_id` = step `assistantMessageID`) or `compaction_input` (`native_id` = `compaction.started.inputID`) |
| `request_ended.started_at_ms` | `Option<i64>`, SCE-209 serde attributes and projection |
| `session_usage_reported` (new variant) | `tokens: TokenCounters`, a cumulative session total as the harness reported it |

- Both key variants serialize with `harness: "opencode"`. The row `harness` is `opencode`.
- `source` mirrors the SCE-209 `ClaudeRequestSource` pattern: it names which native record supplies `native_id`, so a step id and a compaction input id never share a meaning (research C6).
- OpenCode has no attempt number. Each assistant message is one request, and each compaction is one request.
- `TurnKey::OpenCode` returns `session_id` as its thread identity, so the existing `identifiers()` and `thread_id()` signatures stay unchanged.
- `started_at_ms` is omitted outside `0..=JS_MAX_SAFE_INTEGER` on export. Codex rows never set it and keep their bytes and identities.
- `session_usage_reported` is a harness-neutral shared variant. It stores one native cumulative snapshot. It is not a request, not a per-request value, and not a derived delta. Its counters follow `TokenCounters` rules: absent stays absent, `0` stays `Some(0)`. It holds no cost. It uses the UUIDv7 lifecycle insert, because the native event has no durable identity and equal snapshots can recur; a consumer must treat the rows as monotonic cumulative totals.
- `session_usage_reported` exports through `to_remote()` with the existing bounds, and the `shared_contract_v1` fixtures gain one row. The SCE-212 release prerequisite applies unchanged.

Plugin correlation (bounded, in the `setup` closure). Each session has: the durable-seq high-water mark, a pending first prompt, an active turn, an "execution running" flag, a "next execution is compaction" flag, a "background pending" flag, and an in-flight compaction (`inputID` and its turn). Child sessions map to the parent `TurnKey`. In-flight steps map to their turn, model, and native `started`.

| Native event | Plugin state change | Observations written |
|---|---|---|
| Any event with `durable.seq` ≤ the session's high-water mark | none | none (conversation handling is unchanged) |
| `session.prompt` hook, execution running in the session | Absorb into the active turn. | none |
| `session.prompt` hook, no execution running, session is not a known child | Set the pending first prompt when none exists. | none |
| `session.compaction` hook | Mark the next execution as compaction. | none |
| `subagent` tool `execute.after` with `result.output.sessionID` | Map the child session to the parent's active turn, when one exists. Record the child as known. | none |
| `session.created` with `parentID` | Record the child as known. | `subagent_started` (T04) |
| `session.experimental.idle` hook | Background pending := `background` is non-empty. | none |
| `session.execution.started`, compaction mark set | Clear the mark; execution running. | none |
| `session.execution.started`, known child session | Clear any pending prompt; execution running. | none |
| `session.execution.started`, pending prompt | Active turn := pending prompt (any open turn is replaced without an end fact); clear pending; execution running. | `turn_started` |
| `session.execution.started`, no pending prompt | Keep the active turn (continuation); execution running. | none |
| `session.step.started` (agent is not `title`) | Remember the request's turn (the active turn, or the child's parent turn), model, and `started`. | assistant `message` (unchanged), `request_started`, plus `request_turn_linked` when a turn is known |
| `session.step.ended` / `session.step.failed` | Forget the request entry. | `request_ended`, plus `request_turn_linked` when the request had a turn |
| `session.execution.succeeded` | Execution stops running. When background is not pending, clear the active turn. | `turn_ended{completed}` only when an active turn is cleared |
| `session.execution.interrupted` | Execution stops running; clear the active turn, background flag, and any in-flight compaction. | `turn_ended{interrupted}` when a turn was active |
| `session.compaction.started` with `inputID` | Remember the in-flight compaction: `inputID` and the active turn, if any. | `request_started{kind: "compaction"}` (source `compaction_input`), plus `request_turn_linked` when a turn is active (T06) |
| `session.compaction.ended` with an in-flight compaction | Forget the in-flight compaction. | `request_ended{kind: "compaction"}` with model and usage, plus `request_turn_linked` when the compaction had a turn (T06) |
| `session.compaction.ended` without an in-flight compaction | none | no request fact; the compaction lifecycle fact only |

- Rows of a child session have `session_id = oc_<child ses>` and row `agent_id = <child ses>`. A child session writes no `turn_started` or `turn_ended`, because its prompt comes from the agent, not the user. Its steps link to the parent `TurnKey` across sessions. A child without a known parent turn writes unlinked requests.
- A step in an execution without a prompt and without an active turn writes unlinked request facts. Absence of a link means the request is unattributed.
- A missing terminal event writes no `turn_ended` and no `request_ended`. SCE never writes a synthetic end.
- A redelivered or stale event changes no state and writes no fact. Content-addressed execution IDs keep any repeated fact at one row.
- Every map is a FIFO cache bounded at 4 096 entries, like `MAX_PERSISTED_BUS_PART_IDENTITIES`. State lasts for one plugin instance.

Field mapping in Rust:

- `kind` is `"step"` for a step request and `"compaction"` for a compaction request.
- `model_id` is `providerID/id`, the format the diff trace already uses. A step takes it from `step.started.model`; a compaction takes it from `compaction.ended.model` and has no model on `request_started`. The same format applies to `model_changed`.
- `request_ended.outcome`: `step.ended` with `finish: "error"` → `failed`; any other `step.ended` → `completed`; `step.failed` with `error.type: "aborted"` → `cancelled`; any other `step.failed` → `failed`; `compaction.ended` → `completed`. No native compaction failure event was observed, so an interrupted compaction stores no `request_ended`.
- `started_at_ms` is the native `step.started.started`. A compaction has no native request start time, so it stays absent.
- `error` is the native `error.message` when delivered.
- A `tokens` object maps to `usage.state = final`: `input` → `input_tokens`, `output` → `output_tokens`, `reasoning` → `reasoning_tokens`, `cache.read` → `cache_read_tokens`, `cache.write` → `cache_write_tokens`. `total_tokens` stays absent. A `null` or absent `tokens` maps to `unreported`. The same counter mapping applies to `compaction.ended.tokens` and to `session_usage_reported`.
- `response_id` stays absent; OpenCode delivers no provider response id. Native `cost` (on steps, compaction, and usage snapshots) is not stored.

Shared lifecycle and part metadata (SCE-215):

| Native event | Observation |
|---|---|
| `session.created` with `parentID` | `subagent_started{agent_type: data.agent}` on row `session_id = oc_<parent>`, `agent_id = <child ses>`, no `turn` |
| `session.compaction.started` | `compaction_started{trigger: reason}`, no `turn` |
| `session.compaction.ended` | `compaction_ended{trigger: reason}`, no `turn`; `text` is never stored (model and tokens go to the compaction `request_ended`) |
| `session.model.selected` | `model_changed{from_model: previous, to_model: model}`, no `source` |
| `permission.asked` | `permission_requested{tool_name: action, tool_call_id: source.id}` |
| `permission.replied` with `reply: "reject"` | `permission_denied{tool_name, tool_call_id}` from the matching `permission.asked`; no `reason` |
| `session.usage.updated` | `session_usage_reported{tokens}` |
| `question` / `patch` parts from tool hooks | part `tool_call_id` = native tool hook `id` |
| parts of a known child session | part `agent_id` = child `ses_…`, `agent_type` = the `subagent` tool `input.agent` or `session.created.data.agent` |

OpenCode emits no native subagent end, session start in headless mode, session end, or working-directory change in the captured evidence, so SCE writes none of them. `location.shutdown` is not scoped to a session.

## Acceptance criteria

How this plan is proven complete. Each criterion is observable and names the check that proves it. `/validate` runs these checks; no task in the stack performs final validation.

- [x] AC1: `TurnKey::OpenCode` and `RequestKey::OpenCode` (with `source` `assistant_message` or `compaction_input`) serialize with `harness: "opencode"` and native identifiers only, round-trip through serde, store `exec-<sha256>` rows with `harness = opencode`, reject an empty native identifier before any write, and store no new row when the same facts are replayed. Codex execution rows keep their serialized bytes and observation IDs.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db::` passes, including the new OpenCode key tests and the unchanged Codex identity tests.
- [x] AC2: One normal OpenCode turn with several steps produces exactly one `turn_started`, one `turn_ended{completed}`, one `request_started` and one `request_ended` per step, and one `request_turn_linked` per step that names the turn's first user `messageID`. Tool calls, text, reasoning, usage snapshots, and lifecycle facts add no request.
  - Validate: the plugin replay test built from OC-E29 and the Rust intake test for the same envelopes pass under `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'` and `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::`.
- [x] AC3: `request_ended` preserves native metadata: `kind: "step"`, `model_id` as `providerID/id`, native `started_at_ms`, raw token counters with their native meaning, and outcome `completed`, `failed`, or `cancelled`. A step with `tokens: null` or no `tokens` stores `usage.state = unreported`, never zeros.
  - Validate: Rust mapping tests for `step.ended`, an OC-E21 `step.failed{aborted}`, a non-aborted `step.failed`, `finish: "error"`, and `tokens: null` pass under `hooks::`.
- [x] AC4: The OC-E18 background-subagent sequence produces one root turn that spans both parent executions: one `turn_started`, one `turn_ended{completed}` after the continuation execution, and links from every parent step and every child step to that turn. The child session writes no turn facts, and its rows carry row `agent_id = <child ses>`.
  - Validate: the plugin OC-E18 replay test asserts these counts and links; a Rust test stores a child request linked to a parent `TurnKey` with a different `session_id`.
- [x] AC5: Redelivered or stale events (durable `seq` at or below the session's high-water mark) change no correlation state and write no new execution row. A prompt delivered while an execution runs starts no turn. A compaction execution consumes no pending prompt and starts no turn. A turn or step without a terminal event stores no `turn_ended` or `request_ended`. An open turn replaced by a new prompt gets no synthetic end.
  - Validate: plugin tests for replayed and out-of-order `execution.*` and `step.*` events, a mid-execution prompt, the OC-E20 and OC-E27 compaction executions, and a run truncated before `execution.succeeded` pass; a Rust test inserting the same envelope twice asserts an unchanged execution row count.
- [x] AC6: Lifecycle facts follow native evidence: `subagent_started` on the parent session for a child `session.created`; `compaction_started` and `compaction_ended` for manual compaction, which add no request beside the compaction request of AC12; `model_changed` for `session.model.selected`; `permission_requested` for `permission.asked`; `permission_denied` only for a `reject` reply. Title generation stores no request, no turn, and no message.
  - Validate: plugin and Rust tests driven by OC-E18, OC-E20, OC-E23, OC-E27, OC-E28, and a title-agent step pass under the two targeted commands in AC2.
- [x] AC7: Every `session.usage.updated` stores one `session_usage_reported` row with the native cumulative counters unchanged, including the OC-E27 pre-step title snapshot and the compaction snapshots (OC-E20 input 9 605, output 307; OC-E27 input 5 257, output 179). No row holds a delta, a total, a cost, or a zero for an absent counter.
  - Validate: a plugin test replaying OC-E20 and OC-E27 and a Rust mapping test assert the stored counters; `agent_trace_db::` tests cover the new variant's serialization and projection.
- [x] AC8: SCE-207 conversation capture is unchanged: the same `messages` and `parts` text rows, text and reasoning replay deduplication, the 4 096-entry identity cache, the 2 000 ms synchronous timeout, and the failure warnings. An observation insert failure logs a warning and does not drop the conversation rows of the same envelope. Part rows gain only `tool_call_id`, `agent_id`, and `agent_type` values where native evidence exists.
  - Validate: the existing `agent-trace-runtime.test.ts` and `conversation_trace` tests pass with unchanged assertions; a new Rust test forces an execution insert rejection and asserts that the message and part rows of the same envelope are stored.
- [x] AC9: The source plugin and the repository-local installed plugin are byte-identical, and generated outputs are current.
  - Validate: `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts` prints nothing; `nix run .#pkl-check-generated` passes.
- [x] AC10: The export reader projects OpenCode execution rows and the new shared observation fields to the SCE-proposed contracts.
  - Validate: the `execution_observation_export` tests compare export output with `fixtures/execution_observations/opencode.jsonl`, including a compaction request row, and the `shared_contract_v1` fixture test covers `session_usage_reported`; both pass under `agent_trace_export::`.
- [ ] AC11: A real OpenCode run persists the facts end to end in bounded standalone and serve lanes, isolated from user state and from any Control Plane.
  - Validate: follow the OC-E37 recipe. Set `HOME` and `XDG_*` under a scratch root and confirm with `opencode debug paths`. Build the lab with `context/reports/harness-capabilities/tooling/make-lab-repo.sh`, write `.sce/config.json` `{"auth":{"mode":"disabled"},"agent_trace":{"auto_sync":false}}`, then run `sce setup --opencode --hooks --non-interactive` with a scratch `XDG_STATE_HOME`. Do not use the user's `opencode serve --service` and do not run `sce sync`. Standalone lane: three `opencode run --standalone --format json -m <model>` runs, stdin `/dev/null`, 150 s timeout each, stop at the first rate-limit error; prompts: a two-step tool turn, a background-subagent turn, and a turn followed by `/compact` through the API or TUI. Serve lane: one private `opencode serve --hostname 127.0.0.1` with a random port and a random `OPENCODE_SERVER_PASSWORD`, three `run --server` clients, 30 s settle, then SIGTERM. Compare `agent_observations` with the observe-only `opencode-durability-probe.ts` records: one turn pair per user turn, one request pair per non-title step, one compaction request pair per `compaction.started`/`compaction.ended` pair with the delivered `tokens`, links as in AC2 and AC4, one usage snapshot per delivered `session.usage.updated`. Delete the scratch roots afterwards. Record "not run" with the reason when no model access exists.
- [x] AC12: A manual compaction stores exactly one compaction request: `request_started` and `request_ended` with `kind: "compaction"`, `RequestKey::OpenCode{source: compaction_input, native_id: inputID}`, `model_id` from `compaction.ended`, `outcome: completed`, and `usage.state = final` with the native counters (OC-E20: input 5 017, output 200, reasoning 0, cache read 768, cache write 0; OC-E27: input 672, output 118, reasoning 0, cache read 5 120, cache write 0). It has no link when no turn is active. A `compaction.ended` without a seen `compaction.started` stores no request fact. No compaction counter is derived from `session.usage.updated`.
  - Validate: a plugin test replaying OC-E20 and OC-E27 and a Rust mapping test assert these rows under the two targeted commands in AC2.
- [x] AC13: The recorded research no longer states that OpenCode compaction has no per-request usage.
  - Validate: inspect `context/reports/harness-capabilities/fixtures/opencode/OC-E36/README.md` and `context/reports/harness-capabilities/execution-contract-validation.md` (§1, §4 E36, §8, C10): each names the `compaction.ended.tokens` evidence from OC-E20 and OC-E27, and title generation remains the only session-level-only consumption.

### Full validation

Repository-wide checks `/validate` runs after the last task, regardless of which criterion they map to.

- `nix flake check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix run .#pkl-check-generated`

### Context sync

- T01 — `context/sce/agent-trace-execution-observations.md`: the `OpenCode` key variants, the `opencode` harness value, the optional `request_ended.started_at_ms` field and its remote projection, and that Codex rows are unchanged.
- T02 — new `context/sce/opencode-execution-observations.md`: the native-event-to-observation mapping, field mapping, outcome and usage rules, child-session `agent_id` and cross-session link rule, fail-open behavior, and the OpenCode 2.5.1 evidence it rests on; `context/context-map.md` entry for it.
- T02 — `context/sce/agent-trace-export-readers.md`: the `opencode.jsonl` execution-observation fixture and its test.
- T03 — `context/sce/opencode-agent-trace-plugin-runtime.md`: the correlation state and bounds, the durable-seq replay guard, the background-continuation turn rule, the steering and compaction rules, the child-to-parent turn map, the missing-terminal-event rule, and the unchanged synchronous persistence.
- T03 — `context/sce/opencode-execution-observations.md`: the plugin correlation rules and the replay evidence.
- T04 — `context/sce/agent-trace-shared-lifecycle-observations.md`: the OpenCode row of the harness mapping table (implemented variants and unsupported ones).
- T04 — `context/sce/opencode-agent-trace-plugin-runtime.md`: the subagent, compaction, model, and permission capture sources.
- T05 — `context/sce/opencode-agent-trace-plugin-runtime.md`: part `tool_call_id`, `agent_id`, and `agent_type` sources and the child-prompt ordering limitation.
- T06 — `context/sce/opencode-execution-observations.md`: the compaction request mapping (`compaction_input` source, `kind: "compaction"`, model, native tokens, no start time, no derived counters) and its OC-E20 and OC-E27 evidence.
- T06 — `context/reports/harness-capabilities/fixtures/opencode/OC-E36/README.md` and `context/reports/harness-capabilities/execution-contract-validation.md` (§1, §4 E36, §8, C10): correct the statement that OpenCode compaction has no per-request usage, citing the raw `compaction.ended.tokens` payloads; title generation stays session-level only.
- T07 — `context/sce/agent-trace-shared-lifecycle-observations.md`: the `session_usage_reported` variant, its cumulative-snapshot meaning, UUIDv7 identity, and projection.
- T07 — `context/sce/agent-trace-export-readers.md`: the new `shared_contract_v1` fixture row.
- T08 — `context/sce/opencode-execution-observations.md`: the session-level consumption evidence for title generation, and that SCE stores no delta or cost.

## Task context synchronization lifecycle

Persist this field in every plan; this is durable plan state, not chat state:

- **Task context synchronization:** every task carries `pending | synced | blocked`. A completed task must be `synced` before another task can start or the plan can finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition** beside the status. Never infer `synced` from conversation history; write every lifecycle transition to the plan file.

## Constraints and non-goals

- **In scope:** `cli/src/services/agent_trace_db/mod.rs`, `remote_observation.rs`, and their tests; `cli/src/services/hooks/conversation_trace.rs` and a new OpenCode observation mapping module under `cli/src/services/hooks/`; the export fixture directories `cli/src/services/agent_trace_export/fixtures/execution_observations/` and `fixtures/shared_contract_v1/` and their tests; `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `agent-trace-runtime.test.ts`, and the installed copy `.opencode/sce-plugins/sce-agent-trace/index.ts`; sanitized OpenCode event fixtures copied from `context/reports/harness-capabilities/fixtures/opencode/` for tests.
- **Out of scope:** the Claude adapter and the rest of SCE-209 (`api_request_id`, `provider_request_id`, `ClaudeRequestSource`, transcript attribution, `sync.rs` contract-gap tests); Pi (SCE-211); Control Plane ingestion and the vendored `fixtures/control_plane/` files (SCE-212); usage resolution, consumption deltas, attribution of usage to title or compaction, and cost (SCE-213); recovery from `opencode.db`; `InputObserved` modelling.
- **Constraints:** no new table or migration; no new persistence pipeline, queue, background service, or generic harness abstraction; reuse `ExecutionObservationInsert`, `insert_execution_observations()`, `insert_agent_observation()`, and content-addressed identity unchanged; keep bus-event persistence synchronous with one `sce` child per bus event; send every new item in the same envelope as the record it accompanies, or alone for events that have no conversation record; follow `AGENTS.md` (typed errors, static dispatch, no narrating comments); store only fields the native event delivered; never normalize, sum, subtract, or price token counters.
- **Non-goal:** a harness-neutral correlation engine in Rust, or a shared TypeScript helper for Pi. The correlation stays inside the OpenCode plugin.

## Assumptions

- The Plane task SCE-210 is not readable from this environment. The plan rests on the change request, the review findings, the merged SCE-215 contract, and the OpenCode research fixtures.
- `kind: "step"` and `kind: "compaction"` are the OpenCode request kinds. OpenCode has no native request kind; SCE-209 likewise uses fixed kinds for Claude, and Codex reports compaction with its own kind.
- A compaction is one LLM invocation, so it is one request under the team definition. `compaction.started.inputID` is its identity because `compaction.ended` carries no id; the plugin pairs them by session, one compaction at a time, as in OC-E20 and OC-E27. Automatic compaction was not reproduced; it follows the same mapping only if it emits the same events.
- Compaction `tokens` map to `final`, because `compaction.ended` is the terminal event for that invocation and its counters equal the native session-total jump.
- Reported `tokens` on a `step.failed` map to `final`, because OpenCode reports no later value for that step and the research observed no provisional values.
- An `interrupted` execution maps to `TurnOutcome::Interrupted`. Its native `reason` is not stored, because `turn_ended` has no reason field.
- `durable.seq` increases strictly per session and arrives in order, as in every fixture. Gaps are allowed. Events without `durable` follow the idempotent rules only.
- A redelivered event whose first delivery failed to persist is not retried. This matches the existing "no plugin retry" rule.
- `permission.asked.action` is the only native tool label for permissions; it equals the tool name in OC-E28 (`edit`).
- The OpenCode items travel in the existing `sce hooks conversation-trace` envelope as new item types accepted only for `tool_name: "opencode"`. This keeps one synchronous child per bus event (OC-E37 measured about 26 ms each) and adds no hook subcommand.
- `session_usage_reported` uses UUIDv7 identity. A redelivered snapshot can store a duplicate row; the snapshots are cumulative, so a duplicate adds no consumption.
- Correlation uses the plugin's in-memory state. A plugin reload or a second OpenCode process loses the active turn, so later steps of that turn are stored unattributed.

## Task stack

- [x] T01: `Add OpenCode turn and request keys to execution observations` (status:done)
  - Task ID: T01
  - Scope: In — `TurnKey::OpenCode { session_id, first_user_message_id }`, `RequestKey::OpenCode { session_id, source, native_id }` with `OpenCodeRequestSource { AssistantMessage, CompactionInput }` (snake_case serde), an `OPENCODE_HARNESS` constant, the optional `request_ended.started_at_ms` field with the SCE-209 serde attributes and remote projection, and unit and DB tests in `agent_observation_tests.rs`. Out — any producer, the Rust intake, the plugin, every other SCE-209 field, session usage.
  - Dependencies: none
  - Done when: OpenCode keys serialize as `{"harness":"opencode",…}` with `source` `assistant_message` or `compaction_input` and round-trip; two keys with equal `native_id` and different `source` are distinct; an insert stores `exec-<sha256>` rows with `harness = opencode` and a replay stores none; an empty `session_id`, `first_user_message_id`, or `native_id` rejects the batch before any write; `started_at_ms` is omitted when absent and withheld from export when negative or above the safe integer bound; existing Codex serialization and identity tests pass unchanged.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db::`; `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`.
  - Completed: 2026-12-21
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_export/mod.rs`, `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: Added `TurnKey::OpenCode { session_id, first_user_message_id }`, `RequestKey::OpenCode { session_id, source, native_id }`, `OpenCodeRequestSource { AssistantMessage, CompactionInput }`, and `OPENCODE_HARNESS = "opencode"`. Both key variants carry `#[serde(rename = "opencode")]`, because `rename_all = "snake_case"` would otherwise serialize the tag as `open_code`. Request identifiers are `[session_id, native_id]`; turn identifiers are `[session_id, first_user_message_id]`; `TurnKey::OpenCode::thread_id()` returns `session_id`. The existing generic empty-identifier rejection and the remote projection apply unchanged. Tests cover exact serialization and round-trip, `started_at_ms` omission, source distinctness (two rows with distinct IDs), `exec-<sha256>` rows with `harness = opencode`, replay storing no row, rejection of each empty identifier before any write, and export withholding of empty identifiers and of `started_at_ms` values that are negative or above the safe-integer bound.
  - Verify outcomes: `agent_trace_db::` passed (62 passed, 0 failed, including the unchanged Codex and Claude tests); `agent_trace_export::` passed (52 passed, 0 failed); `clippy --all-targets -- -D warnings` passed; `cargo fmt --check` passed.
  - Deviation: SCE-209 is already on this branch, so `request_ended.started_at_ms`, its serde attributes, and its `0..=JS_MAX_SAFE_INTEGER` projection already existed. T01 added only OpenCode-keyed tests for that field and no new field.
  - Context impact: shared contract (agent-trace execution-observation keys); affects `context/sce/agent-trace-execution-observations.md` (OpenCode key variants, `opencode` harness value, `started_at_ms` already present, Codex rows unchanged).
  - Context synchronization: synced

- [x] T02: `Persist OpenCode execution items from the conversation-trace intake` (status:done)
  - Task ID: T02
  - Scope: In — a new `execution` item type in the normalized `sce hooks conversation-trace` envelope, accepted only for `tool_name: "opencode"`; typed parsing of native turn, step, and link fields, including a link whose turn session differs from the request session; the field mapping in this plan (kind, model, outcome, error, usage, `started_at_ms`, child `agent_id`); one `insert_execution_observations()` call per envelope on the existing DB handle; a logged, fail-open insert failure that keeps the envelope's message and part rows; `fixtures/execution_observations/opencode.jsonl` and its export test. Out — plugin changes, lifecycle and usage items, part metadata, Pi.
  - Dependencies: T01
  - Done when: Rust tests show that an envelope with a step message plus `request_started` and a link stores the message row and both execution rows; `step.ended`, `step.failed{aborted}`, other `step.failed`, `finish: "error"`, and `tokens: null` map to the outcomes and usage states in this plan; a reported `0` stays `Some(0)` and absent counters stay absent; a child-session item stores the child `agent_id` and a link to a parent-session `TurnKey`; the same envelope twice adds no execution row; a rejected execution batch still stores the conversation rows; a `pi` envelope with an `execution` item stores no execution row; existing conversation-trace tests pass unchanged; the export of the stored rows equals `opencode.jsonl`.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export::`.
  - Completed: 2026-12-21
  - Files changed: `cli/src/services/hooks/opencode_execution.rs` (new), `cli/src/services/hooks/conversation_trace.rs`, `cli/src/services/hooks/mod.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl` (new), `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: The normalized `sce hooks conversation-trace` envelope accepts `{"type": "execution", "observation": …, "session_id", "generated_at_unix_ms", "agent_id"?}` items, but only for `tool_name: "opencode"`. Supported `observation` values:
    - `turn_started` and `turn_ended` (with `outcome`) carry `first_user_message_id`.
    - `step_started`, `step_ended`, and `step_failed` carry `assistant_message_id`, plus native `model{id, providerID}`, `started`, `finish`, `error{type, message}`, and `tokens`.
    - `request_turn_linked` carries `assistant_message_id` and `turn{session_id, first_user_message_id}`, so a child request can link to a parent-session turn.

    The new `opencode_execution` module parses items with serde and returns the typed error `OpenCodeExecutionItemError`. It applies this plan's field mapping (`kind: "step"`, `providerID/id`, outcome, `error.message`, the `final`/`unreported` usage rule, `started_at_ms`). It stores rows as `session_id = oc_<ses>` and `observed_at_ms = generated_at_unix_ms`, with the optional `agent_id` unchanged. An invalid, empty-identifier, or non-OpenCode item is skipped and logged as `payload_skipped execution`. Each envelope makes one `insert_execution_observations()` call, after messages and parts. On failure it logs `agent_trace_db_batch_failed execution` and keeps the conversation rows. The summary line appends `persisted_executions=N` after `skipped`. `opencode.jsonl` holds 9 rows built from OC-E18 (root turn, linked parent step, child step linked to the parent turn, completed end) and OC-E21 (aborted step `cancelled` with error, interrupted turn end). The export test feeds those rows through the intake parser.
  - Verify outcomes: `hooks::conversation_trace` passed (34 passed, 0 failed, including 8 new OpenCode execution tests and all existing tests unchanged); `agent_trace_export::` passed (53 passed, 0 failed, including the new `opencode.jsonl` fixture test); `clippy --all-targets -- -D warnings` passed; `cargo fmt --check` passed.
  - Context impact: shared intake interface (new `execution` item type in the normalized conversation-trace envelope, consumed by T03) and the OpenCode execution-observation mapping; affects new `context/sce/opencode-execution-observations.md`, `context/context-map.md`, and `context/sce/agent-trace-export-readers.md` (the `opencode.jsonl` fixture and its test).
  - Context synchronization: synced

- [x] T03: `Correlate OpenCode turns and steps in the agent-trace plugin` (status:done)
  - Task ID: T03
  - Scope: In — plugin handling of `session.prompt`, the `session.compaction` and `session.experimental.idle` hooks, the `subagent` tool `execute.after`, `session.created{parentID}` (child tracking only), `session.execution.started/succeeded/interrupted`, and `session.step.started/ended/failed` per the correlation table; the per-session `durable.seq` high-water guard; bounded FIFO maps for per-session state, child-to-parent turns, and in-flight requests; execution items sent in the same synchronous envelope as the step message, or alone for execution and step-end events; title-agent steps ignored; sanitized OC-E18, OC-E20, OC-E21, OC-E27, and OC-E29 event sequences as test fixtures; the installed copy synchronized. Out — lifecycle items, usage snapshots, part metadata, recovery from `opencode.db`, any change to text and reasoning deduplication or the failure warnings.
  - Dependencies: T02
  - Done when: replaying OC-E29 yields one turn, one link per step, and matching request start and end items; OC-E18 yields one root turn across both parent executions, ended once after the continuation, with every parent and child step linked to it and no child turn items; OC-E21 yields a cancelled `request_ended` and `turn_ended{interrupted}`; OC-E20 and OC-E27 compaction executions yield no turn and no step request and leave a pending prompt untouched; a prompt injected during a running execution yields no new turn; a redelivered or lower-`seq` `execution.*` or `step.*` event changes no state and emits nothing; a sequence cut before `execution.succeeded` produces no turn end; each map stays at or below 4 096 entries; the step-started path still spawns exactly one synchronous `sce` child; all existing plugin tests pass; the source and installed copies are identical.
  - Verify: `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`; `nix run .#pkl-check-generated`.
  - Completed: 2026-12-22
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `config/lib/agent-trace-plugin/fixtures/opencode/{OC-E18,OC-E20,OC-E21,OC-E27,OC-E29}.jsonl` (new), `config/lib/agent-trace-plugin/fixtures/opencode/README.md` (new), `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: The plugin implements the correlation table inside `setup`. It keeps four FIFO maps, each bounded at `MAX_CORRELATION_ENTRIES = 4_096`:
    - `sessionCorrelations`: the `durable.seq` high-water mark, the pending first prompt, the active turn, and the execution-running, next-execution-is-compaction, and background-pending flags
    - `childSessions`: child `ses` → parent turn
    - `inFlightSteps`: `[ses, msg]` → turn, model, and native `started`
    - `ignoredTitleSteps`

    New handlers:
    - `session.hook("compaction")` and `session.hook("experimental.idle")`
    - the `subagent` branch of `execute.after`
    - `session.created{parentID}`
    - `session.execution.started/succeeded/interrupted` and `session.step.ended/failed`

    An `execution.*` or `step.*` event whose `durable.seq` is at or below its aggregate's high-water mark changes no state and sends no execution item. A stale `step.started` still sends its assistant `message` row. `step.started` sends one synchronous envelope `[message, step_started, request_turn_linked?]`. Turn facts and step ends each send their own synchronous envelope, through the existing `runSceConversationTraceSync` with record kind `execution`. Items of a known child session carry `agent_id = <child ses>` and link to the parent turn. The child session sends no turn items. Text and reasoning deduplication and the failure warnings are unchanged.

    The tests replay sanitized OC-E18, OC-E20, OC-E21, OC-E27, and OC-E29 sequences, and add synthetic cases for steering, replacement of an open turn, stale and redelivered `seq`, cut-off sequences, a pending prompt across a compaction, title steps, child sessions without a parent turn, and eviction from each of the four maps.
  - Verify outcomes: `bun test agent-trace-plugin` passed (63 passed, 0 failed, including every existing test). It was run as `nix run nixpkgs#bun -- test agent-trace-plugin` from `config/lib`, because the repository bash policy blocks a bare `bun` inside `nix develop`. `diff` of the source and installed copies showed no difference. `nix run .#pkl-check-generated` passed (181 files). `biome check agent-trace-plugin` passed. `tsc --noEmit` reported no errors in `agent-trace-plugin`; the errors it reported in `pi-plugin` predate this task. Mutation spot-checks each made tests fail: disabling the seq guard, the background rule, the compaction mark, or the map bound.
  - Deviations and assumptions:
    - The OC-E29 research capture holds only its `step.ended` bus events. `OC-E29.jsonl` rebuilds the prompt, `execution.started`, both `step.started` events, and `execution.succeeded` from the capture's `opencode.db` rows, and marks those records `source: "reconstructed"`.
    - `backgroundPending` is reset at every `execution.started`, so a stale flag from an earlier execution cannot keep a turn open.
    - A `step.ended` or `step.failed` without an in-flight entry still sends `step_ended` or `step_failed`, without model and `started`. A step whose `step.started` came from the title agent sends nothing.
    - The high-water mark advances only on `execution.*` and `step.*` events.
    - T03 sets `agent_id` on execution items of known child sessions, as AC4 requires. Part metadata stays in T05.
    - One existing test now expects the `step_started` item in the step envelope.
    - The new fixture directory is untracked. It must be added to Git before `nix flake check` can see it.
  - Context impact: OpenCode plugin runtime behavior (turn and step correlation, replay guard, bounded state, child-session turn links, new hooks); affects `context/sce/opencode-agent-trace-plugin-runtime.md` and `context/sce/opencode-execution-observations.md` (the plugin now emits `execution` items, plus the correlation rules and replay evidence).
  - Context synchronization: synced

- [x] T04: `Map OpenCode lifecycle events to the shared lifecycle observations` (status:done)
  - Task ID: T04
  - Scope: In — `lifecycle` items in the OpenCode envelope for `session.created{parentID}`, `session.compaction.started`, `session.compaction.ended`, `session.model.selected`, `permission.asked`, and `permission.replied{reject}`; a bounded map from permission `id` to its asked event; Rust mapping to `subagent_started`, `compaction_started`, `compaction_ended`, `model_changed`, `permission_requested`, and `permission_denied` through `insert_agent_observation()` with `harness = opencode`; the durable-seq guard for events that carry `durable`; plugin emission and tests driven by OC-E18, OC-E20, OC-E23, OC-E27, and OC-E28; installed copy synchronized. Out — `subagent_ended`, `session_started`, `session_ended`, `working_directory_changed`, compaction `turn` links, the compaction request (T06).
  - Dependencies: T03
  - Done when: a compaction run stores one `compaction_started{trigger: "manual"}` and one `compaction_ended{trigger: "manual"}` with no `turn`, the lifecycle facts add no request, and compaction `text` is never stored; a child `session.created` stores one `subagent_started` with `agent_type`, row `session_id = oc_<parent>`, and row `agent_id = <child ses>`; a `session.created` without `parentID` stores nothing; a blank child id is rejected by `SubagentIdentityError` and logged; `session.model.selected` stores `model_changed` with `providerID/id` values and no `source`; `permission.asked` stores `permission_requested{tool_name: action, tool_call_id}`; a `reject` reply stores `permission_denied` with the asked event's fields, and a `once` reply or an unmatched `requestID` stores nothing.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Completed: 2026-12-22
  - Files changed: `cli/src/services/hooks/opencode_lifecycle.rs` (new), `cli/src/services/hooks/conversation_trace.rs`, `cli/src/services/hooks/mod.rs`, `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `config/lib/agent-trace-plugin/fixtures/opencode/OC-E20.jsonl`, `config/lib/agent-trace-plugin/fixtures/opencode/OC-E27.jsonl`, `config/lib/agent-trace-plugin/fixtures/opencode/OC-E23.jsonl` (new), `config/lib/agent-trace-plugin/fixtures/opencode/OC-E28.jsonl` (new), `config/lib/agent-trace-plugin/fixtures/opencode/README.md`, `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: The normalized `sce hooks conversation-trace` envelope accepts `{"type": "lifecycle", "observation": …, "session_id", "generated_at_unix_ms", "agent_id"?}` items, but only for `tool_name: "opencode"`. The new `opencode_lifecycle` module parses them with serde, returns the typed error `OpenCodeLifecycleItemError`, and builds an `AgentObservation` with `harness = opencode` and `session_id = oc_<ses>`:
    - `subagent_started{agent_type}` → `SubagentStarted{agent_type, turn: None}`. The row `agent_id` is the child `ses` exactly as delivered, so a blank or missing child id reaches `insert_agent_observation()` and is rejected there by `SubagentIdentityError::MissingAgentId`.
    - `compaction_started{reason}` and `compaction_ended{reason}` → `CompactionStarted` and `CompactionEnded` with `trigger = reason` and no `turn`.
    - `model_changed{model, previous}` → `ModelChanged` with `providerID/id` values and no `source`.
    - `permission_requested{action, tool_call_id}` and `permission_denied{action, tool_call_id}` → `PermissionRequested` and `PermissionDenied` with `tool_name = action`, and with no `permission_mode` or `reason`.

    Intake persistence:
    - Each lifecycle observation is inserted on its own through `insert_agent_observation()`, after messages, parts, and executions.
    - A failed insert logs `agent_trace_db_batch_failed lifecycle 1` and leaves every other row in place.
    - An invalid, blank-`action`, blank-`session_id`, blank non-subagent `agent_id`, unknown-observation, or non-OpenCode item is skipped and logged as `payload_skipped lifecycle`.
    - The summary line appends `, persisted_lifecycle=N` only when the envelope holds lifecycle items, so the output for other envelopes is unchanged.

    The plugin sends each lifecycle item in its own synchronous envelope (record kind `lifecycle`):
    - A child `session.created{parentID}` sends `subagent_started` on the parent session, with `agent_id = <child ses>` and `agent_type = data.agent`. A `session.created` without `parentID` sends nothing.
    - `session.compaction.started` and `session.compaction.ended` send only `reason`. They never forward `inputID`, `model`, `tokens`, or `text`.
    - `session.model.selected` sends `model` and `previous` as `{id, providerID}`.
    - `permission.asked` sends `permission_requested` with `action` and `source.id`, and stores the request in a FIFO map keyed by permission `id` and bounded at 4 096 entries.
    - `permission.replied` removes the matching entry and sends `permission_denied` only for `reply: "reject"`. An unmatched or repeated reply sends nothing.
    - Items of a known child session carry `agent_id = <child ses>`.
    - `session.created`, `compaction.*`, and `model.selected` go through the `durable.seq` guard. A stale or redelivered event sends nothing.
  - Verify outcomes:
    - `hooks::conversation_trace` passed: 41 passed, 0 failed, including 7 new lifecycle tests and every existing test with unchanged assertions.
    - `hooks::` passed: 336 passed, 0 failed.
    - `bun test agent-trace-plugin` passed: 68 passed, 0 failed, 10 of them new. The baseline at `HEAD` was 58. It was run as `nix run nixpkgs#bun -- test agent-trace-plugin` from `config/lib`, because the repository bash policy blocks a bare `bun`.
    - `diff` of the source and installed plugin copies showed no difference.
    - `clippy --all-targets -- -D warnings`, `cargo fmt --check`, `biome check agent-trace-plugin` (through `nix develop`), and `nix run .#pkl-check-generated` (181 files) passed.
    - `tsc --noEmit` reported no errors in `agent-trace-plugin`.
  - Deviations and assumptions:
    - The `durable.seq` high-water mark now also advances on `session.created`, `session.compaction.*`, and `session.model.selected`, not only on `execution.*` and `step.*`, because T04 applies the guard to every event that carries `durable`. Native `seq` is per aggregate and ordered in OC-E20 and OC-E27, so the existing correlation replays are unchanged.
    - A stale `session.created` no longer re-registers its child. Registration is idempotent, so this changes nothing for a child that is already known.
    - `subagent_started` has no `turn`, so it uses the existing UUIDv7 insert. Permission events carry no `durable`, so a redelivered `permission.asked` can store a second `permission_requested` row.
    - The native `permission.rejected` event and `session.tool.failed` are not mapped, because the plan names only `permission.replied{reject}`.
    - `persist_conversation_trace_payload_to_agent_trace_db_with` gained a fourth insert closure (`AsyncFnMut(AgentObservation)`). The one T02 test that calls it directly passes the extra closure, and its assertions are unchanged.
    - `OC-E23.jsonl` and `OC-E28.jsonl` are new and untracked. They must be added to Git before `nix flake check` can see them.
    - The T03 record states 63 plugin tests. The count at `HEAD` measured 58.
  - Context impact: shared intake interface (new `lifecycle` item type in the normalized conversation-trace envelope) and OpenCode plugin runtime behavior (subagent, compaction, model, and permission capture; permission request map; the durable-seq guard on lifecycle events); affects `context/sce/agent-trace-shared-lifecycle-observations.md` (OpenCode row of the harness mapping), `context/sce/opencode-agent-trace-plugin-runtime.md` (capture sources and bounds), and likely `context/sce/opencode-execution-observations.md` and `context/sce/agent-trace-hooks-command-routing.md` (the envelope item types).
  - Context synchronization: synced

- [x] T05: `Fill OpenCode part tool-call and agent metadata` (status:done)
  - Task ID: T05
  - Scope: In — optional `tool_call_id`, `agent_id`, and `agent_type` fields on normalized `message.part` items parsed into the existing `parts` columns; the plugin sets `tool_call_id` from the tool hook `id` on `question` and `patch` parts, and sets `agent_id` and `agent_type` on parts of a child session known from the T03 child map; installed copy synchronized. Out — part text, message rows, Pi producer changes, parent tool-call columns.
  - Dependencies: T03
  - Done when: a `question` or `patch` part stores the native tool-call id; a text or reasoning part of a known child session stores the child id and agent type; a root-session part and the child prompt part (delivered before the child is known) store `NULL` metadata; a part item without the new fields parses as before; a Pi envelope without the fields stores unchanged rows; existing conversation-trace and plugin tests pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Completed: 2026-12-22
  - Files changed: `cli/src/services/hooks/conversation_trace.rs`, `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `config/lib/agent-trace-plugin/fixtures/opencode/OC-E18.jsonl`, `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: `parse_message_part_updated_item` reads optional `tool_call_id`, `agent_id`, and `agent_type` from a normalized `message.part` item into the existing `parts` columns (`tool_call_id` as `ToolCallId`). A non-empty string is stored. An absent, `null`, blank, or non-string value stores `NULL` and does not reject the part, so the part text is always kept. The fields are read for every normalized `tool_name`; Pi sends none, so its rows are unchanged. In the plugin:
    - `ChildSession` gains `agentType`, filled from the `subagent` tool `input.agent` or `session.created.data.agent`; the first known value is kept.
    - `partItem` takes optional metadata. `childPartMetadata(sessionId)` returns `agent_id = <child ses>` and `agent_type` only for a known child session.
    - Text and reasoning bus parts and the prompt text part carry the child metadata. The child prompt arrives before the child is known (OC-E18 event 39), so its part carries none.
    - `question` and `patch` parts carry `tool_call_id` = the tool hook `id`, plus the child metadata in a child session.
  - Verify outcomes:
    - `hooks::conversation_trace` passed: 45 passed, 0 failed, including 4 new part-metadata tests and every existing test unchanged.
    - `hooks::` passed: 340 passed, 0 failed.
    - `bun test agent-trace-plugin` passed: 72 passed, 0 failed, 4 of them new, every existing test unchanged. It was run as `nix run nixpkgs#bun -- test agent-trace-plugin` from `config/lib`, because the repository bash policy blocks a bare `bun`.
    - `diff` of the source and installed plugin copies showed no difference.
    - `clippy --all-targets -- -D warnings`, `cargo fmt --check`, `biome check agent-trace-plugin`, and `nix run .#pkl-check-generated` (181 files) passed. `tsc --noEmit` reported no errors in `agent-trace-plugin`.
    - Mutation spot-checks each made tests fail: dropping the `tool_call_id` (1 failure), and dropping the child metadata (4 failures).
  - Deviations and assumptions:
    - `OC-E18.jsonl` adds the native `input: {"agent": "general"}` to the `subagent` `execute.after` record, taken from the research capture event 40, because the plugin now reads it.
    - The OC-E18 part test adds prompt text to the replayed prompt hooks and emits synthetic `session.text.ended` and `session.reasoning.ended` events, because the sanitized fixture keeps neither.
    - When the `subagent` tool and `session.created` name different agents, the first one seen is kept. OC-E18 shows the same value from both sources.
    - `subagent_started` reads the same `agentType` value as before; its output is unchanged.
  - Context impact: OpenCode plugin runtime behavior and the normalized conversation-trace part item (optional `tool_call_id`, `agent_id`, `agent_type`); affects `context/sce/opencode-agent-trace-plugin-runtime.md` (part metadata sources and the child-prompt ordering limitation) and likely `context/sce/agent-trace-hooks-command-routing.md` (the part item fields).
  - Context synchronization: synced

- [x] T06: `Capture OpenCode compaction as a request with native usage` (status:done)
  - Task ID: T06
  - Scope: In — plugin state for one in-flight compaction per session; execution items for `session.compaction.started` (`request_started{kind: "compaction"}`, source `compaction_input`, `native_id` = `inputID`) and `session.compaction.ended` (`request_ended` with `model_id`, `outcome: completed`, native `tokens`), plus `request_turn_linked` when a turn is active; Rust mapping of the compaction item fields; the durable-seq guard; tests driven by the raw OC-E20 and OC-E27 payloads; a compaction row in `fixtures/execution_observations/opencode.jsonl`; the research corrections listed under Context sync; installed copy synchronized. Out — compaction lifecycle facts (T04), usage snapshots (T07, T08), cost, automatic compaction.
  - Dependencies: T04
  - Done when: OC-E20 stores one compaction `request_started` and one `request_ended` with `model_id` `opencode/big-pickle` and `usage.state = final` `{input_tokens: 5017, output_tokens: 200, reasoning_tokens: 0, cache_read_tokens: 768, cache_write_tokens: 0}`; OC-E27 stores the same shape with `{672, 118, 0, 5120, 0}` and model `opencode/deepseek-v4.1-flash-free`; neither has a link, because no turn is active; a `compaction.ended` without a seen `compaction.started` stores no request fact; an interrupted compaction stores no `request_ended`; `tokens: null` stores `unreported`; a replayed `compaction.*` event adds no row; no step request, turn fact, or derived counter is added; the export equals the updated `opencode.jsonl`; the source and installed plugin copies are identical.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export::`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Completed: 2026-12-22
  - Files changed: `cli/src/services/hooks/opencode_execution.rs`, `cli/src/services/hooks/conversation_trace.rs`, `cli/src/services/agent_trace_export/mod.rs`, `cli/src/services/agent_trace_export/fixtures/execution_observations/opencode.jsonl`, `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`, `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `context/reports/harness-capabilities/fixtures/opencode/OC-E36/README.md`, `context/reports/harness-capabilities/execution-contract-validation.md`, `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: The `execution` item of the normalized conversation-trace envelope accepts three new observations, still only for `tool_name: "opencode"`:
    - `compaction_request_started{input_id}` → `request_started` with `RequestKey::OpenCode{source: compaction_input, native_id: input_id}`, `kind: "compaction"`, and no `model_id`.
    - `compaction_request_ended{input_id, model?, tokens?}` → `request_ended` with `kind: "compaction"`, `model_id` as `providerID/id`, `outcome: completed`, no `started_at_ms`, no `error`, and the existing token mapping (`null` or absent → `unreported`; absent counters stay absent).
    - `compaction_request_turn_linked{input_id, turn}` → `request_turn_linked` with the `compaction_input` key.

    A blank `input_id` is rejected by `OpenCodeExecutionItemError::EmptyField` and logged as `payload_skipped execution`. In the plugin, `SessionCorrelation` gains `inFlightCompaction {inputId, turn?}`:
    - A fresh `session.compaction.started` with `inputID` records the compaction with the active turn, if any. Its synchronous envelope is `[compaction_started lifecycle, compaction_request_started, compaction_request_turn_linked?]`.
    - A fresh `session.compaction.ended` with an in-flight compaction clears it. Its envelope is `[compaction_ended lifecycle, compaction_request_ended{model, tokens}, compaction_request_turn_linked?]`. The `text`, `cost`, and model `variant` are not sent.
    - A `compaction.ended` without an in-flight compaction sends only the lifecycle item.
    - `session.execution.interrupted` clears the in-flight compaction.
    - The `durable.seq` guard from T04 applies unchanged. Each bus event still spawns one `sce` child.

    `opencode.jsonl` gains rows 10 and 11: the OC-E20 compaction `request_started` and `request_ended` (`opencode/big-pickle`, final `{5017, 200, 0, 768, 0}`, no link). The research corrections name the `compaction.ended.tokens` evidence from OC-E20 and OC-E27. They are in OC-E36 `README.md` and `execution-contract-validation.md` (§1 accounting invariants and recommended contract, §4 E36, §8 matrix, C10, and §10 item 7). Title generation stays the only session-level-only consumption.
  - Verify outcomes:
    - `hooks::conversation_trace` passed: 48 passed, 0 failed, including 3 new compaction tests and one blank-`input_id` case added to the existing invalid-items test.
    - `hooks::` passed: 343 passed, 0 failed.
    - `agent_trace_export::` passed: 53 passed, 0 failed, including the updated `opencode.jsonl` fixture test.
    - `bun test agent-trace-plugin` passed: 75 passed, 0 failed, 3 of them new. The T04 redelivery test also covers compaction request items. It was run as `nix run nixpkgs#bun -- test agent-trace-plugin` from `config/lib`, because the repository bash policy blocks a bare `bun`.
    - `diff` of the source and installed plugin copies showed no difference.
    - `clippy --all-targets -- -D warnings`, `cargo fmt --check`, `biome check agent-trace-plugin`, and `nix run .#pkl-check-generated` (181 files) passed.
    - `tsc --noEmit` reported no errors in `agent-trace-plugin`. The errors it reported in `pi-plugin` predate this task.
    - Mutation spot-checks each made a test fail: not clearing the in-flight compaction, and not recording the active turn.
  - Deviations and assumptions:
    - The compaction request items travel in the same envelope as the T04 compaction lifecycle item (record kind `lifecycle`), so each bus event still spawns one `sce` child. Three existing T04 and T03 plugin tests changed for this reason:
      - the OC-E20 lifecycle test now counts only lifecycle items per envelope;
      - the OC-E20 and OC-E27 replay sequences now include the unlinked compaction request between the two turns, and also check the request item contents and the envelope composition.
    - The T04 redelivery test now sends a compaction `inputID` and also checks that a redelivered or lower-seq compaction event sends no request item.
    - A compaction links to the session's active turn only, as the correlation table states. A child-session compaction does not link to the parent turn.
    - A second `compaction.started` before an end replaces the in-flight compaction, and the first compaction gets no `request_ended`.
    - The `opencode.jsonl` observation IDs come from the content-addressed identity. The payloads were written from the plan contract.
  - Context impact: shared intake interface (three new `execution` observations in the normalized conversation-trace envelope) and OpenCode plugin runtime behavior (in-flight compaction state, compaction request items in the compaction lifecycle envelope); affects `context/sce/opencode-execution-observations.md` (the compaction request mapping and its OC-E20 and OC-E27 evidence), `context/sce/opencode-agent-trace-plugin-runtime.md` (the in-flight compaction state and the combined envelope), likely `context/sce/agent-trace-export-readers.md` (the compaction rows in `opencode.jsonl`), and the corrected research reports.
  - Context synchronization: synced

- [x] T07: `Add the shared session usage snapshot observation` (status:done)
  - Task ID: T07
  - Scope: In — the `session_usage_reported { tokens: TokenCounters }` variant of `AgentObservationPayload` with UUIDv7 identity through `insert_agent_observation()`; its `to_remote()` projection with the existing counter bounds; one new row in `fixtures/shared_contract_v1/observations.jsonl` and its README; serde, insert, and projection tests. Out — any producer, deltas, totals, cost, Control Plane changes.
  - Dependencies: T01
  - Done when: the variant serializes as `{"type":"session_usage_reported","tokens":{…}}` with absent counters omitted and round-trips; an insert stores a row with the given harness; a counter that is not a non-negative safe integer is omitted on export, never replaced by `0`; existing Codex lifecycle tests and the `shared_contract_v1` test pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db::`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export::`.
  - Completed: 2026-12-22
  - Files changed: `cli/src/services/agent_trace_db/mod.rs`, `cli/src/services/agent_trace_db/remote_observation.rs`, `cli/src/services/agent_trace_db/agent_observation_tests.rs`, `cli/src/services/agent_trace_db/remote_observation/tests.rs`, `cli/src/services/hooks/claude_observation.rs`, `cli/src/services/hooks/codex/shared_contract_export_tests.rs`, `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/observations.jsonl`, `cli/src/services/agent_trace_export/fixtures/shared_contract_v1/README.md`, `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: `AgentObservationPayload` gains `SessionUsageReported { tokens: TokenCounters }`, which serializes as `{"type":"session_usage_reported","tokens":{…}}`:
    - `tokens` is required. Each counter in it is optional, absent counters are omitted, and a reported `0` stays `Some(0)`.
    - `insert_agent_observation()` stores it unchanged with a UUIDv7 `observation_id` per delivery. It needs no change, because only subagent facts with a `turn` are content-addressed.
    - `to_remote()` keeps the payload and clamps each counter through the new `TokenCounters::project_remote`. `RequestUsage::project_remote` now delegates to it, so request usage and session usage share one bound: a counter that is not a non-negative safe integer is omitted, never replaced by `0`, and never withholds the row.
    - The Claude model-state match in `claude_observation.rs` ignores the new variant.

    `shared_contract_v1/observations.jsonl` gains row 22: an `opencode` row with `sessionId` `oc_shared-contract` and the OC-E27 pre-step cumulative counters `{input_tokens: 92, output_tokens: 7, cache_read_tokens: 384, cache_write_tokens: 0, reasoning_tokens: 0}`, with no `total_tokens`. The legacy `claude_subagent_stop` row moves from 22 to 23. The README documents the `opencode` harness, the `oc_` session prefix, the payload fields, the cumulative-snapshot meaning, and the counter projection rule. The coverage test requires exactly one `session_usage_reported` row.
  - Verify outcomes:
    - `agent_trace_db::` passed: 65 passed, 0 failed, including 3 new tests: serde round-trip with absent and zero counters, a UUIDv7 row per delivery with harness `opencode`, and remote projection that keeps `2^53 − 1` and omits `2^53` and `u64::MAX` for each counter.
    - `agent_trace_export::` passed: 53 passed, 0 failed.
    - `hooks::` passed: 343 passed, 0 failed. This includes the `shared_contract_v1` fixture tests in `hooks::codex::shared_contract_export` (the Verify list names `agent_trace_export::`, but the test module lives under `hooks::`) and the existing Codex lifecycle tests.
    - `clippy --all-targets -- -D warnings` and `cargo fmt --check` passed.
    - A mutation spot-check that dropped the counter projection for the new variant made the projection test fail.
  - Deviations and assumptions:
    - The fixture row has one populated shape only, as the task specifies, instead of the populated and all-optional-absent pair the ten earlier shared types have.
    - The shared-contract test that checks the fixture lives in `hooks::codex::shared_contract_export`, not in `agent_trace_export::`. It was run through `hooks::`.
  - Context impact: shared contract (a new harness-neutral `session_usage_reported` observation variant, its UUIDv7 identity, and its remote projection; one new `shared_contract_v1` fixture row with harness `opencode`); affects `context/sce/agent-trace-shared-lifecycle-observations.md` and `context/sce/agent-trace-export-readers.md`.
  - Context synchronization: synced

- [x] T08: `Capture OpenCode session usage snapshots` (status:done)
  - Task ID: T08
  - Scope: In — plugin emission of a `lifecycle` item for every `session.usage.updated`; Rust mapping to `session_usage_reported` with native counters only; child-session rows carry the child `agent_id`; tests driven by OC-E20 and OC-E27; installed copy synchronized. Out — deltas, title or compaction attribution, cost, any change to request usage.
  - Dependencies: T04, T07
  - Done when: replaying OC-E20 and OC-E27 stores one `session_usage_reported` row per delivered `session.usage.updated` with counters equal to the native values, including the OC-E27 pre-step title snapshot (input 92, output 7) and the post-compaction snapshots (OC-E20 input 9 605, output 307; OC-E27 input 5 257, output 179); an absent counter stays absent; no request, turn, or link row is added; the source and installed plugin copies are identical.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Completed: 2026-12-22
  - Files changed: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, `.opencode/sce-plugins/sce-agent-trace/index.ts`, `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`, `config/lib/agent-trace-plugin/fixtures/opencode/OC-E20.jsonl`, `config/lib/agent-trace-plugin/fixtures/opencode/OC-E27.jsonl`, `config/lib/agent-trace-plugin/fixtures/opencode/README.md`, `cli/src/services/hooks/opencode_lifecycle.rs`, `cli/src/services/hooks/opencode_execution.rs`, `cli/src/services/hooks/conversation_trace.rs`, `context/plans/sce-210-opencode-turn-request-capture.md`
  - Result: The plugin handles every `session.usage.updated` bus event with a non-empty `sessionID` and a `tokens` object. It sends one synchronous envelope that holds one `lifecycle` item, `{observation: "session_usage_reported", tokens}`. The item carries the native `tokens` object unchanged and the child `agent_id` for a known child session. The native `cost` is not sent. The event has no `durable`, so the durable-seq guard does not apply, and each delivery is sent. The normalized `lifecycle` item accepts `session_usage_reported{tokens}`, still only for `tool_name: "opencode"`. It maps the item to `AgentObservationPayload::SessionUsageReported`, with the counter mapping that request usage already uses: `NativeTokens::into_counters` in `opencode_execution.rs` is now `pub(super)` and is reused. An absent counter stays absent, `0` stays `Some(0)`, and `total_tokens` stays absent. An item without a `tokens` object, with `tokens: null`, or with a negative counter is skipped as `payload_skipped lifecycle`. The plugin replay fixtures OC-E20 and OC-E27 gain their five plugin-copy `session.usage.updated` events each, in capture order, with `sessionID`, `cost`, and `tokens`.
  - Verify outcomes:
    - `hooks::conversation_trace` passed: 53 passed, 0 failed. This includes 5 new tests: the OC-E20 snapshots (including the post-compaction snapshot with input 9 605 and output 307); the OC-E27 snapshots (including the pre-step title snapshot with input 92 and output 7, and the post-compaction snapshot with input 5 257 and output 179); absent counters, zero counters, the child `agent_id`, and no stored cost; skipped items without `tokens`; and a redelivery that stores a second UUIDv7 row. The snapshot tests also check that no row other than `session_usage_reported` is stored.
    - `hooks::` passed: 348 passed, 0 failed.
    - `bun test agent-trace-plugin` passed: 82 passed, 0 failed, 7 of them new. Two of them are differential tests: replaying OC-E20 or OC-E27 with and without the usage events yields the same non-usage items. It was run as `nix run nixpkgs#bun -- test agent-trace-plugin` from `config/lib`, because the repository bash policy blocks a bare `bun`.
    - `diff` of the source and installed plugin copies showed no difference.
    - `clippy --all-targets -- -D warnings`, `cargo fmt --check`, `biome check agent-trace-plugin`, and `nix run .#pkl-check-generated` (181 files) passed. `tsc --noEmit` reported no errors in `agent-trace-plugin`.
    - A mutation spot-check that dropped the child `agent_id` from the usage item made a test fail.
  - Deviations and assumptions:
    - The OC-E20 and OC-E27 lifecycle tests from T04 now exclude usage items from their enumerations, because the replay fixtures now contain usage events.
    - A usage event without a `tokens` object sends nothing and stores nothing. The shared variant requires `tokens`, and the plan forbids zeros for absent counters.
    - The plugin forwards the native `tokens` object as delivered. Rust selects the known counters.
  - Context impact: shared intake interface (a new `session_usage_reported` observation in the normalized conversation-trace `lifecycle` item) and OpenCode plugin runtime behavior (a new `session.usage.updated` capture source with no durable guard). Affects `context/sce/opencode-execution-observations.md` (session-level consumption evidence for title generation, and that SCE stores no delta or cost), `context/sce/opencode-agent-trace-plugin-runtime.md` (the usage capture source), and likely `context/sce/agent-trace-shared-lifecycle-observations.md` (the OpenCode producer of `session_usage_reported`).
  - Context synchronization: synced

## Open questions

- The background-continuation turn rule (`session.experimental.idle`), the child-to-parent turn link, and the absence of a `session.prompt` on the continuation rest on one OC-E18 run of OpenCode 2.5.1, and the hook is named `experimental`. Durable seq 26 of that run was removed by sanitization and may be a native `session.inbox.*` record with a stronger anchor. AC11 includes a background-subagent prompt to confirm the rule live; if the live run contradicts it, T03 must fall back to ending the turn at each `execution.succeeded`.
- Native `cost` (per step, per compaction, and per session) is not stored, because it was always 0 in the evidence and the request excludes pricing. Should SCE-213 rather receive the raw native value through these rows? Storing it later needs one more optional field.

## Validation Report

**Status:** failed  
**Date:** 2026-12-22

### Commands run

- `nix flake check` -> exit 0 (all checks passed on x86_64-linux; other systems omitted)
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings` -> exit 0 (no warnings)
- `nix run .#pkl-check-generated` -> exit 0 (181 files, generated outputs current)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db::` -> exit 0 (65 passed, 0 failed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::` -> exit 0 (348 passed, 0 failed)
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export::` -> exit 0 (53 passed, 0 failed)
- `nix run nixpkgs#bun -- test agent-trace-plugin` (from `config/lib`) -> exit 0 (82 passed, 0 failed; run through `nix run` because the repository bash policy blocks bare `bun`)
- `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts` -> exit 0 (no output)
- AC11 OC-E37 live recipe -> not run (no model access in an isolated scratch `HOME`)

### Success-criteria verification

- [x] AC1: OpenCode turn/request keys, harness tag, empty-id rejection, replay without new rows, Codex identity unchanged -> `agent_trace_db::` 65 passed, including `opencode_execution_keys_serialize_with_the_opencode_harness_tag_and_native_ids`, `opencode_execution_observations_store_opencode_harness_rows_and_reject_empty_native_ids`, `execution_observations_are_content_addressed_and_replay_without_new_rows`
- [x] AC2: one turn pair, one request pair and link per step -> plugin `OC-E29: one turn with two steps` tests and Rust `step_message_with_request_start_and_link_stores_the_message_and_both_rows` passed
- [x] AC3: `request_ended` native metadata, outcomes, unreported usage for null tokens -> `step_terminal_events_map_to_outcome_error_and_usage`, plugin `OC-E21: interrupted steps` and `a step end keeps native null tokens and a non-aborted failure` passed
- [x] AC4: OC-E18 root turn spans both executions, child links, child `agent_id` -> plugin OC-E18 replay test and Rust `child_step_stores_the_child_agent_and_links_to_the_parent_turn` passed
- [x] AC5: replay, stale seq, steering, compaction, missing terminal events -> plugin "steering, replay, and missing terminal events" suite, `a sequence cut before execution.succeeded stores no turn end`, compaction-execution tests, and Rust `replayed_envelope_adds_no_execution_row` passed
- [x] AC6: lifecycle facts from native evidence; title generation stores nothing -> plugin lifecycle tests (OC-E18, OC-E20, OC-E23, OC-E27, OC-E28, title step) and Rust lifecycle tests passed
- [x] AC7: one `session_usage_reported` per `session.usage.updated` with native cumulative counters -> `oc_e20_usage_snapshots_…`, `oc_e27_usage_snapshots_…`, plugin usage-snapshot tests, and `agent_trace_db::` variant tests passed
- [x] AC8: SCE-207 conversation capture unchanged; execution insert failure keeps conversation rows -> existing `agent-trace-runtime.test.ts` and `conversation_trace` tests passed; `rejected_execution_batch_keeps_the_conversation_rows` passed
- [x] AC9: source and installed plugin identical; generated outputs current -> `diff` printed nothing; `pkl-check-generated` passed
- [x] AC10: export reader projects OpenCode execution rows and `session_usage_reported` -> `agent_trace_export::` passed; `opencode.jsonl` contains a `compaction_input` request; `shared_contract_v1` row 22 is `session_usage_reported` (fixture test under `hooks::codex::shared_contract_export` passed)
- [ ] AC11: real OpenCode run persists facts end to end in standalone and serve lanes -> not run: no provider key exists in the environment, and the only model credentials are in the user's `~/.local/share/opencode/auth.json`, which the recipe's isolation from user state excludes; installed OpenCode is v2.4.5, not the 2.5.1 the evidence rests on
- [x] AC12: manual compaction stores exactly one compaction request with native counters -> `native_compactions_map_to_one_compaction_request_with_native_model_and_usage`, `compaction_envelopes_store_the_lifecycle_fact_and_the_request`, plugin OC-E20/OC-E27 compaction replay and unpaired-end tests passed
- [x] AC13: research no longer states that OpenCode compaction has no per-request usage -> inspected `context/reports/harness-capabilities/fixtures/opencode/OC-E36/README.md` (manual compaction names `compaction.ended.tokens` from OC-E20 and OC-E27) and `execution-contract-validation.md` §1 (line 74), §4 E36, §8 (line 343, title generation "session-level delta only"), C10 (line 364)

### Failed checks and follow-ups

- AC11: live end-to-end OpenCode run not performed; evidence: no model access in an isolated scratch `HOME`, installed OpenCode v2.4.5; required: run the OC-E37 recipe in an environment with isolated model access (for example a scratch-only provider key) and OpenCode 2.5.1, or have the user accept recording AC11 as "not run" and amend the criterion. The open question on the OC-E18 background-continuation rule stays unconfirmed live until then.

### Residual risks

- The background-continuation turn rule rests on one OC-E18 run of OpenCode 2.5.1 and an `experimental` hook; it is unconfirmed live.
- Automatic compaction was not reproduced; its mapping is assumed to match manual compaction.

### Retry

After repairs, rerun:

`/validate context/plans/sce-210-opencode-turn-request-capture.md`
