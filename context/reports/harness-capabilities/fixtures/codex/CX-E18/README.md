# CX-E18 — E18 subagent delegation

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E18 subagent delegation
- Execution mode: headless exec (runE18b)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "You MUST use the spawn_agent tool exactly once ..."
- Expected side effect: sub-agent ran `cat src/greeting.txt`
- Observed: `collaborationspawn_agent` / `collaborationwait_agent` Pre/Post (ids `call_*`, spawn `message` is an encrypted `gAAAA...` blob); SubagentStart/SubagentStop with `agent_id` = child thread id, `agent_type:"default"`, child `turn_id`; child tool calls carry `agent_id`; child Pre/PostModelRequest carry `thread_id`=child + token_usage; SubagentStop has `agent_transcript_path`; child rollout session_meta has `parent_thread_id`, depth, agent_path
- Missing / caveats: First attempt (runE18, not kept) the model did the work itself without spawning.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:SessionStart → codex-hook:UserPromptSubmit → codex-hook:PreModelRequest → codex-hook:PreToolUse → codex-hook:PostModelRequest → codex-hook:PostToolUse → codex-hook:PreModelRequest → codex-hook:SubagentStart → codex-hook:PreModelRequest → codex-hook:PreToolUse → codex-hook:PostModelRequest → codex-hook:PostModelRequest → codex-hook:PreToolUse → codex-hook:PostToolUse → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:SubagentStop → codex-hook:PostToolUse → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:Stop → codex-hook:SessionEnd → codex-exec-json:item.completed → codex-exec-json:item.completed → codex-rollout(child):session_meta → codex-rollout(child):session_meta

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
