# CX-E24 — E24 test run and git commit in the SCE lab

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E24 test run and git commit in the SCE lab
- Execution mode: headless exec (runE24: default workspace-write sandbox; runE24b: `-s danger-full-access`)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "git add ... && git commit -m 'lab: codex commit' ."
- Expected side effect: commit created in runE24b only
- Observed: workspace-write sandbox blocks `.git/index.lock`; with full access SCE git hooks ran and wrote one `agent_traces` row attributing ai lines to model `gpt-6-luna` with `cx_` session links
- Missing / caveats: None.
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-exec-json(runE24):item.completed → codex-exec-json(runE24):item.completed → codex-exec-json(runE24):item.completed → codex-exec-json(runE24b):item.completed → codex-exec-json(runE24b):item.completed → codex-exec-json(runE24b):item.completed → sce-agent-trace-db:agent_traces

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
