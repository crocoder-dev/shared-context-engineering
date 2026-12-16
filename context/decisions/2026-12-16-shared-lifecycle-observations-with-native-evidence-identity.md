# Decision: Shared lifecycle observations with native-evidence identity

Date: 2026-12-16
Status: Accepted
Plan: `context/plans/shared-observation-conversation-contract.md`
Task: `T01`

## Context

Several harness adapters must store and export the same lifecycle facts, such as
a session start, a subagent start, or a permission request. Until now, every
lifecycle fact was a Claude-specific `AgentObservationPayload` variant. Native
lifecycle events deliver different subsets of fields, and most of them carry no
per-delivery identity. A subagent event carries native agent identity and, for
Codex, the child turn. Rows sync through a monotonic cursor, so the stored shape
and identity are costly to change after rows sync. Claude permission denial
reasons are not exported under the existing Control Plane privacy contract.

## Decision

Harness-neutral lifecycle facts are stored as ten shared `AgentObservationPayload`
variants in `agent_observations`. The variants are `session_started`,
`session_ended`, `model_changed`, `subagent_started`, `subagent_ended`,
`compaction_started`, `compaction_ended`, `permission_requested`,
`permission_denied`, and `working_directory_changed`.

- A shared variant holds only fields that the native event delivered. Every
  field is optional except `tool_name` on the two permission variants. The
  `turn` field reuses `TurnKey`. Harness, session, and agent stay in the row
  envelope.
- `subagent_started` and `subagent_ended` with a `turn` get the
  content-addressed ID `life-<sha256 of the serialized payload>`. Every other
  shared lifecycle observation gets a UUIDv7 ID for each delivery. SCE adds no
  other deduplication.
- The insert rejects a subagent fact before any write when the row `agent_id`
  is blank, or when `turn.thread_id` differs from it. The typed error is
  `SubagentIdentityError`. SCE writes no substitute identity.
- `to_remote()` withholds a row when `tool_name` or a `turn` identifier is empty
  or over the ID bound. It omits an empty or over-bound optional string. It never
  exports `permission_denied.reason`.
- A valid row is always exported. No flag, filter, or prefix defers it. The SCE
  release that ships these variants requires the SCE-212 Control Plane
  deployment first.
- Legacy Claude variants stay native and unchanged.

## Rationale

Optional fields filled only from native evidence let one variant set serve every
harness without fabricated values. A child `TurnKey` identifies one native
subagent fact, so content addressing makes its replay safe. Other lifecycle
events have no native per-delivery identity, and equal payloads can be distinct
legitimate events, so content addressing would drop real events. Rejecting
subagent facts without native identity keeps subagent correlation trustworthy.
Dropping the denial reason from the remote form preserves the existing privacy
contract.

## Alternatives considered

- **Harness-prefixed lifecycle variants per adapter** — Each harness would
  multiply variants and consumers would map each one separately.
- **Content-addressed IDs for every shared lifecycle variant** — Two legitimate
  events with equal payloads would collapse into one row.
- **UUIDv7 IDs for subagent facts** — A replayed subagent hook would append a
  duplicate row although native identity exists.
- **Withholding shared rows until the Control Plane supports them** — The sync
  cursor would advance past held rows and lose them.

## Compatibility and risks

- Stored legacy Claude payloads, their IDs, and their remote forms are
  unchanged.
- A `life-` ID hashes the serialized payload, so a change to field names, order,
  or tagging changes identity and needs a new decision.
- A replayed non-subagent lifecycle delivery stores a new row. Consumers must
  tolerate repeated lifecycle facts.
- Shipping before SCE-212 is deployed would upload types the Control Plane does
  not accept. Release coordination mitigates this.

## Guardrails

- An adapter must not fill an absent field from another event, timestamps,
  ordering, or model names.
- Shared variants carry no tool input, prompt text, or free-form metadata bag.
- `observed_at_ms` is SCE capture time, never native event time.

## Consequences

- Adapters for Codex, Claude, OpenCode, and Pi can map native events onto one
  contract.
- Consumers correlate subagent facts by `agent_id` and child `TurnKey`.
- `permission_denied.reason` exists only in the local database.

## Follow-up

- Codex lifecycle producers (plan task `T04`).
- Versioned SCE-proposed contract fixtures for SCE-212 (plan task `T06`).

## References

- Plan: [`shared-observation-conversation-contract`](../plans/shared-observation-conversation-contract.md)
- Task: `T01`
- Current-state context: [`agent-trace-db.md`](../sce/agent-trace-db.md)
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Current-state context: [`agent-trace-execution-observations.md`](../sce/agent-trace-execution-observations.md)
- Evidence: [`mod.rs`](../../cli/src/services/agent_trace_db/mod.rs)
- Evidence: [`remote_observation.rs`](../../cli/src/services/agent_trace_db/remote_observation.rs)
- Related decision: [`Typed execution observations with content-addressed identity`](2026-12-15-typed-execution-observations-with-content-addressed-identity.md)
