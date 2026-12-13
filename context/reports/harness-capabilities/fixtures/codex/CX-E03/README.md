# CX-E03 — E03 successful file edit

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E03 successful file edit
- Execution mode: headless exec (runB)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "using your patch tool, change 'hello' to 'hello world' in src/greeting.txt"
- Expected side effect: src/greeting.txt updated
- Observed: `apply_patch` Pre/Post with identical `tool_use_id`; `tool_input.command` = freeform patch text; `tool_response` = "Exit code: 0 ... Success. Updated the following files: M src/greeting.txt"
- Missing / caveats: none
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreToolUse → codex-hook:PostModelRequest → codex-hook:PostToolUse → codex-exec-json:item.completed

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
