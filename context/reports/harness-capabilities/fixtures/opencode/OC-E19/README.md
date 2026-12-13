# OC-E19

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E19
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`; second prompt with `-s <sid> -m opencode/big-pickle`
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Ask codeword after model change
- Expected side effect: none
- Observed side effect: answer PAPAYA; step.started.model = big-pickle
- Event sequence (key): no session.model.selected delivered to plugin in headless -m resume; model only in step.started / model.request
- Missing / notable: API switch emits session.model.selected (see OC-E20)
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
