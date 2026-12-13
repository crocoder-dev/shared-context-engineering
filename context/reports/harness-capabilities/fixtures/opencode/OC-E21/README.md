# OC-E21

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E21
- Mode: headless under setsid; SIGINT to process group after shell.created (run twice)
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: sleep 77 && echo done > after-sleep.txt
- Expected side effect: no file
- Observed side effect: no file; no orphan sleep; rc 130
- Event sequence (key): shell.exited(status killed) → tool.execute.after(error) → session.tool.failed → session.step.failed(aborted) → session.execution.interrupted(reason user) → location.shutdown
- Missing / notable: —
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
