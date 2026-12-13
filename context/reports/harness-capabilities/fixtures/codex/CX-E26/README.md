# CX-E26 — E26 human file modification during a session (SCE lab)

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E26 human file modification during a session (SCE lab)
- Execution mode: headless exec (runE26) + driver writes human.txt during `lab_sleep`
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "call lab_sleep ms 15000; then run echo after > after.txt"
- Expected side effect: human.txt + after.txt
- Observed: SCE mutation trace recorded the human write (plus mcp.log growth) as `ineligible_unscoped` at the next Bash start boundary; after.txt `ai_exclusive`
- Missing / caveats: No harness event for human edits.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): lab-driver:human_write human.txt → sce-agent-trace-db:mutation_trace_events → sce-agent-trace-db:mutation_trace_events → sce-agent-trace-db:mutation_trace_events → sce-agent-trace-db:mutation_trace_events → sce-agent-trace-db:mutation_trace_events → sce-agent-trace-db:mutation_trace_events → codex-exec-json:item.completed → codex-exec-json:item.completed → codex-exec-json:item.completed → codex-exec-json:item.completed

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
