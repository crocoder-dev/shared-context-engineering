# OC-E38: Inbox events of steered, queued, delegated, and reported input

- Harness: opencode v2.6.7, model `opencode/deepseek-v4.1-flash-free`. Date 2026-12-23.
- Mode: private `opencode serve --hostname 127.0.0.1`; prompts through `POST /api/session/{id}/prompt` with an explicit `delivery` for the follow-ups. Two root sessions ran at the same time.
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) via `event.subscribe()`.
- Purpose: earlier fixtures omit `session.inbox.*` and `tool.input.*`. This fixture holds those events and the lifecycle events that show their order.

## Sessions

| Session | Actions |
|---|---|
| `ses_d5c1cd0e0…` (inputs) | A prompt runs `sleep 6`. During the tool call, a `queue` prompt and then a `steer` prompt arrive. |
| `ses_d5c1cd0de…` (reports) | Turn 1 starts a subagent and ends. Its report wakes the session. Turn 2 sends a follow-up to the same child. Turn 3 runs `sleep 14` while the child finishes. |
| `ses_d5c1cc9ec…` (child) | Two delegated inputs in one reused child session. |

## Observed

- The three prompts of the inputs session run in one execution with one `session.execution.succeeded`. The `steer` prompt is delivered before the next model step, and the earlier `queue` prompt after the work ends.
- `session.inbox.enqueued` holds the item type, payload, and delivery. `session.inbox.delivered` holds only `inboxID`, which equals the user message ID.
- `session.tool.input.started` is the only tool event with the tool name.
- For both delegations the order is `tool.progress` with the child session ID, the child `inbox.enqueued`, and then `tool.success` with `metadata.status: "running"`. The reused child gets a new call ID.
- Each report is a `synthetic` item with `metadata.source: "subagent"` and `childID`, and no call ID. It is enqueued after the child terminal event.
- The second report is delivered into the running execution of turn 3. It starts no execution of its own.
- `session.created` has a `parentID` only for the child.

## Sanitization

`tooling/sanitize.sh --lab <scratch> --home <fake-home>`. Omitted: hook records and every bus event type that is not needed to show the order, including text, reasoning, usage, and `*.delta` events. No event of a kept type was removed. `seq` keeps the numbers of the full capture, so gaps are omitted records.
