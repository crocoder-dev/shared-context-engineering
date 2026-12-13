# OC-E20

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E20
- Mode: `opencode serve` + `run --server`; SSE `/api/event` captured; POST /api/session/{id}/model then POST /api/session/{id}/compact
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()` + `tool/shell/permission/session` hooks, plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`); extra sources are named in each record's `source`.
- Prompt / action: Manual compaction + model switch via API
- Expected side effect: none
- Observed side effect: compaction summary produced; next answer KIWI by big-pickle
- Event sequence (key): session.model.selected(previous) → session.compaction hook → session.compaction.started(reason manual) → compaction.ended(summary text, model) → step.started(model big-pickle)
- Missing / notable: SSE records: recv_ts null
- Sanitization: `tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root, so lab dirs appear as `<LAB>/labA`, `<LAB>/labS`, `<LAB>/labL`). Omitted: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info` (tool description), `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`).
