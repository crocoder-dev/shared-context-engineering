# CX-E10 — E10 failing MCP tool call (isError)

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E10 failing MCP tool call (isError)
- Execution mode: headless exec (runC2)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "call lab_fail with reason 'boom'"
- Expected side effect: tool error
- Observed: PreToolUse(mcp__lab__lab_fail) only; NO PostToolUse; MCP log proves the body executed (isError:true); exec JSON mcp_tool_call item carries the error
- Missing / caveats: PostToolUse absent for MCP isError (same as 0.153.4).
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreToolUse → codex-hook:PreToolUse → codex-exec-json:item.completed → lab-mcp-log:tools/call → lab-mcp-log:result

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
