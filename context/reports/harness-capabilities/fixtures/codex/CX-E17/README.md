# CX-E17 — E17 generated SCE workflow invocation `$sce-handover` in the SCE lab

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E17 generated SCE workflow invocation `$sce-handover` in the SCE lab
- Execution mode: headless exec (runE17) with real SCE hooks
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "$sce-handover Write a very short handover ..."
- Expected side effect: context/handovers/handover-*.md created
- Observed: SCE persisted only the prompt text (`parts.text` starting "$sce-handover") and the final assistant text; no skill/workflow observation
- Missing / caveats: Workflow identity derivable only from prompt text prefix.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-exec-json:item.completed → codex-exec-json:item.completed → sce-agent-trace-db:parts → sce-agent-trace-db:parts

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
