# CX-E29 — E29 native usage vs hook-visible usage

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E29 native usage vs hook-visible usage
- Execution mode: headless exec (runA) + TUI compaction request
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: (runA prompt)
- Expected side effect: n/a
- Correction (2026-12-15, [CX-E34](../CX-E34/)): exec `turn.completed.usage` is thread-cumulative. The equality below holds because this was the thread's first turn; on a resumed or forked thread it also counts the earlier history.
- Observed: 6 PostModelRequest token_usage values (per request) sum exactly to exec `turn.completed.usage` (input 74717, cached 65280, output 367); rollout `token_usage_record.usage` == per-request, `turn_token_usage`/`thread_token_usage` cumulative; `token_count.info.last_token_usage` per request, `total_token_usage` cumulative
- Missing / caveats: No cost field anywhere. TUI exit banner reports input excluding cached.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PostModelRequest → codex-hook:PostModelRequest → codex-hook:PostModelRequest → codex-hook:PostModelRequest → codex-hook:PostModelRequest → codex-hook:PostModelRequest → codex-exec-json:turn.completed → codex-rollout:token_usage_record → codex-rollout:event_msg:token_count → codex-rollout:token_usage_record → codex-rollout:event_msg:token_count → codex-rollout:token_usage_record → codex-rollout:event_msg:token_count → codex-rollout:token_usage_record → codex-rollout:event_msg:token_count → codex-rollout:token_usage_record → codex-rollout:event_msg:token_count → codex-rollout:token_usage_record → codex-rollout:event_msg:token_count → codex-hook:PostModelRequest

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
