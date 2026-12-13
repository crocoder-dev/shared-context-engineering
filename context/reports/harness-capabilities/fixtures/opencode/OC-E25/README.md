# OC-E25

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E25
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free` with extra plugins: throw-in-setup, syntax-error, 15 s async execute.before
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: env | grep OPENCODE
- Expected side effect: none
- Observed side effect: command ran after 15 s hook delay
- Event sequence (key): debug log: failed to load plugin (BuildMessage / LAB_SETUP_THROW) WARN; capture plugin still loaded; tool output shows AGENT=1, OPENCODE=1, OPENCODE_SESSION_ID
- Missing / notable: no plugin-load-failure event; slow hook not timed out (15 s)
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
