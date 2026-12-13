# OC-E05

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E05
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: bash tests/run.sh
- Expected side effect: none
- Observed side effect: none
- Event sequence (key): tool.execute.before(shell) → shell.create.before(command,cwd,timeout,shell) → permission.evaluate(shell, resources=[subcommands]) → shell.created(sh_ id) → shell.exited(exit 0) → tool.execute.after(exitCode 0, wallTimeSeconds) → session.tool.success
- Missing / notable: tool id is `shell`, not `bash`
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
