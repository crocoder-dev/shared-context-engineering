# CX-E23 — E23 resume and fork identity

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E23 resume and fork identity
- Execution mode: headless `codex exec resume <id>` (runE23) and `codex exec fork <id>` (runFork)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "Reply with the single word: resumed" / "forked"
- Expected side effect: none
- Observed: Resume: same session_id, SessionStart{source:"resume"}, same transcript_path. Fork: new session_id, SessionStart{source:"fork"}, no parent id in hook; rollout session_meta `forked_from_id`
- Missing / caveats: Fork parent link only in the rollout.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:SessionStart → codex-hook:UserPromptSubmit → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:Stop → codex-hook:SessionEnd → codex-hook(fork):SessionStart → codex-hook(fork):UserPromptSubmit → codex-rollout(fork):session_meta

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
