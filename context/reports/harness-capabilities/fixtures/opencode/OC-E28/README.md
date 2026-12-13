# OC-E28

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E28
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`; edit permission set to ask; OC-E28a without, OC-E28b with --auto
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Edit greeting
- Expected side effect: a: unchanged; b: modified
- Observed side effect: as expected
- Event sequence (key): permission.evaluate(effect ask) → permission.asked → a: tool.execute.after(error non-interactive) → permission.replied(reject) → tool.failed(permission.rejected); b: permission.replied(once) → completed
- Missing / notable: —
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
