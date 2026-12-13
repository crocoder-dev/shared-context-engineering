# OC-E03

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E03
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Edit greeting hello→goodbye
- Expected side effect: src/greeting.txt modified
- Observed side effect: modified (git status M)
- Event sequence (key): read → edit: tool.execute.before(edit) → permission.evaluate(edit) → tool.execute.after(result.metadata.files[].patch unified diff) → session.tool.success(metadata.files) → session.step.ended(files:[src/greeting.txt])
- Missing / notable: no summary.diffs / session.diff; patch only in tool metadata
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
