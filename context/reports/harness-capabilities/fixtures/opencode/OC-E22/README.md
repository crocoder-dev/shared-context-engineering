# OC-E22

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E22
- Mode: headless under setsid; SIGKILL to process group
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: same
- Expected side effect: no file
- Observed side effect: no file; no orphan; rc 137
- Event sequence (key): last events shell.created, tool.progress, usage.updated, then location.shutdown from standalone server; DB: session time_busy set, time_idle null, assistant finish error
- Missing / notable: no tool/step/execution terminal events
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
