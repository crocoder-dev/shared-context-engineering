# CX-E15 — E15 explicit skill invocation `$lab-echo`

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E15 explicit skill invocation `$lab-echo`
- Execution mode: headless exec (runE15)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "$lab-echo please run the lab echo skill."
- Expected side effect: LAB_ECHO_SKILL_RAN echoed
- Observed: Hooks show only the raw prompt text and the resulting Bash call; rollout has a user message `<skill><name>lab-echo</name><path>...SKILL.md</path>...` with `content_item_kinds:["skills.selected_skill_instructions"]`
- Missing / caveats: No skill hook event; skill identity only in rollout.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:SessionStart → codex-hook:UserPromptSubmit → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:PreToolUse → codex-hook:PostToolUse → codex-hook:PreModelRequest → codex-hook:PostModelRequest → codex-hook:Stop → codex-hook:SessionEnd → codex-rollout:response_item:message

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
