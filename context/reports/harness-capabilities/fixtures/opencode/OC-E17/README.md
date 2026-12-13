# OC-E17

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E17
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free` in SCE-setup lab (labS)
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Load generated sce-handover skill, report heading
- Expected side effect: none
- Observed side effect: skill tool id sce-handover completed; SCE DB unchanged
- Event sequence (key): opencode-run-json only (no capture plugin in this lab)
- Missing / notable: SCE plugins failed to load (see OC-E30)
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
