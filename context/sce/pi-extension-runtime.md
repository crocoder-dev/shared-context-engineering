# Pi extension runtime (SCE)

Project-local Pi extension that wires the Pi coding agent into SCE runtime
systems. Source of truth: `config/lib/pi-plugin/sce-pi-extension.ts`, emitted
verbatim by `config/pkl/generate.pkl` to payload-relative
`config/.pi/extensions/sce/index.ts` beneath Cargo `OUT_DIR`, temporary previews,
or packaging fallbacks.

## Registration model

- Pi auto-discovers `.pi/extensions/*/index.ts` in a trusted project; there is
  no registration manifest (unlike OpenCode's `opencode.json` `plugin` field).
- The extension is a single self-contained TypeScript file with no npm
  dependencies; imports from `@earendil-works/pi-coding-agent` are type-only
  (plus the `isToolCallEventType` narrowing helper).
- `config/lib/package.json` pins `@earendil-works/pi-coding-agent` `0.80.6` so
  the source type-checks under `config/lib` tooling; nothing is installed under
  `.pi/extensions/`. The runtime baseline is Pi `1.10.0`. The extension reads
  four Pi `1.10.0` additions through narrow local types, because the pinned
  types do not declare them: `turn_end.messageEntryId`, `agent_settled.aborted`,
  `session_compact.compactionEntry.usage`, and the `agent_before_settle` event
  with its `outcome`.
- Entry contract: default export `ExtensionFactory` — `(pi: ExtensionAPI) =>
  void` — registering handlers via `pi.on(event, handler)`.

## Implemented slice: bash policy enforcement

- `pi.on("tool_call", ...)` narrowed to bash via
  `isToolCallEventType("bash", event)`; non-bash events pass through.
- Delegates to `spawnSync("sce", ["policy", "bash", "--input", "normalized",
  "--output", "json"])` with `{ "command": ... }` on stdin and a 10s timeout —
  the same Rust evaluator contract used by the OpenCode plugin and the Claude
  `PreToolUse` hook.
- On `decision === "deny"` with a `reason`, the handler returns
  `{ block: true, reason }` (Pi's block-by-return contract; OpenCode blocks by
  throwing). The reason string comes from Rust
  `format_policy_block_message`, so it carries the policy ID and message.
- Fail-open: missing `sce` binary (ENOENT logs install guidance), timeout,
  non-zero exit, empty stdout, or invalid JSON all return without blocking.

## Implemented slice: conversation text capture

- `pi.on("message_end", ...)` captures completed messages, narrowed to
  `role === "user" | "assistant"` (skips `toolResult` and custom messages).
- Pi `message_end` carries no per-message ID in `0.80.6` or `1.10.0`; the
  handler uses `AssistantMessage.responseId` when present, otherwise
  `randomUUID()`. The parent `message` item and its `message.part` items ship
  in one mixed batch, so no cross-event ID mapping is needed.
- Part extraction: `TextContent.text` → `part_type: "text"`,
  `ThinkingContent.thinking` → `part_type: "reasoning"`; string user content
  becomes a single text part; empty text is skipped.
- Batches are piped to `sce hooks conversation-trace` with the normalized mixed
  `message` / `message.part` envelope and hardcoded `tool_name: "pi"`, keyed by
  `ctx.sessionManager.getSessionId()` with `cwd` from `ctx.cwd`.
- Fail-open fire-and-forget spawn: stdio `["pipe", "ignore", "ignore"]`,
  ENOENT logs install guidance, the promise resolves on every outcome and is
  not awaited by the handler.

## Implemented slice: edit/write diff capture

- `pi.on("tool_call", ...)` narrowed to `edit`/`write` records a pending
  mutation keyed by `toolCallId`: absolute target path (resolved against
  `ctx.cwd`), a repo-relative diff label (absolute when outside `cwd`), and
  prior file contents (`undefined` when the file does not exist yet).
- `pi.on("tool_result", ...)` looks up and deletes the pending entry first
  (cleanup on every result, including errors and duplicates), skips
  `isError` results, then re-reads the file; missing post-contents or
  unchanged contents are no-ops.
- Unified diffs come from writing before/after contents to `mkdtemp` temp
  files and spawning `git diff --no-index --no-ext-diff` — no npm
  dependencies. Only exit status 1 ("files differ") is accepted; the temp dir
  is always removed in `finally`. Header labels (`diff --git`, `---`, `+++`)
  are rewritten to the diff label only before the first `@@` marker so
  content lines are never touched; file creation rewrites to `--- /dev/null`.
- Each diff is emitted twice, both fire-and-forget fail-open spawns:
  - `sce hooks conversation-trace`: a mixed batch with `tool_name: "pi"` and a synthetic assistant
    `message` (`message_id` = `${toolCallId}-patch`) plus one
    `part_type: "patch"` part, mirroring the OpenCode patch-batch shape.
  - `sce hooks diff-trace`: normalized `{ sessionID, diff, time, model_id,
    tool_name: "pi", tool_version }` where `model_id` is
    `${ctx.model.provider}/${ctx.model.id}` or null, and `tool_version` is
    resolved from the installed Pi package (walking up from the resolved
    entry point, since `package.json` is not in Pi's `exports` map), nullable.

## Implemented slice: tool-call parts

- The first `tool_call` handler sends one `tool_call` part for every tool,
  including read-only and custom tools. It sends the part before the Bash
  policy and the mutation-scope gate, so a blocked call still has its
  `requested` part. The part does not mean that the tool ran.
- The first `tool_result` handler sends one `tool_result` part, or one
  `tool_failure` part when `isError` is true. The response is the native
  `content` array. The error is the text of its text blocks. `details` is not
  sent.
- Each item goes to `sce hooks conversation-trace` in its own one-item batch,
  through the same fire-and-forget spawn as the other slices. It has the native
  `toolCallId` as `tool_use_id`, and no `message_id` and no agent fields. The
  intake builds the message row and the `pi:` message ID; see
  [hooks command routing](agent-trace-hooks-command-routing.md).
- Tool parts do not depend on the execution tracker.

## Implemented slice: execution observations

- Handlers for `input`, `agent_start`, `turn_end`, `agent_before_settle`,
  `agent_settled`, `session_before_switch`, `session_shutdown`, and
  `session_start` feed `createPiExecutionTracker`. The tracker groups the
  events into executions. It sends turn, request, input, and terminal facts
  to the hidden `sce hooks pi-observation` intake.
- Handlers for `session_start`, `session_shutdown`, `model_select`, and
  `session_compact` send lifecycle and compaction facts to the same intake,
  independently of the tracker.
- The grouping, entry resolution, input pairing, lifecycle, and delivery rules are in
  [Pi execution observation capture](pi-execution-observations.md).
- The `message_end` conversation capture is independent of this slice and
  carries no usage.

## Verification

- `nix run .#pkl-check-generated` requires `config/.pi/extensions/sce/index.ts`
  in both temporary inventories and rejects a committed `config/.pi` tree.
- Edit `config/lib/pi-plugin/` and inspect temporary output when needed; never
  create or edit a repository generated copy.

## Rust-side session provenance

Rust `diff-trace` intake prefixes stored `diff_traces.session_id` values for
`tool_name: "pi"` payloads with `pi_` (idempotent for already-prefixed IDs),
via the `"pi"` arm in `prefixed_diff_trace_session_id()`
(`cli/src/services/hooks/mod.rs`). Unknown tool names still pass through
unprefixed.

Rust `conversation-trace` intake applies the same idempotent `pi_` prefix to
both message and part session IDs, while skipped and batch-failure diagnostics
retain the original producer-native session ID.

## Implemented slice: mutation-scope lifecycle

- `tool_call` gates the tracked built-ins `bash`, `edit`, and `write` through
  the hidden `sce hooks pi-mutation-scope` command and blocks fail-closed when
  attribution cannot be established. Read-only, custom, and unknown tools do
  not invoke the adapter.
- `tool_result` is forwarded as execution evidence; `tool_execution_end` is
  delivered only after that exact attempt's result delivery settles. A missing
  result or terminal transport failure uses the adapter's abandon/rebaseline
  path rather than fabricating a Close. `tool_execution_start` is telemetry
  only.
- Terminal delivery state is keyed by `(session_id, tool_call_id)` and blocks
  later tracked Starts while unresolved. Pi session and model provenance are
  captured at Start admission.

## Implemented slice: guarded user Bash

- `user_bash` uses the Pi `{ operations, result }` result API, which `0.80.6`
  and `1.10.0` share. On Unix it arms
  `sce hooks external-mutation-guard`, waits for durable `Armed`, and returns
  operations that relay the command, output, cancellation, and final result to
  the supervisor; Pi/Node never spawns the shell locally. On Windows it
  returns a full replacement failure result and never executes the command.
- The human command never creates a Pi AI scope. When SCE receives the event,
  the supervisor's guard remains active through shell termination and cleanup.
- A real interactive-TUI smoke confirmed marker presence during a running
  `!` command and marker cleanup after Pi cancellation; see
  [`Pi mutation-scope integration`](../cli/pi-mutation-scope-integration.md).

## Asset pipeline, install, and doctor coverage

- For repository builds, a pre-Cargo step evaluates the canonical Pkl model and
  passes its checksummed payload through `SCE_CLI_GENERATED_INPUT_DIR`.
  `cli/build.rs` validates and copies it into `OUT_DIR/pkl-generated`, then
  embeds the generated `config/.pi` tree wholesale as `PI_EMBEDDED_ASSETS`, so
  `sce setup --pi` installs the extension to
  repo-root `.pi/extensions/sce/index.ts` with no per-asset enumeration.
  Pkl-free package fallback preparation is owned by the Cargo distribution
  path rather than this runtime contract.
- `sce doctor` buckets embedded Pi assets under `extensions/` into a
  `Pi extensions` integration group (`collect_pi_integration_groups()` in
  `cli/src/services/doctor/inspect.rs`, `pi_asset::EXTENSIONS_DIR`), reporting
  present/missing/content-mismatch through the existing Pi integration problem
  kinds.

## Deferred non-goals

User-shell `!`/`!!` policy enforcement and bash-mutation diff tracing remain
deferred (see `context/plans/pi-extension-sce-integration.md`).

See also: [generated-opencode-plugin-registration.md](generated-opencode-plugin-registration.md),
[bash-tool-policy-enforcement-contract.md](bash-tool-policy-enforcement-contract.md)
