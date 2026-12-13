# OC-E29

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E29
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free` (E05 session) + opencode.db read after run
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: usage comparison
- Expected side effect: none
- Observed side effect: step_finish/step.ended per-step tokens; session.usage.updated cumulative; session_v2 totals include title call
- Event sequence (key): —
- Missing / notable: cost 0 on free model
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
