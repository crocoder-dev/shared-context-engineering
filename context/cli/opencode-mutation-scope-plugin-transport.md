# OpenCode mutation-scope plugin transport

Detail split out of
[`opencode-mutation-scope-integration.md`](opencode-mutation-scope-integration.md)
to keep that file under the repository's per-file line budget: how the generated
OpenCode 2.x plugin maps OpenCode hooks onto the unchanged Rust adapter
(`sce hooks opencode-mutation-scope`), observes model provenance, and is ordered
against other plugins. Runtime evidence: OpenCode 2.5.1,
[`../reports/harness-capabilities/opencode.md`](../reports/harness-capabilities/opencode.md).

## Hook mapping

The plugin (`config/lib/mutation-scope-plugin/opencode-sce-mutation-scope-plugin.ts`,
installed as `.opencode/sce-plugins/sce-mutation-scope/index.ts`) is a pure
transport adapter — no protocol state, no business logic. It translates the 2.x
tool vocabulary into the adapter's (`shell` → `bash`):

| OpenCode 2.x | Adapter event | Failure mode |
|---|---|---|
| `tool.hook("execute.before")`, tool `write`/`edit`/`apply_patch` | `ToolExecuteBefore` (write-ahead `Start`) | fail-closed (throw) |
| `tool.hook("execute.before")`, tool `shell` | `ShellEnv` (bash `Start`) | fail-closed (throw) |
| `tool.hook("execute.after")`, tracked tool, `status: "completed"` | `ToolExecuteAfter` (`Close`) | best-effort |
| `tool.hook("execute.after")`, tracked tool, any other status | `ToolError` (abandon) | best-effort |

- Identity: `session_id` = hook `sessionID`, `call_id` = hook `id` (the provider
  call id). A missing/empty id on a tracked `execute.before` throws without
  spawning the adapter.
- The bash `Start` is anchored at `execute.before` because 2.x
  `shell.hook("create.before")` carries no `sessionID`/call id and fires before
  the permission check anyway. A denied or validation-failed call now receives
  `execute.after` with `status: "error"` (static deny, `Could not find oldString`,
  SIGINT interrupt), which the plugin forwards as `ToolError`, so a rejected
  call's scope is abandoned rather than left without a terminal signal.
- A shell command with a non-zero exit is a completed tool result and closes
  normally.
- `sce` runs synchronously (`spawnSync`, 20 s timeout) with `cwd` = the OpenCode
  location directory. Any failure to establish a `Start` — non-zero exit, spawn
  failure, timeout, or a missing `sce` CLI (`ENOENT`, which also logs an install
  hint) — throws, so OpenCode blocks the tool.

## Model and session provenance

The plugin reads `session.step.started` from `ctx.event.subscribe()` and keeps a
per-session model map: `model = providerID + "/" + id` from the step's `model`,
ignoring the `title` agent. Every step **replaces** the session's observation; a
step without a valid model **deletes** the entry, so a model switch or missing
evidence never resurrects a stale model. At `Start` the adapter receives the
cached model or `null` — never guessed, never copied from another session
(consistent with [`mutation-scope-provenance.md`](mutation-scope-provenance.md)).
Each model step is its own assistant message in 2.x, and `step.started` precedes
the tool calls of that step. Bus delivery is asynchronous, so a missing
observation yields `model: null` rather than a wrong model.

## Plugin ordering

A throw in an earlier plugin's `execute.before` skips every later plugin's
`execute.before` and every `execute.after` for that call. The mutation-scope
plugin therefore loads last: SCE plugins are configured directory entries in
`.opencode/sce-plugins/`, which load after all auto-discovered
`.opencode/plugins/*` user plugins and in `plugins`-array order, with
`sce-mutation-scope` last after the merge appends SCE entries behind every user
entry. A rejecting policy or user plugin thus runs before any `Start` is
established. `sce doctor` (`inspect_opencode_plugin_ordering_health`) flags an
installed `opencode.json` that lists `./sce-plugins/sce-mutation-scope` anywhere
but last. See
[`generated-opencode-plugin-registration.md`](../sce/generated-opencode-plugin-registration.md).
