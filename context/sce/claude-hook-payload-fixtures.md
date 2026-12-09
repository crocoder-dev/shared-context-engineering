# Claude Hook Payload Fixtures

## Scope

This file describes the committed real Claude Code hook payloads and the hook behavior that those payloads prove. The authoritative per-event detail is in `cli/src/services/hooks/fixtures/claude/README.md`.

## Fixture set

- Fixtures live in `cli/src/services/hooks/fixtures/claude/<version>/<Event>[-<variant>].json`.
- The only fixture version is Claude Code 2.1.337.
- Each fixture is one stdin payload that Claude Code delivered to a command hook in a real headless (`claude -p`) or interactive session.
- Synthetic payloads must not be added to this directory.
- Paths are redacted to `/workspace/repo`, `/home/user`, and `/tmp/claude/...`. No other field is changed.
- The README lists each deferred hook with its reason. Deferred hooks are `WorktreeRemove`, `InstructionsLoaded`, `DirectoryAdded`, `PermissionDenied`, `Elicitation`, `ElicitationResult`, and `TeammateIdle`.

## Test helper

- `cli/src/services/hooks/claude_fixture.rs` is a test-only module.
- `claude_fixture(name)` returns the parsed payload for `<name>.json` in the fixture version directory.
- `claude_fixture_names()` returns every fixture name in sorted order.
- The module tests check these properties:
  - Each `hook_event_name` matches its file name.
  - Every validated event has at least one fixture, and no fixture belongs to an unvalidated event.
  - Every path is redacted.
  - The resumed-subagent completions share one `agent_id` and carry no completion identifier.
- `flake.nix` includes `cli/src/services/hooks/fixtures` in `workspaceSrc`, so Nix test builds can read the fixtures.

## Runtime facts proven by the fixtures

- `SubagentStop` has no completion identifier. A subagent continued with `SendMessage` fires a new `SubagentStart` and a new `SubagentStop` with the same `agent_id`.
- `SubagentStop` also fires for internal agents. They have `agent_type: ""` and no matching `SubagentStart`. After `/compact`, `last_assistant_message` is the compaction summary.
- `PostToolBatch` items include failed calls and calls whose permission was not granted. In those items, `tool_response` is the error or refusal text.
- `SessionStart.model` is absent on headless `startup` and on `resume`. `SessionStart` carries `prompt_id` only when `source` is `compact`.
- Interactive sessions add a `scratchpad_dir` field to every event.
- Background subagent results reach the main thread as `UserPromptSubmit` events with a `<task-notification>` prompt.
- Default git worktree removal does not run `WorktreeRemove` hooks unless a `WorktreeCreate` hook is registered.
- Claude Code 2.1.337 ignores an unknown hook event name. The interactive TUI shows a startup warning for it.

## Related context

- [Agent Trace hooks command routing](agent-trace-hooks-command-routing.md)
- [Agent Trace DB](agent-trace-db.md)
