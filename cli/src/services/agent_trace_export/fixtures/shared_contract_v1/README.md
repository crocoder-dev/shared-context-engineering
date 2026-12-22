# SCE shared observation and conversation contract, version 1 (proposed)

This directory holds the SCE-proposed remote contract that SCE-212 implements
in the Control Plane. It is not a vendored Control Plane contract: the vendored
contract lives in `../control_plane/` and stays byte-identical to its source.
The test module `shared_contract_export` in
`cli/src/services/hooks/codex/shared_contract_export_tests.rs` writes rows
through production write paths, reads them through `AgentTraceExportReader`,
and compares the output with these files. No production code reads them.

## Release prerequisite

The SCE release that contains this contract must not ship before SCE-212 is
deployed to the Control Plane. SCE exports every valid row and never withholds
or defers a row because the Control Plane does not support its type or key yet.
This is a release prerequisite, not a runtime check.

## Files

| File | Content |
|---|---|
| `observations.jsonl` | Outbound `agent_observations` rows, one per line, with `payload` as a JSON string. |
| `messages.jsonl` | Outbound conversation message rows. |
| `parts.jsonl` | Outbound conversation part rows. |

## Cases

| Case | Rows | Source |
|---|---|---|
| Session | `session_started` (`startup`, `compact`), `session_ended` | Codex dispatcher, CX-E18 and CX-E20 hooks |
| Model change | `model_changed` | Shape only, see below |
| Subagent | `subagent_started`, `subagent_ended` with the child `TurnKey` | Codex dispatcher, CX-E18 hooks |
| Compaction | `compaction_started`, `compaction_ended` with `trigger` and `TurnKey` | Codex dispatcher, CX-E20 hooks |
| Permission | `permission_requested` with `permission_mode`; `permission_denied` | Codex dispatcher, CX-E28 hook; denial is shape only |
| Working directory | `working_directory_changed` | Shape only, see below |
| Missing optional metadata | One row of each of the ten shared types with every optional field absent | Repository DB insert |
| Session usage | `session_usage_reported` with the OC-E27 pre-step cumulative counters; `total_tokens` absent | Repository DB insert, harness `opencode` |
| Subagent text | Codex `cx:subagent:<agent_id>:<turn_id>` text part with `agentId` and `agentType` | Codex dispatcher, CX-E18 `SubagentStop` |
| Opaque subagent text | `opaque-subagent-response-1` text part with `agentId` and `agentType` and a message ID without a `cc:` or `cx:` prefix | Repository DB conversation insert |
| Multi-stage tool | `tool_call/requested`, `tool_result/success`, and `tool_result/delivered` parts of one Read call that share one `toolCallId`; a `tool_failure/error` part; a subagent Bash call with `agentId` and `agentType` | Claude conversation transform, Claude `2.1.337` fixtures |
| Legacy Claude | `claude_subagent_stop` observation and its `cc:subagent:` text part | Claude observation hook path |
| Content omitted | A stored tool part with `content_omitted` | Withheld: absent from `parts.jsonl` |
| Local-only | A `local-` observation and a `cc:local:` message and part | Withheld: absent from every file |
| Denial reason | `permission_denied` stored with a `reason` | The exported payload has no `reason` |

`model_changed`, `permission_denied`, and `working_directory_changed` have no
current producer. Codex has no native event for them, and the Claude adapter
migration is SCE-209. Their rows show the contract shape with harness `claude`.

## Observation rows

| Column | Rule |
|---|---|
| `sourceRowId` | Local row cursor. |
| `observationId` | `life-<sha256>` for `subagent_started`/`subagent_ended` with a `turn`: lowercase hex SHA-256 of the stored `payload` string. A UUIDv7 for every other shared lifecycle observation and for legacy Claude observations. |
| `sessionId` | `cx_<session_id>` for Codex, `cc_<session_id>` for Claude, `oc_<session_id>` for OpenCode. Opaque to consumers. |
| `agentId` | Native agent identity of a subagent, otherwise `null`. Required and non-blank for `subagent_started` and `subagent_ended`. |
| `harness` | `codex`, `claude`, or `opencode`. No payload repeats it. |
| `observedAtMs` | SCE capture time. No shared lifecycle payload holds a native timestamp. |

UUIDv7 identifiers are not deterministic. In these files each UUIDv7
`observationId` is the example value `01a27100-0000-7000-8000-<sourceRowId>`,
with `sourceRowId` zero-padded to twelve digits. The test checks that the real
identifier is a version 7 UUID and then replaces it with the example. The
legacy Claude subagent message ID `cc:subagent:<agent_id>:<completion_id>`
also ends with a UUIDv7, which the files show as
`01a27100-0000-7000-8000-000000000000`. Timestamps in the files are fixed test
values. A
replayed delivery of a UUIDv7 observation stores a new row. A replayed
`life-` observation stores no new row.

## Shared lifecycle payloads

Every field except `tool_name` is optional and is omitted when absent. A row
holds only fields that the native event delivered.

| `type` | Fields |
|---|---|
| `session_started` | `source?` (native string, such as `startup`, `resume`, `fork`, `compact`), `model_id?` |
| `session_ended` | `reason?` (native string) |
| `model_changed` | `from_model?`, `to_model?`, `source?` |
| `subagent_started` | `agent_type?`, `turn?` (`TurnKey` of the child turn; its `thread_id` equals the row `agentId`) |
| `subagent_ended` | `agent_type?`, `turn?` |
| `compaction_started` | `trigger?` (native string), `turn?` |
| `compaction_ended` | `trigger?`, `turn?` |
| `permission_requested` | `tool_name`, `tool_call_id?`, `permission_mode?` |
| `permission_denied` | `tool_name`, `tool_call_id?`, `permission_mode?` |
| `working_directory_changed` | `old_cwd?`, `new_cwd?` |
| `session_usage_reported` | `tokens` (`input_tokens?`, `output_tokens?`, `cache_read_tokens?`, `cache_write_tokens?`, `reasoning_tokens?`, `total_tokens?`) |

`TurnKey` is the SCE-208 key: `harness`, `thread_id`, `turn_id`.

`session_usage_reported` holds one cumulative session total exactly as the
harness reported it. It is not a per-request value and not a delta, and it
holds no cost. Its `tokens` object is required; each counter in it is
optional. A reported `0` stays `0`. Equal snapshots can recur, so each
delivery is a new row, and consumers treat the rows as monotonic cumulative
totals.

Projection rules:

- An empty or over-bound `tool_name`, or a `turn` with an empty or over-bound identifier, withholds the row.
- An empty or over-bound optional string is omitted. ID-class values use the ID bound; `old_cwd` and `new_cwd` use the Long bound.
- `permission_denied.reason` is stored locally and is never exported.
- A `session_usage_reported` counter that is not a non-negative safe integer is omitted, never replaced by `0`. An omitted counter never withholds the row.

## Part rows

| Key | Rule |
|---|---|
| `toolCallId` | Native tool-call identity, shared by every stage of one tool call. Each stage is a distinct message. |
| `agentId` | Native agent identity of the producing subagent. Absent for the main agent. |
| `agentType` | Native agent type, when delivered. |

- Each of the three keys is omitted when its value is absent, empty, or over the ID bound. An omitted key never withholds the row.
- A part without metadata exports the same keys as before this contract.
- A `text` part is a subagent response when it has `agentId`, or when its message ID has the legacy `cc:subagent:` prefix. A subagent response text is cut to 16,384 bytes. The `opaque-subagent-response-1` row is a subagent response whose message ID has no prefix. The `agent_trace_export` test `text_with_agent_id_gets_the_subagent_cut_under_an_opaque_message_id` checks the cut boundary.
- `messageId` and `sessionId` are opaque. Consumers must not parse a `cc:` or `cx:` prefix.
- Tool part text keeps the existing truncation flags, byte counts, and MCP metadata. SCE never sets `content_omitted`, and a stored part that has it is withheld. Its message row still exports.

## Unsupported native evidence

| Evidence | Status |
|---|---|
| Codex model change, permission denial, working-directory change | No native Codex event. No Codex producer. |
| Codex `PermissionRequest` tool-call identity | Not delivered. `tool_call_id` is absent. |
| Codex tool-call parts | Not captured. Deferred to a later ticket. |
| Parent agent identity, parent tool-call identity | No verified native evidence in Claude or Codex hook payloads. No key exists. |
