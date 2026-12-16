# Codex lifecycle observation capture

`sce hooks codex` produces the
[shared lifecycle observations](agent-trace-shared-lifecycle-observations.md)
from native Codex lifecycle hooks. The mapping lives in
`cli/src/services/hooks/codex/lifecycle.rs`. The dispatch arm
`CodexDispatchArm::Lifecycle(LifecycleHook)` lives in
`cli/src/services/hooks/codex/mod.rs`. The mapping rests on the CX-E18,
CX-E20, CX-E23, and CX-E28 evidence for Codex `0.177.4`.

## Hook-to-observation mapping

| Codex hook | Shared observation | Fields from the native payload | Row `agent_id` | Identity |
|---|---|---|---|---|
| `SessionStart` | `session_started` | `source`, `model` → `model_id` | native `agent_id`, else `NULL` | UUIDv7 |
| `SessionEnd` | `session_ended` | `reason` | native `agent_id`, else `NULL` | UUIDv7 |
| `SubagentStart` | `subagent_started` | `agent_type`, `turn` | native `agent_id` (required) | `life-<sha256>` with `turn`, else UUIDv7 |
| `SubagentStop` | `subagent_ended` | `agent_type`, `turn` | native `agent_id` (required) | `life-<sha256>` with `turn`, else UUIDv7 |
| `PreCompact` | `compaction_started` | `trigger`, `turn` | native `agent_id`, else `NULL` | UUIDv7 |
| `PostCompact` | `compaction_ended` | `trigger`, `turn` | native `agent_id`, else `NULL` | UUIDv7 |
| `PermissionRequest` | `permission_requested` | `tool_name` (required), `permission_mode` | native `agent_id`, else `NULL` | UUIDv7 |

- Every row has `harness = codex` and `session_id = cx_<session_id>`.
- An optional field holds the native value as delivered. An absent native field
  stays absent. SCE fills no field from another event.
- `turn` is a `TurnKey::Codex` with the native `turn_id`. It is absent when
  `turn_id` is missing or blank. A subagent `turn` uses `thread_id = agent_id`,
  because the subagent hooks carry the child `turn_id`. A compaction `turn`
  uses the turn-hook thread rule of
  [Codex execution observations](codex-execution-observations.md): `agent_id`
  when present, otherwise `session_id`.
- `permission_requested` has no `tool_call_id`, because Codex
  `PermissionRequest` carries no `tool_use_id`. SCE does not store
  `tool_input`. The hook returns empty output, so SCE makes no approval
  decision.
- `observed_at_ms` is SCE capture time. Codex lifecycle hooks carry no native
  timestamp.

## Replay behavior

- A replayed `SubagentStart` or `SubagentStop` with a `turn` writes no new row,
  because its `life-` ID is content-addressed.
- Every other replayed lifecycle hook stores one new UUIDv7 row. No native
  per-delivery identity exists for these events.

## Subagent text response

After the `subagent_ended` observation, the `SubagentStop` arm writes one
`role = "assistant"` message with one `part_type = "text"` part through
`insert_conversation_event`. The part text is the native
`last_assistant_message`, unchanged.

- The session is `cx_<session_id>`. The message ID is
  `cx:subagent:<agent_id>:<turn_id>`, from the native child identity.
  Consumers must treat it as opaque.
- The part stores the native `agent_id` and, when it is non-blank, the native
  `agent_type`. It stores no `tool_call_id`.
- A replayed `SubagentStop` writes no second message or part, through the
  existing `(session_id, message_id)` deduplication.
- No part is written when `last_assistant_message` is missing, `null`, or
  blank, or when `turn_id` is missing or blank. The observation is still stored.
  A blank `agent_id` rejects the whole hook before the database opens.
- A failed response insert is logged as
  `sce.hooks.codex.subagent_response_write_failed`. The hook still returns
  empty output.

## Failure behavior

- A hook without a non-blank `session_id`, a subagent hook without a non-blank
  `agent_id`, and a `PermissionRequest` without a non-blank `tool_name` write
  nothing. The arm returns the typed `MissingIdentifier` error before the
  database opens. The dispatcher logs `sce.hooks.codex.error` and fails open.
- A failed insert is logged as `sce.hooks.codex.observation_write_failed`. It
  does not fail the hook.

## Unsupported Codex events

Codex has no native hook for a model change, a permission denial, or a
working-directory change. SCE writes no `model_changed`, `permission_denied`,
or `working_directory_changed` row for Codex. The fork parent link and the
subagent parent tool call exist only in the Codex rollout, which SCE does not
read.

## Hook registration

The generated `.codex/hooks.json` registers `sce hooks codex` for the seven
lifecycle hooks, each with a `"timeout": 5`. `SessionEnd` uses
`"timeout": 3`, because Codex clamps `SessionEnd` and `Interrupt` hook
timeouts to 3 s. `SubagentStop` and `SessionEnd` also keep their separate
`sce hooks codex-mutation-scope` groups. `codex_hook_config.rs` requires all
seven registrations, so `sce doctor` reports a document without them as
missing registrations and `sce setup --codex` merges them.

## Replay evidence

`cli/src/services/hooks/fixtures/codex/cx-e18.jsonl`, `cx-e20.jsonl`,
`cx-e23.jsonl`, and `cx-e28.jsonl` hold the `codex-hook` lines of the
sanitized harness-capability fixtures, unchanged. The `codex::lifecycle_replay`
tests replay them through the production dispatcher. They assert the stored
rows for subagent identity (CX-E18), compaction and the `compact` session start
(CX-E20), resume and fork session starts (CX-E23), and `permission_mode`
(CX-E28). They assert that a second CX-E18 replay adds no `life-` or `exec-`
row and no subagent response message or part.

## Related context

- [Agent Trace shared lifecycle observations](agent-trace-shared-lifecycle-observations.md)
- [Codex execution observations](codex-execution-observations.md)
- [Codex hook runtime](codex-integration-runtime.md)
- [Codex harness capabilities report](../reports/harness-capabilities/codex.md)
