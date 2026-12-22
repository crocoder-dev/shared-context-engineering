# Decision: Input and session-consumption execution variants with Pi keys

Date: 2026-12-22
Status: Accepted
Plan: `context/plans/pi-execution-observations.md`
Task: `T01`

## Context

The typed execution-observation contract has five variants: `turn_started`,
`turn_ended`, `request_started`, `request_ended`, and `request_turn_linked`.
Pi is the third producer of the contract. Pi delivers two facts that no
existing variant represents:

- An input that arrives while an execution runs, such as a steering message.
  Pi absorbs it into the running execution, so it is not a new turn.
- Token consumption that has no request, such as a compaction entry with
  `usage` but no `responseId` and no model.

`compaction_ended` uses UUIDv7 observation IDs, so a replay adds a row. That
makes it unsafe as a record of usage.

## Decision

The execution-observation contract gets two more harness-neutral `exec-`
variants and a new key family. Pi joins as the third harness.

- `input_observed { turn, entry_id, delivery? }` records one persisted input
  entry that belongs to a turn. This includes an input absorbed into a running
  turn. `delivery` is the native delivery mode, such as Pi `steer` or
  `followUp`.
- `session_consumption_observed { consumption, kind, model_id?, trigger?, usage }`
  records token consumption that no request key covers. `consumption` is a new
  `harness`-tagged `ConsumptionKey`. `usage` is `RequestUsage`. A consumer
  counts it once per `consumption` key and never attributes it to a request.
- Pi keys hold the raw Pi session ID and a native entry ID:
  - `RequestKey::Pi { session_id, entry_id }`: the entry is `turn_end.messageEntryId`.
  - `TurnKey::Pi { session_id, entry_id }`: the entry is the first persisted
    `user` or `custom_message` entry of one Pi execution.
  - `ConsumptionKey::Pi { session_id, entry_id }`: the entry is the compaction
    entry.
- The row `harness` is `pi`, and the row session ID is `pi_<session_id>`.
- Both variants use the existing content-addressed `exec-<sha256>` identity
  and the existing empty-identifier rejection. The projection withholds a row
  only when a required identifier or `kind` is empty or over the ID bound. It
  omits `delivery`, `model_id`, and `trigger` when they are empty or over the
  ID bound.

## Rationale

The existing content-addressed insert already makes replay safe without a new
table or migration. A separate consumption key records request-less usage
without inventing a request identifier. A variant for input membership keeps
one turn per execution and still records each input.

## Alternatives considered

- **Reuse `compaction_ended` for consumption usage** — Its UUIDv7 IDs are not
  replay-safe, so a replay would count usage twice.
- **Synthesize a request key for compaction** — This breaks the guardrail
  against synthetic identifiers.
- **Record steering inputs as extra turns** — This breaks the rule of one turn
  per execution.

## Compatibility and risks

- Existing Codex and Claude payloads, stored JSON, and observation IDs are
  unchanged.
- The vendored Control Plane contract does not list these types or
  `harness = pi`. Every valid Pi row is exported without a gate. Control Plane
  ingestion that accepts Pi rows must be deployed before an SCE release ships
  Pi capture.
- The serialized payload is hashed into `observation_id`. A change to the
  field names, field order, or tagging of these variants changes identity and
  needs a new decision.

## Guardrails

- A missing or empty required native identifier rejects the observation.
- SCE writes no synthetic identity for an execution that has no anchor entry.
- `session_consumption_observed` has no request key and is never linked to a
  request.

## Consequences

- The contract has seven execution variants and three key families.
- Consumers must count `session_consumption_observed` usage separately from
  `request_ended` usage.

## Follow-up

- The Pi producers write these rows: the `sce hooks pi-observation` intake and
  the Pi extension, in later tasks of the plan.

## References

- Plan: [`pi-execution-observations`](../plans/pi-execution-observations.md)
- Task: `T01`
- Current-state context: [`agent-trace-execution-observations.md`](../sce/agent-trace-execution-observations.md)
- Current-state context: [`agent-trace-export-readers.md`](../sce/agent-trace-export-readers.md)
- Evidence: [`execution_observations/pi.jsonl`](../../cli/src/services/agent_trace_export/fixtures/execution_observations/pi.jsonl)
- Evidence: [`execution_observations/README.md`](../../cli/src/services/agent_trace_export/fixtures/execution_observations/README.md)
- Related decision: [`Typed execution observations with content-addressed identity`](2026-12-15-typed-execution-observations-with-content-addressed-identity.md)
- Related decision: [`request_ended final supersedes provisional per request key`](2026-12-17-request-ended-final-supersedes-provisional-per-request-key.md)
