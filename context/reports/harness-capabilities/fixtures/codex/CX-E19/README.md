# CX-E19 — E19 mid-session model switch via TUI `/model`

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E19 mid-session model switch via TUI `/model`
- Execution mode: interactive TUI under tmux (tui1), `/model` -> GPT-5.6-Luna low "session only"
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "Run the shell command 'echo after-switch'"
- Expected side effect: none
- Observed: All subsequent hook payloads carry `model:"gpt-5.6-luna"`; no event announces the switch; config.toml unchanged
- Missing / caveats: No model-change/config-change hook.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:Stop → codex-hook:UserPromptSubmit → codex-hook:PreModelRequest → codex-hook:PreToolUse → codex-hook:PostModelRequest → codex-hook:PostToolUse → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:Stop

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
