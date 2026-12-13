# CX-E20 — E20 manual compaction `/compact`

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E20 manual compaction `/compact`
- Execution mode: interactive TUI (tui1)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: `/compact`
- Expected side effect: context compacted
- Observed: PreCompact{trigger:"manual"} -> PreModelRequest{kind:"foreground_compaction"} -> PostModelRequest (token_usage) -> PostCompact{trigger:"manual"}; then SessionStart{source:"compact"} at the next prompt; rollout `compacted` record has `message:""` and `replacement_history` (truncated here)
- Missing / caveats: Pre/PostCompact carry session_id, turn_id, model, trigger, cwd, transcript_path but no summary text. Auto-compaction not attempted (bounded budget).
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreCompact → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:PostCompact → codex-hook:SessionStart → codex-rollout:event_msg:thread_settings_applied → codex-rollout:event_msg:thread_settings_applied → codex-rollout:event_msg:thread_settings_applied → codex-rollout:compacted → codex-rollout:event_msg:thread_settings_applied → codex-rollout:event_msg:thread_settings_applied

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
