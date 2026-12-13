# OC-E27

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E27
- Mode: interactive TUI (`opencode --standalone` in tmux)
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: shell run, /compact, then Esc-interrupted sleep
- Expected side effect: none
- Observed side effect: all hooks delivered; root session.created delivered; compaction; interruption
- Event sequence (key): same hook set as headless; session.created present interactively
- Missing / notable: —
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
