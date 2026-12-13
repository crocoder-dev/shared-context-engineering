# OC-E15

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E15
- Mode: headless `opencode run --standalone --format json -m opencode/deepseek-v4.1-flash-free`
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Use the lab-echo skill
- Expected side effect: LAB_ECHO_SKILL_RAN echoed
- Observed side effect: skill ran
- Event sequence (key): tool.execute.before(skill, input.id lab-echo) → permission.evaluate(skill, resources [lab-echo]) → tool.execute.after(directory + <skill_content>) → shell echo
- Missing / notable: skill discovered from .opencode/skills
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
