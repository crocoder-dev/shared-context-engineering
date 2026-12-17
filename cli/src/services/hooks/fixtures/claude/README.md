# Claude Code hook payload fixtures

Real stdin payloads that Claude Code delivered to command hooks. The tests load them through `cli/src/services/hooks/claude_fixture.rs` (`claude_fixture(name)`). Synthetic payloads do not belong in this directory.

## Versions

| Version | Status |
|---|---|
| 2.1.337 | Captured. This is the only hook payload fixture version. |
| 2.1.346 | Transcript fixtures only. See [Transcript fixtures](#transcript-fixtures-21346). |

The plan `claude-hook-capture-expansion` originally asked for 2.1.309 and one newer release. On 2026-12-10 the user upgraded the installed Claude Code to 2.1.337 and decided that only 2.1.337 is captured. No 2.1.309 fixtures are committed.

## Capture method

- Date: 2026-12-10, on Linux.
- A throwaway git repository registered one temporary hook command per event in `.claude/settings.json`. The command was `cat > <file>`, it exited 0, it wrote no stdout, and it had `timeout: 5`. No SCE hook ran inside that repository.
- Headless sessions used `claude -p`, with scenarios for parallel Read and Grep calls, a failing Bash call, a Write, a failing Read, an Agent subagent, a subagent resumed twice through `SendMessage`, slash commands and skills, a `!`-command skill, `/compact`, `--resume`, `/model`, TaskCreate and TaskUpdate, EnterWorktree and ExitWorktree, `--init`, `-w`, and auto mode.
- Interactive sessions ran the full TUI under a pseudo-terminal driven by a script. They covered permission prompts, idle notification, `/compact`, a local settings edit, `/add-dir`, and a `-w` worktree session exit.
- One representative payload was kept per event and variant. File names are `<Event>[-<variant>].json`.

### Redaction

Fixtures are pretty-printed with `jq`. Paths are rewritten as follows. No other field was changed.

| Original | Fixture |
|---|---|
| scratch repository | `/workspace/repo` |
| scratch output directory | `/workspace/out` |
| `~/.claude/projects/<slug>` | `/home/user/.claude/projects/-workspace-repo` |
| per-session temp and scratchpad directories | `/tmp/claude/...` |
| any other home directory | `/home/user` |

Session, prompt, agent, and tool-use identifiers are random values that Claude generated, and they are kept.

## Assumption results (2.1.337)

Each claim of the plan's "Verified hook contract" section is checked against the real payloads.

### Confirmed

- Common fields `session_id`, `transcript_path`, `cwd`, and `hook_event_name` exist on every event.
- `effort.level` exists on tool-context events: `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `PermissionRequest`, `PreSkillShellCommand`, `Stop`, and `SubagentStop`.
- `agent_id` and `agent_type` exist on tool events inside a subagent.
- No field exposes the Claude Code version.
- `PreToolUse` carries `tool_name`, `tool_input`, and `tool_use_id`.
- `PostToolUse` carries `tool_input`, `tool_response`, `tool_use_id`, and `duration_ms`, and it has no `is_error` field. `tool_response` is structured JSON for most tools and differs per tool.
- `PostToolUseFailure` carries `error`, `is_interrupt`, `duration_ms`, and `tool_use_id`.
- `PostToolBatch` carries `tool_calls[]` with `tool_name`, `tool_input`, `tool_use_id`, and `tool_response`. Items have no duration and no error flag. `tool_response` is the model-visible string.
- `UserPromptExpansion` carries `expansion_type`, `command_name`, `command_args`, `command_source`, and `prompt`, and it has no expansion ID. A skill and a `.claude/commands` command both report `expansion_type: "slash_command"`.
- `UserPromptSubmit` carries `prompt`.
- `Stop` carries `stop_hook_active`, `last_assistant_message`, `background_tasks[]`, and `session_crons[]`.
- `SubagentStart` carries `agent_id` and `agent_type`, and it has no parent-agent field.
- `SubagentStop` carries `stop_hook_active`, `agent_id`, `agent_type`, `agent_transcript_path`, `last_assistant_message`, `background_tasks`, and `session_crons`.
- On resume, `SessionStart` carries `seconds_since_last_response`, `context_tokens`, `prompt_cache_likely_expired`, and `estimated_cache_write_usd`.
- `SessionEnd` carries `reason`, with the values `other` (headless) and `prompt_input_exit` (interactive `/exit`).
- `PreCompact` carries `trigger` and `custom_instructions`, which is `null` when no instructions were given. `PostCompact` carries `trigger` and `compact_summary`.
- `PermissionRequest` carries `tool_name`, `tool_input`, and `permission_suggestions`, and it has no `tool_use_id`.
- `PreModelSwitch` and `PostModelSwitch` carry the same fields: `from_model`, `to_model`, `requested_model`, `source`, `context_tokens`, `prompt_cache_warm`, `cache_ttl`, `estimated_cache_write_usd`, and `pricing`.
- `ConfigChange` carries `source` (`local_settings`) and `file_path`.
- `CwdChanged` carries `old_cwd` and `new_cwd`. A Bash `cd` fires it.
- `PreSkillShellCommand` carries `tool_name`, `tool_input.command`, `tool_use_id`, `command_name`, `command_source`, and `invoked_by` (`user` or `claude`).
- `TaskCreated` and `TaskCompleted` carry `task_id`, `task_subject`, and `task_description`.
- `Notification` carries `message` and `notification_type` (`permission_prompt` or `idle_prompt`).
- `Setup` carries `trigger` (`init`).

### Refuted or refined

- **`SessionStart.model` is not always present.** It is absent on a headless `startup` and on `resume`. It is present on an interactive `startup` and on `compact`.
- **`SessionStart` has no `permission_mode`.** It has `prompt_id` only when `source` is `compact`.
- **`Notification.title` is absent** in both captured types.
- **`PostToolBatch` covers more than successful calls.** It includes failed calls, where `tool_response` is the error text (`PostToolBatch-failed_tool`). It also includes calls whose permission was not granted, where `tool_response` is the refusal text and no `PostToolUse` or `PostToolUseFailure` follows (`PostToolBatch-permission_declined`).
- **`SubagentStop` also fires for internal agents.** These have `agent_type: ""` and no matching `SubagentStart`:
  - After `/compact` (`SubagentStop-compaction`), `last_assistant_message` is the compaction summary.
  - After an interactive turn ends (`SubagentStop-internal_after_stop`), `last_assistant_message` is the main thread's closing text.
- **Interactive sessions add an undocumented `scratchpad_dir` field** to every event.
- **Background subagent results reach the main thread as `UserPromptSubmit`.** The `prompt` is a `<task-notification>` block (`UserPromptSubmit-task_notification`).
- **`UserPromptExpansion` and `UserPromptSubmit` carry no `effort`.**
- **`Setup` carries no `prompt_id` and no `permission_mode`.**

## `SubagentStop` completion identifier

No completion identifier exists. One subagent was started and then continued twice with `SendMessage`. It produced three `SubagentStop` payloads (`SubagentStop-resumed-1` to `-3`) with the same `agent_id` and the same key set, and they differ only in content. Each continuation also fires a new `SubagentStart` with the same `agent_id` (`SubagentStart-resumed`). T10 therefore uses the UUIDv7 fallback for `<completion>`.

## `prompt_id` presence per event

| Event | `prompt_id` |
|---|---|
| `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch` | present |
| `UserPromptSubmit`, `UserPromptExpansion` | present |
| `Stop`, `SubagentStart`, `SubagentStop` | present |
| `SessionEnd` | present (the last prompt's ID) |
| `SessionStart` | absent, except `source: "compact"` |
| `PreCompact`, `PostCompact` | present |
| `PermissionRequest`, `Notification` | present |
| `PreModelSwitch`, `PostModelSwitch` | present |
| `ConfigChange`, `CwdChanged`, `TaskCreated`, `TaskCompleted`, `PreSkillShellCommand` | present |
| `Setup` | absent |

## Unknown hook events

The bogus event `FutureUnknownEventXyz` was registered next to the real events.

- **2.1.337:** the interactive TUI shows the startup warning `Unknown hook event "FutureUnknownEventXyz" was ignored`, followed by the valid event list. The session then runs normally, and every other hook fires. Headless sessions run normally and print nothing.
- **2.1.309:** before the version decision, headless sessions on 2.1.309 ran normally with `FutureUnknownEventXyz` registered, and every other hook fired. No 2.1.309 payloads are committed.

Unconditional registration of events that an older Claude Code does not know is therefore tolerated. The interactive warning is visible to the user.

## `WorktreeRemove` with a second synchronous handler

Two synchronous `WorktreeRemove` handlers were registered without a `WorktreeCreate` hook. Neither fired in any of these cases:

- `ExitWorktree` with `action: "remove"`, headless.
- `-w` headless.
- `-w` interactive exit. The TUI reported `Worktree removed (no changes)`.

Default git worktree removal therefore does not run `WorktreeRemove` hooks, and the second handler did not change removal behavior. The existing `claude-mutation-scope` `WorktreeRemove` registration has the same limitation.

## Deferred hooks

These hooks could not be produced on 2.1.337. They are not registered by this plan.

| Hook | Reason |
|---|---|
| `WorktreeRemove` | Not fired by default git worktree removal (see above). Producing it requires a `WorktreeCreate` hook, which this plan must not register. |
| `InstructionsLoaded` | Not fired in headless or interactive sessions that loaded the root `CLAUDE.md`, read a file under a directory with a nested `CLAUDE.md`, or matched a `.claude/rules` `paths` rule. |
| `DirectoryAdded` | Not fired by `--add-dir` in headless sessions. Interactive `/add-dir` needs the directory trust dialog to be accepted, and the only available scratch location sits inside a git repository rooted at `/tmp`. Accepting would trust all of `/tmp`, so it was declined. |
| `PermissionDenied` | Fires only for auto-mode classifier denials. The classifier allowed every harmless command tried, and the model refused the rest before calling a tool. The existing `ClaudePermissionDenied` capture is unchanged. Only its fixture is missing. |
| `Elicitation`, `ElicitationResult` | Require an MCP server that issues elicitation requests. None is available. |
| `TeammateIdle` | Requires agent teams. None was configured. |

`FileChanged`, `MessageDisplay`, and `WorktreeCreate` are out of scope for the plan and were not registered.

## Interactive validation record

One interactive TUI session on Linux, driven through `tmux`, in a scratch repository set up with `sce setup --claude` and a release build of this checkout. The hook-invocation log and the Agent Trace DB were checked with the functions of `scripts/claude-hook-capture-smoke.sh`.

| Date | Claude Code | Scenario | Result |
|---|---|---|---|
| 2026-12-10 | 2.1.337 | Read, Bash, and an approved Write | Pass. Each call has an attempt and a result row. The Write also has a patch part. |
| 2026-12-10 | 2.1.337 | Write rejected at the permission prompt | Pass. The call has an attempt row only: no result row, no batch row, and no `PermissionDenied` observation. |
| 2026-12-10 | 2.1.337 | `/sce-plan` expansion | Pass. One `prompt_expansion` part. |
| 2026-12-10 | 2.1.337 | Subagent resumed twice | Pass. Three completions of one `agent_id`, three stored responses. |
| 2026-12-10 | 2.1.337 | `/compact`, two `/model` switches, `/exit` | Pass. `claude_pre_compact`, `claude_post_compact`, two `claude_model_switch`, and `claude_session_end` observations. |
| 2026-12-10 | 2.1.337 | Whole session | Pass. 140 hook calls exited 0, `conversation-trace` wrote no stdout, p95 hook wall time was 102 ms (max 110 ms), and the export reader returned no local-only row. |
| 2026-12-10 | 2.1.337 | `sce sync --format json` with the installed `sce`, in a separate interactive session on this repository | Pass. In the synced ID ranges, 16 `cc:local:` messages, 16 `cc:local:` parts, and 3 `local-` observations were not uploaded. All other rows were: 3 messages, 3 parts, and 13 observations. |

The session did not run a failing tool or `Grep`. The headless smoke script covers both.

Usage capture logs `usage_capture_failed` for a missing transcript on the first `UserPromptSubmit` of a session, because Claude Code has not written the file yet. `main` behaves the same. The smoke script counts these lines and does not fail on them.

## Transcript fixtures (2.1.346)

`2.1.346/transcript-<experiment>-<session>.jsonl` files are Claude transcript records, not hook payloads. The tests load them through `claude_transcript_fixture(name)`. Each line is rebuilt from a sanitized research record in `context/reports/harness-capabilities/fixtures/claude/<experiment>/events.jsonl` (CL-E36) or `transcripts.jsonl` (CL-E31): the record's `payload`, with the top-level `type` (and `subtype` for `system:<subtype>` events) taken from the record's `event` field. Message `content` is already reduced to `content_types` in the research fixture. No other field was changed.

### Bridge records

The sanitized research transcripts dropped records (tool results, attachments, and system records) that sit between kept records on a `parentUuid` chain. The request attribution walk needs those links. Each rebuilt transcript fixture therefore inserts one bridge record per `parentUuid` that no kept record of the same file defines:

```json
{"type":"attachment","uuid":"<missing parentUuid>","parentUuid":"<uuid of the nearest preceding kept record with a uuid>","sceFixtureBridge":true}
```

- A bridge is inserted directly before the first record that references the missing uuid. Records without a `uuid` (`api-request`, `queue-operation`) are not bridge targets.
- A bridge is never real Claude output. The marker `"sceFixtureBridge": true` identifies it.
- Removing every bridge line from the CL-E36 original and fork fixtures gives the earlier rebuild, byte for byte.
- The bridged files reproduce `CL-E31/correlation-matrix.json` when given to `tooling/claude-request-attribution.py --prefix-check`: every message has the same prompt, chain result, record count, and `requestRef`, and no prefix mismatches. The research computed that matrix on the raw transcripts. The `claude_request_attribution_*` tests assert the same values, transcribed from the matrix.
- The `model-calls` fixtures need no bridges.

### Files

| File | Source |
|---|---|
| `transcript-CL-E31-A.jsonl` | CL-E31 run A with the D and F resumes (`transcript:A(+D,F resume)`, session `bf9cb259…`): sequential Reads, two identical `Reply with exactly: ok` prompts, a two-block parallel Read message (`msg_…7vgdtp`), the resume, `/compact`, and a post-compaction Read. |
| `transcript-CL-E31-B.jsonl` | CL-E31 run B (`transcript:B`, session `ab49d647…`): a background Agent call and the later `task_notification` prompt turn. |
| `transcript-CL-E31-B-subagent.jsonl` | CL-E31 run B (`transcript:B subagent`, agent `a2064ec8d17ac8933`): a sidechain root `user` record with the spawning `promptId` and two subagent messages. Read as a subagent transcript. |
| `transcript-CL-E31-C.jsonl` | CL-E31 run C (`transcript:C`, session `7baf5eca…`): a tool turn interrupted through the SDK, then a new prompt. |
| `transcript-CL-E31-E-fork.jsonl` | CL-E31 run E (`transcript:E fork`, session `af5f5b50…`, `--resume A --fork-session`): eight messages copied from A, carrying `requestSessionId` (A) and user records with a rewritten `promptId` but the original `turnPromptId`, then one new fork message. No `api-request` record is copied. |
| `transcript-CL-E31-I.jsonl` | CL-E31 run I (`transcript:I`, session `f6b45be3…`): a second prompt queued mid-turn and absorbed without a new prompt record. |
| `transcript-CL-E36-original.jsonl` | CL-E36 S1 (`transcript:S1`): sequential Reads, an interrupted streamed request (`msg_…t2J3`, output 2, no `stop_reason`), `/compact`, and a completed reply. |
| `transcript-CL-E36-fork.jsonl` | CL-E36 S2 (`transcript:S2 fork`, `--resume S1 --fork-session`): the interrupted message copied with zero counters, a completed copy, and one new fork message. Copies carry `requestSessionId` (S1) and `sessionId` (S2). |
| `transcript-CL-E36-model-calls.jsonl` | CL-E36 S1 (`transcript:S1 model-calls`): the `/compact` request from `<session>/subagents/model-calls/*.record`. It contains an `attachment{model_call, sent{model}}`, the `user` prompt linked by `parentUuid`, and an `attachment{model_call, came{requestId, isAborted, stop_reason, usage}}`. It has no `msg_…` id. |
| `transcript-CL-E31-model-calls.jsonl` | CL-E31 (`transcript:A model-calls` in `transcripts.jsonl`, session `bf9cb259…`): the same `sent` → `user` → `came` compaction request shape with different counters. |
