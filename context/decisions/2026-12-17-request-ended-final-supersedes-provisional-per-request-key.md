# Decision: A final `request_ended` row supersedes provisional rows with the same request key

Date: 2026-12-17
Status: Accepted
Plan: `context/plans/sce-209-claude-turn-request-attribution.md`
Task: `T05`

## Context

Execution observations use content-addressed `exec-<sha256>` identity. Each
distinct payload is a separate row. Therefore one `request` key can have
several `request_ended` rows. The
[typed execution observations decision](2026-12-15-typed-execution-observations-with-content-addressed-identity.md)
allows several rows per key, but it does not state which row a consumer must
use.

Claude writes each distinct native usage snapshot of one API message as its own
`request_ended` row. A snapshot without `stop_reason` has `provisional` usage.
The snapshot with `stop_reason` has `final` usage. Both rows have one key. The
tests `claude_execution_provisional_and_final_snapshots_share_one_request_key`
and `claude_execution_request_fields_follow_the_claude_mapping` show this.

No stored field orders the `provisional` rows of one key. `observed_at_ms` is
capture time, and one capture can write several snapshots.

The Control Plane (SCE-212) and SCE-213 accounting consume these rows. They
must count each request and its usage once.

## Decision

A consumer counts one request and one usage per `request` key. A `final`
`request_ended` row supersedes every `provisional` row with the same key. When a
key has `provisional` rows and no `final` row, no order among those rows is
guaranteed. The consumer counts one request, and its usage is an estimate.

Producers continue to write every distinct snapshot as its own row. No payload
field and no observation ID changes.

## Rationale

The rule claims only what SCE can prove. A `final` snapshot is the native end
report, so it is authoritative over earlier snapshots. Without a `final` row,
SCE has no evidence that orders the provisional rows. The rule therefore marks
the usage as an estimate and does not select a row.

## Alternatives considered

- **The provisional row with the highest counters wins** — This assumes that
  the snapshots of one message only grow. No evidence shows that yet.
- **A new ordering field in the payload** — This changes the payload contract
  and the content-addressed `exec-` IDs of every affected row.

## Compatibility and risks

- No stored row, payload, or ID changes. Existing exports, including
  `claude.jsonl` and `codex.jsonl`, stay valid.
- A consumer that sums every `request_ended` row of one key counts usage more
  than once. Consumers must apply this rule.

## Guardrails

- The rule does not choose between several `final` rows with one key.
- The rule makes no claim about `unreported` rows.
- Producers must not collapse snapshots into one row to satisfy this rule.

## Consequences

- Consumers must group `request_ended` rows by `request` key before they count
  requests or usage.
- A request that has only `provisional` rows is visible as an estimate, not as a
  measured usage.

## Follow-up

- None.

## References

- Plan: [`sce-209-claude-turn-request-attribution`](../plans/sce-209-claude-turn-request-attribution.md)
- Task: `T05`
- Current-state context: [`agent-trace-execution-observations.md`](../sce/agent-trace-execution-observations.md)
- Current-state context: [`claude-execution-observations.md`](../sce/claude-execution-observations.md)
- Evidence: [`execution_observations` fixture README](../../cli/src/services/agent_trace_export/fixtures/execution_observations/README.md)
- Evidence: [`execution_tests.rs`](../../cli/src/services/hooks/claude_observation/execution_tests.rs)
- Related decision: [Typed execution observations with content-addressed identity](2026-12-15-typed-execution-observations-with-content-addressed-identity.md)
