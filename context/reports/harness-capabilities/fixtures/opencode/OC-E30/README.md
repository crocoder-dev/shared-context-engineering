# OC-E30

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E30
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free` in a lab after `sce setup --opencode --hooks --non-interactive` (labS)
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: read, edit, shell, MCP, skill
- Expected side effect: edit lands; SCE rows expected
- Observed side effect: edit landed; SCE DB: 0 messages/parts/diff_traces/scopes/observations; doctor ok
- Event sequence (key): debug log: all 3 SCE plugins 'failed to load plugin … Plugin must export a default definition'
- Missing / notable: SCE integration inert; failure only a WARN log
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
