# OC-E23

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E23
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`; run -s <sid> twice, then -c --fork
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Remember PAPAYA, recall
- Expected side effect: none
- Observed side effect: same sessionID across E23a/E23b/E19; fork gave new ses_ id
- Event sequence (key): session.fork hook + session.model.selected on fork
- Missing / notable: —
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
