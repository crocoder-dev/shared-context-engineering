# Native harness capability matrix

What each installed harness exposes through supported interfaces (hooks,
plugin/extension APIs, structured CLI output, session files), independent of
SCE. SCE coverage is classified separately in
[sce-coverage-matrix.md](sce-coverage-matrix.md). Versions: Claude Code 2.1.346,
Codex 0.177.4, OpenCode 2.5.1, Pi 1.10.0 (2026-12-13).

Statuses: `verified` (real runtime evidence), `conditional` (verified only in
some modes, sources, or configurations), `documented-only` (docs/types/binary
strings, not observed), `unavailable` (not exposed through the investigated
interfaces), `unknown` (insufficient evidence). Each cell's exact semantics are
in the harness report; the semantic differences that matter most for parity
are listed below the table. Evidence IDs resolve to
`fixtures/<harness>/<ID>/` (CL = Claude, CX = Codex, OC = OpenCode, PI = Pi);
at most two per harness are listed.

| Capability | Claude | Codex | OpenCode | Pi | Evidence |
|---|---|---|---|---|---|
| `session.id` | verified | verified | verified | verified | CL-E01, CL-E30, CX-E01, CX-E30, OC-E01, OC-E30, PI-E01, PI-E30 |
| `session.start_event` | verified | verified | conditional | verified | CL-E23, CL-E30, CX-E27, OC-E18, OC-E27, PI-E23 |
| `session.end_event_normal` | verified | conditional | verified | verified | CL-E01, CL-E27, CX-E01, CX-E27, OC-E01, OC-E30, PI-E21 |
| `session.end_reason` | verified | verified | verified | verified | CL-E21, CL-E27, CX-E21, OC-E21, OC-E29, PI-E21 |
| `session.end_on_sigint` | verified | verified | verified | unavailable | CL-E08, CL-E21, CX-E21, OC-E21, OC-E30, PI-E21, PI-E27 |
| `session.end_on_sigkill` | unavailable | unavailable | unavailable | unavailable | CL-E22, CX-E22, OC-E22, OC-E30, PI-E22 |
| `session.resume_same_id` | verified | verified | verified | verified | CL-E23, CX-E23, OC-E23, OC-E30, PI-E23 |
| `session.fork` | conditional | verified | verified | verified | CL-E23, CX-E23, OC-E23, OC-E30, PI-E23 |
| `session.clear_reset` | unknown | unknown | unknown | documented-only | OC-E30 |
| `session.title` | documented-only | documented-only | verified | verified | CX-E19, OC-E01, OC-E30, PI-E27 |
| `session.cwd` | verified | verified | verified | verified | CL-E30, CX-E01, OC-E05, OC-E30, PI-E01 |
| `session.repo_identity` | unavailable | unavailable | conditional | unavailable | CL-E30, CX-E30, OC-E20, OC-E30, PI-E30 |
| `session.harness_version` | conditional | verified | verified | conditional | CL-E30, CX-E23, CX-E30, OC-E18, OC-E30, PI-E30 |
| `session.exec_mode` | conditional | conditional | conditional | verified | CL-E01, CL-E27, CX-E23, OC-E27, OC-E30, PI-E19, PI-E27 |
| `session.timestamps` | conditional | conditional | verified | verified | CL-E30, CX-E29, OC-E29, OC-E30, PI-E01 |
| `turn.prompt_submit_event` | verified | verified | verified | verified | CL-E30, CX-E30, OC-E01, OC-E30, PI-E15 |
| `turn.prompt_text` | verified | verified | verified | verified | CL-E18, CL-E30, CX-E17, OC-E01, OC-E30, PI-E15, PI-E30 |
| `turn.turn_id` | conditional | verified | conditional | conditional | CL-E01, CL-E18, CX-E30, OC-E01, OC-E30, PI-E01 |
| `turn.end_event` | verified | verified | verified | verified | CL-E30, CX-E30, OC-E01, OC-E30, PI-E01 |
| `turn.interrupted_visible` | conditional | verified | verified | verified | CL-E21, CL-E27, CX-E21, OC-E21, OC-E30, PI-E08 |
| `turn.failed_visible` | documented-only | conditional | conditional | documented-only | CX-E29, OC-E21, OC-E30 |
| `turn.tool_to_turn_link` | verified | verified | verified | verified | CL-E30, CX-E30, OC-E05, OC-E30, PI-E01, PI-E30 |
| `turn.workflow_to_turn_link` | verified | unavailable | conditional | conditional | CL-E17, CL-E30, CX-E17, OC-E17, OC-E30, PI-E17 |
| `model.id_session` | conditional | verified | verified | verified | CL-E20, CL-E30, CX-E24, CX-E30, OC-E18, OC-E30, PI-E24, PI-E30 |
| `model.id_per_invocation` | verified | verified | verified | verified | CL-E30, CX-E29, OC-E19, OC-E30, PI-E19 |
| `model.provider` | conditional | conditional | verified | verified | CL-E01, CX-E20, OC-E19, OC-E30, PI-E30 |
| `model.switch_attribution` | conditional | verified | conditional | verified | CL-E19, CL-E27, CX-E19, OC-E19, OC-E20, PI-E19, PI-E27 |
| `model.subagent_model` | verified | verified | verified | conditional | CL-E18, CL-E30, CX-E18, OC-E18, OC-E30, PI-E18 |
| `model.effort` | verified | conditional | documented-only | verified | CL-E30, CX-E20, OC-E19, OC-E30, PI-E19 |
| `model.context_window` | verified | conditional | unknown | verified | CL-E01, CX-E29, OC-E27, OC-E30, PI-E19 |
| `model.invocation_timing` | conditional | verified | verified | verified | CL-E01, CL-E30, CX-E29, OC-E29, OC-E30, PI-E01 |
| `model.errors_retries` | unknown | documented-only | documented-only | documented-only | CX-E29, OC-E30, PI-E01 |
| `usage.input_tokens` | verified | verified | verified | verified | CL-E30, CX-E29, OC-E29, OC-E30, PI-E29 |
| `usage.output_tokens` | verified | verified | verified | verified | CL-E29, CL-E30, CX-E29, OC-E29, OC-E30, PI-E29 |
| `usage.cache_read` | verified | verified | verified | verified | CL-E30, CX-E29, OC-E29, OC-E30, PI-E29 |
| `usage.cache_creation` | verified | verified | verified | conditional | CL-E30, CX-E29, OC-E29, OC-E30, PI-E29 |
| `usage.reasoning_tokens` | verified | verified | verified | verified | CL-E29, CX-E29, OC-E29, OC-E30, PI-E20, PI-E29 |
| `usage.cost` | verified | unavailable | conditional | verified | CL-E01, CL-E23, CX-E29, OC-E29, OC-E30, PI-E29 |
| `usage.semantics_incremental` | verified | verified | verified | verified | CL-E23, CL-E29, CX-E29, OC-E29, OC-E30, PI-E01, PI-E29 |
| `usage.dedup_key` | verified | verified | verified | verified | CL-E30, CX-E29, OC-E29, OC-E30, PI-E23 |
| `conv.user_message` | verified | verified | verified | verified | CL-E30, CX-E30, OC-E01, OC-E30, PI-E30 |
| `conv.assistant_message` | conditional | verified | verified | verified | CL-E30, CX-E30, OC-E01, OC-E30, PI-E30 |
| `conv.message_ids` | conditional | conditional | verified | conditional | CL-E30, CX-E30, OC-E29, OC-E30, PI-E30 |
| `conv.reasoning_exposed` | conditional | conditional | verified | verified | CL-E01, CX-E20, OC-E07, OC-E30, PI-E30 |
| `conv.streaming_deltas` | verified | unavailable | verified | verified | CL-E01, CL-E29, CX-E01, OC-E01, OC-E30, PI-E01 |
| `conv.structured_question` | unknown | unknown | unknown | unavailable | OC-E30 |
| `conv.system_context_injection` | conditional | conditional | verified | verified | CL-E15, CL-E26, CX-E15, OC-E20, OC-E30, PI-E01 |
| `conv.attachments` | conditional | unknown | documented-only | documented-only | CL-E26, OC-E01, OC-E30 |
| `tool.pre_event` | verified | verified | verified | verified | CL-E30, CX-E01, CX-E09, OC-E07, OC-E30, PI-E01 |
| `tool.call_id_stable` | verified | verified | conditional | verified | CL-E09, CL-E30, CX-E09, CX-E30, OC-E09, OC-E30, PI-E14, PI-E30 |
| `tool.input` | verified | verified | verified | verified | CL-E30, CX-E03, OC-E05, OC-E30, PI-E03 |
| `tool.post_success` | verified | verified | verified | verified | CL-E30, CX-E05, OC-E05, OC-E30, PI-E30 |
| `tool.post_failure` | verified | conditional | verified | verified | CL-E30, CX-E04, CX-E06, OC-E02, OC-E30, PI-E06 |
| `tool.denied_distinguishable` | conditional | conditional | verified | conditional | CL-E07, CL-E30, CX-E07, OC-E07, OC-E30, PI-E07, PI-E30 |
| `tool.permission_request` | verified | verified | verified | unavailable | CL-E27, CL-E28, CX-E28, OC-E28, OC-E30, PI-E28 |
| `tool.permission_decision` | conditional | unavailable | verified | unavailable | CL-E27, CL-E28, CX-E28, OC-E28, OC-E30, PI-E28 |
| `tool.cancel_visible` | conditional | conditional | verified | verified | CL-E21, CL-E27, CX-E21, OC-E21, OC-E30, PI-E08 |
| `tool.duration` | verified | conditional | verified | verified | CL-E30, CX-E25, OC-E29, OC-E30, PI-E06 |
| `tool.parallel` | conditional | unknown | verified | verified | CL-E14, CX-E14, OC-E14, OC-E30, PI-E14 |
| `tool.background` | verified | verified | verified | unavailable | CL-E08, CL-E18, CX-E21, OC-E18, OC-E30, PI-E21 |
| `bash.pre_observe_full_command` | verified | verified | verified | verified | CL-E30, CX-E05, OC-E05, OC-E30, PI-E30 |
| `bash.cwd` | conditional | conditional | verified | conditional | CL-E30, CX-E07, OC-E05, OC-E30, PI-E30 |
| `bash.deny` | verified | verified | verified | verified | CL-E25, CL-E30, CX-E07, CX-E25, OC-E07, OC-E30, PI-E07, PI-E30 |
| `bash.deny_reason` | verified | verified | verified | verified | CL-E30, CX-E07, OC-E07, OC-E30, PI-E30 |
| `bash.modify_command` | documented-only | verified | conditional | documented-only | CX-E25, OC-E30 |
| `bash.exit_status` | conditional | conditional | verified | verified | CL-E06, CX-E06, OC-E06, OC-E30, PI-E06 |
| `bash.human_vs_agent` | conditional | unknown | conditional | verified | OC-E25, OC-E30, PI-E26, PI-E27 |
| `bash.fail_open_closed_documented` | verified | verified | conditional | verified | CL-E25, CX-E25, OC-E07, OC-E25, PI-E25 |
| `mut.native_edit_boundaries` | verified | verified | verified | verified | CL-E30, CX-E30, OC-E03, OC-E30, PI-E30 |
| `mut.native_create` | verified | verified | verified | verified | CL-E30, CX-E11, OC-E11, OC-E30, PI-E24, PI-E30 |
| `mut.patch_apply` | unavailable | verified | unknown | unavailable | CL-E01, CX-E14, OC-E30 |
| `mut.shell_boundaries` | conditional | verified | verified | verified | CL-E12, CL-E30, CX-E30, OC-E12, OC-E30, PI-E12, PI-E30 |
| `mut.failed_partial` | conditional | conditional | verified | verified | CL-E13, CX-E13, OC-E13, OC-E30, PI-E13 |
| `mut.cancel` | conditional | conditional | verified | verified | CL-E21, CL-E30, CX-E21, OC-E21, OC-E30, PI-E08 |
| `mut.concurrent` | conditional | unknown | conditional | verified | CL-E14, CX-E14, OC-E14, OC-E30, PI-E14, PI-E26 |
| `mut.background` | conditional | verified | unknown | unavailable | CL-E08, CX-E21, OC-E30, PI-E21 |
| `mut.mcp_side_effect` | conditional | verified | conditional | verified | CL-E30, CX-E30, OC-E09, OC-E30, PI-E24, PI-E30 |
| `mut.custom_tool` | unknown | unknown | documented-only | verified | CX-E07, OC-E30, PI-E14 |
| `mut.human_during_session` | unavailable | unavailable | verified | conditional | CL-E26, CX-E26, OC-E26, OC-E30, PI-E26 |
| `mut.attribution_reliability` | conditional | conditional | conditional | conditional | CL-E30, CX-E24, OC-E26, OC-E30, PI-E24, PI-E26 |
| `skill.discovery` | verified | verified | verified | verified | CL-E01, CX-E15, OC-E15, OC-E30, PI-E16 |
| `skill.explicit_invocation` | verified | conditional | verified | verified | CL-E15, CL-E30, CX-E15, CX-E17, OC-E15, OC-E30, PI-E15, PI-E30 |
| `skill.auto_invocation` | verified | unknown | conditional | conditional | CL-E15, CL-E30, OC-E15, OC-E30, PI-E17 |
| `skill.slash_command` | verified | unknown | unknown | verified | CL-E17, OC-E30, PI-E17 |
| `skill.expanded_content` | conditional | conditional | verified | verified | CL-E15, CX-E15, OC-E15, OC-E30, PI-E17, PI-E30 |
| `skill.identity_source` | verified | conditional | verified | conditional | CL-E15, CX-E15, OC-E15, OC-E30, PI-E15 |
| `skill.reference_vs_execution` | verified | conditional | verified | conditional | CL-E16, CX-E16, OC-E16, OC-E30, PI-E15, PI-E16 |
| `skill.sce_workflow_measurable` | verified | conditional | conditional | conditional | CL-E17, CL-E30, CX-E17, OC-E17, OC-E30, PI-E17 |
| `ctx.compaction_manual` | verified | verified | verified | verified | CL-E20, CL-E27, CX-E20, OC-E20, OC-E27, PI-E20, PI-E27 |
| `ctx.compaction_auto` | documented-only | unknown | unknown | verified | OC-E30, PI-E20 |
| `ctx.compaction_summary` | verified | unavailable | verified | verified | CL-E20, CX-E20, OC-E20, OC-E30, PI-E20 |
| `ctx.instructions_loaded` | documented-only | conditional | conditional | verified | CL-E26, CL-E27, CX-E15, OC-E01, OC-E30, PI-E01 |
| `ctx.config_change` | verified | unavailable | conditional | documented-only | CL-E27, CX-E19, OC-E01, OC-E30 |
| `ctx.cwd_change` | documented-only | unavailable | unknown | documented-only | OC-E30 |
| `sub.native` | verified | verified | verified | unavailable | CL-E18, CL-E30, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.identity` | verified | verified | verified | conditional | CL-E30, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.parent_link` | conditional | verified | verified | conditional | CL-E18, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.start` | verified | verified | verified | conditional | CL-E30, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.stop` | verified | verified | verified | conditional | CL-E30, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.model` | verified | verified | verified | conditional | CL-E30, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.usage` | verified | verified | verified | conditional | CL-E30, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.tool_attribution` | verified | verified | verified | conditional | CL-E18, CX-E18, OC-E18, OC-E30, PI-E18 |
| `sub.nested` | unknown | documented-only | unknown | unknown | CL-E18, CX-E18, OC-E30, PI-E18 |
| `mcp.server_identity` | verified | verified | verified | verified | CL-E09, CL-E30, CX-E09, OC-E09, OC-E30, PI-E09 |
| `mcp.tool_distinguishable` | verified | verified | verified | verified | CL-E30, CX-E09-resources, OC-E09, OC-E30, PI-E09 |
| `mcp.args` | verified | verified | verified | verified | CL-E30, CX-E09, OC-E09, OC-E30, PI-E09 |
| `mcp.result` | verified | verified | verified | verified | CL-E30, CX-E09, OC-E09, OC-E30, PI-E09 |
| `mcp.error` | verified | conditional | verified | verified | CL-E10, CX-E10, OC-E10, OC-E30, PI-E10 |
| `mcp.duration` | verified | conditional | conditional | verified | CL-E30, CX-E09, OC-E09, OC-E30, PI-E09 |
| `mcp.permission` | conditional | verified | verified | unavailable | CX-E28, OC-E09, OC-E30 |
| `mcp.cancel` | unavailable | unknown | unknown | documented-only | CL-E21, OC-E30 |
| `mcp.resource` | unknown | verified | documented-only | documented-only | CX-E09-resources, OC-E30 |
| `mcp.prompt` | conditional | unknown | documented-only | unavailable | CL-E01, OC-E30 |
| `perm.mode` | verified | verified | conditional | unavailable | CL-E30, CX-E28, OC-E28, OC-E30 |
| `perm.mode_change` | conditional | unknown | unknown | unavailable | CL-E27, OC-E30 |
| `perm.sandbox` | unknown | conditional | unknown | unavailable | CX-E24, CX-E28, OC-E30 |
| `hook.trust` | verified | verified | conditional | verified | CL-E27, ENVIRONMENT.md, CX-E25-untrusted, CX-E30, OC-E25, OC-E30, PI-E30 |
| `hook.health_detectable` | conditional | unavailable | unavailable | conditional | CL-E25, CL-E30, CX-E25, CX-E30, OC-E25, OC-E30, PI-E25, PI-E30 |
| `plugin.load_failure_visible` | conditional | unknown | unavailable | verified | CL-E27, OC-E30, PI-E25 |

## Semantic differences behind equal statuses

Equal statuses do not mean equal semantics. These differences decide what a
harness-neutral contract can promise.

| Concept | Claude | Codex | OpenCode | Pi |
|---|---|---|---|---|
| Session end vs turn end | `SessionEnd{reason}` (process exit, `other` on SIGINT/SIGTERM) is separate from `Stop` (turn end); `Stop` fires before async subagents finish ([CL-E18](fixtures/claude/CL-E18/)) | `SessionEnd.reason` was always `other`; TUI `/quit` fires none until the daemon exits ([CX-E27](fixtures/codex/CX-E27/)) | turn = `session.execution.started…succeeded\|interrupted`; `location.shutdown` on exit ([OC-E21](fixtures/opencode/OC-E21/)) | `agent_end`/`agent_settled` per run, `session_shutdown` on clean exit only ([PI-E21](fixtures/pi/PI-E21/)) |
| Abrupt termination | SIGKILL: nothing | SIGKILL: nothing | SIGKILL: nothing, session left busy | SIGINT **and** SIGKILL: nothing, bash child orphaned |
| Turn identity | `prompt_id` per user prompt (task notifications open a new one) | `turn_id` UUIDv7 per turn, subagent turns own one | none; user `messageID` + execution events | `turnIndex` per model request, not per prompt |
| Model invocation unit | one API message (`message.id`) | one model request (`request_id`/`attempt_number`, `response_id`) | one step = one assistant message | one provider request = one assistant message (`responseId`) |
| Usage source | transcript per message (final), stream-json `assistant` provisional; no usage in hooks | `PostModelRequest.token_usage` per request (hook) | `session.step.ended.tokens` per step; session totals cumulative incl. title call | assistant `message_end.usage` per request; compaction/subagent usage elsewhere |
| `input_tokens` vs cache | separate `cache_read_input_tokens`/`cache_creation_input_tokens` | **includes** `cached_input_tokens` | separate `cache.read`/`cache.write` | separate `cacheRead`/`cacheWrite` |
| Cost | reported (`total_cost_usd`, cumulative, inherited by forks) | none anywhere | per step `cost` (0 on free model; paid unverified) | computed locally from price table (`totalFromProvider:false`) |
| Tool request vs execution | PreToolUse precedes permission rules; denials and validation failures have no terminal event ([CL-E04](fixtures/claude/CL-E04/), [CL-E07](fixtures/claude/CL-E07/)) | PostToolUse absent on failure, denial, MCP `isError`, interrupt | `session.tool.failed.error.type` separates `permission.rejected` / `tool.execution` / plugin denial ([OC-E07](fixtures/opencode/OC-E07/)) | `tool_execution_end` for every finalized call incl. blocked; `durationMs` absent when not run ([PI-E07](fixtures/pi/PI-E07/)) |
| Shell exit status | text inside `error` only | exec JSON only (headless) | `shell.exited` + `exitCode`; nonzero is tool **success** | `tool_result.structuredContent.exit_code` |
| Skill invocation | `UserPromptExpansion` (typed) or `Skill` tool (model) | no hook; rollout `<skill>` injection only | `skill` tool with `input.id` | `input` raw `/skill:` + `before_agent_start` expanded |
| Subagents | native `Agent` tool, async by default | native `collaboration*` tools, child thread = `agent_id` | native `subagent` tool, child session `parentID`, background by default | **none native**; example extension spawns child `pi` processes |
| MCP | `mcp__srv__tool` hooks with `mcp_server` | `mcp__srv__tool` hooks, nested code-mode ids | nested inside Code Mode `execute`, synthetic inner ids | native since 0.99.0, `mcp__srv__tool`, `details.server` |
| Extension trust | project hooks run headless even when untrusted | untrusted hooks skipped silently | no trust gate; load errors are WARN log lines | untrusted `.pi/extensions` skipped silently headless |
| Pre-tool handler failure | fail open (exit ≠ 2, timeout, garbage) | fail open | throw blocks; no timeout observed | throw blocks; broken extension aborts startup |
