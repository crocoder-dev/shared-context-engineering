# Decision: Typed nullable part metadata columns

Date: 2026-12-16
Status: Accepted
Plan: `context/plans/shared-observation-conversation-contract.md`
Task: `T02`

## Context

Several harness adapters must correlate conversation parts with a tool call and
with the subagent that produced them. Part text is plain text, and the shared
contract forbids a JSON envelope around it. Message IDs carry harness prefixes
such as `cc:subagent:`, but a shared consumer that parses them would depend on
each adapter's ID scheme. The part export reader does not join `messages`, and
the subagent text cut is a part rule. Exported parts sync through a monotonic
cursor to the Control Plane, so the stored shape and the outbound part keys are
costly to change after rows sync.

## Decision

Shared conversation part metadata is stored in three nullable typed columns on
`parts`: `tool_call_id`, `agent_id`, and `agent_type`. The additive migration
`010_part_metadata` adds them.

- `InsertPartInsert` carries `tool_call_id: Option<ToolCallId>`, `agent_id`,
  and `agent_type`. `ToolCallId` is a newtype that an adapter builds from a
  native tool-use identifier. `agent_id` is `NULL` for the main agent.
- The part export row carries the optional keys `toolCallId`, `agentId`, and
  `agentType`. Each key is omitted when its value is `NULL`, empty, or over the
  3,074-byte ID bound. An omitted key never withholds the row. A part without
  metadata exports byte-identical.
- A `text` part is a subagent response, and gets the 16,384-byte cut, when its
  stored `agent_id` is non-empty or its message ID has the legacy
  `cc:subagent:` prefix.
- `message_id` and `session_id` stay opaque. A shared consumer must not parse a
  harness prefix to find agent or tool identity.
- No column exists for parent agent identity or parent tool-call identity.

## Rationale

Typed columns keep part text unchanged, so existing parts and their export bytes
stay stable. Columns on `parts` serve the part reader and the subagent rule
without a join. Omitting an invalid optional key, instead of withholding the
row, keeps valid parts flowing past the sync cursor. Opaque message IDs let each
adapter keep its own deterministic ID scheme.

## Alternatives considered

- **JSON envelope in part text** — The shared contract forbids it, and it would
  change the text bytes of every part.
- **Parse harness-prefixed message IDs** — Every consumer would depend on each
  adapter's ID scheme, and the prefixes carry no agent type.
- **Columns on `messages`** — The part export reader does not join `messages`,
  and the subagent text rule is a part rule.
- **Parent agent and parent tool-call columns now** — No verified native
  evidence for either exists in Claude or Codex hook payloads.

## Compatibility and risks

- The migration adds nullable columns only. Existing rows read `NULL`, and no
  index, trigger, or uniqueness constraint changes.
- A part without metadata exports byte-identical, so the existing Control Plane
  part contract and vendored fixtures stay valid.
- The new optional keys require Control Plane support. The SCE release that
  contains them must not ship before SCE-212 is deployed to the Control Plane.

## Guardrails

- An adapter fills a metadata column only from native evidence.
- Message deduplication on `(session_id, message_id)` does not change.
- A new metadata column requires verified native evidence from an adapter.

## Consequences

- Several parts with distinct message IDs can share one `tool_call_id`, which
  correlates the stages of one tool call.
- Subagent text from any harness gets the subagent cut without a Claude message
  ID prefix.
- Over-bound metadata is stored locally but not exported.

## Follow-up

- Claude tool, patch, and subagent response writers fill the columns (plan task
  T03).
- Codex subagent text responses fill `agent_id` and `agent_type` (plan task T05).

## References

- Plan: [`shared-observation-conversation-contract`](../plans/shared-observation-conversation-contract.md)
- Task: `T02`
- Current-state context: [`agent-trace-db-schema.md`](../sce/agent-trace-db-schema.md)
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Current-state context: [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Evidence: [`010_part_metadata.sql`](../../cli/migrations/agent-trace-repository/010_part_metadata.sql)
- Related decision: [`Shared lifecycle observations with native-evidence identity`](2026-12-16-shared-lifecycle-observations-with-native-evidence-identity.md)
- Related decision: [`Fail-closed local-only export boundary`](2026-12-10-fail-closed-local-only-export-boundary.md)
- Related decision: [`Typed execution observations with content-addressed identity`](2026-12-15-typed-execution-observations-with-content-addressed-identity.md)
