# PI-E32: Stable turn identity and lifecycle

- Harness: Pi coding agent `1.10.0` (`@earendil-works/pi-coding-agent`), Node 24.16.0, Linux. Date 2026-12-15. SCE `0.4.0-pre-alpha-v19` (not loaded: capture extension only).
- Model: `openai-codex/gpt-5.6-luna`, thinking `low`.
- Mode: headless RPC (`pi --mode rpc --approve -e pi-capture.ts`) via [`tooling/pi-rpc-driver.mjs`](../../../tooling/pi-rpc-driver.mjs); P6 is `--mode json --fork`.
- Capture: [`tooling/pi-capture.ts`](../../../tooling/pi-capture.ts) (all 41 events; `PI_CAP_CONTINUE_ONCE` for P2), RPC stdout, session files. `_ctx` holds `sessionManager.getSessionId()` / `getLeafId()` at handler time (capture-side, not native).

## Runs

| Run | Action | Scenario |
|---|---|---|
| P1 | one process: `Reply with exactly: one`; two sequential reads; `Reply with exactly: one` again; `bash tests/slow.sh` + RPC `steer` after 4 s; `sleep 4; echo a` + RPC `follow_up` after 1.5 s; `bash tests/slow.sh` + RPC `abort` after 5 s; `Reply with exactly: after-abort` | 1, 2, 3, 4, 5, 7 |
| P2 | `Reply with exactly: first`; the capture extension returns `{continue: true}` plus a hidden `custom_message` from the first `agent_before_settle` | 6 |
| P3 | `bash tests/slow.sh`, then SIGINT to the process after 5 s | 8 |
| P4 | new process `--session <P3 file>`: `Reply with exactly: resumed` | 10 |
| P5 | one process: prompt in a new session, RPC `switch_session` to the P1 file, prompt | 9 |
| P6 | `--mode json --fork <P1 file> "Reply with exactly: forked"` | 11 (CLI) |
| P7 | `--session <P1 file>`, RPC `fork{entryId}`, prompt | 11 (RPC) |

## Observed

- `input` (`source: rpc`, text only, **no id**) is the first event of every accepted top-level prompt, followed by `before_agent_start` → `agent_start`.
- **Steering** (P1): `input` fires mid-run without `before_agent_start` / `agent_start`; the steer text becomes a `user` entry and the next `turn_start` (index 1) of the **same** `agent_start … agent_settled`.
- **Follow-up** (P1): `input` fires during the run; after the tool turn and the assistant's reply, the follow-up becomes `turn_start` index 2 with its own `user` entry, still inside the same `agent_start … agent_end`; one `agent_settled`.
- **Continuation** (P2): `agent_end` → `agent_before_settle` (returns `continue`) → a **second `agent_start` / `turn_start(0)` / `agent_end` / `agent_before_settle`** → one `agent_settled`. The continued request's entry is parented by the `custom_message` entry.
- **Abort** (P1): `tool_result` "Command aborted", assistant `stopReason: aborted` with `responseId: null` and usage all 0, `turn_end{outcome: aborted}`, `agent_end` → `agent_settled{aborted: true}`; **no `agent_before_settle`**.
- **SIGINT** (P3): the process exits; no `tool_execution_end`, `turn_end`, `agent_end`, `agent_settled` or `session_shutdown`. The session file ends at the assistant `toolUse` entry. **Resume from a new process** (P4) appends a new `user` entry under that dangling entry; no tool result and no marker for the lost execution is ever written.
- **Resume in the same process** (P5): `session_before_switch{reason: resume}` → `session_shutdown{reason: resume}` → `session_start{reason: resume}` with the original session id; new entries append to the original file.
- `turnIndex` restarts at 0 on every `agent_start`; it counts model requests within one low-level run, not prompts.
- `turn_end.messageEntryId` is the assistant entry; its `parentId` chain reaches the `user` (or `custom_message`) entry that caused it. `getLeafId()` at `input` / `before_agent_start` / `turn_start(0)` is still the previous entry: the prompt's own entry id is not known until the first `turn_end`.
- **Fork** (P6 CLI, P7 RPC): new session id, header `parentSession`, `session_start{reason: fork}` in process (P7). **Copied entries keep their entry ids, `parentId`s, `responseId`s and message timestamps.** PI-E23 states the opposite for entry ids; its own fixture shows them preserved too (`4a756ff3` in `events-E23a.jsonl` and `session-file-fork.jsonl`).

## Missing events

- No native id on `input`, `before_agent_start` or `agent_start`. No terminal event on SIGINT/SIGKILL.

## Files

- `events.jsonl`: reduced capture events (`pi-capture:<run>`) and RPC traffic (`rpc:<run>`); system-prompt messages omitted.
- `session-files.jsonl`: reduced session-file entries (ids, parents, roles, `responseId`, usage, content cut at 100 characters) for P1 (after P5/P7/P8), P2, P3 (after SIGINT), P4, P6, P7, P8.

Sanitized with `tooling/sanitize.sh` (scratch root → `<LAB>`), session directory → `--<LAB_ENC>--`. Session, entry, response and tool-call ids are kept.
