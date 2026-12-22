# Claude Raw Hook Capture (removed)

## Removal summary

The `sce hooks claude-capture <event-name>` CLI route, `ClaudeCaptureEvent`, `HookSubcommand::ClaudeCapture`, the former `claude_transcript.rs` enrichment module (the current `claude_transcript.rs` is the bounded transcript reader used by the Claude model resolver), and `RepoPaths::claude_capture_tmp_dir()` were removed in T05 of the `claude-typescript-model-cache-remove-rust-capture` plan.

Rust now exposes these active intakes for Claude/OpenCode editor runtimes:

- `sce hooks diff-trace` — STDIN JSON intake for OpenCode normalized or Claude structured diff-trace payloads with optional/nullable direct attribution. Rust persists direct payload-derived `model_id` and `tool_version` values as-is; Claude model metadata is resolved by the [Claude model resolver](./claude-model-resolver.md), which does not restore the generic session-level abstraction.
- `sce hooks conversation-trace` — STDIN JSON intake for normalized mixed-batch message/part payloads and supported raw Claude `UserPromptSubmit`, `Stop`, `StopFailure`, `PostToolUse`, and `PostToolUseFailure` events, which persist as typed atomic message/part events (every failed tool call and every API-error turn ending included). Claude `PostToolUse` `Write` / `Edit` patch parts get their line `session_id`, hunk `model_id`, and `attribution` object from the [Claude model resolver](./claude-model-resolver.md#patch-part-attribution). Runtime intake failures log `sce.hooks.conversation_trace.error` and fail open to the hook producer.

`sce hooks session-model` is no longer supported. Generated Claude settings register `SessionStart` for local model-state attribution only and newly register `PostModelSwitch`; neither event is part of the removed raw-capture route.

## Historical artifact contract

Before removal, the raw capture route:

- Was a hidden/internal CLI route: `sce hooks claude-capture <event-name>`.
- Accepted `SessionStart`, `UserPromptSubmit`, `PostToolUse`, and `Stop`.
- Wrote pretty-printed JSON artifacts to `context/tmp/claude/<timestamp>-<attempt>-<event-name>.json`.
- Enriched `PostToolUse` artifacts with the model identity from the Claude transcript.
- Did not write AgentTraceDb or derive diff traces.

The generated Claude TypeScript runtime at `config/.claude/plugins/sce-agent-trace.ts` previously forwarded the original payload to `sce hooks claude-capture` before deriving normalized `diff-trace` payloads. That raw-capture forwarding was removed in T04 when the TypeScript runtime switched to sending only normalized `session-model` and `diff-trace` payloads.

## Current state

- Claude settings call the generated Bash helper `.claude/hooks/run-sce-or-show-install-guidance.sh` via generated `.claude/settings.json` command hooks before invoking `sce`: `SessionStart`, `PostModelSwitch`, `SessionEnd`, `PreCompact`, `PostCompact`, `PermissionRequest`, `PermissionDenied`, `SubagentStart`, and `SubagentStop` pipe lifecycle JSON to `sce hooks claude-observation` (unmatched), matched `PostToolUse Write|Edit|MultiEdit|NotebookEdit` pipes raw hook event JSON to `sce hooks diff-trace`, `UserPromptSubmit`, `Stop`, `StopFailure`, unmatched `PostToolUse`, and `PostToolUseFailure` pipe raw hook event JSON to `sce hooks conversation-trace`, and `PreToolUse Bash` pipes raw hook event JSON to `sce policy bash`. The helper emits `sce CLI not found. Install it from https://sce.crocoder.dev/docs/getting-started#install-cli` and exits successfully when `sce` is missing; when `sce` exists it `exec`s the original command arguments so Rust receives stdin and owns stdout/stderr/exit behavior. Rust handles extraction, validation, and persistence without a TypeScript intermediary. The lifecycle registrations append typed `agent_observations` rows and update model state only for `SessionStart` and `PostModelSwitch`; they do not restore raw event capture.
- Generated `.claude/settings.json` also registers the hidden `sce hooks claude-mutation-scope` mutation-scope adapter through the same Bash helper, with **no** `matcher`, on `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `PostToolBatch`, `PermissionDenied`, `UserPromptSubmit`, `Stop`, `StopFailure`, `SubagentStop`, `SessionEnd`, and `WorktreeRemove`. These are additional entries alongside the model-state, bash-policy, `diff-trace`, and `conversation-trace` registrations, not replacements, and still do not restore raw event capture (the adapter drives the mutation-cursor runtime, writing `mutation_trace_*` rows only). Full contract in [../cli/claude-mutation-scope-integration.md](../cli/claude-mutation-scope-integration.md).
- The former Claude TypeScript runtime at `config/.claude/plugins/sce-agent-trace.ts` was removed in T07 of the `claude-rust-diff-trace` plan.
- Rust owns normalized persistence: `diff-trace` inserts into `diff_traces` with `payload_type` classification (`"patch"` for OpenCode, `"structured"` for Claude), while `conversation-trace` inserts OpenCode/Pi normalized message/part batches and typed Claude message/part events.
- Claude `diff-trace` stores the nullable model from the [Claude model resolver](./claude-model-resolver.md) in `diff_traces`; OpenCode sends `model_id` directly and may send nullable `tool_version`. Missing metadata is persisted as `NULL`; Claude lifecycle state is local-only and is not a generic session cache.
- No raw Claude hook payload artifacts are written by TypeScript or Rust.

See also: [agent-trace-hooks-command-routing.md](./agent-trace-hooks-command-routing.md), [../context-map.md](../context-map.md)
