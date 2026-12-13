# OC-E26

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E26
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`; external append to src/math.sh during lab_sleep
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: greeting edited by agent, math.sh by human
- Expected side effect: both modified
- Observed side effect: step.ended(files:[src/math.sh]) for the step that only ran lab_sleep + read
- Event sequence (key): human edit misattributed to agent step via snapshot
- Missing / notable: 
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
