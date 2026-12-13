# CX-E28 — E28 permission request / approval / denial

- Harness: OpenAI Codex CLI `codex-cli 0.177.4` (native `x86_64-unknown-linux-musl`), model `gpt-6-luna` effort `low` unless stated
- Experiment: E28 permission request / approval / denial
- Execution mode: headless exec read-only sandbox + `approval_policy="on-request"` (runE28); MCP with `approval_policy="never"` (runC)
- Capture: observe-only command hook [`tooling/codex-capture-hook.sh`](../../../tooling/codex-capture-hook.sh) registered for all 14 events in lab `.codex/hooks.json` (source `codex-hook`); `codex exec --json` stdout (`codex-exec-json`); rollout JSONL under `$CODEX_HOME/sessions` (`codex-rollout`); lab MCP log; SCE Agent Trace DB (`sce-agent-trace-db`) where applicable
- Prompt / action: "Run the shell command: echo perm > perm.txt ... request escalated permissions once"
- Expected side effect: perm.txt absent
- Observed: Sandbox failure -> PostToolUse with error text; escalation -> PreToolUse then PermissionRequest{tool_input.description} with no tool_use_id; exec auto-rejects (no PostToolUse). MCP with policy never -> PermissionRequest then call fails "requires approval, but approval policy is never"
- Missing / caveats: No hook event for the approval decision itself; `permission_mode` is "default" (on-request) vs "bypassPermissions" (never).
- Event sequence (file order; hook `seq` can collide when hooks run concurrently, use `recv_ts`): codex-hook:PreToolUse → codex-hook:PostToolUse → codex-hook:PreToolUse → codex-hook:PermissionRequest → codex-exec-json:item.completed → codex-exec-json:item.completed → codex-hook(mcp-approval-never):PermissionRequest → codex-exec-json(mcp-approval-never):item.completed

Sanitization: `tooling/sanitize.sh` (lab root → `<LAB>`, scratch `CODEX_HOME` → `<FAKE_HOME>`, scratch dir → `<SCRATCH>`), rollout `creator_user_id`/`creator_account_id` → `<REDACTED_ACCOUNT>`, strings longer than 700 chars cut with a `…<truncated:N chars>` marker. Rollout records are a selected subset, not full transcripts. Exec JSON / rollout / DB records have `seq:null, recv_ts:null` (not hook-delivered).
