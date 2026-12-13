# CX-E14 — E14 multi-file edit in one tool call

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E14 multi-file edit in one tool call
- Execution mode: headless exec (runB)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "in ONE single patch tool call, add a line to src/math.sh AND create src/b.txt"
- Expected side effect: both files changed
- Observed: One apply_patch Pre/Post pair covering two files; exec `file_change` lists both
- Missing / caveats: True concurrent/parallel tool calls were NOT reproduced (model serialized calls); see CX-E18 for overlapping hook delivery.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreToolUse → codex-hook:PostToolUse → codex-exec-json:item.completed

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
