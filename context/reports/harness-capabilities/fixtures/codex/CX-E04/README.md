# CX-E04 — E04 invalid edit (old text absent)

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E04 invalid edit (old text absent)
- Execution mode: headless exec (runB)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "using your patch tool, try to replace NONEXISTENT_TEXT"
- Expected side effect: no change
- Observed: PreToolUse(apply_patch) fired; NO PostToolUse; rollout `custom_tool_call_output` carries "apply_patch verification failed"; no exec JSON item
- Missing / caveats: PostToolUse for failed apply_patch is absent (same as 0.153.4 probe06).
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreModelRequest → codex-hook:PreToolUse → codex-hook:PostModelRequest → codex-hook:PreModelRequest → codex-hook:PreToolUse → codex-rollout:response_item:custom_tool_call_output

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
