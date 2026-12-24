# SCE integration coverage matrix

What SCE `0.4.0-pre-alpha-v18` (commit `49ca7816`) captures, persists locally,
and marks eligible for remote export for each harness, on the installed harness
versions. Native capability is classified separately in
[capability-matrix.md](capability-matrix.md). Runtime results come from each
harness's E30 experiment, where the real integration was installed in a lab
(`sce setup --<harness> --non-interactive --hooks`); code references were
checked at the same commit.

**OpenCode was re-scored after the 2.x port (commit `1658d8d2`).** Its cells
describe the ported plugins on 2.5.1, not the `49ca7816` integration that
failed to load ([OC-E30](fixtures/opencode/OC-E30/)). The runtime column
comes from the post-port rerun [OC-E30P](fixtures/opencode/OC-E30P/) (`sce`
built from `1658d8d2`); cells for paths that run did not exercise (`question`,
`apply_patch`, subagents) are read from the plugin sources
([opencode.md §8a](opencode.md#8a-sce-coverage-after-the-2x-port-commit-1658d8d2)).

## Integration status on the installed versions

| Harness | Installed vs SCE evidence pin | Integration loads? | What reaches the Agent Trace DB | Evidence |
|---|---|---|---|---|
| Claude Code | 2.1.346 vs fixtures 2.1.337 | yes, `sce doctor` ready | messages/parts (prompt, final text, tool attempt/result/batch/failure, MCP, patch, expansion, subagent text), `diff_traces`, `mutation_trace_*`, 20 `agent_observations` types | [CL-E30](fixtures/claude/CL-E30/) |
| Codex | 0.177.4 vs 0.153.4 | yes, after hook trust; doctor validates trust hashes | prompt and final text only, `apply_patch` `diff_traces`, `mutation_trace_*`; **0 observations** in CX-E30. Since the `codex-execution-observations` plan, `sce hooks codex` also writes five execution observation types (turn, request attempt, link) | [CX-E30](fixtures/codex/CX-E30/) |
| OpenCode, before the port (`49ca7816`) | 2.5.1 (`@opencode/cli`) vs 1.15.4 (`opencode-ai`) | **no**: all three plugins rejected (`PluginModule.LoadError`), WARN log only; doctor still `ok` | **nothing** (0 rows in every table); Bash policy and fail-closed mutation scopes silently off | [OC-E30](fixtures/opencode/OC-E30/) |
| OpenCode, after the port (`1658d8d2`) | 2.5.1; 1.x no longer supported | yes; a load failure is still only a WARN log line, and doctor checks manifest ordering only | user prompt, assistant text and reasoning per step, question and patch parts, `diff_traces` (model + `tool_version`), `mutation_trace_*` for `shell`/`edit`/`write`/`apply_patch`; final assistant text kept in `--standalone` runs ([OC-E37](fixtures/opencode/OC-E37/)); **0 observations** in OC-E30P. Since the `opencode-turn-request-capture` plan, `sce hooks conversation-trace` also writes execution, compaction consumption, and usage snapshot observations ([OC-E39](fixtures/opencode/OC-E39/), 2.6.7) | [OC-E30P](fixtures/opencode/OC-E30P/) |
| OpenCode (legacy, pre-port plugins) | 1.18.31 (`opencode-ai`, also installed) | yes | messages and text/reasoning parts, `diff_traces`; **patch parts never persist** (envelope lacks `tool_name`) | [OC-E30L](fixtures/opencode/OC-E30L/) |
| Pi | 1.10.0 vs 0.80.6 | only when the project is **trusted**; untrusted headless runs skip it silently while doctor reports `ready` | text/reasoning/patch parts, `diff_traces` (`tool_version` empty), `mutation_trace_*`, external-mutation guard; **0 observations** in PI-E30. Since the `pi-execution-observations` plan, `sce hooks pi-observation` also writes execution, compaction consumption, and lifecycle observations, and tool calls are stored as tool parts | [PI-E30](fixtures/pi/PI-E30/) |

## Coverage by data family

Local = persisted in the repository Agent Trace DB. Export = sent by `sce sync`
(`cli/src/services/sync/sync.rs:242`): `messages`, `parts`, `agent_traces`, and
`agent_observations`, with no harness filter (`cli/src/services/agent_trace_export/mod.rs:104`).
`diff_traces`, `claude_model_state`, and `mutation_trace_*` are local-only.

| Data family | Claude | Codex | OpenCode 2.5.1 (after port) | Pi |
|---|---|---|---|---|
| User prompt / final assistant text | local + export | local + export (`cx:<turn>:user\|assistant`) | local + export (`msg_…` ids); final text kept in `--standalone` runs ([OC-E37](fixtures/opencode/OC-E37/)) | local + export (user id random UUID) |
| Intermediate assistant text, reasoning | not captured (final text only) | not captured | local + export (one assistant message per model step, unbounded); persisted synchronously per record, so a `--standalone` exit keeps the final text | local + export (unbounded) |
| Tool attempts, results, failures | local + export (`cc:attempt:`/`cc:result:`/`cc:batch:`/`cc:tool:`, bounded projection) | not captured | not captured (only `question` answers, as parts) | local + export (`pi:attempt:`/`pi:result:`/`pi:tool:`, bounded projection); every tool |
| Edit patches | `diff_traces` (Write/Edit; MultiEdit/NotebookEdit skipped) + `cc:patch:` parts | `diff_traces` (`apply_patch` only) | `diff_traces` + `patch` parts (`edit`, `write`, `apply_patch`) | `diff_traces` + `patch` parts |
| Mutation scopes and provenance | every non-read-only tool incl. MCP; local only | `Bash`, `apply_patch`; MCP untracked; local only | `shell`, `edit`, `write`, `apply_patch`, fail-closed start; MCP and Code Mode inner tools untracked; local only | `bash`, `edit`, `write` incl. codemode-nested; MCP untracked; local only |
| Commit attribution (`agent_traces`) | export | export | export | export |
| Model / usage / lifecycle observations | 20 `claude_*` types, export | 5 execution types (`turn_started`, `turn_ended`, `request_started`, `request_ended`, `request_turn_linked`), export | 8 execution types (`turn_started`, `turn_ended`, `request_started`, `request_ended`, `request_turn_linked`, `input_observed`, `session_consumption_observed`, `session_usage_snapshot`), export | 6 execution types (`turn_started`, `turn_ended`, `request_ended`, `request_turn_linked`, `input_observed`, `session_consumption_observed`) and 4 lifecycle types (`session_started`, `session_ended`, `model_changed`, `compaction_ended`), export |
| Bash policy | PreToolUse, fail-open | PreToolUse, fail-open (mutation-scope re-check fails closed) | `execute.before` throw on `shell`, fail-open (mutation-scope start fails closed) | `tool_call`, fail-open; **not enforced when untrusted** |

**Downstream compatibility.** The vendored Control Plane contract
(`cli/src/services/agent_trace_export/fixtures/control_plane/README.md`) is
test-only. Its message-id templates cover only UUIDv7 and `cc:*` ids. Codex
`cx:`, OpenCode `msg_…`/`…-patch`, and Pi `responseId`/`<toolCallId>-patch`/`pi:*`
ids are exported but have no contract template. Whether the warehouse accepts
them is unverified. Text, reasoning, patch, and question parts export
unbounded.

## Per-capability coverage

Cells are `capture/persist/export`: `C` complete, `P` partial, `M` missing,
`–` not applicable, `?` unknown. OpenCode cells describe the ported plugins
(`1658d8d2`) on 2.5.1; before the port every OpenCode cell was `M/M/M`.
The Codex turn, model, usage, compaction, and subagent-usage cells describe the
execution observation capture in
[codex-execution-observations.md](../../sce/codex-execution-observations.md).
Dispatcher tests cover that capture, but no live Codex run has confirmed it yet.
The Pi session lifecycle, turn, model, usage, and compaction cells describe the
capture in [pi-execution-observations.md](../../sce/pi-execution-observations.md).
The Pi tool event, call ID, and input cells describe the tool parts in
[pi-extension-runtime.md](../../sce/pi-extension-runtime.md).
Extension and intake tests cover both captures, but no live Pi run has confirmed
them yet. These partial Pi cells have specific limits:

- `turn.end_event` and `turn.failed_visible`: an execution that settles with an
  error writes no `turn_ended`. Only its request has the `failed` outcome.
- `model.invocation_timing`: only the native message `timestamp` is stored, as
  `started_at_ms`. Pi retries are invisible, so `model.errors_retries` covers
  only the failed outcome.
- `session.fork`: the fork's session start and its new requests are stored, but
  no link to the parent session is.

| Capability | Claude | Codex | OpenCode | Pi |
|---|---|---|---|---|
| `session.id` | C/C/C | C/C/C | C/C/C | C/C/C |
| `session.start_event` | C/C/C | M/M/M | M/M/M | C/C/C |
| `session.end_event_normal` | C/C/C | P/M/M | M/M/M | C/C/C |
| `session.end_reason` | C/C/C | M/M/M | M/M/M | C/C/C |
| `session.end_on_sigint` | C/C/C | P/M/M | M/M/M | M/M/M |
| `session.end_on_sigkill` | M/M/M | –/–/– | M/M/M | M/M/M |
| `session.resume_same_id` | C/C/C | C/C/C | C/C/C | P/P/P |
| `session.fork` | P/P/P | M/M/M | M/M/M | P/P/P |
| `session.clear_reset` | ?/?/? | ?/?/? | M/M/M | M/M/M |
| `session.title` | P/P/P | M/M/M | M/M/M | M/M/M |
| `session.cwd` | C/C/C | P/M/M | M/M/M | P/M/M |
| `session.repo_identity` | C/C/C | C/C/C | C/C/C | C/C/? |
| `session.harness_version` | C/C/C | M/M/M | P/P/M | P/P/M |
| `session.exec_mode` | M/M/M | M/M/M | M/M/M | M/M/M |
| `session.timestamps` | P/P/P | P/P/P | P/P/P | P/P/P |
| `turn.prompt_submit_event` | C/C/C | C/C/C | C/C/C | P/P/P |
| `turn.prompt_text` | C/C/C | C/C/C | C/C/C | P/P/P |
| `turn.turn_id` | P/P/P | C/C/C | P/P/P | C/C/C |
| `turn.end_event` | C/C/C | C/C/C | M/M/M | P/P/P |
| `turn.interrupted_visible` | M/M/M | C/C/C | M/M/M | C/C/C |
| `turn.failed_visible` | C/C/C | M/M/M | M/M/M | P/P/P |
| `turn.tool_to_turn_link` | C/C/C | P/P/M | M/M/M | M/M/M |
| `turn.workflow_to_turn_link` | C/C/C | P/P/P | ?/?/? | P/P/P |
| `model.id_session` | P/P/P | P/P/P | P/P/P | P/P/P |
| `model.id_per_invocation` | C/C/C | C/C/C | M/M/M | C/C/C |
| `model.provider` | M/M/M | M/M/M | P/P/P | C/C/C |
| `model.switch_attribution` | P/P/P | P/P/P | P/P/P | C/C/C |
| `model.subagent_model` | C/C/C | M/M/M | M/M/M | M/M/M |
| `model.effort` | C/C/C | M/M/M | M/M/M | M/M/M |
| `model.context_window` | M/M/M | M/M/M | M/M/M | M/M/M |
| `model.invocation_timing` | P/P/P | P/P/P | M/M/M | P/P/P |
| `model.errors_retries` | ?/?/? | C/C/C | M/M/M | P/P/P |
| `usage.input_tokens` | C/C/C | C/C/C | M/M/M | C/C/C |
| `usage.output_tokens` | C/C/C | C/C/C | M/M/M | C/C/C |
| `usage.cache_read` | C/C/C | C/C/C | M/M/M | C/C/C |
| `usage.cache_creation` | C/C/C | P/P/P | M/M/M | C/C/C |
| `usage.reasoning_tokens` | M/M/M | C/C/C | M/M/M | C/C/C |
| `usage.cost` | M/M/M | –/–/– | M/M/M | M/M/M |
| `usage.semantics_incremental` | C/C/C | C/C/C | M/M/M | C/C/C |
| `usage.dedup_key` | C/C/C | C/C/C | M/M/M | C/C/C |
| `conv.user_message` | C/C/C | C/C/C | C/C/C | C/C/C |
| `conv.assistant_message` | P/P/P | P/P/P | P/P/P | C/C/C |
| `conv.message_ids` | P/P/P | P/P/P | P/P/P | P/P/P |
| `conv.reasoning_exposed` | M/M/M | M/M/M | C/C/C | C/C/C |
| `conv.streaming_deltas` | M/M/M | –/–/– | M/M/M | M/M/M |
| `conv.structured_question` | ?/?/? | ?/?/? | C/C/C | –/–/– |
| `conv.system_context_injection` | M/M/M | M/M/M | M/M/M | M/M/M |
| `conv.attachments` | M/M/M | ?/?/? | M/M/M | M/M/M |
| `tool.pre_event` | C/C/C | P/P/M | P/P/M | C/C/C |
| `tool.call_id_stable` | C/C/C | C/P/M | C/P/M | C/C/C |
| `tool.input` | C/C/C | P/P/M | P/M/M | C/C/C |
| `tool.post_success` | C/C/C | P/P/M | P/P/M | C/C/C |
| `tool.post_failure` | C/C/C | P/P/M | P/P/M | C/C/C |
| `tool.denied_distinguishable` | P/P/P | P/M/M | M/M/M | M/M/M |
| `tool.permission_request` | C/C/C | M/M/M | M/M/M | –/–/– |
| `tool.permission_decision` | P/P/P | M/M/M | M/M/M | –/–/– |
| `tool.cancel_visible` | M/M/M | P/M/M | M/M/M | P/?/M |
| `tool.duration` | C/C/C | M/M/M | M/M/M | M/M/M |
| `tool.parallel` | C/C/C | ?/?/? | M/M/M | P/?/M |
| `tool.background` | P/P/P | M/M/M | M/M/M | M/M/M |
| `bash.pre_observe_full_command` | C/C/C | C/M/M | C/M/M | C/M/M |
| `bash.cwd` | P/P/P | P/M/M | M/M/M | P/M/M |
| `bash.deny` | C/C/C | C/–/– | C/M/M | C/M/M |
| `bash.deny_reason` | P/P/P | C/M/M | C/M/M | C/M/M |
| `bash.modify_command` | –/–/– | –/–/– | M/M/M | M/M/M |
| `bash.exit_status` | P/P/P | M/M/M | M/M/M | M/M/M |
| `bash.human_vs_agent` | ?/?/? | ?/?/? | M/M/M | C/P/M |
| `bash.fail_open_closed_documented` | C/–/– | C/–/– | C/–/– | C/–/– |
| `mut.native_edit_boundaries` | C/C/P | C/C/P | C/C/P | C/C/P |
| `mut.native_create` | C/C/P | C/C/P | C/C/P | C/C/P |
| `mut.patch_apply` | –/–/– | C/C/P | C/C/P | –/–/– |
| `mut.shell_boundaries` | P/P/P | C/C/P | C/C/P | C/C/P |
| `mut.failed_partial` | P/P/P | P/P/P | P/P/P | ?/?/? |
| `mut.cancel` | P/P/P | P/P/? | ?/?/? | ?/?/? |
| `mut.concurrent` | C/C/P | ?/?/? | ?/?/? | P/P/P |
| `mut.background` | M/M/M | M/M/M | M/M/M | M/M/M |
| `mut.mcp_side_effect` | P/P/P | M/P/M | M/M/M | P/P/P |
| `mut.custom_tool` | ?/?/? | ?/?/? | M/M/M | P/P/P |
| `mut.human_during_session` | M/M/M | P/P/M | ?/?/? | P/P/P |
| `mut.attribution_reliability` | C/C/P | P/P/P | P/P/P | P/P/P |
| `skill.discovery` | M/M/M | M/M/M | M/M/M | M/M/M |
| `skill.explicit_invocation` | C/C/C | P/P/P | M/M/M | P/P/P |
| `skill.auto_invocation` | C/C/C | ?/?/? | M/M/M | M/M/M |
| `skill.slash_command` | C/C/C | ?/?/? | M/M/M | P/P/P |
| `skill.expanded_content` | M/M/M | M/M/M | M/M/M | C/C/C |
| `skill.identity_source` | C/C/C | M/M/M | M/M/M | P/P/P |
| `skill.reference_vs_execution` | C/–/– | M/M/M | M/M/M | M/M/M |
| `skill.sce_workflow_measurable` | C/C/C | P/P/P | M/M/M | P/P/P |
| `ctx.compaction_manual` | C/C/C | M/M/M | M/M/M | C/C/C |
| `ctx.compaction_auto` | C/C/C | P/P/P | M/M/M | C/C/C |
| `ctx.compaction_summary` | C/C/C | M/M/M | M/M/M | M/M/M |
| `ctx.instructions_loaded` | M/M/M | M/M/M | M/M/M | M/M/M |
| `ctx.config_change` | C/C/C | –/–/– | M/M/M | M/M/M |
| `ctx.cwd_change` | C/C/C | –/–/– | M/M/M | M/M/M |
| `sub.native` | C/C/C | P/M/M | M/M/M | –/–/– |
| `sub.identity` | C/C/C | P/P/M | P/P/P | M/M/M |
| `sub.parent_link` | P/P/P | P/M/M | M/M/M | M/M/M |
| `sub.start` | C/C/C | M/M/M | M/M/M | M/M/M |
| `sub.stop` | C/C/C | P/M/M | M/M/M | M/M/M |
| `sub.model` | C/C/C | P/P/P | M/M/M | M/M/M |
| `sub.usage` | C/C/C | C/C/C | M/M/M | M/M/M |
| `sub.tool_attribution` | C/C/C | C/P/M | P/P/M | M/M/M |
| `sub.nested` | ?/?/? | ?/?/? | M/M/M | M/M/M |
| `mcp.server_identity` | C/C/C | M/M/M | M/M/M | M/M/M |
| `mcp.tool_distinguishable` | C/C/C | M/M/M | M/M/M | M/M/M |
| `mcp.args` | C/C/C | M/M/M | M/M/M | M/M/M |
| `mcp.result` | C/C/C | M/M/M | M/M/M | M/M/M |
| `mcp.error` | C/C/C | M/M/M | M/M/M | M/M/M |
| `mcp.duration` | C/C/C | M/M/M | M/M/M | M/M/M |
| `mcp.permission` | C/C/C | M/M/M | M/M/M | –/–/– |
| `mcp.cancel` | M/M/M | ?/?/? | M/M/M | M/M/M |
| `mcp.resource` | ?/?/? | M/M/M | M/M/M | M/M/M |
| `mcp.prompt` | ?/?/? | ?/?/? | M/M/M | –/–/– |
| `perm.mode` | C/C/C | M/M/M | M/M/M | –/–/– |
| `perm.mode_change` | P/P/P | ?/?/? | M/M/M | –/–/– |
| `perm.sandbox` | ?/?/? | M/M/M | M/M/M | –/–/– |
| `hook.trust` | –/–/– | C/–/– | M/M/M | M/M/M |
| `hook.health_detectable` | P/P/P | P/–/– | P/–/– | P/P/M |
| `plugin.load_failure_visible` | M/M/M | –/–/– | M/M/M | M/M/M |
