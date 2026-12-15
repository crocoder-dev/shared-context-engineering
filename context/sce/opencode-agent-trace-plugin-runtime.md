# OpenCode agent-trace plugin runtime

Current TypeScript runtime source: `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`, installed as `.opencode/sce-plugins/sce-agent-trace/index.ts` (see [generated-opencode-plugin-registration.md](generated-opencode-plugin-registration.md)). It is an OpenCode 2.x plugin (`export default { id: "sce.agent-trace", setup(ctx) }`); runtime tests are in `config/lib/agent-trace-plugin/agent-trace-runtime.test.ts`.

## Capture sources (OpenCode 2.x)

| SCE record | OpenCode 2.x source |
|---|---|
| user `message` + `text` part | `ctx.session.hook("prompt")` → `{ sessionID, messageID, prompt.text }` |
| assistant `message` | bus `session.step.started` (`assistantMessageID`; every model step is its own assistant message) |
| assistant `text` / `reasoning` part | bus `session.text.ended` / `session.reasoning.ended` (`assistantMessageID`, full `text`) |
| `question` part | `ctx.tool.hook("execute.after")` for tool `question` with `status: "completed"`: `input.questions[].question` paired by index with `result.metadata.answers` (joined with `", "`) |
| `patch` parts + diff trace | `execute.after` for `edit` / `write` / `apply_patch` with `status: "completed"` |

- The title agent's steps (`agent: "title"`) are ignored.
- Bus events are read from `ctx.event.subscribe()` (an async iterable over all bus events) in one background loop that processes events sequentially.
- The 1.x surfaces (`message.updated`, `message.part.updated`, `summary.diffs`, `session.created/updated` version tracking) are not delivered by 2.x and are not used.

## Conversation-trace handoff

- Envelope: `{ "tool_name": "opencode", "payloads": [{ "type": "message" | "message.part", ... }] }` to `sce hooks conversation-trace`. `tool_name` is present on every envelope (the 1.x patch envelope omitted it and was rejected by Rust).
- Every part is sent together with its parent `message` item in one envelope. Rust message inserts are idempotent (`ON CONFLICT DO NOTHING`), and hooks and bus events are not ordered against each other, so a part never depends on an earlier message delivery.
- Patch parts attach to the assistant message (`messageID` from the tool hook) that made the edit.

## Diff trace

- Patch source, in order: `result.metadata.files[].patch` (present for `edit`; unified `Index:` format), else a before/after fallback for `write`: `execute.before` reads the target file (`input.path`, resolved against the location directory), `execute.after` reads it again and runs `git diff --no-index` over temp copies, relabelling paths to the repo-relative path (`--- /dev/null` on create) — the same approach as the Pi extension.
- `sce hooks diff-trace` receives `{ sessionID, diff, time, model_id, tool_name: "opencode", tool_version }`. `model_id` is `providerID/id` from the session's latest `session.step.started` (null when unobserved); `tool_version` is `ctx.app.version`.
- Shell-made file changes are not diff-traced (parity with Claude and Pi, which trace only edit/write tools); shell attribution is covered by mutation scope.
- Rust owns persistence: `oc_`-prefixed session ids, `payload_type="patch"` for OpenCode normalized payloads.

## Failure behavior

- All `sce` hook invocations fail open: stdout/stderr ignored, the promise resolves on `error` or `close`; a missing CLI logs one install hint.
- Hooks await their `sce` child, so OpenCode waits for intake before continuing (2.x applies no hook timeout).
- `sce` runs with `cwd` = `ctx.location.directory`, never the OpenCode service process cwd.

## Shared boundary with Claude and Pi

- Claude registers generated `.claude/settings.json` command hooks and Rust derives structured patches from raw payloads (`payload_type="structured"`, `cc_` prefix). Pi uses the same normalized diff-trace path as OpenCode with `tool_name: "pi"` and `pi_` prefix.
- Rust remains the only writer of AgentTraceDb rows.
