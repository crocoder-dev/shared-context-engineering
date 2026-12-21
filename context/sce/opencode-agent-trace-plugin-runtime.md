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
- The loop persists each assistant step, text, and reasoning record with a synchronous `sce` child and does not `await` persistence. An awaited child stops the iterator from pulling later events, and a `--standalone` OpenCode process can exit before it consumes the last step's records.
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

- All `sce` invocations fail open: stdout and stderr are ignored, and a missing CLI logs one install hint.
- Hook records (prompt, `question` parts, `patch` parts, diff trace) use an asynchronous child that the hook awaits. The promise resolves on `error` or `close`, so OpenCode waits for intake before it continues (2.x applies no hook timeout).
- Bus-event records (assistant step, text, reasoning) use `spawnSync` with a 2 000 ms timeout and the same arguments and newline-terminated JSON envelope on stdin. A spawn error, non-zero exit, timeout, or thrown exception skips only that record; the event loop continues with later events. Each record blocks the plugin host's event loop until the child exits or the timeout expires.
- Each failed bus-event persistence attempt logs exactly one `console.warn`. The plugin checks the failure in this order and logs only the first match:
  1. ENOENT: the install hint only.
  2. Any other spawn error, including ETIMEDOUT: the error code and message. The SIGTERM that accompanies a timeout is not logged separately.
  3. A signal termination: the signal.
  4. A non-zero exit: the exit status.
  5. A thrown exception: the exception message.
- A bus-event failure warning names the record kind (`step`, `text`, or `reasoning`) and the session id. It must never contain message text, reasoning text, or the stdin envelope.
- A failure of the bus-event loop itself (the iterator or a handler) is logged with `console.warn` and ends the loop.
- `sce` runs with `cwd` = `ctx.location.directory`, never the OpenCode service process cwd.

## Bus replay deduplication

The plugin skips a repeated `session.text.ended` or `session.reasoning.ended` delivery for a part that it already persisted. It does not deduplicate step records or hook records.

- The part identity is `JSON.stringify([sessionID, assistantMessageID, partType, ordinal])`. `partType` is `text` or `reasoning`. JSON encoding keeps identifiers that contain a delimiter distinct.
- The identity includes `partType` because the bus `ordinal` is a per-kind index. One assistant message can deliver a reasoning part and a text part that both have `ordinal: 0`. The bus `ordinal` is not the native `session_part.ordinal`, which numbers all parts of a message together.
- An `ordinal` is valid when `Number.isInteger(ordinal) && ordinal >= 0`. A record whose `ordinal` is absent or invalid is persisted on every delivery.
- The plugin checks the identity before the `sce` call. It records the identity only after a call that returns no spawn error, no signal, and exit status 0. After any failure in [Failure behavior](#failure-behavior), a later delivery of the same part starts a new call. The plugin itself never retries a call.
- Exit status 0 includes Rust fail-open intake, which stores no row. A redelivery after a fail-open intake is skipped. A timeout counts as a failure, although the child can commit the row before it is killed, so a redelivery after a timeout can store a duplicate row.
- The identity set is a FIFO cache of at most 4096 identities (`MAX_PERSISTED_BUS_PART_IDENTITIES`). After the plugin adds an identity and the set size exceeds 4096, the plugin deletes the oldest identity in insertion order. A skipped redelivery does not refresh the position of its identity. A redelivery of a part whose identity was evicted starts a new call and can store a duplicate row.
- The identity set lives in the `setup` closure. It holds no message or reasoning text and lasts for one plugin instance. A plugin reload, an OpenCode restart, or a second OpenCode process starts with an empty set, so deduplication is not durable and not cross-process. The Agent Trace DB has no unique constraint on `parts`.

## Shutdown limitations

Runtime evidence: [OC-E37](../reports/harness-capabilities/fixtures/opencode/OC-E37/). In that experiment, 20 `--standalone` runs and one `opencode serve` lane persisted every delivered step, text, and reasoning record. One synchronous call took 25.8 ms at the median. OC-E37 ran with the earlier 10 000 ms bus-event timeout. No run measured a cold `sce` start.

- A SIGKILL of the plugin host can lose the one bus-event record whose child is running. Later events are never delivered.
- The plugin host does no other work while a bus-event child runs: about 26 ms per record normally, and up to the 2 000 ms timeout when `sce` hangs. A record whose child exceeds the timeout is lost and logs a timeout warning.
- Hook records keep the awaited asynchronous child. This change does not alter their exit behavior.

## Shared boundary with Claude and Pi

- Claude registers generated `.claude/settings.json` command hooks and Rust derives structured patches from raw payloads (`payload_type="structured"`, `cc_` prefix). Pi uses the same normalized diff-trace path as OpenCode with `tool_name: "pi"` and `pi_` prefix.
- Rust remains the only writer of AgentTraceDb rows.
