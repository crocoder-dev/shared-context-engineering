# CX-E09-resources — E09 supplement: MCP resources and MCP side-effect tool

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E09 supplement: MCP resources and MCP side-effect tool
- Execution mode: headless exec (runC2)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "call lab_write ... read the MCP resource lab://info"
- Expected side effect: mcp-out.txt written by MCP server
- Observed: `list_mcp_resources` / `read_mcp_resource` are hookable tools with `server` in `tool_input`; `mcp__lab__lab_write` Pre/Post
- Missing / caveats: MCP prompts not exercised (Codex exposes no prompt tool to the model in this run).
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreToolUse → codex-hook:PostToolUse → codex-hook:PreToolUse → codex-hook:PostToolUse → codex-hook:PreToolUse → codex-hook:PostToolUse

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
