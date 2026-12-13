# CX-E06 — E06 shell nonzero exit

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E06 shell nonzero exit
- Execution mode: headless exec (runA)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "run: bash tests/fail.sh"
- Expected side effect: none
- Observed: PostToolUse(Bash) fired with `tool_response` "FAIL intentional\n" only; exec JSON `exit_code:3,status:"failed"`
- Missing / caveats: Exit status not in hook payload. Run once for this ID; nonzero-exit PostToolUse also reproduced in CX-E02 and CX-E13.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreToolUse → codex-hook:PostToolUse → codex-exec-json:item.completed

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
