# OC-E07

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E07
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`; lab config permission bash {'*':allow,'touch *':deny} (migrated to shell rules); OC-E07c adds OC_CAP_DENY plugin throw
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: E07/E07b: touch denied-marker.txt; E07c: echo hi > plugin-deny-marker.txt
- Expected side effect: no marker file
- Observed side effect: no marker in all 3 runs (git status clean)
- Event sequence (key): static deny: tool.execute.before → shell.create.before → tool.execute.after(error Permission.BlockedError) → session.tool.failed(type permission.rejected); plugin throw: tool.execute.before → (throw) → session.tool.failed(type unknown, thrown message), no tool.execute.after
- Missing / notable: static deny emits no permission.evaluate; shell.create.before fires before the deny (not proof of execution)
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
