# OC-E09

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E09
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Call lab_ok MCP tool
- Expected side effect: MCP log records tools/call
- Observed side effect: LAB_OK:e09; MCP _meta carries ai.opencode/sessionID
- Event sequence (key): Code Mode: tool.execute.before(execute, code) → tool.execute.before(lab_lab_ok, own call id) → permission.evaluate(action lab_lab_ok) → tool.execute.after(lab_lab_ok) → tool.execute.after(execute, toolCalls[])
- Missing / notable: MCP tools reached via `execute` wrapper; inner call id differs from model call id
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
