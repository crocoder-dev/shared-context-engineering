# OC-E06

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E06
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free` (run twice: OC-E06, OC-E06b)
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: bash tests/fail.sh
- Expected side effect: none
- Observed side effect: none; both runs identical
- Event sequence (key): shell.exited(exit 3) → tool.execute.after(status completed, exitCode 3) → session.tool.success(content incl. 'Exit code: 3')
- Missing / notable: nonzero exit is NOT a tool failure
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
