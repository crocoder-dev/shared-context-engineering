# Parity contract proposal and gaps

The parity analysis drawn from the [native matrix](capability-matrix.md), the
[SCE coverage matrix](sce-coverage-matrix.md), and the four harness reports.
It is a proposal only: the contract itself is not implemented. Since the
report was written, the OpenCode integration was ported to the 2.x plugin API
(commit `1658d8d2`); §1a and §5 reflect that.

Mechanism labels: **direct** (a native event or field observed before or at
the moment it happens), **reconstruction** (deterministic derivation from
direct evidence), **transcript** (after-the-fact session-file read),
**inference** (heuristic, must carry explicit uncertainty), **none** (no
reliable mechanism).

## 1. Common core (all four harnesses, verified)

The minimum parity contract. Every item has runtime evidence on all four
installed versions, in headless mode at least.

| Capability | Claude | Codex | OpenCode | Pi | Mechanism |
|---|---|---|---|---|---|
| Session id, stable across resume | `session_id` | `session_id` (thread) | `ses_…` | session UUIDv7 | direct |
| Prompt submitted + text | UserPromptSubmit | UserPromptSubmit | `session.hook prompt` | `input` | direct |
| Turn end | Stop | Stop | `session.execution.succeeded` | `agent_end` | direct |
| Tool call before execution, with stable id and input | PreToolUse | PreToolUse | `tool.hook execute.before` | `tool_call` | direct |
| Tool success after execution | PostToolUse | PostToolUse | `execute.after` | `tool_result` | direct |
| Block a shell command with a reason | PreToolUse deny | PreToolUse deny | throw in `execute.before` | `tool_call` block | direct |
| Native edit/create boundaries (before + after) | Pre/PostToolUse | Pre/PostToolUse (`apply_patch`) | `execute.before/after` | `tool_call`/`tool_result` | direct |
| Model id per model invocation | `model` on tool/Stop hooks; transcript `message.model` | `PostModelRequest.model` | `session.step.started` | assistant `message_end.model` | direct (Claude usage: transcript) |
| Per-invocation usage: input, output, cache read, reasoning, with a dedup key | transcript `message.usage`, key `message.id` | `PostModelRequest.token_usage`, key `response_id` | `session.step.ended.tokens`, key assistant `messageID` | `message_end.usage`, key `responseId` + entry id | direct; Claude transcript |
| Manual compaction start and end | Pre/PostCompact | Pre/PostCompact | `session.compaction.started/ended` | `session_before_compact`/`session_compact` | direct |
| MCP calls: server, tool, args, result | `mcp__s__t` + `mcp_server` | `mcp__s__t` | inner Code Mode hook | `mcp__s__t` + `details.server` | direct |
| Skill discovery | settings/skill dirs | `.agents/skills` | `skill` tool list | `before_agent_start.skills` | direct |

Core caveats that the contract must state rather than hide:

- **Turn end is not "all work done".** Claude `Stop` and OpenCode turn end
  precede background subagents and timed-out Bash ([CL-E18](fixtures/claude/CL-E18/),
  [OC-E18](fixtures/opencode/OC-E18/)).
- **Usage fields are not interchangeable.** Codex `input_tokens` includes
  `cached_input_tokens` ([CX-E29](fixtures/codex/CX-E29/)); Claude, OpenCode,
  and Pi report cache read and cache write as separate counters. A
  neutral record must carry the harness's raw counters plus an explicit
  `input_includes_cache` flag rather than one normalized number.
- **Turn identity is not common.** Only Codex has a native turn id. Claude has
  `prompt_id`, OpenCode has the user `messageID`, and Pi has none per prompt
  (`turnIndex` counts model requests). A neutral turn key has to be
  reconstructed (prompt event → turn end), not read.

## 1a. SCE parity on the common core (after the OpenCode port)

§1 says what every harness *exposes*. This table says what SCE *delivers* for
each common-core item today, from the
[coverage matrix](sce-coverage-matrix.md). "export" = reaches `sce sync`;
"local" = Agent Trace DB only; "none" = not captured.

| Common-core item | Claude | Codex | OpenCode 2.5.1 | Pi | Parity? |
|---|---|---|---|---|---|
| Session id, stable across resume | export | export | export | export | **yes** |
| Prompt submitted + text | export | export | export | export | **yes** |
| Assistant text | export (final only) | export (final only) | export (every step, + reasoning; `--standalone` kept 20/20, [OC-E37](fixtures/opencode/OC-E37/)) | export (every step, + reasoning) | yes; granularity differs |
| Edit patches + commit attribution (`agent_traces`) | export | export (`apply_patch` only) | export | export | **yes** |
| Native edit/create mutation scopes | local | local | local | local | **yes** (local-only by design) |
| Shell mutation scopes | local | local | local | local | **yes** (local-only by design) |
| Block a shell command with a reason | yes, fail-open | yes, fail-open | yes, fail-open | yes, fail-open; off when untrusted | yes, except untrusted Pi |
| Turn end | export (`claude_stop`) | none | none | none | **no**: Claude only |
| Tool call before / after, with id and input | export (attempt/result parts) | local (scopes) | local (scopes, tracked tools only) | local (scopes) | **no**: export is Claude only |
| Model id per invocation | export (observations) | none per invocation | local per step (diff traces, scopes); export via `agent_traces` | session-level | **no** |
| Per-invocation usage with dedup key | export | none | none | none | **no**: Claude only |
| Manual compaction start / end | export | none | none | none | **no**: Claude only |
| MCP server, tool, args, result | export | none | none | partial | **no** |
| Skill discovery | none | none | none | none | no one (common gap) |

**Verdict.** With the port, OpenCode reaches the same level as Pi and Codex:
all four harnesses now have parity on *conversation and attribution* (session,
prompt, assistant text, patches, mutation scopes, commit attribution, shell
blocking). Parity on *telemetry* (turn end, per-invocation model and usage,
compaction, tool lifecycle, MCP) still exists only for Claude, even though
§1 shows every harness exposes it natively. Closing that is #4, #5 and #9 in §5.
The OpenCode post-port evidence is the E30 rerun
[OC-E30P](fixtures/opencode/OC-E30P/) plus code review of the paths it did not
exercise; the rest of the E01–E29 catalog was not rerun.

## 2. Conditional or extended capabilities

Represent these where they exist, and never fabricate them elsewhere.

| Capability | Available in | Missing or limited in | Evidence |
|---|---|---|---|
| Distinguish denied from failed tool calls | OpenCode (`error.type`), Pi (`tool_execution_end` for blocked calls) | Claude and Codex: denial and validation failure have **no terminal tool event** | [OC-E07](fixtures/opencode/OC-E07/), [CL-E07](fixtures/claude/CL-E07/), [CX-E07](fixtures/codex/CX-E07/) |
| Shell exit status | OpenCode, Pi (structured) | Claude (text only), Codex (headless exec JSON only) | [OC-E06](fixtures/opencode/OC-E06/), [PI-E06](fixtures/pi/PI-E06/), [CL-E06](fixtures/claude/CL-E06/), [CX-E06](fixtures/codex/CX-E06/) |
| Monetary cost | Claude (session-cumulative), OpenCode (per step), Pi (locally computed) | Codex: none | [CL-E23](fixtures/claude/CL-E23/), [OC-E29](fixtures/opencode/OC-E29/), [PI-E29](fixtures/pi/PI-E29/) |
| Native subagents with parent link, model, usage | Claude, Codex, OpenCode | Pi: extension-only child processes | [CL-E18](fixtures/claude/CL-E18/), [CX-E18](fixtures/codex/CX-E18/), [OC-E18](fixtures/opencode/OC-E18/), [PI-E18](fixtures/pi/PI-E18/) |
| Permission request / decision events | Claude, Codex (request only), OpenCode | Pi: no permission system | [CL-E28](fixtures/claude/CL-E28/), [CX-E28](fixtures/codex/CX-E28/), [OC-E28](fixtures/opencode/OC-E28/) |
| Model switch event | Claude (`/model` only), OpenCode (API/TUI), Pi | Codex: only the `model` field changes | [CL-E27](fixtures/claude/CL-E27/), [OC-E20](fixtures/opencode/OC-E20/), [PI-E19](fixtures/pi/PI-E19/), [CX-E19](fixtures/codex/CX-E19/) |
| Compaction summary | Claude, OpenCode, Pi | Codex: none | [CX-E20](fixtures/codex/CX-E20/) |
| Command rewrite before execution | Codex (`updatedInput`), Pi (input mutation), OpenCode (input mutation) | Claude: documented-only here | [CX-E25](fixtures/codex/CX-E25/) |
| Human vs agent shell | Pi (`user_bash`), OpenCode (`AGENT=1` env) | Claude, Codex | [PI-E27](fixtures/pi/PI-E27/), [OC-E25](fixtures/opencode/OC-E25/) |
| Explicit vs automatic skill invocation | Claude (`UserPromptExpansion` vs `Skill` tool), OpenCode (`skill` tool) | Codex: rollout injection only; Pi: expanded text only | [CL-E15](fixtures/claude/CL-E15/), [CX-E15](fixtures/codex/CX-E15/), [PI-E15](fixtures/pi/PI-E15/) |
| Effort / reasoning level | Claude, Pi (`thinkingLevel`) | Codex (rollout), OpenCode (unverified) | harness reports §5 |
| Streaming deltas | Claude (`MessageDisplay`), OpenCode, Pi | Codex | [CL-E01](fixtures/claude/CL-E01/) |
| Patch application tool | Codex (`apply_patch`); OpenCode for some models | Claude, Pi | [CX-E03](fixtures/codex/CX-E03/) |
| Clean SIGINT terminal events | Codex, OpenCode; Claude (`SessionEnd` only) | Pi: none | [PI-E21](fixtures/pi/PI-E21/) |

## 3. Unsupported or unresolved

| Capability | Status | Why |
|---|---|---|
| Termination on SIGKILL | none, all four | no event is ever delivered; sessions and open tool attempts must be closed by a consumer-side rule ([CL-E22](fixtures/claude/CL-E22/), [CX-E22](fixtures/codex/CX-E22/), [OC-E22](fixtures/opencode/OC-E22/), [PI-E22](fixtures/pi/PI-E22/)) |
| Native event timestamps in hooks | none in Claude and Codex hook payloads | only receive time exists; OpenCode bus events and Pi messages carry native times |
| Shell side effects | reconstruction only | `rm`, redirects, and failing commands are visible only as command text; mutation scopes must diff the worktree (all E12/E13) |
| Human edits during an agent tool | inference at best | Pi attributed an external edit to an open bash scope as `ai_exclusive` ([PI-E26](fixtures/pi/PI-E26/)); OpenCode step file lists include human edits ([OC-E26](fixtures/opencode/OC-E26/)) |
| Mutations after an interrupt | none | Codex TUI Esc left the command running and it wrote 42 s later with no hook ([CX-E21](fixtures/codex/CX-E21/)); Pi and Claude orphan children on SIGINT/SIGKILL |
| Automatic compaction | unverified for Claude | not forced within token bounds; Pi verified by lowering `reserveTokens`, Codex by `model_auto_compact_token_limit` ([CX-E36](fixtures/codex/CX-E36/)), OpenCode by a small model `limit.context` ([OC-E39](fixtures/opencode/OC-E39/)) |
| Model errors, retries, rate limits | partial | Codex failed retries verified: same `request_id`, `attempt_number` 1–3, no usage ([CX-E34](fixtures/codex/CX-E34/)); retry-then-success unverified; no Claude or Pi API error occurred; OpenCode 429 recorded as `finish: error` with `tokens: null` ([OC-E35](fixtures/opencode/OC-E35/)) |
| MCP cancellation, nested subagents | unknown or unavailable | not observed in any harness |
| Self-health of the integration | partial | OpenCode load errors (still possible after the port, for example on a 1.x install), untrusted Codex hooks, and untrusted Pi extensions are all **silent**, and `sce doctor` reports ready for OpenCode and Pi ([OC-E30](fixtures/opencode/OC-E30/), [PI-E30](fixtures/pi/PI-E30/), [CX-E25-untrusted](fixtures/codex/CX-E25-untrusted/)) |

## 4. Claude observation types: which generalize

| Claude type | Equivalent elsewhere | Verdict |
|---|---|---|
| `claude_model_usage` | Codex `PostModelRequest.token_usage`, OpenCode `session.step.ended.tokens`, Pi assistant `usage` | **Neutral candidate.** Same unit (one model invocation) and a dedup key in each, but counter semantics differ (cache inclusion, reasoning subset), and Claude's comes from the transcript, not a hook |
| `claude_model_invocation_time` | Codex `PreModelRequest`, OpenCode `time.created/firstToken`, Pi message `timestamp` | **Neutral candidate, with a fix.** Claude's current value is the record write time, not request start; the transcript `api-request.timestamp` is the comparable field |
| `claude_pre_compact` / `claude_post_compact` | Codex Pre/PostCompact, OpenCode `compaction.started/ended`, Pi `session_before_compact`/`session_compact` | **Neutral candidate.** Summary is optional (Codex has none) |
| `claude_user_prompt_submit`, `claude_stop` | prompt and turn-end events above | **Neutral candidate** for turn boundaries, with the "turn end ≠ work done" caveat |
| `claude_session_start` | Codex `SessionStart{source}`, Pi `session_start{reason}`, OpenCode `session.created` (headless root missing) | **Partial.** Keep the raw source vocabulary; do not map `startup/resume/fork/compact` across harnesses without evidence |
| `claude_session_end` | Codex `SessionEnd` (`other` only), Pi `session_shutdown`, OpenCode shutdown | **Partial.** Presence is meaningful, reason is not comparable, absence proves nothing |
| `claude_subagent_start` / `_stop` | Codex Subagent*, OpenCode child sessions | **Conditional** (no Pi native) |
| `claude_model_switch` | OpenCode `session.model.selected`, Pi `model_select` | **Conditional** (Codex has no event) |
| `claude_permission_request` | Codex PermissionRequest, OpenCode `permission.asked` | **Conditional** (no Pi) |
| `claude_permission_denied`, `claude_config_change`, `claude_cwd_changed`, `claude_pre_skill_shell_command`, `claude_task_created/completed`, `claude_notification`, `claude_setup` | none verified | **Keep Claude-specific** |

## 5. Follow-up implementation work

"Persist" / "Export" / "CP" mean a change is needed to the local persistence
contract, the remote export contract, or the Control Plane.

| # | Gap | Harnesses | Evidence | Source of information | SCE components | Persist | Export | CP | Risks / open assumptions | Priority |
|---|---|---|---|---|---|---|---|---|---|---|
| 1 | **Done in `1658d8d2`.** Integration did not load on 2.x; Bash policy and fail-closed mutation scopes were silently off | OpenCode | [OC-E30](fixtures/opencode/OC-E30/), [opencode.md §8a](opencode.md#8a-sce-coverage-after-the-2x-port-commit-1658d8d2) | v2 plugin API `export default {id, setup}`: `tool.hook`, `shell.hook`, `event.subscribe` | `config/lib/*-plugin`, `config/pkl/renderers`, `opencode_mutation_scope` | no | no | no | resolved: 1.x dropped. Remaining: no installed docs or types for the v2 API (the obsolete `@opencode-ai/plugin` 1.15.4 pin is removed); rerun done ([OC-E30P](fixtures/opencode/OC-E30P/)) | done |
| 2 | Inactive integration is invisible: doctor reports ready when the plugin did not load or the project is untrusted. After the port, OpenCode doctor checks only that `./sce-plugins/sce-mutation-scope` is last in `plugins` | OpenCode, Pi, Codex | [OC-E30](fixtures/opencode/OC-E30/), [PI-E30](fixtures/pi/PI-E30/), [CX-E25-untrusted](fixtures/codex/CX-E25-untrusted/) | installed version, Pi `trust.json`, Codex `trusted_hash`, a heartbeat written by the integration | `sce doctor` | no | no | no | a heartbeat proves a past load only; trust files are harness-internal formats | P0 |
| 3 | **Moot after `1658d8d2`** (1.x unsupported; the 2.x envelope always carries `tool_name`). Patch envelope lacks `tool_name`; patch parts never persist | OpenCode 1.x | [OC-E30L](fixtures/opencode/OC-E30L/) | plugin envelope | `opencode-sce-agent-trace-plugin.ts:259` | no | no | no | none | done |
| 4 | No model/usage observations outside Claude | Codex, OpenCode, Pi | [CX-E29](fixtures/codex/CX-E29/), [OC-E29](fixtures/opencode/OC-E29/), [PI-E29](fixtures/pi/PI-E29/) | §4 equivalents | `AgentObservationPayload`, `remote_observation.rs`, hooks/plugins | yes | yes | yes | counter semantics differ (§1); double counting if session totals are mixed with per-step records | P1 |
| 5 | Turn and session lifecycle observations outside Claude | Codex, OpenCode, Pi | §1 core table | prompt / turn-end / compaction events | same as #4 | yes | yes | yes | turn key must be reconstructed for OpenCode and Pi | P1 |
| 6 | Non-Claude message ids have no remote contract template | Codex, OpenCode, Pi | `agent_trace_export/fixtures/control_plane/README.md` | existing ids | export contract fixtures | no | yes | yes | unverified whether the warehouse drops them today | P1 |
| 7 | Cancelled and rejected attempts are not closed | Claude (`Interrupt` not registered), Codex | [CL-E27](fixtures/claude/CL-E27/), [CX-E21](fixtures/codex/CX-E21/) | Claude `Interrupt{reason}`, Codex `Interrupt` | `claude_mutation_scope`, Claude settings renderer | no | no | no | Codex Esc lets the command keep writing after the scope is abandoned | P1 |
| 8 | Attribution of concurrent human edits | Pi, all | [PI-E26](fixtures/pi/PI-E26/), [CX-E26](fixtures/codex/CX-E26/) | none direct | mutation protocol | maybe | no | no | needs protocol research and Quint review; no native signal exists | P2 |
| 9 | Tool lifecycle parts (attempt, result, failure, exit code) outside Claude | Codex, OpenCode, Pi | harness reports §8 | PreToolUse/PostToolUse; OpenCode `execute.before/after`, `session.tool.failed.error.type`, `shell.exited`; Pi `tool_execution_end`, `structuredContent.exit_code` | conversation trace, part types | yes | yes | yes | Codex has no terminal event on failure | P2 |
| 10 | Claude task-notification turns are stored as human prompts | Claude | [CL-E18](fixtures/claude/CL-E18/) | prompt text starts with `<task-notification>` | `claude_transforms.rs` | maybe | maybe | maybe | relies on a textual marker: classify with explicit uncertainty | P2 |
| 11 | Claude hook fields not kept: `model`/`context_window` on Stop and tool events, `thinking_tokens`, `api-request` start time | Claude | [CL-E29](fixtures/claude/CL-E29/), [CL-E01](fixtures/claude/CL-E01/) | hook payloads, transcript | `claude_observation.rs`, `claude_transcript.rs` | yes | yes | yes | additive fields only | P2 |
| 12 | Skill and workflow usage not measurable from native evidence outside Claude | Codex, OpenCode, Pi | [CX-E15](fixtures/codex/CX-E15/), [OC-E15](fixtures/opencode/OC-E15/), [PI-E17](fixtures/pi/PI-E17/) | Codex rollout `<skill>` item (transcript); OpenCode `skill` tool `input.id` (direct); Pi `input` + `before_agent_start` (direct) | conversation trace | yes | yes | yes | Codex has no direct signal | P2 |
| 13 | `diff_traces.tool_version` empty on Pi 1.10.0 | Pi | [PI-E30](fixtures/pi/PI-E30/) | package `VERSION` export | `sce-pi-extension.ts:221` | no | no | no | cause of the failed `import.meta.resolve` unverified | P3 |
| 14 | No version-drift canary; Claude, Codex and Pi pins lag the installed versions, and the OpenCode type pin is still 1.15.4 | all | §1 of each report | this report's tooling | `scripts/`, CI | no | no | no | needs credentials and model spend | P2 |
| 15 | **Done by synchronous bus-event persistence.** Final assistant text is lost when a `--standalone` OpenCode process exits right after the turn: awaiting an async child inside the plugin's `for await` loop stops later events from being delivered before exit | OpenCode | [OC-E30P](fixtures/opencode/OC-E30P/), [OC-E33](fixtures/opencode/OC-E33/) (SCE lost the final text in 13 of 20 standalone runs and 0 of 20 server runs; `execFileSync` per record kept everything delivered in every normal, SIGINT, host-kill, CLI-kill and server run; a synchronous `process.on("exit")` flush lost everything on a host kill); fix verified in [OC-E37](fixtures/opencode/OC-E37/) (20/20 standalone and 10/10 server runs, 0 delivered records missing) | bus events; native `opencode.db` for recovery by assistant `msg_` | `opencode-sce-agent-trace-plugin.ts` event loop | no | no | no | resolved: each step, text and reasoning record now persists through a synchronous `sce` child (10 s timeout). Remaining: a host SIGKILL can lose the one in-flight record; each record blocks the plugin host's event loop; hook records stay asynchronous; a SIGKILL leaves no turn outcome even in `opencode.db` | done |
| 16 | Claude compaction requests are not captured: they exist only in `subagents/model-calls/*.record` | Claude | [CL-E36](fixtures/claude/CL-E36/) | `model_call` attachment `came{requestId, usage}` | `claude_observation.rs:451` (`subagent_transcripts_in`) | yes | yes | yes | the file format is undocumented; no `msg_` id | P1 |
| 17 | Fork copies of interrupted Claude messages produce a second `claude_model_usage` row (counters 0) for the same `message_id` | Claude | [CL-E36](fixtures/claude/CL-E36/) | `requestSessionId != sessionId` marks copies | `claude_transcript.rs:157` | yes | maybe | maybe | provisional snapshots also need a state; content addressing alone cannot tell a copy from a new snapshot | P1 |
| 18 | No turn/request execution contract outside Claude; per-harness keys, attempts, provisional usage, unattributed requests and session-level consumption are not modeled | all | [execution-contract-validation.md](execution-contract-validation.md) §10 | §5–§8 there | `AgentObservationPayload`, hooks/plugins, export contract | yes | yes | yes | replaces the turn-key risk of #4/#5 | P1 |

## 6. Observation from running the research

While parallel agents ran in this checkout, the SCE Claude mutation-scope
adapter of the checkout itself denied **every** mutation-capable tool call (Bash,
Write, and unknown tools such as agent messaging) for several minutes.
`.git/sce/claude-mutation-scope-state.json` held `recovery_pending: true` with
one `active` attempt from a long-running Bash call. Per the Blocked rule in
[claude-mutation-scope-health.md](../../cli/claude-mutation-scope-health.md), an
active attempt is never inferred stale, so nothing could run until it finished.
It cleared by itself when that call completed. What set `recovery_pending` was
not established. This is designed fail-closed behavior, but its cost with
concurrent agents (one long-running tool blocks all others in the checkout)
should be weighed alongside #2.
