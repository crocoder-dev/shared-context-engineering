# PI-E28 — not run

Pi 1.10.0 has no built-in permission request/approval flow: `docs/security.md`
("it does not ask for approval before every tool call") and `docs/extensions.md`
(blocking is an extension `tool_call` gate). The only native approval-like prompt is
project trust (`project_trust` event, `--approve` / `--no-approve`, `~/.pi/agent/trust.json`),
exercised in PI-E30 (`events-untrusted-headless.jsonl` shows the `project_trust` event).
An approval UI can be built by an extension (`examples/extensions/permission-gate.ts`
using `ctx.ui.confirm`, surfaced as `ui_prompt_start` / `ui_prompt_end`); it was not run.
