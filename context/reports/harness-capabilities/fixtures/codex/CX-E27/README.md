# CX-E27 — E27 interactive-mode spot check of hook delivery

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E27 interactive-mode spot check of hook delivery
- Execution mode: interactive TUI (tui1) via tmux after "Trust all" in the hook review dialog
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "Run the shell command 'cat src/greeting.txt', then call the lab_ok MCP tool"
- Expected side effect: none
- Observed: Same event set as headless; SessionStart fires lazily at first prompt; hooks run in the app-server daemon process; `/quit` did NOT fire SessionEnd (fired ~45 s later only when the daemon was terminated, reason "other")
- Missing / caveats: Two hooks shared one capture seq number (concurrent hook processes); use recv_ts for order.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:SessionStart → codex-hook:UserPromptSubmit → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:PreToolUse → codex-hook:PostToolUse → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:PreModelRequest → codex-hook:PreToolUse → codex-hook:PostModelRequest → codex-hook:PostToolUse → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:Stop

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
