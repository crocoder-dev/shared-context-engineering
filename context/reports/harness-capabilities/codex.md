# Codex CLI capability report

Evidence for what OpenAI Codex CLI 0.177.4 exposes and what SCE's Codex integration
captures. Method: [experiment-methodology.md](experiment-methodology.md). Fixtures:
[`fixtures/codex/`](fixtures/codex/). Environment and isolation:
[`fixtures/codex/ENVIRONMENT.md`](fixtures/codex/ENVIRONMENT.md).

## 1. Verified environment

| Item | Value |
|---|---|
| Harness | `codex-cli 0.177.4`. The npm launcher `@openai/codex/bin/codex.js` runs the native `@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex` |
| OS / runtime | NixOS 26.05, Linux 6.18.37 x86_64. Lab MCP server on bun 1.3.13 |
| Modes exercised | `codex exec --json` (headless), `exec resume`, `exec fork`, and the interactive TUI under tmux (default daemon, plus `--no-daemon`) |
| Model / provider | `gpt-6-luna` at effort `low`, provider `openai` (ChatGPT auth). One TUI turn used `gpt-5.6-luna` at `low` after `/model` |
| Date / SCE commit | 2026-12-13 / `49ca7816`, using `sce 0.4.0-pre-alpha-v18` |
| SCE pins | Context and fixtures pin **codex-cli 0.153.4** (`cli/src/services/hooks/codex_mutation_scope/fixtures/NOTES.md:16-21`, `context/cli/codex-mutation-scope-integration.md:10-11`, `context/overview.md:17`) |

## 2. Integration interfaces

- **Command hooks.** These are configured in project `.codex/hooks.json` or in `$CODEX_HOME/hooks.json`.
  - Feature flag `hooks` is stable and on. `plugin_hooks` is `removed`.
  - The TUI `/hooks` dialog lists **14 events**. Every one of them was delivered at runtime (see §3).
  - The two events new since 0.153.4 are `PreModelRequest` and `PostModelRequest`. 0.153.4 had 12 events, per `NOTES.md:281`.
- **Hook trust.**
  - Hooks that are not trusted are skipped silently in `exec`: no hook ran and no warning appeared ([CX-E25-untrusted](fixtures/codex/CX-E25-untrusted/)).
  - Trust is stored in `config.toml` as `[hooks.state."<abs hooks.json>:<event_snake>:<group>:<handler>"] trusted_hash = "sha256:…"`.
  - That entry is written by the TUI "Hooks need review → Trust all" dialog or by `/hooks` → `t`.
  - For non-interactive runs, `--dangerously-bypass-hook-trust` (on `exec` and the TUI) runs hooks without stored trust. When it is set, exec JSON emits an `error` item saying hooks run unreviewed.
  - No `trust` subcommand exists. `exec --trust` trusts the *project* (MCP and sandbox), not hooks.
- **Hook timeouts.** Codex clamps the `SessionEnd` and `Interrupt` hook timeouts to 3 s and reports the clamp as an exec JSON `error` item.
- **Structured output.** `codex exec --json` emits `thread.started`, `turn.started`, `item.started`, `item.completed` and `turn.completed{usage}`.
  - Item types seen: `command_execution{exit_code,status}`, `file_change{changes[]}`, `mcp_tool_call`, `collab_tool_call`, `agent_message{phase}` and `error`.
- **Session artifacts.** Rollouts are written to `$CODEX_HOME/sessions/YYYY/MM/DD/rollout-*-<thread>.jsonl`.
  - Record types: `session_meta`, `turn_context`, `world_state`, `response_item` (message, custom_tool_call, reasoning, additional_tools), `event_msg` (`task_started`, `item_completed`, `token_count`, `turn_aborted`, `task_complete`), `token_usage_record` and `compacted`.
  - SQLite state lives alongside them: `state_5`, `thread_history_1`, `turn_metadata_1` and `logs_2`.
  - `logs_2` stayed empty.
- **Tool surface.** `gpt-6-luna` runs in `code_mode_only`. The model calls a JavaScript `exec` custom tool, which calls nested tools.
  - Hooks still see normalized tool names: `Bash` (from `exec_command`), `apply_patch`, `mcp__<server>__<tool>`, `list_mcp_resources`, `read_mcp_resource`, `collaborationspawn_agent` and `collaborationwait_agent`.
  - Nested calls use ids of the form `exec-<uuid>`. The rollout records only the outer `call_*` id ([CX-E07](fixtures/codex/CX-E07/)).
- **MCP.** Configured under `[mcp_servers.<name>]`.
  - The server receives `_meta.callId` equal to the hook `tool_use_id`, and `x-codex-turn-metadata` carrying the session id ([CX-E09](fixtures/codex/CX-E09/)).
- **Daemon.** The interactive TUI starts an app-server daemon by default, and hooks execute inside it ([CX-E27](fixtures/codex/CX-E27/)).

## 3. Native event inventory

All events below were delivered as command-hook stdin in 0.177.4. Common fields are
`session_id`, `cwd`, `transcript_path` and `hook_event_name`. Most events also carry `model` and
`permission_mode`, and turn events carry `turn_id`.

| Event | Trigger | Blocks? | Modifies? | On failure (exit 1 / bad JSON / timeout) | On cancel | Interactive | Headless | Evidence |
|---|---|---|---|---|---|---|---|---|
| SessionStart | first prompt (lazy in TUI); `source` = startup / resume / fork / compact | no | unknown | unverified | n/a | yes | yes | [E23](fixtures/codex/CX-E23/), [E20](fixtures/codex/CX-E20/) |
| UserPromptSubmit | prompt submitted; has `prompt` | exit 2 blocks (binary string) | unknown | exit 1 → ignored | n/a | yes | yes | [E25](fixtures/codex/CX-E25/) |
| PreModelRequest | each model request; `kind` = sampling / foreground_compaction, plus `request_id`, `attempt_number`, `thread_id` | unknown | no | unverified | n/a | yes | yes | [E29](fixtures/codex/CX-E29/) |
| PostModelRequest | request completed; `status`, `error`, `token_usage`, `response_id` | no | no | unverified | not seen after SIGINT | yes | yes | [E29](fixtures/codex/CX-E29/) |
| PreToolUse | before Bash / apply_patch / MCP / collab / resource tools | yes: `permissionDecision:"deny"`+reason, or exit 2 | yes: `allow`+`updatedInput` rewrote the command | **fail-open** (command ran) | n/a | yes | yes | [E07](fixtures/codex/CX-E07/), [E25](fixtures/codex/CX-E25/) |
| PermissionRequest | approval needed (escalation, MCP approval); `tool_input.description`, **no tool_use_id** | documented in strings only | unknown | unverified | n/a | unverified | yes | [E28](fixtures/codex/CX-E28/) |
| PostToolUse | tool returned normally; `tool_response` is a string (Bash / apply_patch) or an object (MCP) | documented in strings only ("blocked the tool result") | unknown | unverified | **absent** | yes | yes | [E01](fixtures/codex/CX-E01/), [E09](fixtures/codex/CX-E09/) |
| PreCompact / PostCompact | `/compact`; `trigger:"manual"`, no summary | unknown | no | unverified | n/a | yes | not run | [E20](fixtures/codex/CX-E20/) |
| SubagentStart / SubagentStop | child thread spawn / child turn end; `agent_id`, `agent_type`; Stop has `agent_transcript_path` and `last_assistant_message` | unknown | unknown | unverified | unverified | unverified | yes | [E18](fixtures/codex/CX-E18/) |
| Stop | turn end; `last_assistant_message`, `stop_hook_active` | exit 2 continuation (strings) | unknown | bad JSON → ignored | absent on interrupt | yes | yes | [E25](fixtures/codex/CX-E25/) |
| Interrupt | SIGINT (exec) or Esc (TUI) during a turn; carries `turn_id` only | unknown | no | unverified | is the cancel signal | yes | yes | [E21](fixtures/codex/CX-E21/) |
| SessionEnd | exec exit, exec SIGINT, or daemon shutdown; `reason:"other"` in every case seen; no `model` | no | no | unverified | fires (`other`) | only on daemon exit | yes | [E21](fixtures/codex/CX-E21/), [E27](fixtures/codex/CX-E27/) |

## 4. Experiment results

| ID | Outcome | Fixture |
|---|---|---|
| E01 | Read happens through `Bash cat`. Pre/Post fired. `tool_response` is stdout only | [CX-E01](fixtures/codex/CX-E01/) |
| E02 | PostToolUse fired with stderr text. Exit code 1 appears only in exec JSON | [CX-E02](fixtures/codex/CX-E02/) |
| E03 | `apply_patch` Pre/Post with the same `exec-` id. Input is the freeform patch | [CX-E03](fixtures/codex/CX-E03/) |
| E04 | PreToolUse only, no PostToolUse. The verification error appears only in the rollout | [CX-E04](fixtures/codex/CX-E04/) |
| E05 | Pre/Post(Bash), exit 0 in exec JSON | [CX-E05](fixtures/codex/CX-E05/) |
| E06 | PostToolUse fired. `exit_code:3` appears only in exec JSON (one run, corroborated by E02 and E13) | [CX-E06](fixtures/codex/CX-E06/) |
| E07 | Hook deny, 2 of 2 runs: no PostToolUse and no side effect. The reason reaches the model | [CX-E07](fixtures/codex/CX-E07/) |
| E08 | Covered by E21 (`sleep 60` interrupted) | [CX-E21](fixtures/codex/CX-E21/) |
| E09 | `mcp__lab__lab_ok` Pre/Post. The id matches the MCP `callId`. Resource tools are hookable too | [CX-E09](fixtures/codex/CX-E09/), [res](fixtures/codex/CX-E09-resources/) |
| E10 | MCP `isError`: PreToolUse only, although the server log proves the body ran | [CX-E10](fixtures/codex/CX-E10/) |
| E11 | `apply_patch` Add File with an absolute path | [CX-E11](fixtures/codex/CX-E11/) |
| E12 | `rm` is visible only as a command string | [CX-E12](fixtures/codex/CX-E12/) |
| E13 | Write then `false`: PostToolUse fired with no status, and the file was modified | [CX-E13](fixtures/codex/CX-E13/) |
| E14 | One `apply_patch` edited 2 files. True parallel tool calls were not reproduced | [CX-E14](fixtures/codex/CX-E14/) |
| E15 | `$lab-echo`: no hook marks the skill. The rollout `<skill>` message is tagged `skills.selected_skill_instructions` | [CX-E15](fixtures/codex/CX-E15/) |
| E16 | Mention only: no tools and no injection | [CX-E16](fixtures/codex/CX-E16/) |
| E17 | `$sce-handover` ran. SCE stored only the prompt and final text | [CX-E17](fixtures/codex/CX-E17/) |
| E18 | Spawn and wait tools fired, then SubagentStart/Stop. Child tool and model events carry `agent_id` (a first attempt did not spawn) | [CX-E18](fixtures/codex/CX-E18/) |
| E19 | `/model` switch (TUI): later payloads show the new `model`. No switch event | [CX-E19](fixtures/codex/CX-E19/) |
| E20 | `/compact`: PreCompact, compaction model request, PostCompact, then SessionStart(`compact`) | [CX-E20](fixtures/codex/CX-E20/) |
| E21 | SIGINT, 2 of 2 runs: Interrupt then SessionEnd(other), exit 1. TUI Esc: Interrupt, **but the command kept running and wrote its file about 42 s later** | [CX-E21](fixtures/codex/CX-E21/) |
| E22 | SIGKILL: no Interrupt and no SessionEnd. The rollout is truncated | [CX-E22](fixtures/codex/CX-E22/) |
| E23 | Resume keeps the id (`source:resume`). Fork gets a new id, and the parent appears only in rollout `forked_from_id` | [CX-E23](fixtures/codex/CX-E23/) |
| E24 | The sandbox blocks `.git` writes. With full access, the commit produced an SCE `agent_traces` row | [CX-E24](fixtures/codex/CX-E24/) |
| E25 | exit 1, bad JSON and timeout are fail-open and silent. exit 2 blocks. `updatedInput` rewrite works | [CX-E25](fixtures/codex/CX-E25/) |
| E26 | A human write is folded into SCE `ineligible_unscoped` at the next boundary | [CX-E26](fixtures/codex/CX-E26/) |
| E27 | TUI delivers the same events, but SessionEnd fires only when the daemon exits | [CX-E27](fixtures/codex/CX-E27/) |
| E28 | Escalation: PermissionRequest, then auto-reject in exec. MCP under `never` approval: PermissionRequest, then the call fails | [CX-E28](fixtures/codex/CX-E28/) |
| E29 | Sum of per-request `token_usage` equals `turn.completed.usage` exactly, in the first turn of a new thread only: exec usage is thread-cumulative ([CX-E34](fixtures/codex/CX-E34/)) | [CX-E29](fixtures/codex/CX-E29/) |
| E30 | SCE setup loads and works on 0.177.4. Doctor validates trust. 0 `agent_observations` | [CX-E30](fixtures/codex/CX-E30/) |

## 5. Identifier & timestamp semantics

- **Session and thread ids.**
  - `session_id` is the UUIDv7 thread id. It equals `thread_id` in model-request events and appears in the rollout filename.
  - Resume reuses it. Fork creates a new one ([CX-E23](fixtures/codex/CX-E23/)).
  - Subagents keep the parent `session_id`, and `agent_id` is the child thread id ([CX-E18](fixtures/codex/CX-E18/)).
- **Turn ids.** `turn_id` is a UUIDv7 per turn. A subagent turn has its own `turn_id`.
- **Tool ids.**
  - Hook `tool_use_id` for nested code-mode tools is `exec-<uuid>`, stable from Pre to Post and equal to the MCP `_meta.callId`.
  - Collaboration tools use `call_<hex>`.
  - The rollout `custom_tool_call.call_id` identifies the outer JS `exec`, not the nested tool.
- **Model-request ids.** `request_id` (UUID) is per model request and `attempt_number` counts retries. `response_id` (`resp_…`) appears in PostModelRequest and in the rollout `token_usage_record`.
- **Timestamps.**
  - Hook payloads carry **no native timestamps**. Only the capture `recv_ts` is available.
  - Rollout lines have `timestamp`. Items have `started_at_ms` and `completed_at_ms`. `task_complete` has `duration_ms` and `time_to_first_token_ms`.
  - SCE rows carry `created_at` and `generated_at_unix_ms`.
- **Hook concurrency.** Hooks run concurrently. Two captures shared a `seq` ([CX-E27](fixtures/codex/CX-E27/)), and a model request can complete after the PreToolUse it streamed.

## 6. Usage accounting semantics

- `PostModelRequest.token_usage` reports **one model request**. Its fields are `input_tokens`, `cached_input_tokens`, `cache_write_input_tokens`, `output_tokens`, `reasoning_output_tokens` and `total_tokens`.
  - In runA, six requests summed exactly to exec `turn.completed.usage` ([CX-E29](fixtures/codex/CX-E29/)). That holds only because runA was the thread's first turn: **`turn.completed.usage` is thread-cumulative**. It includes earlier turns, resumed history and a fork's parent history, and it excludes compaction requests ([CX-E34](fixtures/codex/CX-E34/) X5a, X5b, X6).
- Retries keep `request_id` and increment `attempt_number`. Failed attempts emit `PostModelRequest{status: failed, error}` with no usage and no `response_id` ([CX-E34](fixtures/codex/CX-E34/) X7b). A retry that then succeeds was not reproduced.
- `token_count.total_token_usage` excludes compaction requests; `token_usage_record.thread_token_usage` includes them ([CX-E34](fixtures/codex/CX-E34/) X6).
- `input_tokens` **includes** `cached_input_tokens`. The TUI exit banner reports input net of cache.
- Compaction requests also emit PostModelRequest with `kind:"foreground_compaction"`. Subagent requests carry the child `thread_id` and `agent_id`.
- Rollout fields:
  - `token_usage_record.usage` is per request. `turn_token_usage` and `thread_token_usage` are cumulative.
  - `token_count.info.last_token_usage` is per request. `total_token_usage` is cumulative for the thread.
  - Summing `total_*` double-counts.
- Dedup key: `response_id`, or `request_id`+`attempt_number`.
- No cost field exists anywhere. The rate-limit percentage is available only in rollout `token_count.rate_limits`.

## 7. Lifecycle & reliability limitations

- PostToolUse is absent in these cases:
  - failed `apply_patch` ([CX-E04](fixtures/codex/CX-E04/))
  - MCP `isError` ([CX-E10](fixtures/codex/CX-E10/))
  - hook-denied calls
  - rejected escalations
  - interrupted calls
- Bash PostToolUse carries no exit status, and sandbox denials show up only as stderr text.
- A TUI Esc interrupt leaves the shell command running as a "background terminal". Its later file write has no hook ([CX-E21](fixtures/codex/CX-E21/)).
- Interactive `/quit` does not fire SessionEnd. The daemon keeps the thread until the daemon itself exits.
- `SessionEnd.reason` was `other` for normal exit, SIGINT and daemon stop. SIGKILL emits nothing.
- Hook failures (exit 1, malformed JSON, timeout) fail open with no exec JSON, rollout or log record. Only exit-2 blocks appear in stderr ([CX-E25](fixtures/codex/CX-E25/)).
- Untrusted hooks are skipped silently. Trust hashes change whenever a handler command changes.

## 8. Current SCE coverage

`sce setup --codex` writes `.codex/hooks.json`, a wrapper script, and `.agents/skills`.
It writes no `config.toml`, feature flag or trust entry (`cli/src/services/setup/install.rs:613-615,678-693`).
It registers 10 handlers across 7 events (`cli/src/services/codex_hook_config.rs:37-56`). There are no
registrations for SessionStart, SubagentStart, PermissionRequest, Pre/PostCompact, or Pre/PostModelRequest.

| Capability | Capture | Persist | Export | Code refs |
|---|---|---|---|---|
| Prompt / final assistant text | complete | `messages` + `parts`, `cx_<sid>`, `cx:<turn>:user\|assistant` | eligible (no harness filter) | `hooks/codex/user_prompt_submit.rs:203-245`, `stop.rs:321-370`, `sync/sync.rs:250-286` |
| apply_patch diffs | complete for successful patches | `diff_traces` (model_id, `tool_name:"codex"`, synthetic hunk line numbers) | local only | `hooks/codex/apply_patch/mod.rs:168-193`, `normalize.rs:148-189` |
| Bash policy | PreToolUse(Bash) deny | none | n/a | `hooks/codex/bash_policy.rs:419-455` |
| Mutation scopes | Bash + apply_patch Pre/Post, Stop, Interrupt, SubagentStop, SessionEnd | `mutation_trace_*` and scope provenance(model_id) | local only | `hooks/codex_mutation_scope/events.rs:207,243-314`, `lifecycle.rs:146-195` |
| Commit attribution | post-commit | `agent_traces` (ai `model_id`, `cx_` session URLs) | eligible | `services/agent_trace/evidence.rs:139-149` |
| Observations (session, model, usage, subagent, compaction, permission) | **missing** | **0 rows**; every `AgentObservationPayload` variant is `Claude*` | n/a | `agent_trace_db/mod.rs:203-358`, `hooks/claude_observation.rs:707` |
| MCP / resource tools | ignored (untracked) | its side effects become `ineligible_unscoped` | n/a | `codex_mutation_scope/events.rs:207-218`, [CX-E30](fixtures/codex/CX-E30/) |
| Trust / health | doctor checks `trusted_hash` and agrees with 0.177.4 TUI trust | n/a | n/a | `services/codex_hook_trust.rs:33-79`, [CX-E30](fixtures/codex/CX-E30/) |

Drift check:

- The 0.153.4 assumptions still hold on 0.177.4: field names, `exec-` ids, the absence of PostToolUse on failures, the `collaboration*` names, and the trust key format ([CX-E30](fixtures/codex/CX-E30/)).
- New events and code-mode tool routing did not break SCE.
- One gap: a TUI Esc interrupt lets a command mutate the tree *after* SCE abandoned its scope on Interrupt. SCE then classifies that write as unscoped (inferred from [CX-E21](fixtures/codex/CX-E21/) and [CX-E26](fixtures/codex/CX-E26/); not run against SCE hooks).

## 9. Potential additional capture paths

- **Model-request events.** `PostModelRequest` gives model id, per-request usage, `response_id`, status and errors, and retry attempt. It covers sampling and compaction requests and carries the subagent `agent_id`. This is the Codex equivalent of Claude model-usage observations.
- **Session and lifecycle events.** `SessionStart{source,model}`, `SessionEnd{reason}`, `Interrupt`, `SubagentStart`, `SubagentStop{agent_transcript_path}`, `Pre/PostCompact{trigger}` and `PermissionRequest` are all delivered but unregistered.
- **Rollout tail.** Reading the rollout through `transcript_path` would add:
  - effort (`turn_context`)
  - context window
  - skill injection (`content_item_kinds`)
  - `turn_aborted`
  - fork and subagent parent ids
  - `duration_ms` and `time_to_first_token_ms`
- **Exec JSON.** `exit_code` is available headless only.
- **MCP.** `mcp__*` Pre/Post hooks carry server, tool, args and result, which would allow attributing MCP side effects.

## 10. References

- Fixtures: `fixtures/codex/CX-E01` … `CX-E30` (E08 is covered by E21), plus `CX-E09-resources` and [`ENVIRONMENT.md`](fixtures/codex/ENVIRONMENT.md).
- Tooling: [`tooling/codex-capture-hook.sh`](tooling/codex-capture-hook.sh).
- Upstream: the installed package (`@openai/codex@0.177.4`, `@openai/codex-linux-x64`) ships no docs or schemas. Evidence comes from:
  - `codex --help`, `codex exec --help` and `codex features list`
  - the TUI `/hooks` event descriptions
  - strings in the native binary, for example "PreToolUse hook returned unsupported permissionDecision:ask", "PermissionRequest hook returned unsupported updatedInput" and "PostToolUse hook blocked the tool result"
- Prior SCE probe set (0.153.4): `cli/src/services/hooks/codex_mutation_scope/fixtures/NOTES.md`.
