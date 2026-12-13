# CX-E01 — E01 successful file read (plus session bootstrap events)

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E01 successful file read (plus session bootstrap events)
- Execution mode: headless `codex exec --json` (runA)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: Step 1 of a 5-step prompt: "show the contents of src/greeting.txt using a shell command"
- Expected side effect: none (read)
- Observed: `cat src/greeting.txt` ran via tool `Bash` (code-mode `exec_command`); hook `tool_response` is stdout only
- Missing / caveats: No dedicated read tool: reads are shell commands (`tool_name: "Bash"`). No exit code in hook payload; exit code only in exec JSON `item.exit_code`.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:SessionStart → codex-hook:UserPromptSubmit → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:PreToolUse → codex-hook:PostToolUse → codex-exec-json:item.started → codex-exec-json:item.completed

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
