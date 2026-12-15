# CX-E34: Request identity and retry semantics

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna`, effort `low` unless stated, provider `openai` (ChatGPT auth). Date 2026-12-15. SCE `0.4.0-pre-alpha-v19` (not installed in this lab).
- Mode: headless `codex exec --json --dangerously-bypass-hook-trust --skip-git-repo-check`, `CODEX_HOME=<scratch>/home` (copied `auth.json`, hash unchanged), `approval_policy=never`, `sandbox_mode=workspace-write`.
- Capture: [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) on all 14 events (`codex-hook:<run>`), exec JSON (`codex-exec-json:<run>`), rollout records (`rollout:<thread suffix>`).

## Runs

| Run | Action | Scenario |
|---|---|---|
| X1 | `cat src/greeting.txt`, then `cat src/math.sh`, then one line (thread `…46c4df`) | 1, 2 |
| X2 | `-c model_reasoning_effort=high`: arithmetic + `cat src/math.sh` (thread `…c94a8d`) | 2, reasoning |
| X3 | spawn one subagent to `cat src/math.sh`, wait (thread `…be3287`, child `…f430d9`) | 3 |
| X4 | 900-word essay, SIGINT after 6 s (thread `…c11bb6`) | 5 |
| X5a / X5b | `exec resume <X1>` / `exec fork <X1>` (fork thread `…7344bb`) | 6 |
| X6 | `-c model_auto_compact_token_limit=12300 exec resume <X2>` + two commands | 4 (automatic foreground compaction) |
| X7, X7b, X7ca, X7cb | custom provider `labretry` = same ChatGPT endpoint and auth, `supports_websockets=false`, `request_max_retries=0`, `stream_max_retries=2`, `stream_idle_timeout_ms` 1200 / 50 / 400 / 400, effort `high` | 7 |

## Identity correlation

| Run | request_id | attempt | kind | turn_id | agent_id | status | response_id | usage (in / cached / out / reasoning / total) |
|---|---|---|---|---|---|---|---|---|
| X1 | `9dcea7d9` | 1 | sampling | `…296e4e` | – | completed | `…840fc47c` | 12010 / 9472 / 82 / 0 / 12092 |
| X1 | `660616e0` | 1 | sampling | `…296e4e` | – | completed | `…88ae8d94` | 12117 / 12007 / 56 / 0 / 12173 |
| X1 | `037a54cb` | 1 | sampling | `…296e4e` | – | completed | `…60693ae4` | 12214 / 12114 / 24 / 0 / 12238 |
| X2 | `a76b38a7` | 1 | sampling | `…69d8d8` | – | completed | `…3c85f2d1` | 12017 / 9472 / 121 / 46 / 12138 |
| X3 | `59f3e7fb` | 1 | sampling | `…84578a` (child) | `…f430d9` | completed | `…47e11132` | 19776 / 13932 / 54 / 0 / 19830 |
| X4 | `60912408` | 1 | sampling | `…91f1d9` | – | **cancelled** | – | none |
| X6 | `d29babd7` | 1 | sampling | `…611c28` | – | completed | `…310a97d0` | 14267 / 12176 / 77 / 0 / 14344 |
| X6 | `073c47a2` | 1 | **foreground_compaction** | `…611c28` | – | completed | `…bebdd3c9` | 14431 / 14264 / 160 / 0 / 14591 |
| X6 | `a4047346` | 1 | sampling | `…611c28` | – | completed | `…5eaac49b` | 14048 / 9472 / 29 / 0 / 14077 |
| X7b | `8dc53416` | 1, 2, 3 | sampling | `…bf601c` | – | **failed** ×3: "stream disconnected before completion: idle timeout waiting for SSE" | – | none |
| X7ca / X7cb | `5b56e9e9` / `f61b2c96` | 1, 2, 3 | sampling | – | – | failed ×3 each | – | none |

(Full rows for all 27 `PostModelRequest`s are in `events.jsonl`.)

## Observed

- `request_id` is one logical request: it **stays the same across retries** while `attempt_number` goes 1 → 2 → 3 (`PreModelRequest` and `PostModelRequest` per attempt, X7b/X7ca/X7cb). `(request_id, attempt_number)` was unique in all 27 observations.
- Every failed or cancelled attempt emits `PostModelRequest` with `status` (`failed` + `error`, or `cancelled`) and **no `token_usage` and no `response_id`**. The rollout has no `token_usage_record` for them. Whether the provider metered input for them is not observable.
- A retry that then succeeds was **not** reproduced (1200 ms: no retry; 50 ms and 400 ms ×2: all three attempts failed).
- After 3 failed attempts: exec `error` "Reconnecting... 1/2", "2/2", then `turn.failed`; rollout `task_complete{error}`; hooks `SessionEnd` but **no `Stop`**.
- `response_id` (`resp_…`) appears once per completed attempt, in `PostModelRequest` and `token_usage_record.response_id`. No response id appeared under two request ids. The fork rollout did not copy parent `token_usage_record`s, so no response id was seen twice across threads either.
- Subagent: child requests carry `thread_id` = child thread = `agent_id`, the child's own `turn_id`, and the **parent's** `session_id`. The hook payload has no parent turn id; the child rollout's `task_started.turn_attribution` has `parent_turn_id` = parent turn, `root_turn_id` = parent turn, `initiating_agent_path: "/root"`, and child `token_usage_record.root_turn_id` = parent turn.
- SIGINT during streaming (X4): `PostModelRequest{status: cancelled}` → `Interrupt` → `SessionEnd`; rollout `turn_aborted{reason: interrupted}`; no usage anywhere.
- Resume (X5a) appends to the same rollout and keeps the thread id; fork (X5b) creates a new thread whose `session_meta.forked_from_id` names the parent.
- **exec `turn.completed.usage` is thread-cumulative, not per turn**: X5a reports input 50602 although its only request had 14261; X5b (fork) reports 64881 = parent cumulative 50602 + own 14279. In a new thread's first turn it equals the turn sum (X1: 36341), which is what [CX-E29](../CX-E29/) observed.
- **Compaction usage is excluded from `token_count.total_token_usage` and from exec usage but included in `token_usage_record.thread_token_usage`**: X6 ends with exec / `token_count` output 274 and `thread_token_usage` output 434 = 274 + 160 (the compaction request). The `token_count` right after compaction has `last_token_usage` all 0.
- Rollout `compacted` carries `compaction_response_id` (= the compaction request's `response_id`) and `latest_token_usage_record`.

## Files

- `events.jsonl`: hook payloads reduced to identity, status and usage fields; exec `thread.*`/`turn.*`/`error` lines; rollout `session_meta`, `token_usage_record`, `compacted` and `event_msg` `task_started` / `task_complete` / `turn_aborted` / `token_count` (info only; rate limits dropped).

Sanitization: `tooling/sanitize.sh` with the scratch root as `<LAB>`; rollout content items, rate limits and account fields omitted.
