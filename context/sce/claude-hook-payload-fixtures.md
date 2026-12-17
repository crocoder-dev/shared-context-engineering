# Claude Hook Payload Fixtures

## Scope

This file describes the committed real Claude Code hook payloads and the hook behavior that those payloads prove. The authoritative per-event detail is in `cli/src/services/hooks/fixtures/claude/README.md`.

## Fixture set

- Fixtures live in `cli/src/services/hooks/fixtures/claude/<version>/<Event>[-<variant>].json`.
- The only hook payload fixture version is Claude Code 2.1.337.
- Each fixture is one stdin payload that Claude Code delivered to a command hook in a real headless (`claude -p`) or interactive session.
- Synthetic payloads must not be added to this directory.
- Paths are redacted to `/workspace/repo`, `/home/user`, and `/tmp/claude/...`. No other field is changed.
- The README lists each deferred hook with its reason. Deferred hooks are `WorktreeRemove`, `InstructionsLoaded`, `DirectoryAdded`, `PermissionDenied`, `Elicitation`, `ElicitationResult`, and `TeammateIdle`.

## Transcript fixtures

- Claude Code 2.1.346 transcript fixtures live in `cli/src/services/hooks/fixtures/claude/2.1.346/transcript-<experiment>-<session>.jsonl`. They are transcript records, not hook payloads.
- Each line is rebuilt from a sanitized research record of CL-E31 or CL-E36 under `context/reports/harness-capabilities/fixtures/claude/`. The research dropped records between kept chain records.
- One bridge record per missing `parentUuid` restores the chain: `{"type":"attachment","uuid":"<missing>","parentUuid":"<nearest preceding kept uuid>","sceFixtureBridge":true}`. It is the only synthetic content in these files, and the `sceFixtureBridge` marker identifies it.
- With the bridges, `tooling/claude-request-attribution.py` reproduces `CL-E31/correlation-matrix.json`, which the research computed on the raw transcripts. The `claude_request_attribution_*` reader tests assert those values.
- `claude_transcript_fixture(name)` returns the bytes of `transcript-<name>.jsonl`.
- The fixtures README lists each file, its source run, and the scenario it covers.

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

## Runtime validation

`scripts/claude-hook-capture-smoke.sh --claude <path>` validates capture against real headless Claude Code sessions. It is a manual check and is not part of CI, because it needs Claude credentials and uses model quota.

- The script builds a release `sce` unless `--sce-bin` is given. It runs the sessions in a scratch repository with isolated SCE state, config, and cache directories.
- A temporary `sce` wrapper logs each hook call. The script compares that log with the Agent Trace DB.
- It checks completeness, batch order, silent `conversation-trace` stdout, subagent completions, and a p95 hook wall time of at most 250 ms.
- The ignored test `claude_smoke_database_outbound_bodies_conform_to_the_contract` in `services::sync` runs a real sync of the smoke database against an in-process scripted control plane. It writes the outbound rows, batches, and contract violations to a dump file.
- From that dump, the script checks that the outbound bodies conform to the [vendored Control Plane contract](agent-trace-export-readers.md#remote-contract-conformance-checker-test-only). It also checks that capture writes only remote identities, that the `cc:attempt:`, `cc:result:`, `cc:batch:`, `cc:expansion:`, and `cc:subagent:` identities upload, that every stored part uploads with its message, that every stored observation uploads, and that no local-only row uploads.
- A scenario that the model does not perform fails the run. The script does not report a vacuous pass.

Claude Code writes a session transcript after the first `UserPromptSubmit` hook starts. Usage capture on that event therefore logs `usage_capture_failed` for a missing file. The script counts these lines and does not fail on them.

The fixtures README records the interactive session results.

## Related context

- [Agent Trace hooks command routing](agent-trace-hooks-command-routing.md)
- [Agent Trace DB](agent-trace-db.md)
