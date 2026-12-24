# OC-E39: Live check of the SCE turn and request capture

- Harness: opencode v2.6.7, model `opencode/deepseek-v4.1-flash-free`. Date 2026-12-23.
- SCE: `nix build .#sce` from `802312d9` plus the uncommitted plugin change of plan `opencode-turn-request-capture` (T04). The installed plugin was byte-identical to `.opencode/sce-plugins/sce-agent-trace/index.ts` of the checkout.
- Capture: the lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`) next to the three SCE plugins. A scratch script compared each native event with the scratch Agent Trace DB.
- Limit: 120 seconds for each standalone run and for each wait in the serve run. No run reached it.

## Runs

| Run | Mode | Actions |
|---|---|---|
| `standalone` | `opencode run --standalone` | One turn starts a background subagent, runs `sleep 12`, runs a test script, and replies. |
| `serve` | private `opencode serve` | One session has two turns and then a manual compaction through `POST /api/session/{id}/compact`. A second session is interrupted during `sleep 30`. |
| `auto-compaction` | `opencode run --standalone` | One turn reads three files of 130 lines each. Lab config: model `limit.context: 12000` and `limit.output: 1500`; `compaction.buffer: 2000` and `compaction.keep.tokens: 500`. |

## Result

Every expected row was present, and no request row was extra. The final assistant text, `request_ended`, and `turn_ended` were stored in all three runs.

| Check | `standalone` | `serve` | `auto-compaction` |
|---|---|---|---|
| Model steps with an assistant message, `request_started`, and `request_ended` with equal tokens | 6/6 | 5/5 | 4/4 |
| Requests linked to a turn | 6 (2 from the child) | 5 | 4 |
| Text and reasoning parts, exact text | 7/7 | 4/4 | 4/4 |
| `session.usage.updated` events with one equal snapshot | 7/7 | 6/6 | 6/6 |
| `turn_ended` | 1 `completed` | 2 `completed`, 1 `interrupted` | 1 `completed` |
| Compaction rows | 0 | 1, trigger `manual` | 1, trigger `auto` |

- The child requests of `standalone` link to the root turn. The child has no turn of its own.
- `session.compaction.ended` held `tokens` for both the manual and the automatic compaction. The stored usage is equal.
- The manual compaction ran in an execution of its own, with its own `session.execution.succeeded`. It stored no turn, request, or second `turn_ended`.
- The automatic compaction ran inside the execution of the turn. The later requests kept the link to the same turn.
- As a control, the same comparison against the DB of a different run reported every native event of that capture as missing.

## Limits of this evidence

- Each scenario ran once. The runs do not show a persistence rate; see [OC-E37](../OC-E37/) for repeated runs.
- In `standalone`, the child report arrived while the parent still ran. A child that outlives the standalone process was not tested.

## Files and sanitization

- `events.jsonl`: native events that open, order, or end inputs, executions, steps, and compactions, and the usage events. Other event types and all hook records are omitted. `seq` keeps the numbers of the full capture.
- `observations.jsonl`: all `agent_observations` rows of these sessions.
- `tooling/sanitize.sh --lab <scratch>` was applied to both files.
