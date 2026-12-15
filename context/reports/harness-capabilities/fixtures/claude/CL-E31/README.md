# CL-E31: Request-to-turn correlation

- Harness: Claude Code 2.1.346 (linux-x64 native binary), model `claude-haiku-5-5` (alias `haiku`), effort `medium`.
- Experiment: E31. Date 2026-12-15. SCE `0.4.0-pre-alpha-v19` (installed binary; worktree at `7bdb445a`).
- Mode: headless `claude -p --input-format stream-json --output-format stream-json --verbose --include-hook-events`, driven by [`tooling/claude-stream-driver.mjs`](../../../tooling/claude-stream-driver.mjs) so that several prompts, interrupts and background turns run in **one persistent process**. Flags: `--setting-sources project,local --strict-mcp-config --mcp-config <empty> --allowedTools Read,Bash,Agent,Glob,Grep`.
- Capture: observe-only command hook [`tooling/claude-capture-hook.sh`](../../../tooling/claude-capture-hook.sh) on every event; stream-json stdout; the session transcripts after the runs. Correlation computed by [`tooling/claude-request-attribution.py`](../../../tooling/claude-request-attribution.py) (structural only: no timestamp matching).

## Runs

| Run | Session | Prompt / action | Scenario |
|---|---|---|---|
| A | `bf9cb259…` | read greeting, then math (sequential); `Reply with exactly: ok` twice; two parallel Reads | 1, 2, 3, 4 |
| B | `ab49d647…` | Agent tool, `run_in_background: true`, reply `started`; wait for the task notification turn | 5, 6 |
| C | `7baf5eca…` | `bash tests/slow.sh` (sleep 20), SDK `control_request{subtype: interrupt}` after ~5 s, then `Reply with exactly: after` | 7 |
| D | `bf9cb259…` | `--resume A`, `Reply with exactly: resumed` | 8 |
| E | `af5f5b50…` | `--resume A --fork-session`, `Reply with exactly: forked` | 9 |
| F | `bf9cb259…` | `--resume A`, `/compact`, then a Read prompt | 10 |
| I | `f6b45be3…` | second prompt sent 1.2 s into a running tool turn | queued input |
| S1/S2 | `6d82e3ff…` / `9e9439ec…` | real SCE integration (`sce setup --claude`): sequential reads, streamed essay interrupted, `/compact`, then a fork | SCE capture, see [CL-E36](../CL-E36/) |

## Observed

- Every assistant record resolves to exactly one prompt by walking `parentUuid` to the nearest **prompt record** (a `user` record with `turnPromptId`). A 10/10, B 5/5, C 2/2, E 9/9, I 3/3, S1 5/5 attributed; S2 2/3 ([correlation-matrix.json](correlation-matrix.json)). Prompt records also carry `turnOrigin` (`sdk`, `task_notification`), `promptSource`, `turnPosition{promptIndex, turnIndex}`, `sentAtMs`.
- Subagent records carry `agentId`, `isSidechain: true` and the **originating** `promptId` (B: the background subagent's two messages → the prompt that spawned it, not the task-notification turn that later reported it). `subagents/agent-<id>.meta.json` has `toolUseId` of the parent Agent call.
- Hook `prompt_id` equals transcript `promptId`/`turnPromptId` for every prompt turn. Hook-only prompt ids: `/compact` (F: `PreCompact`, `SubagentStop`, `SessionStart(compact)`, `PostCompact` share a `prompt_id` that has no prompt record).
- Assistant records carry `requestRef` = `api-request.id`; `api-request` records carry `thread.previous_message_id` and `base` (the previous request). One `api-request` per sampling request; **not copied into forks**.
- Parallel tool calls (A, 4th prompt): one API message (`msg_…Li7r`), two transcript records (`apiBlockIndex` 0, 1), identical usage.
- **Fork (E): copied user records get their `promptId` rewritten to the fork's new prompt**; `uuid`, `turnPromptId` and assistant `requestSessionId` (= parent session) are preserved. The "nearest `promptId`" rule therefore mis-attributes all 8 copied messages; the prompt-record rule does not. Copied messages are recognisable by `requestSessionId != sessionId`.
- Fork after compaction (S2): the fork starts at the `compact_boundary`. The preserved interrupted message lost its prompt record and is **unattributable inside the fork** (`<chain-root>`); its original attribution exists only in S1.
- Background turn (B): `Stop(ee80230a)` → `SubagentStop(ee80230a)` → `UserPromptSubmit(a920dd81)` with `<task-notification>`, prompt record `turnOrigin: task_notification`, `promptSource: system`.
- Interrupt (C): `PreToolUse` → `Interrupt{reason: stop}` → no `Stop`, no `PostToolUse`; `result{subtype: error_during_execution, terminal_reason: aborted_tools}`. The interrupted request had completed (`stop_reason: tool_use`) and is attributed normally.
- Queued input (I): a second prompt sent mid-turn fires `UserPromptSubmit` **again with the same `prompt_id`**; the transcript has `queue-operation{remove, reason: absorbed_mid_turn}` and an `attachment{type: queued_command}`, no new prompt record; one `Stop`, one `result`.
- Rescan: attribution recomputed on every transcript prefix ending at a prompt record matched the full-file result in all runs (`prefix_check.mismatches: []`).

## Missing events

- No hook carries `message.id`, `requestId` or usage. `MessageDisplay.message_id` / `turn_id` are UUIDs unrelated to `msg_…`.
- No `Stop` for an interrupted turn; no `UserPromptSubmit` for `/compact`.

## Files

- `events.jsonl`: hook payloads (reduced to identity and lifecycle fields) and stream-json `result` / `assistant` / `control_response` records, per run (`source` = `hook:<run>`, `stream-json:<run>`, `driver:<run>`).
- `transcripts.jsonl`: transcript `user`, `assistant`, `api-request`, `queue-operation`, `queued_command` / `model_call` attachments and `compact_boundary` records, content replaced by content types; the source file is in `source`.
- `correlation-matrix.json`: output of `claude-request-attribution.py --prefix-check` per session (prompts, every API message with mechanism, attribution, copy origin and rule disagreement).

Sanitization: [`tooling/sanitize.sh`](../../../tooling/sanitize.sh) with the scratch root as `<LAB>`, plus `<LAB_ENC>`, `<CLAUDE_TMP>`, `<ORG_UUID>`, `<PARENT_HARNESS_SESSION>`. Prompt text cut at 100 characters; system prompts, attachments other than `queued_command` / `model_call`, and account records dropped.
