# Pi coding agent: harness capability report

Current-state evidence for Pi `1.10.0` and SCE's generated Pi extension at SCE commit
`49ca7816`. Method: [experiment-methodology.md](experiment-methodology.md). Fixtures:
[`fixtures/pi/`](fixtures/pi/). Environment and isolation:
[`fixtures/pi/ENVIRONMENT.md`](fixtures/pi/ENVIRONMENT.md).

## 1. Verified environment

| Item | Value |
|---|---|
| Harness | `@earendil-works/pi-coding-agent` **1.10.0**; `~/.bun/bin/pi` → `…/dist/bundle/cli.js` (Node 24.16.0) |
| SCE pin | `config/lib/package.json` pins **0.80.6**; prior evidence (`cli/src/services/hooks/pi_mutation_scope/fixtures/NOTES.md`) is 0.80.6-bound |
| OS | Linux 6.18.37 x86_64 (NixOS) |
| Modes verified | `--mode json` (one-shot JSONL), `--mode rpc` (JSONL commands), interactive TUI (tmux); `-p` text mode exists, not separately probed |
| Model / provider | `openai-codex` / `gpt-5.6-luna` thinking `low`; `gpt-5.6-terra` for E19 |
| Isolation | `PI_CODING_AGENT_DIR=<scratch>` (documented `docs/environment-variables.md`), `PI_OFFLINE=1`, `XDG_STATE_HOME=<scratch>`, `--approve` per process |
| Date / SCE | 2026-12-13 / `sce 0.4.0-pre-alpha-v18`, commit `49ca7816` |

## 2. Integration interfaces

- **Extensions** (TypeScript, loaded via jiti): `pi.on(event, handler)` for 41 events
  (`dist/core/extensions/types.d.ts:1252-1292`), `registerTool`, `registerCommand`,
  `appendEntry`, `appendUsage`, `registerMcpServer`, `ctx.sessionManager`. Locations: `-e`,
  `~/.pi/agent/extensions`, project `.pi/extensions` (**only after project trust**,
  `docs/extensions.md` "Extension Locations", `docs/security.md#project-trust`).
- **Project trust**: `.pi/extensions|skills|prompts|settings.json|mcp.json` require a trust
  decision; print/json/rpc modes cannot prompt and, with default `defaultProjectTrust: "ask"`,
  **skip** them unless `--approve`, a saved `trust.json` decision, or a user/CLI extension
  answering `project_trust` decides (`docs/security.md` "Project trust without an interactive prompt").
- **Structured output**: `--mode json` emits the session header plus agent/turn/message/tool
  events (`docs/json.md`); `--mode rpc` adds commands (`prompt`, `abort`, `set_model`,
  `compact`, `bash`, `fork`, `get_session_stats`, …; `docs/rpc-commands.md`).
- **Session files**: `<agent-dir>/sessions/--<cwd>--/<ts>_<uuidv7>.jsonl`, version 3 tree of
  entries with 8-hex `id`/`parentId` (`docs/session-format.md`).
- **Built-in extensions since 0.99.0**: native **MCP** (`builtin:mcp`, `~/.pi/agent/mcp.json`,
  trusted `.pi/mcp.json`), `codemode` (scripted nested tool calls), `tool_search`
  (`docs/mcp.md`, `docs/codemode.md`, CHANGELOG 0.99.0). No native subagents
  (`examples/extensions/subagent` spawns child `pi` processes).
- **Shell env**: agent `bash` gets `PI_SESSION_ID`, `PI_SESSION_FILE`, `PI_PROVIDER`,
  `PI_MODEL`, `PI_REASONING_LEVEL`; not injected into human `!` commands.

## 3. Native event inventory

Blocks/modifies per `docs/extensions.md` "Handler Composition"; delivery per fixtures.

| Event | Trigger | Blocks? | Modifies? | On failure | On cancel | Interactive | Headless | Evidence |
|---|---|---|---|---|---|---|---|---|
| `project_trust` | startup with trust-gated project files | decides trust | – | – | – | doc | verified (json, no `--approve`) | [PI-E30](fixtures/pi/PI-E30/) untrusted |
| `session_start` / `resources_discover` | startup/reload/new/resume/fork | no | resources | – | – | verified | verified (`reason: startup` even for `--session`/`--fork`) | [PI-E23](fixtures/pi/PI-E23/) |
| `session_shutdown` | quit/reload/new/resume/fork; SIGTERM, Ctrl+D | no | no | – | – | verified (Ctrl+D) | verified (normal, SIGTERM); **absent on SIGINT/SIGKILL** | [PI-E21](fixtures/pi/PI-E21/), [PI-E22](fixtures/pi/PI-E22/) |
| `session_info_changed` | `/name`, `setSessionName` | no | no | – | – | verified | doc | [PI-E27](fixtures/pi/PI-E27/) |
| `session_before_compact` / `session_compact` / `session_compact_failed` | `/compact`, RPC `compact`, threshold, overflow | can cancel | custom summary | `_failed` with `errorMessage` | `aborted` | verified (manual) | verified (manual, threshold) | [PI-E20](fixtures/pi/PI-E20/), [PI-E19](fixtures/pi/PI-E19/) |
| `session_before_switch/fork/tree`, `session_tree` | `/new`, `/resume`, `/fork`, `/clone`, `/tree` | can cancel | – | – | – | documented-only | documented-only | not exercised |
| `input` | user/RPC/extension text, before expansion | `handled` | `transform` | – | – | verified | verified (`source: interactive|rpc`) | [PI-E15](fixtures/pi/PI-E15/) |
| `before_agent_start` | after expansion, before run | no | system prompt, inject message | – | – | verified | verified (expanded prompt, skills, contextFiles, tools) | [PI-E17](fixtures/pi/PI-E17/) |
| `agent_start` / `agent_end` / `agent_before_settle` / `agent_settled` | run lifecycle | no | settle: entries/continue | – | `agent_settled.aborted` | verified | verified | [PI-E08](fixtures/pi/PI-E08/) |
| `turn_start` / `turn_end` | each model request (+tools) | no | entries/continue | – | `outcome: aborted` | verified | verified (`turnIndex`, `messageEntryId`) | [PI-E01](fixtures/pi/PI-E01/) |
| `message_start/update/end` | every message incl. **system**, user, assistant, toolResult | no | `message_end` replace | assistant `stopReason: error` (not observed) | `stopReason: aborted` | verified | verified | [PI-E01](fixtures/pi/PI-E01/) |
| `context`, `context_with_system`, `before_provider_headers`, `before_provider_request`, `provider_stream_event` | per model request | no | yes (payload/messages) | – | – | verified | verified | capture logs (omitted from fixtures for size) |
| `after_provider_response` | HTTP response | no | no | – | – | not delivered | not delivered (WebSocket transport, documented gap) | [PI-E01](fixtures/pi/PI-E01/) |
| `tool_execution_start` | tool preflight (source order) | no | no | – | – | verified | verified | [PI-E14](fixtures/pi/PI-E14/) |
| `tool_call` | before execution | **yes** (`block`, `terminate`; throw = block) | `input` in place | throw → blocked | – | verified | verified | [PI-E07](fixtures/pi/PI-E07/), [PI-E25](fixtures/pi/PI-E25/) |
| `tool_execution_update` | streaming output | no | no | – | – | verified | verified | capture logs |
| `tool_result` | after execution (not for blocked calls) | no | patch result | `isError: true` | `Command aborted` | verified | verified | [PI-E06](fixtures/pi/PI-E06/) |
| `tool_execution_end` | every finalized call (incl. blocked/invalid) | no | no | `isError`, `durationMs` absent if not run | `isError` | verified | verified; absent on SIGINT/SIGKILL | [PI-E07](fixtures/pi/PI-E07/), [PI-E21](fixtures/pi/PI-E21/) |
| `user_bash` | `!`/`!!` (TUI) and RPC `bash` | **can intercept** (`operations`/`result`) | backend | – | – | verified | verified (RPC) | [PI-E27](fixtures/pi/PI-E27/), [PI-E19](fixtures/pi/PI-E19/) |
| `model_select` / `thinking_level_select` | `/model`, Ctrl+P, RPC `set_model`, `setModel` | no | no | – | – | verified (`source: set`) | verified | [PI-E19](fixtures/pi/PI-E19/), [PI-E27](fixtures/pi/PI-E27/) |
| `mcp_servers_change`, `cache_warming_decision`, `ui_prompt_start/end` | extension MCP registration, cache refresh, extension dialogs | – | – | – | – | documented-only | documented-only | not exercised |

## 4. Experiment results

| ID | Outcome | Fixture |
|---|---|---|
| E01 | read: full 4-event bracket; system message precedes user message | [PI-E01](fixtures/pi/PI-E01/) |
| E02 | ENOENT → `isError: true` | [PI-E02](fixtures/pi/PI-E02/) |
| E03 / E04 | edit success / "Could not find the exact text" `isError` | [PI-E03](fixtures/pi/PI-E03/), [PI-E04](fixtures/pi/PI-E04/) |
| E05 / E06 | exit code in `tool_result.structuredContent.exit_code` and as text only; run twice, identical | [PI-E05](fixtures/pi/PI-E05/), [PI-E06](fixtures/pi/PI-E06/) |
| E07 | extension `tool_call` block: no `tool_result`, file absent (twice). No native deny rules | [PI-E07](fixtures/pi/PI-E07/) |
| E08 | RPC `abort` mid-tool: `Command aborted`, `stopReason: aborted`, `agent_settled.aborted` | [PI-E08](fixtures/pi/PI-E08/) |
| E09 / E10 | MCP via native `mcp.json`: `mcp__lab__lab_ok`, `details {server, tool}`; `isError` propagated | [PI-E09](fixtures/pi/PI-E09/), [PI-E10](fixtures/pi/PI-E10/) |
| E11 / E12 / E13 | write create; `rm` and modify-then-exit-4 visible only as bash commands | [PI-E11](fixtures/pi/PI-E11/), [PI-E12](fixtures/pi/PI-E12/), [PI-E13](fixtures/pi/PI-E13/) |
| E14 | parallel edits interleave; codemode nested calls carry `parentToolCallId`, id `<parent>/<n>` | [PI-E14](fixtures/pi/PI-E14/) |
| E15 / E16 | `/skill:` expanded before `before_agent_start`; mention-only runs no tools | [PI-E15](fixtures/pi/PI-E15/), [PI-E16](fixtures/pi/PI-E16/) |
| E17 | `/handover` template → "Invoke the `sce-handover` skill"; model reads SKILL.md; aborted at 15 s | [PI-E17](fixtures/pi/PI-E17/) |
| E18 | example subagent extension: one `subagent` tool call; child data only in `details` | [PI-E18](fixtures/pi/PI-E18/) |
| E19 | `model_select` + `thinking_level_select`; per-message `model`, `thinkingLevel` | [PI-E19](fixtures/pi/PI-E19/) |
| E20 | manual compaction (RPC and TUI) and threshold compaction (forced by `reserveTokens`) | [PI-E20](fixtures/pi/PI-E20/), [PI-E27](fixtures/pi/PI-E27/) |
| E21 | SIGINT (RPC, twice; TUI `kill -INT`): immediate exit, no terminal events, bash child orphaned; SIGTERM graceful | [PI-E21](fixtures/pi/PI-E21/) |
| E22 | SIGKILL: no terminal events, orphaned child, session file ends at `toolUse` | [PI-E22](fixtures/pi/PI-E22/) |
| E23 | `--session` keeps id; `--fork` new id + `parentSession` | [PI-E23](fixtures/pi/PI-E23/) |
| E24 | test + commit via bash in SCE lab: agent trace with ai/unknown ranges | [PI-E24](fixtures/pi/PI-E24/) |
| E25 | throw in `tool_call` → blocked; broken `-e` extension → Pi exits 1; missing `sce` → SCE fails closed for mutations, open for policy | [PI-E25](fixtures/pi/PI-E25/) |
| E26 | external edit during an open AI bash scope → SCE `ai_exclusive` (misattributed) | [PI-E26](fixtures/pi/PI-E26/) |
| E27 | TUI matches headless event shapes; Escape aborts, Ctrl+C key does not | [PI-E27](fixtures/pi/PI-E27/) |
| E28 | not run: no native permission requests (only project trust) | [PI-E28](fixtures/pi/PI-E28/) |
| E29 | per-request usage on assistant messages; stats = sum incl. compaction usage | [PI-E29](fixtures/pi/PI-E29/) |
| E30 | SCE extension loads and works on 1.10.0 when trusted; silently absent when not | [PI-E30](fixtures/pi/PI-E30/) |

## 5. Identifier and timestamp semantics

- **Session id**: UUIDv7 string (`01a27102-5ff9-…`), in session header, `ctx.sessionManager.getSessionId()`,
  `PI_SESSION_ID`. Stable across `--session` resume; new id on `--fork` with `parentSession`
  path in the header ([PI-E23](fixtures/pi/PI-E23/)). SCE prefixes `pi_`.
- **Entry ids**: 8-hex `id`/`parentId` per session-file entry; `turn_end.messageEntryId` and
  `toolResultEntryIds` expose them; **`message_end` does not carry the entry id**, and
  `getLeafId()` at user `message_end` still points at the previous entry ([PI-E01](fixtures/pi/PI-E01/)).
  Forked sessions copy entries with the **same** entry ids, `parentId`s, `responseId`s and timestamps
  ([PI-E32](fixtures/pi/PI-E32/) P6/P7; the PI-E23 fixture shows the same, contrary to its first README).
  `get_session_stats` on a fork counts the copied history again ([PI-E35](fixtures/pi/PI-E35/)).
- **Assistant ids**: `responseId` (`resp_…`, provider id) on assistant messages; reused verbatim
  in forked copies. User, toolResult and system messages have no id.
- **Tool call id**: `call_<32hex>|fc_<hex>` (provider composite), stable across all tool events;
  nested codemode calls `<parent id>/<n>` with `parentToolCallId` ([PI-E14](fixtures/pi/PI-E14/)).
- **Times**: messages carry `timestamp` (ms epoch; assistant `timestamp` = request start) and
  assistant `durationMs`; `turn_start.timestamp`; `tool_execution_end.durationMs`
  (absent when not executed); session entries carry ISO `timestamp`. No native time on
  `tool_call`/`tool_result`; capture `recv_ts` is local. SCE uses `Date.now()` at handler time
  for `generated_at_unix_ms` (`config/lib/pi-plugin/sce-pi-extension.ts:195`).

## 6. Usage accounting semantics

- Each assistant `message_end` carries `usage {input, output, cacheRead, cacheWrite, reasoning,
  totalTokens, cost{…, totalFromProvider:false}}` for **one provider request**
  (incremental, not cumulative): e.g. turn 0 input 1804, turn 1 input 1844 ([PI-E01](fixtures/pi/PI-E01/)).
  Cost is computed locally from the model price table.
- Dedup key: `responseId` per request (fork copies reuse it; the session-file entry id is the
  unique per-session key). `turn_end.message` repeats the same object (double-count risk if
  both are summed).
- Usage **not** on any message: compaction summary usage (in `compaction` entry and
  `session_compact.compactionEntry.usage`), branch summaries, `appendUsage` entries (e.g.
  subagents), tool-reported `tool_result.usage`. RPC `get_session_stats` sums all of these
  ([PI-E29](fixtures/pi/PI-E29/)). Example subagent usage is only inside tool `details` ([PI-E18](fixtures/pi/PI-E18/)).
- Aborted assistant messages report usage 0 ([PI-E08](fixtures/pi/PI-E08/)).

## 7. Lifecycle and reliability limitations

- **Project trust gates SCE**: in an untrusted project, headless json/print/rpc silently skip
  `.pi/extensions/sce`; the SCE bash policy did not run (`deny-marker.txt` created), nothing
  persisted, no stderr warning, and `sce doctor` still reports `ready`
  ([PI-E30](fixtures/pi/PI-E30/) `events-untrusted-headless.jsonl`, `sce-doctor.json`).
  Interactive first runs prompt. Child `pi` processes (subagent example) need their own trust.
- **SIGINT/SIGKILL** end the process without `tool_execution_end`, `agent_end` or
  `session_shutdown`, and leave the bash child running ([PI-E21](fixtures/pi/PI-E21/),
  [PI-E22](fixtures/pi/PI-E22/)). SIGTERM and Ctrl+D shut down cleanly. In the TUI, Escape
  aborts; the Ctrl+C key did not abort a running tool.
- `after_provider_response` is not delivered on the Codex WebSocket transport.
- A broken extension aborts Pi startup (exit 1) — a broken SCE extension would block Pi
  entirely; a throwing `tool_call` handler blocks the call ([PI-E25](fixtures/pi/PI-E25/)).
- Exit code of bash only in `tool_result.structuredContent.exit_code` and in result text; the
  session file keeps only the text.
- Out-of-band file edits produce no event; `rm` / redirects are only visible as bash commands.

## 8. Current SCE coverage

Install: `sce setup --pi` writes `.pi/extensions/sce/index.ts` (byte-identical to
`config/lib/pi-plugin/sce-pi-extension.ts`), 6 skills and 5 prompt templates under `.pi/`
([PI-E30](fixtures/pi/PI-E30/)). On 1.10.0 the extension **loads and fires** when trusted.

| Concern | Capture | Persist | Export | Code / evidence |
|---|---|---|---|---|
| Bash policy deny | `tool_call` (bash) → `sce policy bash`; fail-open | – | – | `sce-pi-extension.ts:735-755`; [PI-E30](fixtures/pi/PI-E30/) p5 |
| Mutation scopes (bash/edit/write, incl. codemode-nested) | `tool_call` write-ahead start (fail-closed), `tool_execution_start`, `tool_result`, `tool_execution_end` | `mutation_trace_*` tables (`actor_kind pi`, provenance session + `provider/model`) | local only | `sce-pi-extension.ts:350,757-828`; `db-mutation-*.jsonl` |
| Human `!` / RPC `bash` | `user_bash` → `sce hooks external-mutation-guard` (taint + recover, no scope) | rebaseline, no event | – | `sce-pi-extension.ts:830-856`; [PI-E26](fixtures/pi/PI-E26/) |
| User/assistant text, reasoning summaries | `message_end` (role user/assistant) | `messages` + `parts` (`text`, `reasoning`) | messages/parts streams | `sce-pi-extension.ts:940-953,190-215`; `cli/src/services/agent_trace_export/mod.rs:104-117` |
| Edit/write diffs | `tool_call` before-snapshot + `tool_result` re-read | `parts` type `patch` (structured JSON) + `diff_traces` | patch parts yes; `diff_traces` no | `sce-pi-extension.ts:858-938`; `db-parts.jsonl`, `db-diff-traces.jsonl` |
| Commit attribution | git hooks (`--hooks`) | `agent_traces` (`tool.name pi`) | agent_traces stream | [PI-E24](fixtures/pi/PI-E24/) |
| Observations (session/turn/tool/model/usage) | none | `agent_observations`: **0 rows** | – | `db-table-counts.txt` |

Gaps observed: user message ids are random UUIDs and assistant ids are `responseId`
(`sce-pi-extension.ts:194`), so ids do not match session-file entry ids; assistant
tool-call-only messages become `messages` rows with no parts; tool calls/results, exit codes,
MCP calls, usage, per-message model, thinking level, compaction, model switches and session
lifecycle are not captured; `diff_traces.tool_version` was empty on 1.10.0 (the
`import.meta.resolve` lookup at `sce-pi-extension.ts:221-235` returned nothing; cause
unverified); skill/template invocations persist only as expanded user text
([PI-E17](fixtures/pi/PI-E17/)); MCP and custom-tool mutations are recorded as
`ineligible_unscoped` and commit lines as `unknown` (correct but unattributed); external
edits during an open bash scope are attributed `ai_exclusive` ([PI-E26](fixtures/pi/PI-E26/)).

## 9. Potential additional capture paths

- `turn_end` (`messageEntryId`, `toolResultEntryIds`, assistant `usage`, `model`,
  `thinkingLevel`, `responseId`) for per-request model/usage observations keyed by entry id.
- `tool_execution_end` for every finalized tool call (incl. blocked/invalid), with
  `durationMs`, `isError`, `parentToolCallId`, MCP `details.server/tool`;
  `tool_result.structuredContent.exit_code` for bash.
- `input` (raw `/skill:` / template text, `source`) plus `before_agent_start` (expanded prompt,
  `skills`, `contextFiles`, selected tools) for skill/workflow measurement.
- `session_start`/`session_shutdown` reasons, `session_info_changed`, `model_select`,
  `thinking_level_select`, `session_compact` (+usage), `agent_settled.aborted`.
- `project_trust` from a user-level extension, or a `sce doctor` check for trust, to detect the
  silent-skip case. Session JSONL (`PI_SESSION_FILE`) as an after-the-fact reconciliation source.

## 10. References

- Fixtures: [`fixtures/pi/`](fixtures/pi/) (PI-E01…E30, E26/E28 README-only), [`ENVIRONMENT.md`](fixtures/pi/ENVIRONMENT.md).
- Tooling: [`tooling/pi-capture.ts`](tooling/pi-capture.ts), [`tooling/pi-rpc-driver.mjs`](tooling/pi-rpc-driver.mjs).
- Installed package (`…/node_modules/@earendil-works/pi-coding-agent/`): `docs/extensions.md`
  (events, handler composition, Calling Other Tools), `docs/security.md` (project trust),
  `docs/environment-variables.md`, `docs/cli.md`, `docs/json.md`, `docs/rpc-commands.md`,
  `docs/session-format.md`, `docs/compaction.md`, `docs/mcp.md`, `docs/codemode.md`,
  `docs/settings.md`, `dist/core/extensions/types.d.ts`, `dist/core/tools/index.js`
  (built-ins `read bash powershell edit write grep find ls`), `examples/extensions/subagent/`,
  `CHANGELOG.md` (0.99.0 MCP/codemode).
- SCE: `config/lib/pi-plugin/sce-pi-extension.ts`, `cli/src/services/hooks/pi_mutation_scope/`,
  `cli/src/services/hooks/runtime.rs:18`, `cli/src/services/agent_trace_export/mod.rs:104-131`,
  `context/sce/pi-extension-runtime.md`, `context/cli/mutation-trace-external-mutation-guard.md`.
