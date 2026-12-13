# OC-E30L

- Harness: opencode v2.5.1 (`@opencode/cli`); secondary runs on `opencode-ai` 1.18.31 (legacy plugin API)
- Experiment: E30L
- Mode: `opencode-ai` 1.18.31 (also installed globally, legacy plugin API), SCE setup lab (labL), legacy capture plugin prepended; runs E30L (killed by 180 s timeout after ~170 s startup) and E30L2
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: edit tasks
- Expected side effect: SCE rows
- Observed side effect: messages 10 (dedup by id), parts 5 (no duplicates), diff_traces 2, scopes 2, no -patch rows
- Event sequence (key): message.updated(user, summary.diffs) ×3; sce log: missing required field 'tool_name'
- Missing / notable: agent-trace helper export `recordConversationTrace` called as plugin → load error logged
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
