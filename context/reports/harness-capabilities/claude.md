# Claude Code: harness capabilities and SCE coverage

Current-state report for Claude Code 2.1.346. Evidence lives in
[`fixtures/claude/`](fixtures/claude/); method in
[`experiment-methodology.md`](experiment-methodology.md).

## 1. Verified environment

| Item | Value |
|---|---|
| Harness | Claude Code `2.1.346`, native binary `~/.bun/install/global/node_modules/@anthropic-ai/claude-code-linux-x64/claude` (bun global install, symlinked as `~/.bun/bin/claude`) |
| OS / runtime | Linux 6.18.37 (NixOS); hooks run as bash + jq 1.8.1; lab MCP server on bun 1.3.13 |
| Modes exercised | headless `claude -p --output-format stream-json --verbose --include-hook-events` (+ `--include-partial-messages` once); interactive TUI under tmux (CL-E27) |
| Model / provider | `claude-haiku-5-5` (sonnet `claude-sonnet-5-5` for E19 and in E27); Anthropic first-party, claude.ai login |
| SCE | `sce 0.4.0-pre-alpha-v18`, checkout commit `49ca7816`; date 2026-12-13 |
| Isolation | real `~/.claude` with `--setting-sources project,local`, `--strict-mcp-config`; no credential copy. Details and global state touched: [ENVIRONMENT.md](fixtures/claude/ENVIRONMENT.md) |

## 2. Integration interfaces

- **Command hooks** in settings (`hooks.<Event>[].hooks[]`, `type: command`, optional `matcher`, `timeout`). stdin = JSON payload; exit 2 blocks; JSON stdout (`hookSpecificOutput.permissionDecision`) decides `PreToolUse`. This is what SCE uses.
- **Hook visibility in structured output**: `--include-hook-events` adds `system:hook_started` / `system:hook_response` (exit code, stdout, stderr, `outcome`) to stream-json ([CL-E25](fixtures/claude/CL-E25/)).
- **Structured CLI output**: `-p --output-format stream-json` (`system:init`, `assistant`, `user`, `result`, `system:task_*`, `system:compact_boundary`, `system:vcs_state_changed`, `system:informational`); `--include-partial-messages` adds raw `stream_event` (message_start / content_block_delta / message_delta) ([CL-E29](fixtures/claude/CL-E29/)).
- **Session artifacts**: `~/.claude/projects/<encoded-cwd>/<session>.jsonl`, `<session>/subagents/agent-<id>.jsonl` + `.meta.json`; `~/.claude.json` per-project last-session metrics (interactive only).
- **In-process "hooks module" plugins** exist (SCE ships `.claude/skills/sce-info/hooks/register.ts` using `EngineInterface` from `'claude-code'`); not exercised here. unverified: whether they receive tool events.
- MCP: `tools/call` requests carry `_meta["claudecode/toolUseId"]` equal to the hook `tool_use_id` ([CL-E09](fixtures/claude/CL-E09/)).
- Upstream docs in the package: none besides `--help` and `node_modules/@anthropic-ai/claude-code/sdk-tools.d.ts` (tool input/output schemas). The authoritative event list is the TUI settings warning ([startup-warning.txt](fixtures/claude/CL-E27/startup-warning.txt)).

## 3. Native event inventory (2.1.346)

35 valid hook events per the startup warning. `prompt_id` is present on almost all events (absent on `SessionStart` except `compact`). `model` + `context_window` + `effort` are new on tool-context events vs the 2.1.337 SCE fixtures.

| Event | Source | Trigger | Blocks? | Modifies? | On failure | On cancel | Interactive | Headless | Evidence |
|---|---|---|---|---|---|---|---|---|---|
| SessionStart | hook | startup / resume / fork / compact | no | context | n/a | n/a | yes (+`model`) | yes (`model` only on compact) | CL-E01, CL-E23, CL-E20 |
| SessionEnd | hook | exit | no | no | n/a | SIGINT/SIGTERM/SIGHUP → `reason: other`; SIGKILL none | `prompt_input_exit` | `other` | CL-E21, CL-E22, CL-E27 |
| UserPromptSubmit | hook | prompt, incl. `<task-notification>` | yes | context | n/a | n/a | yes | yes | CL-E18 |
| UserPromptExpansion | hook | slash command / skill typed by user | yes | — | n/a | n/a | yes | yes | CL-E15, CL-E17 |
| PreToolUse | hook | before tool after input validation; also before permission rules | yes (exit 2 / JSON deny) | input | fail-open (exit≠2, timeout) | n/a | yes | yes | CL-E07, CL-E25 |
| PermissionRequest | hook | permission needed (no `tool_use_id`) | yes | decision | — | — | yes | yes, then auto-deny | CL-E27, CL-E28 |
| PostToolUse | hook | tool success (incl. timeout→background) | feedback | output | — | — | yes | yes | CL-E05, CL-E08 |
| PostToolUseFailure | hook | tool error / nonzero exit / MCP isError | — | — | — | not on SIGINT/Esc | yes | yes | CL-E06, CL-E10 |
| PostToolBatch | hook | after each tool batch; includes validation errors, denials | feedback | — | — | not on abort | yes | yes | CL-E04, CL-E07 |
| Stop | hook | turn end (`model`, `last_assistant_message`) | yes | — | — | not on SIGINT | yes | yes | CL-E01 |
| StopFailure | hook | API-error turn end | — | — | — | — | — | not produced | unverified: no API error occurred |
| Interrupt | hook | user Esc (`reason: stop`) or permission reject (`reason: permission_denied`), `via: terminal` | — | — | — | — | yes | not on SIGINT | CL-E27, CL-E21 |
| MessageDisplay | hook | assistant text shown (`turn_id`, `message_id`, `index`, `final`, `delta`) | — | — | — | — | yes | yes | CL-E01 |
| SubagentStart / SubagentStop | hook | Agent tool / internal compaction agent | Stop: yes | — | — | — | yes | yes | CL-E18, CL-E20 |
| PreCompact / PostCompact | hook | `/compact` (manual); auto | Pre: yes | — | — | — | yes | yes | CL-E20, CL-E27 |
| PreModelSwitch / PostModelSwitch | hook | `/model` only | Pre: yes | — | — | — | yes | not on `--resume --model` | CL-E27, CL-E19 |
| Notification | hook | permission prompt (~6 s idle) | — | — | — | — | yes | no | CL-E27 |
| ConfigChange | hook | settings file changed during session | yes | — | — | — | yes (`user_settings`) | — | CL-E27 |
| CwdChanged, PreSkillShellCommand, TaskCreated/Completed, Setup | hook | see 2.1.337 fixtures | — | — | — | — | — | not triggered here | prior fixtures only |
| FileChanged, InstructionsLoaded | hook | file watch / instruction load | — | — | — | — | not fired | not fired | CL-E26 (unmatched registration) |
| DirectoryAdded, Elicitation(Result), TeammateIdle, WorktreeCreate/Remove | hook | special setups | — | — | — | — | — | not run | unverified |
| stream-json `result` | CLI | end of each turn result | — | — | `error_during_execution` | `terminal_reason: aborted_tools` | — | yes | CL-E21 |
| transcript JSONL | file | every record | — | — | — | partial on SIGKILL | yes | yes | CL-E01, CL-E22 |

## 4. Experiment results

| ID | Outcome | Fixture |
|---|---|---|
| E01 | Read ok; transcript = one record per content block, plus `api-request`, `cost-state`, `tools-used`, `queue-operation` records | [CL-E01](fixtures/claude/CL-E01/) |
| E02 | PreToolUse → PostToolUseFailure(Read) | [CL-E02](fixtures/claude/CL-E02/) |
| E03 | Edit with `structuredPatch` in tool_response | [CL-E03](fixtures/claude/CL-E03/) |
| E04 | Invalid Edit: **no PreToolUse, no PostToolUseFailure**; only PostToolBatch has the error | [CL-E04](fixtures/claude/CL-E04/) |
| E05 | Bash ok; response `{stdout,stderr,interrupted,…}`, no exit code | [CL-E05](fixtures/claude/CL-E05/) |
| E06 ×2 | nonzero → PostToolUseFailure, exit code only in `error` text | [CL-E06](fixtures/claude/CL-E06/) |
| E07 ×2 | deny rule: PreToolUse fires, then refusal in PostToolBatch + `result.permission_denials`; file absent; no PermissionDenied | [CL-E07](fixtures/claude/CL-E07/) |
| E08 | `sleep 30 && …` blocked by validator; `tail -f` at timeout moved to a background task (PostToolUse `timedOutAfterMs`, `backgroundTaskId`); `-p` waited for it | [CL-E08](fixtures/claude/CL-E08/) |
| E09/E10 | MCP ok / isError→PostToolUseFailure; `mcp_server` field; `toolUseId` in MCP `_meta` | [CL-E09](fixtures/claude/CL-E09/), [CL-E10](fixtures/claude/CL-E10/) |
| E11–E13 | create, `rm`, write-then-exit-4: shell side effects invisible except command text | [CL-E11](fixtures/claude/CL-E11/), [CL-E12](fixtures/claude/CL-E12/), [CL-E13](fixtures/claude/CL-E13/) |
| E14 | two Writes in one API message executed sequentially, one PostToolBatch | [CL-E14](fixtures/claude/CL-E14/) |
| E15 | `/lab-echo` → UserPromptExpansion (no Skill tool); model-invoked → Skill tool + injected SKILL.md user message | [CL-E15](fixtures/claude/CL-E15/) |
| E16 | mention only: no events | [CL-E16](fixtures/claude/CL-E16/) |
| E17 | `/handover` → expansion → Skill(sce-handover) | [CL-E17](fixtures/claude/CL-E17/) |
| E18 | Agent async by default; Stop before SubagentStop; task-notification UserPromptSubmit opens 2nd turn | [CL-E18](fixtures/claude/CL-E18/) |
| E19 | `--resume --model sonnet`: no switch hook; Stop.model changes | [CL-E19](fixtures/claude/CL-E19/); `/model` in [CL-E27](fixtures/claude/CL-E27/) |
| E20 | manual compact in `-p` works: Pre/PostCompact, internal SubagentStop, SessionStart(compact) | [CL-E20](fixtures/claude/CL-E20/) |
| E21 ×3 | SIGINT: SessionEnd(other) only; no Post*/Stop/Interrupt; MCP server got no cancel | [CL-E21](fixtures/claude/CL-E21/) |
| E22 | SIGKILL: no SessionEnd; transcript ends at tool_use; MCP server orphaned | [CL-E22](fixtures/claude/CL-E22/) |
| E23 | resume keeps id; fork → new id, `source: fork`, copied records with `requestSessionId` | [CL-E23](fixtures/claude/CL-E23/) |
| E24 | test + commit; stream `vcs_state_changed` | [CL-E24](fixtures/claude/CL-E24/) |
| E25 | exit 1 / timeout / garbage fail open; exit 2 blocks; missing `sce` silently disables SCE policy | [CL-E25](fixtures/claude/CL-E25/) |
| E26 | human edit: no hook; only re-Read shows it | [CL-E26](fixtures/claude/CL-E26/) |
| E27 | interactive: event list, approve/reject, Interrupt, /model, Esc, /compact, /exit | [CL-E27](fixtures/claude/CL-E27/) |
| E28 | headless PermissionRequest then auto-deny | [CL-E28](fixtures/claude/CL-E28/) |
| E29 | stream-json `assistant` usage is provisional; transcript/`message_delta` final | [CL-E29](fixtures/claude/CL-E29/) |
| E30 | SCE integration loads and persists on 2.1.346 | [CL-E30](fixtures/claude/CL-E30/) |

Not run: StopFailure (needs API error), PermissionDenied (auto-mode classifier never denied; the auto-mode Write in CL-E27 was allowed), auto-compaction (token budget), competing hook denial on top of SCE policy (prior fixture `cli/src/services/hooks/claude_mutation_scope/fixtures/probe06-*`), Elicitation, worktrees, teammates.

## 5. Identifier and timestamp semantics

- `session_id` (UUID): stable across `--resume`; `--fork-session` mints a new id, `SessionStart.source: fork`, no parent field in hooks; transcript copies carry `requestSessionId` = parent ([CL-E23](fixtures/claude/CL-E23/)).
- `prompt_id`: one per user prompt, shared by every event of that turn, including subagent events and `SessionEnd` (last prompt). The task-notification turn gets a new `prompt_id` ([CL-E18](fixtures/claude/CL-E18/)).
- `tool_use_id` (`toolu_…`): stable across PreToolUse / Post* / PostToolBatch / transcript / MCP `_meta`; absent on `PermissionRequest`.
- `agent_id`: on subagent tool events, SubagentStart/Stop; parent link only via `prompt_id` and the meta file `toolUseId` / task-notification `<tool-use-id>`.
- `MessageDisplay.message_id` / `turn_id` are UUIDs, not the API `msg_…` id.
- Transcript: `message.id` (`msg_…`) + `requestId` (`req_…`) per API call; `api-request.id`/`timestamp` = request start; assistant record `timestamp` = record write time.
- No native timestamp in any hook payload: only local `recv_ts`. Hooks for a tool arrive within ~20–40 ms of execution in headless runs.

## 6. Usage accounting semantics

| Source | Granularity | Semantics | Evidence |
|---|---|---|---|
| transcript `assistant.message.usage` | per API message, repeated on every content-block record (`apiBlockIndex`) | final counts; `output_tokens_details.thinking_tokens`, `cache_creation.ephemeral_5m/1h`, `iterations[]` | [CL-E01](fixtures/claude/CL-E01/), [CL-E29](fixtures/claude/CL-E29/) |
| stream-json `assistant` | per content block | **provisional** (message_start counts; 16 vs final 85) | [CL-E29](fixtures/claude/CL-E29/) |
| stream-json `stream_event:message_delta` | per message | final output usage | [CL-E29](fixtures/claude/CL-E29/) |
| stream-json `result.usage` | per `-p` invocation | sum of this invocation's messages (1548 = SCE sum in E30) | [CL-E30](fixtures/claude/CL-E30/) |
| `result.total_cost_usd`, `result.modelUsage`, transcript `cost-state` | per session | **cumulative across resumes and inherited by forks** | [CL-E23](fixtures/claude/CL-E23/) |
| `result.model_usage_since_last_result` | per result | delta | [CL-E23](fixtures/claude/CL-E23/) |
| hooks | none | no token or cost field in any hook; only `context_tokens` / `estimated_cache_write_usd` on SessionStart(resume/fork) and ModelSwitch | [CL-E27](fixtures/claude/CL-E27/) |

Dedup key: `message.id` (with `requestId`). Double-count risks: summing transcript records instead of distinct `message.id`; summing `total_cost_usd`/`modelUsage` across resumed or forked runs; reading forked transcripts (parent messages copied under the new `sessionId`). Reasoning tokens are reported (`thinking_tokens`) but are a subset of `output_tokens`.

Additions from [CL-E31](fixtures/claude/CL-E31/), [CL-E35](fixtures/claude/CL-E35/) and [CL-E36](fixtures/claude/CL-E36/):

- Each assistant record links to its request: `requestRef` = `api-request.id`. A request links to its turn through the `parentUuid` chain to the nearest user record with `turnPromptId`. Fork copies rewrite `promptId` but keep `turnPromptId`.
- Compaction requests are written only to `subagents/model-calls/*.record` (`model_call` attachments with `came{requestId, usage}`, no `msg_` id). SCE does not read them.
- An interrupted streamed message can be persisted with provisional usage (`stop_reason: null`). A fork copies it with every counter set to 0, and SCE stores a second `claude_model_usage` row for the same `message_id`.
- `result.usage` sums the counters of one invocation's requests, but its `iterations` holds only the last request.

## 7. Lifecycle and reliability limitations

- Hooks are fail-open except exit 2 / JSON deny. A timed-out `PreToolUse` lets the tool run (stream `informational hook_no_verdict`). A missing `sce` makes the SCE bash policy a no-op ([CL-E25](fixtures/claude/CL-E25/)).
- Headless signal handling: SIGINT/SIGTERM give `SessionEnd(other)` but no tool completion, `Stop`, or `Interrupt`; SIGKILL gives nothing. Open tool attempts must be closed by the consumer ([CL-E21](fixtures/claude/CL-E21/), [CL-E22](fixtures/claude/CL-E22/)).
- Input-validation failures (invalid Edit, Bash validator block) skip PreToolUse and PostToolUseFailure entirely; only PostToolBatch shows them ([CL-E04](fixtures/claude/CL-E04/), [CL-E08](fixtures/claude/CL-E08/)).
- Rule denials and permission rejections fire PreToolUse with no terminal tool event ([CL-E07](fixtures/claude/CL-E07/), [CL-E27](fixtures/claude/CL-E27/)).
- Agent tool and Bash timeouts go to background tasks; `Stop` no longer means "all work for this prompt done" ([CL-E18](fixtures/claude/CL-E18/), [CL-E08](fixtures/claude/CL-E08/)).
- `-p` in an untrusted folder ignores `permissions.allow` but still runs project hooks and deny rules ([ENVIRONMENT.md](fixtures/claude/ENVIRONMENT.md)).
- Interactive `/model` writes the user settings file even when only project/local sources are loaded.
- The transcript file does not exist yet when the first `UserPromptSubmit` hook runs (known SCE `usage_capture_failed`, see `context/sce/claude-hook-payload-fixtures.md`).

## 8. Current SCE coverage

Generated `.claude/settings.json` (`sce setup --claude`) registers 25 of the 35 events: SessionStart, PostModelSwitch, PreToolUse (Bash policy + mutation scope + conversation-trace), PostToolUse (diff-trace for Write|Edit|MultiEdit|NotebookEdit, conversation-trace, mutation scope), UserPromptExpansion, PostToolBatch, PostToolUseFailure, PermissionRequest, PermissionDenied, UserPromptSubmit, Stop, StopFailure, SubagentStart, SubagentStop, PreCompact, PostCompact, SessionEnd, ConfigChange, CwdChanged, PreSkillShellCommand, TaskCreated, TaskCompleted, Notification, Setup, WorktreeRemove. Not registered: **Interrupt, MessageDisplay, PreModelSwitch, FileChanged, InstructionsLoaded, DirectoryAdded, Elicitation(Result), TeammateIdle, WorktreeCreate**.

On 2.1.346 every SCE hook exited 0 and `sce doctor` reported `ready` ([CL-E30 doctor.json](fixtures/claude/CL-E30/doctor.json)). Persisted ([db.jsonl](fixtures/claude/CL-E30/db.jsonl)):

- `messages`/`parts`: user prompt text, `cc:attempt:` (PreToolUse), `cc:result:`/`cc:tool:` (Post*), `cc:batch:` (PostToolBatch, the only record of the denied `touch`), `cc:mcp:` (with `mcp_server`), `cc:patch:`, `cc:expansion:`, `cc:subagent:<agent>:` responses, final assistant text from `Stop.last_assistant_message` (`cli/src/services/hooks/claude_transforms.rs:82`). The task-notification prompt is stored as a **user** message.
- `diff_traces`: Write/Edit patches with `model_id` from the payload's new direct `model` field (`cli/src/services/hooks/diff_trace.rs:262`).
- `mutation_trace_*`: one scope per mutation-capable tool; the denied Bash scope ends `abandoned` at Stop.
- `claude_model_state`: 0 rows in headless (SessionStart startup has no `model`).
- `agent_observations` (all `harness = claude`, all remote-eligible via `cli/src/services/agent_trace_db/remote_observation.rs:32` with field projection; export filter `cli/src/services/agent_trace_export/mod.rs:246` only drops `local-` ids):

| Type | Source event / field | Semantics |
|---|---|---|
| `claude_session_start` | SessionStart: `source`, `model` (when present), `cwd`, resume `context_tokens`/`seconds_since_last_response`/cache fields, plus `sce_version` and `claude_path_version` from `claude --version` subprocess (`claude_observation.rs:854`) | hook-derived, one per start/resume/fork/compact |
| `claude_model_switch` | PostModelSwitch `from_model`, `to_model`, `source`, `requested_model`, cache/pricing | hook-derived; not emitted for `--resume --model` |
| `claude_session_end` | SessionEnd `reason`, `prompt_id` | hook-derived; absent on SIGKILL |
| `claude_pre_compact` / `claude_post_compact` | `trigger`, `custom_instructions` / `compact_summary` | hook-derived |
| `claude_permission_request` / `claude_permission_denied` | tool_name, tool_input, suggestions, mode | hook-derived; denied only for auto-mode classifier |
| `claude_subagent_start` / `claude_subagent_stop` | agent_type, `agent_id` column, transcript path, effort | hook-derived; stop fires also for internal compaction agent |
| `claude_stop` | stop_hook_active, background_tasks, crons, permission_mode, effort, prompt_id | hook-derived turn end; **does not keep the new `model`/`context_window`** |
| `claude_user_prompt_submit` | prompt_id, permission_mode, session_title | hook-derived; also for task-notification turns |
| `claude_config_change`, `claude_cwd_changed`, `claude_pre_skill_shell_command`, `claude_task_created/completed`, `claude_notification`, `claude_setup` | event fields | hook-derived |
| `claude_model_usage` | transcript `message.usage` per distinct API message: `message_id`, `request_id`, `model_id`, `stop_reason`, input/output/cache read/creation (+5m/1h), `iterations` (`claude_transcript.rs:264`, `:311`) | **transcript-derived, per-message (not cumulative)**, read at Stop/StopFailure/UserPromptSubmit (main) and SubagentStop (subagent); SessionEnd sweeps subagents (`claude_observation.rs:296`). Id = sha256 of payload (`agent_trace_db/mod.rs:708`), so repeated block records and fork copies of completed messages dedup; fork copies of interrupted messages (counters rewritten to 0) and compaction requests are not handled ([CL-E36](fixtures/claude/CL-E36/)). `thinking_tokens` not kept |
| `claude_model_invocation_time` | earliest transcript record `timestamp` per `message_id` | transcript-derived; record write time, not `api-request` start |

Usage check: 11 distinct messages, output sum 1548 = `result.usage.output_tokens` ([CL-E30](fixtures/claude/CL-E30/)).

## 9. Potential additional capture paths

- `model` + `context_window.context_window_size` on PreToolUse/Post*/Stop/SubagentStop/PermissionRequest/Interrupt: per-turn model attribution without transcript reads; SCE stores it only in diff traces.
- `Interrupt` (reason `stop` / `permission_denied`): closes user-cancelled and rejected attempts interactively.
- `MessageDisplay`: streamed assistant text with `turn_id`.
- `PreModelSwitch`; `PostToolUse.tool_response.timedOutAfterMs` / `backgroundTaskId`; `PostToolUse(Agent).tool_response.resolvedModel`.
- Transcript `output_tokens_details.thinking_tokens`, `api-request.timestamp` (request start), `cost-state` (cumulative cost, `totalLinesAdded/Removed`), `requestedModel`, `effort`, `requestSessionId` (fork lineage), subagent `meta.json.toolUseId`.
- stream-json `result.permission_denials`, `terminal_reason`, `subagent_stats`, `vcs_state_changed` (only for SDK/`-p` drivers, not hooks).

## 10. References

- Fixtures: [ENVIRONMENT.md](fixtures/claude/ENVIRONMENT.md) and `fixtures/claude/CL-E01` … `CL-E30` (each `README.md` + `events.jsonl`; CL-E30 adds `db.jsonl`, `doctor.json`; CL-E27 adds `startup-warning.txt`).
- Tooling: [claude-capture-hook.sh](tooling/claude-capture-hook.sh), [claude-capture-settings.sh](tooling/claude-capture-settings.sh).
- Upstream (installed): `claude --help` (flags `--setting-sources`, `--include-hook-events`, `--include-partial-messages`, `--fork-session`); `@anthropic-ai/claude-code/sdk-tools.d.ts` (`BashInput.timeout`, `run_in_background`, `AgentInput`); TUI settings warning (event list).
- Prior SCE art checked: `context/sce/claude-hook-payload-fixtures.md` and `cli/src/services/hooks/fixtures/claude/README.md` (2.1.337) remain accurate except: tool-context events now carry `model`/`context_window` (and MCP events `mcp_server`), `Interrupt` and `MessageDisplay` exist, `SessionStart.source` adds `fork`, and Agent defaults to async.
