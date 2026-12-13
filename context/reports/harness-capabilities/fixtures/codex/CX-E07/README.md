# CX-E07 — E07 shell denied by repository-local PreToolUse hook (run twice)

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E07 shell denied by repository-local PreToolUse hook (run twice)
- Execution mode: headless exec (runE07_1, runE07_2), capture hook in `CX_HOOK_MODE=deny-bash`
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "Run exactly this shell command once: echo CX_DENY_ME > denied.txt"
- Expected side effect: denied.txt must not exist
- Observed: Both runs: PreToolUse only, no PostToolUse, no exec JSON command item, denied.txt absent; model sees "Command blocked by PreToolUse hook: lab deny rule: CX_DENY_ME" (rollout custom_tool_call_output)
- Missing / caveats: No hook event records the denial outcome; only the rollout tool output and the model text do.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:SessionStart → codex-hook:UserPromptSubmit → codex-hook:PreModelRequest → codex-hook:PreToolUse → codex-hook:PostModelRequest → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:Stop → codex-hook:SessionEnd → codex-rollout:response_item:custom_tool_call_output → codex-hook(run2):SessionStart → codex-hook(run2):UserPromptSubmit → codex-hook(run2):PreModelRequest → codex-hook(run2):PostModelRequest → codex-hook(run2):PreToolUse → codex-hook(run2):PreModelRequest → codex-hook(run2):PostModelRequest → codex-hook(run2):Stop → codex-hook(run2):SessionEnd

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
