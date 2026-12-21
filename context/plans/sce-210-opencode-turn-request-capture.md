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

- [ ] AC1: `TurnKey::OpenCode` and `RequestKey::OpenCode` (with `source` `assistant_message` or `compaction_input`) serialize with `harness: "opencode"` and native identifiers only, round-trip through serde, store `exec-<sha256>` rows with `harness = opencode`, reject an empty native identifier before any write, and store no new row when the same facts are replayed. Codex execution rows keep their serialized bytes and observation IDs.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db::` passes, including the new OpenCode key tests and the unchanged Codex identity tests.
- [ ] AC2: One normal OpenCode turn with several steps produces exactly one `turn_started`, one `turn_ended{completed}`, one `request_started` and one `request_ended` per step, and one `request_turn_linked` per step that names the turn's first user `messageID`. Tool calls, text, reasoning, usage snapshots, and lifecycle facts add no request.
  - Validate: the plugin replay test built from OC-E29 and the Rust intake test for the same envelopes pass under `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'` and `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::`.
- [ ] AC3: `request_ended` preserves native metadata: `kind: "step"`, `model_id` as `providerID/id`, native `started_at_ms`, raw token counters with their native meaning, and outcome `completed`, `failed`, or `cancelled`. A step with `tokens: null` or no `tokens` stores `usage.state = unreported`, never zeros.
  - Validate: Rust mapping tests for `step.ended`, an OC-E21 `step.failed{aborted}`, a non-aborted `step.failed`, `finish: "error"`, and `tokens: null` pass under `hooks::`.
- [ ] AC4: The OC-E18 background-subagent sequence produces one root turn that spans both parent executions: one `turn_started`, one `turn_ended{completed}` after the continuation execution, and links from every parent step and every child step to that turn. The child session writes no turn facts, and its rows carry row `agent_id = <child ses>`.
  - Validate: the plugin OC-E18 replay test asserts these counts and links; a Rust test stores a child request linked to a parent `TurnKey` with a different `session_id`.
- [ ] AC5: Redelivered or stale events (durable `seq` at or below the session's high-water mark) change no correlation state and write no new execution row. A prompt delivered while an execution runs starts no turn. A compaction execution consumes no pending prompt and starts no turn. A turn or step without a terminal event stores no `turn_ended` or `request_ended`. An open turn replaced by a new prompt gets no synthetic end.
  - Validate: plugin tests for replayed and out-of-order `execution.*` and `step.*` events, a mid-execution prompt, the OC-E20 and OC-E27 compaction executions, and a run truncated before `execution.succeeded` pass; a Rust test inserting the same envelope twice asserts an unchanged execution row count.
- [ ] AC6: Lifecycle facts follow native evidence: `subagent_started` on the parent session for a child `session.created`; `compaction_started` and `compaction_ended` for manual compaction, which add no request beside the compaction request of AC12; `model_changed` for `session.model.selected`; `permission_requested` for `permission.asked`; `permission_denied` only for a `reject` reply. Title generation stores no request, no turn, and no message.
  - Validate: plugin and Rust tests driven by OC-E18, OC-E20, OC-E23, OC-E27, OC-E28, and a title-agent step pass under the two targeted commands in AC2.
- [ ] AC7: Every `session.usage.updated` stores one `session_usage_reported` row with the native cumulative counters unchanged, including the OC-E27 pre-step title snapshot and the compaction snapshots (OC-E20 input 9 605, output 307; OC-E27 input 5 257, output 179). No row holds a delta, a total, a cost, or a zero for an absent counter.
  - Validate: a plugin test replaying OC-E20 and OC-E27 and a Rust mapping test assert the stored counters; `agent_trace_db::` tests cover the new variant's serialization and projection.
- [ ] AC8: SCE-207 conversation capture is unchanged: the same `messages` and `parts` text rows, text and reasoning replay deduplication, the 4 096-entry identity cache, the 2 000 ms synchronous timeout, and the failure warnings. An observation insert failure logs a warning and does not drop the conversation rows of the same envelope. Part rows gain only `tool_call_id`, `agent_id`, and `agent_type` values where native evidence exists.
  - Validate: the existing `agent-trace-runtime.test.ts` and `conversation_trace` tests pass with unchanged assertions; a new Rust test forces an execution insert rejection and asserts that the message and part rows of the same envelope are stored.
- [ ] AC9: The source plugin and the repository-local installed plugin are byte-identical, and generated outputs are current.
  - Validate: `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts` prints nothing; `nix run .#pkl-check-generated` passes.
- [ ] AC10: The export reader projects OpenCode execution rows and the new shared observation fields to the SCE-proposed contracts.
  - Validate: the `execution_observation_export` tests compare export output with `fixtures/execution_observations/opencode.jsonl`, including a compaction request row, and the `shared_contract_v1` fixture test covers `session_usage_reported`; both pass under `agent_trace_export::`.
- [ ] AC11: A real OpenCode run persists the facts end to end in bounded standalone and serve lanes, isolated from user state and from any Control Plane.
  - Validate: follow the OC-E37 recipe. Set `HOME` and `XDG_*` under a scratch root and confirm with `opencode debug paths`. Build the lab with `context/reports/harness-capabilities/tooling/make-lab-repo.sh`, write `.sce/config.json` `{"auth":{"mode":"disabled"},"agent_trace":{"auto_sync":false}}`, then run `sce setup --opencode --hooks --non-interactive` with a scratch `XDG_STATE_HOME`. Do not use the user's `opencode serve --service` and do not run `sce sync`. Standalone lane: three `opencode run --standalone --format json -m <model>` runs, stdin `/dev/null`, 150 s timeout each, stop at the first rate-limit error; prompts: a two-step tool turn, a background-subagent turn, and a turn followed by `/compact` through the API or TUI. Serve lane: one private `opencode serve --hostname 127.0.0.1` with a random port and a random `OPENCODE_SERVER_PASSWORD`, three `run --server` clients, 30 s settle, then SIGTERM. Compare `agent_observations` with the observe-only `opencode-durability-probe.ts` records: one turn pair per user turn, one request pair per non-title step, one compaction request pair per `compaction.started`/`compaction.ended` pair with the delivered `tokens`, links as in AC2 and AC4, one usage snapshot per delivered `session.usage.updated`. Delete the scratch roots afterwards. Record "not run" with the reason when no model access exists.
- [ ] AC12: A manual compaction stores exactly one compaction request: `request_started` and `request_ended` with `kind: "compaction"`, `RequestKey::OpenCode{source: compaction_input, native_id: inputID}`, `model_id` from `compaction.ended`, `outcome: completed`, and `usage.state = final` with the native counters (OC-E20: input 5 017, output 200, reasoning 0, cache read 768, cache write 0; OC-E27: input 672, output 118, reasoning 0, cache read 5 120, cache write 0). It has no link when no turn is active. A `compaction.ended` without a seen `compaction.started` stores no request fact. No compaction counter is derived from `session.usage.updated`.
  - Validate: a plugin test replaying OC-E20 and OC-E27 and a Rust mapping test assert these rows under the two targeted commands in AC2.
- [ ] AC13: The recorded research no longer states that OpenCode compaction has no per-request usage.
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

- [ ] T02: `Persist OpenCode execution items from the conversation-trace intake` (status:todo)
  - Task ID: T02
  - Scope: In — a new `execution` item type in the normalized `sce hooks conversation-trace` envelope, accepted only for `tool_name: "opencode"`; typed parsing of native turn, step, and link fields, including a link whose turn session differs from the request session; the field mapping in this plan (kind, model, outcome, error, usage, `started_at_ms`, child `agent_id`); one `insert_execution_observations()` call per envelope on the existing DB handle; a logged, fail-open insert failure that keeps the envelope's message and part rows; `fixtures/execution_observations/opencode.jsonl` and its export test. Out — plugin changes, lifecycle and usage items, part metadata, Pi.
  - Dependencies: T01
  - Done when: Rust tests show that an envelope with a step message plus `request_started` and a link stores the message row and both execution rows; `step.ended`, `step.failed{aborted}`, other `step.failed`, `finish: "error"`, and `tokens: null` map to the outcomes and usage states in this plan; a reported `0` stays `Some(0)` and absent counters stay absent; a child-session item stores the child `agent_id` and a link to a parent-session `TurnKey`; the same envelope twice adds no execution row; a rejected execution batch still stores the conversation rows; a `pi` envelope with an `execution` item stores no execution row; existing conversation-trace tests pass unchanged; the export of the stored rows equals `opencode.jsonl`.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export::`.
  - Context synchronization: pending

- [ ] T03: `Correlate OpenCode turns and steps in the agent-trace plugin` (status:todo)
  - Task ID: T03
  - Scope: In — plugin handling of `session.prompt`, the `session.compaction` and `session.experimental.idle` hooks, the `subagent` tool `execute.after`, `session.created{parentID}` (child tracking only), `session.execution.started/succeeded/interrupted`, and `session.step.started/ended/failed` per the correlation table; the per-session `durable.seq` high-water guard; bounded FIFO maps for per-session state, child-to-parent turns, and in-flight requests; execution items sent in the same synchronous envelope as the step message, or alone for execution and step-end events; title-agent steps ignored; sanitized OC-E18, OC-E20, OC-E21, OC-E27, and OC-E29 event sequences as test fixtures; the installed copy synchronized. Out — lifecycle items, usage snapshots, part metadata, recovery from `opencode.db`, any change to text and reasoning deduplication or the failure warnings.
  - Dependencies: T02
  - Done when: replaying OC-E29 yields one turn, one link per step, and matching request start and end items; OC-E18 yields one root turn across both parent executions, ended once after the continuation, with every parent and child step linked to it and no child turn items; OC-E21 yields a cancelled `request_ended` and `turn_ended{interrupted}`; OC-E20 and OC-E27 compaction executions yield no turn and no step request and leave a pending prompt untouched; a prompt injected during a running execution yields no new turn; a redelivered or lower-`seq` `execution.*` or `step.*` event changes no state and emits nothing; a sequence cut before `execution.succeeded` produces no turn end; each map stays at or below 4 096 entries; the step-started path still spawns exactly one synchronous `sce` child; all existing plugin tests pass; the source and installed copies are identical.
  - Verify: `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`; `nix run .#pkl-check-generated`.
  - Context synchronization: pending

- [ ] T04: `Map OpenCode lifecycle events to the shared lifecycle observations` (status:todo)
  - Task ID: T04
  - Scope: In — `lifecycle` items in the OpenCode envelope for `session.created{parentID}`, `session.compaction.started`, `session.compaction.ended`, `session.model.selected`, `permission.asked`, and `permission.replied{reject}`; a bounded map from permission `id` to its asked event; Rust mapping to `subagent_started`, `compaction_started`, `compaction_ended`, `model_changed`, `permission_requested`, and `permission_denied` through `insert_agent_observation()` with `harness = opencode`; the durable-seq guard for events that carry `durable`; plugin emission and tests driven by OC-E18, OC-E20, OC-E23, OC-E27, and OC-E28; installed copy synchronized. Out — `subagent_ended`, `session_started`, `session_ended`, `working_directory_changed`, compaction `turn` links, the compaction request (T06).
  - Dependencies: T03
  - Done when: a compaction run stores one `compaction_started{trigger: "manual"}` and one `compaction_ended{trigger: "manual"}` with no `turn`, the lifecycle facts add no request, and compaction `text` is never stored; a child `session.created` stores one `subagent_started` with `agent_type`, row `session_id = oc_<parent>`, and row `agent_id = <child ses>`; a `session.created` without `parentID` stores nothing; a blank child id is rejected by `SubagentIdentityError` and logged; `session.model.selected` stores `model_changed` with `providerID/id` values and no `source`; `permission.asked` stores `permission_requested{tool_name: action, tool_call_id}`; a `reject` reply stores `permission_denied` with the asked event's fields, and a `once` reply or an unmatched `requestID` stores nothing.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Context synchronization: pending

- [ ] T05: `Fill OpenCode part tool-call and agent metadata` (status:todo)
  - Task ID: T05
  - Scope: In — optional `tool_call_id`, `agent_id`, and `agent_type` fields on normalized `message.part` items parsed into the existing `parts` columns; the plugin sets `tool_call_id` from the tool hook `id` on `question` and `patch` parts, and sets `agent_id` and `agent_type` on parts of a child session known from the T03 child map; installed copy synchronized. Out — part text, message rows, Pi producer changes, parent tool-call columns.
  - Dependencies: T03
  - Done when: a `question` or `patch` part stores the native tool-call id; a text or reasoning part of a known child session stores the child id and agent type; a root-session part and the child prompt part (delivered before the child is known) store `NULL` metadata; a part item without the new fields parses as before; a Pi envelope without the fields stores unchanged rows; existing conversation-trace and plugin tests pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Context synchronization: pending

- [ ] T06: `Capture OpenCode compaction as a request with native usage` (status:todo)
  - Task ID: T06
  - Scope: In — plugin state for one in-flight compaction per session; execution items for `session.compaction.started` (`request_started{kind: "compaction"}`, source `compaction_input`, `native_id` = `inputID`) and `session.compaction.ended` (`request_ended` with `model_id`, `outcome: completed`, native `tokens`), plus `request_turn_linked` when a turn is active; Rust mapping of the compaction item fields; the durable-seq guard; tests driven by the raw OC-E20 and OC-E27 payloads; a compaction row in `fixtures/execution_observations/opencode.jsonl`; the research corrections listed under Context sync; installed copy synchronized. Out — compaction lifecycle facts (T04), usage snapshots (T07, T08), cost, automatic compaction.
  - Dependencies: T04
  - Done when: OC-E20 stores one compaction `request_started` and one `request_ended` with `model_id` `opencode/big-pickle` and `usage.state = final` `{input_tokens: 5017, output_tokens: 200, reasoning_tokens: 0, cache_read_tokens: 768, cache_write_tokens: 0}`; OC-E27 stores the same shape with `{672, 118, 0, 5120, 0}` and model `opencode/deepseek-v4.1-flash-free`; neither has a link, because no turn is active; a `compaction.ended` without a seen `compaction.started` stores no request fact; an interrupted compaction stores no `request_ended`; `tokens: null` stores `unreported`; a replayed `compaction.*` event adds no row; no step request, turn fact, or derived counter is added; the export equals the updated `opencode.jsonl`; the source and installed plugin copies are identical.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export::`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Context synchronization: pending

- [ ] T07: `Add the shared session usage snapshot observation` (status:todo)
  - Task ID: T07
  - Scope: In — the `session_usage_reported { tokens: TokenCounters }` variant of `AgentObservationPayload` with UUIDv7 identity through `insert_agent_observation()`; its `to_remote()` projection with the existing counter bounds; one new row in `fixtures/shared_contract_v1/observations.jsonl` and its README; serde, insert, and projection tests. Out — any producer, deltas, totals, cost, Control Plane changes.
  - Dependencies: T01
  - Done when: the variant serializes as `{"type":"session_usage_reported","tokens":{…}}` with absent counters omitted and round-trips; an insert stores a row with the given harness; a counter that is not a non-negative safe integer is omitted on export, never replaced by `0`; existing Codex lifecycle tests and the `shared_contract_v1` test pass.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_db::`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml agent_trace_export::`.
  - Context synchronization: pending

- [ ] T08: `Capture OpenCode session usage snapshots` (status:todo)
  - Task ID: T08
  - Scope: In — plugin emission of a `lifecycle` item for every `session.usage.updated`; Rust mapping to `session_usage_reported` with native counters only; child-session rows carry the child `agent_id`; tests driven by OC-E20 and OC-E27; installed copy synchronized. Out — deltas, title or compaction attribution, cost, any change to request usage.
  - Dependencies: T04, T07
  - Done when: replaying OC-E20 and OC-E27 stores one `session_usage_reported` row per delivered `session.usage.updated` with counters equal to the native values, including the OC-E27 pre-step title snapshot (input 92, output 7) and the post-compaction snapshots (OC-E20 input 9 605, output 307; OC-E27 input 5 257, output 179); an absent counter stays absent; no request, turn, or link row is added; the source and installed plugin copies are identical.
  - Verify: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml hooks::conversation_trace`; `nix develop -c sh -c 'cd config/lib && bun test agent-trace-plugin'`; `diff config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts .opencode/sce-plugins/sce-agent-trace/index.ts`.
  - Context synchronization: pending

## Open questions

- The background-continuation turn rule (`session.experimental.idle`), the child-to-parent turn link, and the absence of a `session.prompt` on the continuation rest on one OC-E18 run of OpenCode 2.5.1, and the hook is named `experimental`. Durable seq 26 of that run was removed by sanitization and may be a native `session.inbox.*` record with a stronger anchor. AC11 includes a background-subagent prompt to confirm the rule live; if the live run contradicts it, T03 must fall back to ending the turn at each `execution.succeeded`.
- Native `cost` (per step, per compaction, and per session) is not stored, because it was always 0 in the evidence and the request excludes pricing. Should SCE-213 rather receive the raw native value through these rows? Storing it later needs one more optional field.
