# OC-E12

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E12
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: rm src/greeting.txt via shell
- Expected side effect: file deleted
- Observed side effect: D src/greeting.txt
- Event sequence (key): shell hooks; step.ended(files:[src/greeting.txt]) from snapshot diff
- Missing / notable: deletion visible only through step.ended.files / snapshot
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
