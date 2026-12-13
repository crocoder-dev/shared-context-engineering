# CX-E13 — E13 modify then fail

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E13 modify then fail
- Execution mode: headless exec (runB)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "run: echo partial >> src/greeting.txt && false"
- Expected side effect: greeting.txt appended
- Observed: PostToolUse(Bash) fired with empty response; exec JSON exit_code 1 status failed; file was modified
- Missing / caveats: Partial mutation is invisible in the hook payload except via the command string.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreToolUse → codex-hook:PostToolUse → codex-exec-json:item.completed

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
