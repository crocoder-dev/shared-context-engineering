# Execution contract validation: turns and requests

Research only. No production behavior depends on it.

This report tests whether a harness-independent Turn and Request model can carry
the middle terms of

```
Total AI spend = Users × Sessions/User × Turns/Session × Requests/Turn × Tokens/Request × Cost/Token
```

for Claude Code, Codex, OpenCode and Pi. It evaluates the proposed
`AgentObservationPayload` extension (`TurnStarted`, `TurnEnded`, `RequestObserved`,
`RequestTimingObserved`, `RequestTurnLinked`) and its accounting invariants against
runtime evidence.

## 1. Executive summary

- **Requests/Turn is measurable in all four harnesses, but only if the contract
  accepts four different native turn anchors and some missing links.** No
  harness emits one id on the turn start, on every request and on the turn end.
  Codex comes closest (`turn_id` on prompt, request and Stop hooks). Claude links
  through the transcript, OpenCode through event order, and Pi through the
  session-entry parent chain.
- **"Turn" is not one thing.** Every harness folds some later inputs into a
  running turn: Claude absorbs a mid-turn prompt (same `prompt_id`, fired
  twice), and Pi folds steering and follow-up inputs into one
  `agent_start … agent_settled`. Pi can also run two `agent_start … agent_end`
  cycles before settling, and OpenCode can deliver a prompt with
  `delivery: steer`. A contract that equates user input with turn would
  double-count turns or orphan requests. Inputs and turns must be separate facts.
- **Request identity is per harness and is not always an attempt.** Codex
  `request_id` survives retries (`attempt_number` 1 → 3, verified). The provider
  `response_id` exists only for completed attempts. Claude `message.id` is the
  completed response, and `api-request.id` is the request. OpenCode has one
  assistant `msg_` per step. Pi has one assistant entry per step, and
  `responseId` is `null` on aborted requests. A single `request_id` field cannot
  hold the same meaning across harnesses.
- **The accounting invariants do not hold as stated.**
  - "Sum of request usage = turn/session usage" fails: Codex exec
    `turn.completed.usage` is thread-cumulative (it contradicts
    [CX-E29](fixtures/codex/CX-E29/)) and excludes compaction.
  - OpenCode session totals include title requests that have no request
    record. A manual compaction has no step record, but `compaction.ended`
    carries its own `tokens` (OC-E20, OC-E27).
  - Pi session stats and Claude cumulative cost include history copied by a
    fork.
  - "Each request has final usage" fails for interrupted requests: Claude
    persists a provisional snapshot, and a fork rewrites it to zeros.
- **Claude's content-addressed usage snapshots are not preserved under forks of
  interrupted messages.** SCE stored two `claude_model_usage` rows for one
  `message_id`, one with output 2 and one with output 0
  ([CL-E36](fixtures/claude/CL-E36/)). Completed messages deduplicated
  correctly. Claude **compaction requests are not captured at all**: they exist
  only in `subagents/model-calls/*.record`, which SCE does not read.
- **OpenCode durability at exit** ([OC-E33](fixtures/opencode/OC-E33/)).
  Synchronous persistence per record (`execFileSync`) kept every delivered
  record in every run across 20 normal completions, 20 group SIGINTs, 20
  SIGKILLs of the plugin host, 5 SIGKILLs of the CLI only and 20 server runs.
  A synchronous `process.on("exit")` flush also survived completion and
  SIGINT, but lost everything when the host was killed, and in server mode it
  wrote nothing until the server stopped. Async children, timers and shutdown
  handlers lost records at standalone exit. In server mode, the current SCE
  pattern lost nothing, and SCE kept the final text in 20/20 runs. Standalone,
  SCE lost the final text in 13 of 20 runs (6 of 9 in round 1). A host kill
  leaves even `opencode.db` without the turn's outcome or the in-flight usage.
  The Zen free tier ran out after round 1; round 2 used the user's OpenCode Go
  subscription.
- **Recommended contract** (§10): keep harness-native identities in a typed
  `RequestKey` enum, not a normalized string. Record attempts and
  provisional/final usage explicitly. Record turn start and turn end as
  optional, separately keyed facts. Make the request-to-turn link a separate,
  rescan-stable fact with an explicit `unattributed` outcome. Record
  session-level-only consumption (OpenCode titles) as its own fact,
  never spread over requests. Treat missing counters as unknown, not zero.
  Mark fork-copied records instead of counting them.

## 2. Versions and environment

| Component | Version | Notes |
|---|---|---|
| Claude Code | 2.1.346 | `claude-haiku-5-5`, claude.ai login, headless stream-json |
| Codex | codex-cli 0.177.4 | `gpt-6-luna`, ChatGPT auth, `codex exec --json` |
| OpenCode | v2.5.1 (`@opencode/cli`) | `opencode/deepseek-v4.1-flash-free` (Zen free tier), then `opencode-go/deepseek-v4.1-flash` (OpenCode Go); `opencode run --standalone --format json` and a private `opencode serve` |
| Pi | 1.10.0 (`@earendil-works/pi-coding-agent`) | `openai-codex/gpt-5.6-luna`, thinking `low`, RPC and JSON modes |
| SCE | 0.4.0-pre-alpha-v19 | installed binary; code read at `7bdb445a` |
| Platform | Linux 6.18.37 (NixOS) | Node 24.16.0, Bun for OpenCode plugins |

Experiments ran on 2026-12-15.

Each harness ran with scratch configuration roots:
- `CLAUDE_CONFIG_DIR` was not changed. Claude used project-only setting
  sources, an empty MCP config, and a lab directory under the session
  scratchpad.
- `CODEX_HOME`, Pi `PI_CODING_AGENT_DIR`, and the OpenCode `HOME` and `XDG_*`
  roots each pointed to a scratch directory.

Credentials were copied into scratch roots only where the harness needs them
(Codex `auth.json`, Pi `auth.json` / `models-store.json`, and the active
OpenCode Go API-key row of the `credential` table in `opencode.db`). Their
sha256 hashes were recorded before the runs and matched the originals
afterwards. The copies were deleted, and the scratch databases were vacuumed.
OpenCode round 1 used the credential-free Zen tier.

SCE ran only in the Claude and OpenCode SCE labs, with a scratch `XDG_STATE_HOME`
and lab config `auth.mode: disabled`, `agent_trace.auto_sync: false`. Nothing was
sent to a Control Plane.

Global state touched:
- Claude wrote its session transcripts under
  `~/.claude/projects/<encoded lab path>/`. They were deleted after the
  fixtures were cut.
- Nothing else outside the scratch roots was written.

## 3. Methodology

The repository methodology applies
([experiment-methodology.md](experiment-methodology.md)): real harness runs, an
isolated lab repository from [`tooling/make-lab-repo.sh`](tooling/make-lab-repo.sh),
observe-only capture, sanitized fixtures, the five native classifications and
the separate SCE classifications. Additions for this round:

| Tool | Purpose |
|---|---|
| [`tooling/claude-stream-driver.mjs`](tooling/claude-stream-driver.mjs) | Keeps one `claude -p` stream-json process alive across prompts, sends SDK `interrupt` control requests and waits for background turns |
| [`tooling/claude-request-attribution.py`](tooling/claude-request-attribution.py) | Structural request-to-prompt attribution over a session's transcripts, with a prefix-rescan check; no timestamp heuristics |
| [`tooling/pi-capture.ts`](tooling/pi-capture.ts) | Existing capture extension, plus `PI_CAP_CONTINUE_ONCE` to request one `agent_before_settle` continuation |
| [`tooling/opencode-durability-probe.ts`](tooling/opencode-durability-probe.ts) | Research plugin that records every delivered bus event and persists it with one of seven strategies |
| [`tooling/opencode-durability-compare.py`](tooling/opencode-durability-compare.py) | Compares probe records, the native `opencode.db` and the SCE Agent Trace DB per run, standalone or per client of a shared server |
| [`tooling/opencode-signal-run.sh`](tooling/opencode-signal-run.sh) | One standalone turn signalled during a 20 s tool call: SIGINT to the group, SIGKILL to the plugin host, or SIGKILL to the CLI only |

Rules applied:
- Every request count comes from a per-request record that a harness emitted.
  None was derived from differences between cumulative counters.
- Codex retries were provoked only through documented provider settings on
  the real endpoint (a short `stream_idle_timeout_ms` with `request_max_retries`
  0 and `stream_max_retries` 2). Rate limits were not exhausted deliberately.
- Codex automatic compaction was provoked through the supported
  `model_auto_compact_token_limit` on an existing ~14k-token thread, not by
  filling the context.

Bounds:
- 120 s per headless process.
- Short prompts.
- No more than three Codex retry configurations.

Approximate consumption (all low-cost models):

| Harness | Consumption |
|---|---|
| Claude | 34 distinct API messages plus 2 compaction calls (input 70, cache read 535k, cache write 110k, output 2.3k tokens) |
| Codex | 27 attempts, 17 completed (input 238k, of which 200k cached; output 813) |
| Pi | 21 requests (input 7.5k, cache read 21.7k, output 275) |
| OpenCode | 41 successful processes on the free tier, plus 45 rejected with HTTP 429; then 294 sessions on OpenCode Go (`deepseek-v4.1-flash`; 275 measured runs plus setup checks): input 695k, cache read 1.35M, output 15k, reasoning 7.4k tokens; reported cost 0 (subscription) |

## 4. Findings

### E31: Claude request-to-turn correlation ([CL-E31](fixtures/claude/CL-E31/))

| Scenario | Result | Class |
|---|---|---|
| 1 single text reply | 1 message → prompt record | Verified |
| 2 sequential tool calls | each `msg_` (2–3 per turn) → same prompt via `parentUuid` chain | Verified |
| 3 repeated identical prompt | distinct `promptId`, distinct messages; never confused | Verified |
| 4 parallel tool calls | one `msg_`, two records (`apiBlockIndex` 0/1), identical usage | Verified |
| 5 subagent | records in `subagents/agent-<id>.jsonl` carry the parent's `promptId`, `agentId`; `meta.json` has `toolUseId` | Verified |
| 6 background task | subagent requests → spawning prompt; the completion arrives as a new turn (`turnOrigin: task_notification`) | Verified |
| 7 interrupt during tool | the request had completed; attributed; `Interrupt{stop}`, no `Stop`, `result error_during_execution` | Verified |
| 7b interrupt mid-stream | no transcript message in one run (H), a provisional message in another (S1) | Conditional |
| 8 resume | same session file; new prompts attribute normally | Verified |
| 9 fork | copied user records get a **rewritten `promptId`**; `turnPromptId`, `uuid`, `requestSessionId` preserved; `api-request` records not copied | Verified |
| 10 compaction | the compaction request has no assistant record; only `model_call` attachments with `came{requestId, usage}` | Verified |
| queued input | `UserPromptSubmit` fires twice with the same `prompt_id`; `queue-operation{absorbed_mid_turn}` | Verified |
| rescan stability | attribution of every prefix cut at a prompt record = full-file result (0 mismatches) | Verified (7 sessions) |

The rule that works:
- Walk `parentUuid` from the assistant record to the nearest `user` record that
  has `turnPromptId`. That record is the turn anchor (`promptId` =
  `turnPromptId` = hook `prompt_id`).
- For sidechain subagent records, use the sidechain root's `promptId`.

The rule that fails:
- "Nearest `promptId`" misattributed all 8 copied messages in the fork.

Remaining gaps:
- A fork that starts at a `compact_boundary` cuts the chain: the preserved
  interrupted message is unattributable inside the fork (S2).
- Hooks never carry `msg_` ids or usage, so request facts come from the
  transcript only.

### E32: Pi stable turn identity ([PI-E32](fixtures/pi/PI-E32/))

| Scenario | Result | Class |
|---|---|---|
| 1 one prompt, one response | `input` → `agent_start` → `turn_start(0)` → `turn_end` → `agent_end` → `agent_before_settle` → `agent_settled` | Verified |
| 2 tool use | `turnIndex` increments per request inside one `agent_start` | Verified |
| 3 repeated identical prompt | distinct user entries; no native id on `input` | Verified |
| 4 steering | mid-run `input`, no new `agent_start`; becomes the next `turn_start` and its own user entry | Verified |
| 5 follow-up | runs as `turn_start(2)` inside the same `agent_start … agent_end` | Verified |
| 6 continuation | a second `agent_start … agent_end` (turnIndex reset), then one `agent_settled` | Verified |
| 7 abort | `stopReason: aborted`, `responseId: null`, zero usage; `agent_settled{aborted: true}`, no `agent_before_settle` | Verified |
| 8 SIGINT | no terminal event; session file ends at a dangling `toolUse` | Verified |
| 9 same-process resume | `session_before_switch` → `session_shutdown(resume)` → `session_start(resume)`, same id | Verified |
| 10 new-process resume | `session_start(startup)`, same id; the dangling call never gets a result | Verified |
| 11 fork | new session id; copied entries keep entry ids, `responseId`s and timestamps | Verified (contradicts the PI-E23 README) |

- The only stable, persisted turn anchor is the user (or `custom_message`)
  entry reached by walking `turn_end.messageEntryId`'s `parentId` chain.
- Its id is unknown at `input` / `agent_start` time: `getLeafId()` still points
  at the previous entry.
- The extension-visible execution unit is `input → agent_settled`, which may
  contain several user entries (steering, follow-up) and several
  `agent_start`s (continuation).

### E33: OpenCode observation durability ([OC-E33](fixtures/opencode/OC-E33/))

Round 1 (free tier, 3 feasibility runs per candidate):

| Candidate | Result | Verdict |
|---|---|---|
| async child awaited in the event loop (current SCE pattern) | 0/3 complete | Rejected for standalone: the loop stops consuming the subscription, so later events are **never delivered** |
| awaited timer | 0/3 | Rejected, same cause |
| awaited `experimental.idle` hook | hook is awaited | Usable as a barrier, but it runs before the step's final usage event |
| flush on idle | 0/3 | Rejected: misses `step.ended`, the final `usage.updated` and `execution.succeeded` |
| async work on `location.shutdown` | 0/3 | Rejected: never completes |

Round 2 (OpenCode Go). Each cell gives the runs with every delivered record persisted:

| Candidate | Normal (20) | SIGINT group (20) | SIGKILL host (20) | SIGKILL CLI (5) | Server (20) |
|---|---|---|---|---|---|
| `execFileSync` per record | 20/20 | 20/20 | 20/20 | 5/5 | 20/20 |
| buffer + sync exit flush | 20/20 | 20/20 | **0/20** | 5/5 | 20/20, written only at server stop |
| async child (current SCE pattern) | 0/3 (round 1) | – | – | – | 19/19 |
| SCE plugin: final text kept | 7/20 | n/a (interrupted before text) | n/a | n/a | 20/20 |
| native `opencode.db` outcome row | 20/20 | 20/20 `interrupted` | **0/20** | **0/5** | 20/20 |

What the runs show:
- `opencode run` hosts plugins in a child process. Killing only the CLI leaves
  that child to shut down cleanly: `location.shutdown`, exit code 0, nothing
  lost. But it never emits `execution.interrupted` and never writes an `idle`
  row, so the turn has no outcome anywhere.
- Killing the host leaves the in-flight assistant row without `finish`,
  `time.completed` or `tokens`.

Classification:
- Synchronous persistence per record survives completion, SIGINT, both kills
  and server mode: **Verified** for these 20-run sets, not a guarantee. A
  record in flight at a host kill can still be lost.
- Exit-flush: **Conditional**. It needs an orderly exit and delays persistence
  until the process ends.
- Recovery from `opencode.db`: complete for orderly exits. After a host kill it
  yields the turn but not its outcome or the in-flight usage.

### E34: Codex request identity and retries ([CX-E34](fixtures/codex/CX-E34/))

| Question | Result | Class |
|---|---|---|
| request id across retries | `request_id` unchanged, `attempt_number` 1 → 2 → 3 | Verified (failed attempts) |
| `(request_id, attempt_number)` unique | 27/27 | Verified |
| `response_id` per completed attempt, never shared | 17/17 distinct, each under one request id | Verified |
| failed or cancelled attempt usage | none (no `token_usage`, no `response_id`, no rollout record) | Verified |
| retry then success | not reproduced (1200 ms: no retry; 50 and 400 ms ×2: all attempts failed) | Unknown |
| subagent request → parent turn | hooks: child `turn_id` and `agent_id`, parent `session_id`; parent turn only in the child rollout `turn_attribution.parent_turn_id` | Verified |
| compaction request | `kind: foreground_compaction`, own ids and usage, same `turn_id` | Verified |
| turn end after exhausted retries | `SessionEnd`, `turn.failed`, `task_complete{error}`; **no `Stop`** | Verified |
| exec turn usage | thread-cumulative across turns, resumes and forks; excludes compaction | Verified (contradicts CX-E29) |

### E35: Token accounting

Detail: [CL-E35](fixtures/claude/CL-E35/), [CX-E35](fixtures/codex/CX-E35/),
[OC-E35](fixtures/opencode/OC-E35/), [PI-E35](fixtures/pi/PI-E35/). Matrix in §7.

Common shape across all four:
- Per-request counters are incremental and final only on completion.
- Cache reads are separate in three harnesses and included in input in Codex.
- Reasoning is a subset of output in three harnesses and separate in OpenCode.
- Every aggregate total the harnesses expose mixes in something the requests
  do not carry: prior turns, forked history, titles or compaction.

### E36: Auxiliary and compaction requests

Detail: [CL-E36](fixtures/claude/CL-E36/), [CX-E36](fixtures/codex/CX-E36/),
[OC-E36](fixtures/opencode/OC-E36/), [PI-E36](fixtures/pi/PI-E36/). Matrix in §8.

- Codex reports compaction as a request.
- Claude reports it only in a side file.
- OpenCode reports compaction with its own usage: `session.compaction.ended`
  carries `model` and `tokens` (OC-E20, OC-E27), and
  `session.compaction.started.inputID` identifies it. OpenCode reports titles
  only as cumulative session deltas.
- Pi reports compaction as an entry with usage but no request id.

## 5. Request identity matrix

"Request" here means one model sampling call (one provider request/response
pair), as the harness records it.

| | Claude | Codex | OpenCode | Pi |
|---|---|---|---|---|
| Request (logical) id | `api-request.id` = assistant `requestRef` (transcript) | `request_id` (hooks) | none separate from the step | none |
| Attempt | not observed; retries are invisible | `attempt_number` | not observed | not observed |
| Completed-response id | `message.id` (`msg_…`), also provider `requestId` | `response_id` (`resp_…`) | assistant `msg_` (`step.ended.assistantMessageID`) | `responseId` on the assistant entry; plus entry `id` |
| Id on interrupted/failed request | `api-request.id`; `msg_` only if a provisional record was written | `request_id` + attempt, no `response_id` | assistant `msg_` with `finish: error` | entry id; `responseId: null` |
| Where usage lives | transcript assistant record (final); stream-json provisional | `PostModelRequest.token_usage`, rollout `token_usage_record` | `step.ended.tokens`, DB assistant row | assistant entry / `turn_end.message.usage` |
| Survives fork | `msg_` copied (same id, `requestSessionId` = origin); `api-request` not copied | parent records not copied; cumulative counters inherited | not tested this round | entry ids, `responseId`s, timestamps copied |
| Dedup key that worked | `message.id` (+ snapshot hash) for completed messages | `(request_id, attempt_number)`; `response_id` | assistant `msg_` | `responseId` when non-null, else entry id |
| Class | Verified (transcript), Unavailable (hooks) | Verified | Verified | Verified |

## 6. Turn lifecycle and attribution matrix

| | Claude | Codex | OpenCode | Pi |
|---|---|---|---|---|
| Native turn anchor | `turnPromptId` prompt record = hook `prompt_id` | `turn_id` | user `msg_` from `session.prompt.messageID`; executions have no id | none at start; the user entry id is known after the first `turn_end` |
| Start event | `UserPromptSubmit` (twice for absorbed input; none for `/compact`) | `UserPromptSubmit{turn_id}` | `session.prompt`, `session.execution.started{sessionID}` | `input` (no id), `agent_start` |
| End event | `Stop`; none on interrupt | `Stop{turn_id}`; none on failed turn | `execution.succeeded/interrupted`, DB `idle{outcome}`; none on SIGKILL | `agent_settled{aborted}`; none on SIGINT/SIGKILL |
| Request → turn | structural, transcript rescan | inline `turn_id` | event order within a session (`durable.seq`), no id on the step | `parentId` chain from the assistant entry |
| Subagent → parent turn | `promptId` on the sidechain records | child rollout `parent_turn_id` only | child session `parentID` + parent tool call | n/a (no native subagents) |
| Inputs merged into a running turn | yes (queued prompt) | not tested | `delivery: steer` exists; not tested | yes (steer, follow-up) |
| Rescan-stable | yes (prefix check) | yes (ids inline) | yes in the DB; live order only | yes (append-only file) |
| Class | Verified | Verified | Conditional (order-based) | Verified (link); Unavailable (start id) |

## 7. Token accounting matrix

| | Claude | Codex | OpenCode | Pi |
|---|---|---|---|---|
| Input includes cache read | no | **yes** | no | no |
| Cache write | `cache_creation` (5m + 1h split) | always 0 here | always 0 here | always 0 here |
| Reasoning | `thinking_tokens` ⊂ output | `reasoning_output_tokens` ⊂ output | **separate** from output | `reasoning` ⊂ output (inferred: ≤ output, not added to total) |
| Native total | none | `input + output` | none per step | `input + output + cacheRead + cacheWrite` |
| Cost | session cumulative only | none | per step (0 on free) | per request, computed locally |
| Provisional values | stream-json, interrupted transcript records | none observed | none observed | none observed |
| Failed / cancelled request | 0 or provisional | no usage | `tokens: null`; the session total says 0 | all 0, `reasoning` absent |
| Aggregates that mix in extra | `result.usage` per invocation; `total_cost_usd` across resume/fork | exec turn usage = thread cumulative; `token_count` excludes compaction; `thread_token_usage` includes it | `session_v2` includes title and compaction | `get_session_stats` includes fork-copied history |

Zero cache writes in Codex, OpenCode and Pi, and zero OpenCode cost, are
**Unknown**, not measured zero: these providers never reported a non-zero value
in any run.

## 8. Auxiliary consumption matrix

| Consumption | Claude | Codex | OpenCode | Pi |
|---|---|---|---|---|
| Manual compaction | request in `model-calls/*.record` (`came.requestId`, usage), no `msg_` | `foreground_compaction` request (CX-E20) | `compaction.ended{model, tokens}`, identified by `compaction.started.inputID`; no step (OC-E20, OC-E27) | `compaction` entry with usage, no request id |
| Automatic compaction | not reproduced | `foreground_compaction` request, verified (X6) | not reproduced | entry with usage (PI-E20, lowered `reserveTokens`) |
| Title generation | not observed | not observed | session-level delta only | not applicable |
| Subagents | ordinary messages in `subagents/agent-*.jsonl` | ordinary requests with `agent_id` | ordinary steps in the child session | not applicable |
| Captured by SCE today | subagents yes; **compaction no** | none | none | none |

## 9. Counterexamples

Each disproves a candidate rule of the proposed contract.

| # | Candidate rule | Counterexample | Evidence |
|---|---|---|---|
| C1 | one user input = one turn | Claude absorbs a mid-turn prompt (same `prompt_id`, two `UserPromptSubmit`); Pi folds steering and follow-up into one run | CL-E31 I, PI-E32 P1 |
| C2 | one turn = one `agent_start … agent_end` | Pi continuation runs two | PI-E32 P2 |
| C3 | every turn has a TurnEnded | none on Claude interrupt, Codex failed turn, Pi SIGINT, any SIGKILL | CL-E31 C, CX-E34 X7b, PI-E32 P3 |
| C4 | the turn id is known at TurnStarted | Pi has none until the first `turn_end`; OpenCode executions have none | PI-E32, OC-E29 |
| C5 | nearest `promptId` attributes a Claude message | wrong for every fork-copied message | CL-E31 E |
| C6 | each request has one stable, global id | Codex: request ≠ attempt ≠ response; Pi aborted `responseId: null`; Claude compaction has no `msg_` | CX-E34, PI-E32, CL-E36 |
| C7 | a message id maps to one usage snapshot | Claude fork copy of an interrupted message: output 2 → 0, two SCE rows | CL-E36 |
| C8 | usage is final when observed | stream-json and interrupted Claude transcript records are provisional | CL-E35 |
| C9 | Σ request usage = turn usage | Codex exec turn usage includes earlier turns and forked history | CX-E34 X5a, X5b |
| C10 | Σ request usage = session usage | OpenCode titles (compaction reports its own `compaction.ended.tokens`, OC-E20, OC-E27); Codex `thread_token_usage` vs `token_count`; Pi fork stats | OC-E36, CX-E34 X6, PI-E35 |
| C11 | missing counter = 0 | OpenCode session totals report 0 for a 429 step whose tokens are `null` | OC-E35 |
| C12 | a fork adds only new requests | Pi and Claude copy entries with the original ids; Claude and Pi aggregates count them again | PI-E32 P6, CL-E31 E |
| C13 | events delivered to a plugin are persisted | OpenCode standalone exit lost the final text in SCE (13/20) with an awaited async child; synchronous persistence kept all records (20/20) | OC-E33, OC-E37 |
| C15 | the native store always records the turn outcome | a SIGKILL of the OpenCode CLI or plugin host leaves no `idle` row and no `execution.interrupted` (75/75 kill runs) | OC-E33 |
| C14 | the subagent request id carries the parent turn | Codex hooks carry only the child turn | CX-E34 X3 |

## 10. Recommended minimal contract

The proposal survives with five changes. Names are illustrative. They follow
the existing `AgentObservationPayload` style and AGENTS.md (typed enums,
static dispatch, typed errors).

1. **Keep identity native and typed.** A `RequestKey` enum with one variant per
   harness:
   - `Claude { message_id, api_request_id: Option }`
   - `Codex { request_id, attempt_number }`, with `response_id` as an attribute
   - `OpenCode { assistant_message_id }`
   - `Pi { entry_id, response_id: Option }`

   The same applies to `TurnKey`:
   - `Claude { prompt_id }`
   - `Codex { turn_id }`
   - `OpenCode { first_user_message_id }`
   - `Pi { first_user_entry_id }`

   Do not flatten these into one opaque string with harness-agnostic meaning:
   C6 shows the meanings differ.
2. **`RequestObserved` is per attempt and carries its own usage state.**
   - `usage: Final(counters) | Provisional(counters) | Unreported`
   - `outcome: completed | failed | cancelled | unknown`

   Counters are `Option<u64>` per field, with the harness's inclusion
   semantics recorded as a static per-harness table (§7), not per row. Zeros
   are only `Some(0)` when the harness reported them on a completed request.
   This preserves Claude's content addressing when the hash input excludes
   copy-origin fields. A provisional snapshot may later be superseded by a
   final one for the same key. A copy must be marked (next item), not
   re-hashed as a new request.
3. **Copy origin is explicit.** `copied_from_session: Option<SessionKey>`.
   - Claude: `requestSessionId != sessionId`.
   - Pi: a fork header plus an entry id already seen.
   - Codex: none needed, because parent records are not copied.

   Accounting excludes copied requests. This also fixes C7 if SCE skips
   usage rows from copied records.
4. **`RequestTurnLinked` stays separate** because three of four harnesses
   resolve it after the request (Claude transcript rescan, Codex child rollout,
   Pi entry chain). It needs an explicit `turn: Linked(TurnKey) | Unattributed
   { reason }` and must be idempotent under rescan. Inline links (Codex
   top-level `turn_id`) emit it in the same write.
5. **`TurnStarted` / `TurnEnded` are optional, keyed facts.**
   - `TurnEnded { outcome: completed | interrupted | failed | unknown }` must
     tolerate absence.
   - A consumer closes a turn when the next turn starts or the session ends.
     It records that closure as inferred and never invents an outcome.
   - Inputs absorbed into a running turn are `InputObserved { turn, delivery:
     new | queued | steer | follow_up }`, so input counts and turn counts stay
     separate.
6. **`RequestTimingObserved` is needed only where start and end arrive in
   different deliveries** (Codex Pre/PostModelRequest). Everywhere else, put
   timing inside `RequestObserved` as `started_at` / `ended_at`, each with
   provenance `native | capture`:
   - Claude `api-request.timestamp` is native; record write time is not
     request start.
   - OpenCode `time.created/completed` and Pi message `timestamp` are native.
   - Codex hooks have capture time only.
7. **Add `SessionConsumptionObserved`** for consumption that has no request
   record:
   - OpenCode title deltas. OpenCode compaction is a request with its own
     `compaction.ended.tokens` (OC-E20, OC-E27).
   - Pi compaction entries.
   - Claude compaction `model_call` records, if they are not modeled as a
     request with `RequestKey::ClaudeAux { request_id }`.

   It carries `kind: title | compaction | unknown`, a model when known, and
   counters. Never spread it across requests or turns.

Invariants that the evidence supports:
- I1: a `RequestKey` appears in at most one non-copied `RequestObserved` with
  final usage.
- I2: Σ final request usage + Σ session-level consumption ≤ the harness's own
  session total, for harnesses whose total excludes forked history (OpenCode
  `session_v2`, Codex `thread_token_usage` for a non-forked thread). Equality
  is unverified.
- I3: every request is either linked to one turn or explicitly unattributed.
- I4: no aggregate counter (exec turn usage, `result.usage`, `total_cost_usd`,
  `get_session_stats`) is used as a per-turn or per-request value.

Rejected: a generic "turn" that equals "user message", a normalized request id,
and deriving per-request usage from cumulative counters.

## 11. Unverified assumptions

| Assumption | Status | What would settle it |
|---|---|---|
| Codex retry that succeeds keeps `request_id` and reports usage only on the successful attempt | Unknown | a transient real network failure; not forced |
| Claude retries are invisible in the transcript | Unknown | an API error during a run |
| Provider bills failed or cancelled attempts | Unknown | provider invoices; not observable locally |
| OpenCode `delivery: steer` merges prompts into one execution | Documented-only (field observed, merge not exercised) | an `opencode serve` session with a mid-turn prompt |
| OpenCode fork copies of assistant rows | Unknown | `session fork` run |
| Claude automatic compaction is captured like manual compaction | Unknown | not forced within bounds |
| Claude title generation makes a request | Unknown | none observed in headless runs |
| Pi `cacheWrite`, Codex `cache_write_input_tokens`, OpenCode cost are real zeros | Unknown | a provider that reports them |
| SCE skipping copied Claude records removes C7 | Unknown (design) | implementation and rerun of CL-E36 |
| Remote export accepts non-Claude request keys | Unknown | Control Plane contract fixtures ([parity-gaps.md §5](parity-gaps.md#5-follow-up-implementation-work) #6) |

## 12. Implementation sequence

Each step is independently shippable and needs its own plan and review. None
is implemented here.

1. **Fix Claude usage capture.**
   - Skip `claude_model_usage` rows for records with `requestSessionId !=
     sessionId`.
   - Read `subagents/model-calls/*.record` for `model_call` usage.
   - Store provisional snapshots (no `stop_reason`) as provisional.

   This is local persistence only and keeps the content-addressed rows for
   completed messages. Evidence: CL-E36.
2. **Make OpenCode capture durable.** Replace the awaited async child in the
   agent-trace event loop with synchronous persistence per record. An exit
   flush alone is not enough, because it loses everything on a host kill and
   delays server-mode writes. Add recovery from `opencode.db`, keyed by
   assistant `msg_`, for turns left without an outcome. That covers a host
   kill and a CLI-only kill.
3. **Add `RequestKey`, `TurnKey`, `RequestObserved` and `RequestTurnLinked`** to
   `AgentObservationPayload`, Codex first: all ids are inline in hook payloads,
   so it needs no rescan.
4. **Add Pi** (`turn_end` + entry chain) and **OpenCode** (`step.ended` + order
   within the execution).
5. **Add `SessionConsumptionObserved`** and the turn facts.
6. **Remote export.** Add contract fixtures for the new kinds, then Control
   Plane ingestion. The accounting invariants I1–I4 become warehouse checks.

## Links

- Fixtures: [CL-E31](fixtures/claude/CL-E31/), [CL-E35](fixtures/claude/CL-E35/),
  [CL-E36](fixtures/claude/CL-E36/), [PI-E32](fixtures/pi/PI-E32/),
  [PI-E35](fixtures/pi/PI-E35/), [PI-E36](fixtures/pi/PI-E36/),
  [OC-E33](fixtures/opencode/OC-E33/), [OC-E35](fixtures/opencode/OC-E35/),
  [OC-E36](fixtures/opencode/OC-E36/), [CX-E34](fixtures/codex/CX-E34/),
  [CX-E35](fixtures/codex/CX-E35/), [CX-E36](fixtures/codex/CX-E36/).
- SCE code read: `cli/src/services/agent_trace_db/mod.rs:203`
  (`AgentObservationPayload`), `:708` (`ContentAddressedObservationRow`);
  `cli/src/services/hooks/claude_transcript.rs:157` (`read_usage_from`);
  `cli/src/services/hooks/claude_observation.rs:451`
  (`subagent_transcripts_in`);
  `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts:378`
  (event loop).
