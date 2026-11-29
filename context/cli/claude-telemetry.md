# Claude telemetry reconstruction

The `claude-sce-owned-telemetry` plan replaces Claude Code's native OpenTelemetry export with telemetry that the SCE CLI reconstructs from hook payloads and transcripts. This file records the parts that exist today. Later tasks of the plan extend it with the parity record, the cutover record, and production activation.

## Current state

The module `cli/src/services/hooks/claude_telemetry/` holds the reconstruction core, the authorization gate, the sender, and the hook entry point. The hook call exists in `sce hooks claude-mutation-scope`, but production never builds a `TelemetryRuntime`, so nothing is exported outside tests. The module is registered with `#[allow(dead_code)]` until production activation.

| Module | Owns |
|---|---|
| `usage` | Reading token usage from a Claude transcript window |
| `pricing` | List-price cost estimates and billing-mode detection |
| `state` | Per-session accounting state, its lock, and its file modes |
| `otlp` | Deterministic span and metric request builders and the attribute allowlist |
| `observe` | Applying one hook event to state and returning the requests to send |
| `preflight` | Read-only check for visible legacy SCE native telemetry settings |
| `gate` | Activation marker, consent and authorization gate, and the authorization fingerprint |
| `sender` | Bearer-authenticated OTLP posting with fixed timeouts and size cap |
| `hook` | Payload parsing and the fail-open `observe_hook` entry point |
| `error` | `TelemetryError`, the typed error for every gate, observe, and send failure |

```mermaid
flowchart LR
  Event[HookEvent + Context] --> Observe[observe]
  Observe -->|lock + load| State[state]
  Observe --> Usage[usage window]
  Usage --> Pricing[pricing]
  Observe --> Otlp[otlp builders]
  Otlp --> Out[Observation: traces + metrics]
  Observe -->|save checkpoint| State
```

## Gate, sender, and hook entry

`observe_hook` runs after the mutation-scope decision and its output are fixed. It returns nothing, logs every error at debug level through the existing logger, and never changes the hook result. `run_claude_mutation_scope_observed` composes the two steps. The production entry point passes no `TelemetryRuntime`, so it observes nothing.

`TelemetryRuntime` carries every input the gate and sender need: endpoints, state root, activation marker, settings paths, global config path, HTTP client, and a `CredentialSource`. Tests inject all of them. No environment variable redirects export.

The gate runs in this order. Any failure deletes the session state, sends nothing, and stops the event.

1. The activation marker `SCE_CLAUDE_TELEMETRY_HOOK` must equal `1`. An unmarked invocation observes nothing.
2. The `CLAUDE_PROJECT_DIR` Git root must exist. Identity never comes from the event `cwd`.
3. The legacy-settings preflight must be clean.
4. The effective access policy must enable telemetry and have no validation errors.
5. `repository_id_for` must resolve the repository identity.
6. The repository-bound credential must resolve within the credential lookup deadline.

The authorization fingerprint hashes the repository identity, the credential's user and workspace binding, and the path, length, and mtime of each loaded config file. A mismatch deletes the state, and the session baselines at the next `UserPromptSubmit`. The credential is resolved again just before send. A failure there drops the measurement.

The preflight reads the user and managed Claude settings files, at most 256 KiB each. These cases block:

- A visible `sce auth telemetry-headers` helper.
- An `env` OTLP endpoint on the collector host.
- An unresolvable user settings path.
- An unreadable, malformed, non-object, or oversized file.

Absent files and unrelated user-owned settings do not block.

`OtlpSender` posts protobuf with a sensitive `Authorization: Bearer` header. It disables redirects, uses a 1 s connect timeout and a 2 s request timeout, and enforces a 3 s total budget and a 4 MiB cap per request. It never retries. Traces and metrics travel in separate requests.

`hook` reads `transcript_path`, `agent_id`, `agent_type`, and `tool_input.skill` from the raw payload, because the mutation-scope parser drops them. It observes `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PostToolUseFailure`, `SubagentStart`, `SubagentStop`, `Stop`, `StopFailure`, and `SessionEnd`. Other events touch no state.

## Session state (`state`)

State lives at `<state_root>/sce/claude-telemetry/<session_id>/state.json`. Directories have mode `0700` and files have mode `0600`.

- A session id must match `[A-Za-z0-9_-]{1,128}`. Any other id is rejected before any path is built.
- Every read-modify-write holds an advisory file lock with a bounded wait. A lock timeout skips the event.
- A write goes to a temporary file in the same directory and replaces the state file by rename.
- State larger than 1 MiB, malformed state, and state with another schema version are deleted and reported as discarded.
- State holds the authorization fingerprint, the baseline time, the main-transcript checkpoint (offset and last record time), the bounded counted-key set, the open turn, open tool entries, open subagent entries with their own checkpoints, and covered active intervals. Caps bound each collection.
- State older than seven days is expired. A `UserPromptSubmit` removes expired state of other sessions.

## Observation (`observe`)

`observe` takes a typed `HookEvent`, a `Context` with the session id, transcript path, repository identity, fingerprint, billing mode, and an injected clock, and a `StateStore`. It returns an `Observation` with an optional trace request and an optional metrics request.

- `UserPromptSubmit` with no valid state creates a baseline at the transcript end and opens a turn. With an open turn, it first closes that turn up to its last counted record, then opens the next turn.
- `Stop`, `StopFailure`, and `SessionEnd` read the window from the checkpoint, advance the checkpoint, and close the open turn. `SessionEnd` then deletes the state. Events without state never create files.
- `SubagentStart` records a subagent only when session state exists. Its baseline is the current end of its transcript, and it records the parent trace and span. `SubagentStop` accounts the subagent from its own checkpoint. A subagent without an observed start is not accounted.
- A fingerprint mismatch or expired state deletes the state. At `UserPromptSubmit` the session then baselines at once. Other events export nothing.
- An empty window emits no metric points. Tool spans wait in state until the next completion of their turn or subagent.
- An offset beyond the transcript end deletes the state. A missing transcript leaves the state unchanged.

## OTLP shape (`otlp`)

- Span and trace ids derive from SHA-256 over the session id, turn sequence, tool use id, and agent id. The same state yields the same requests.
- Each turn is one trace. Spans are a `claude_code.turn` root, `chat <model>` children that alone carry token attributes and have zero duration, `execute_tool <name>` spans with `Error` status on failure, and `invoke_agent <type>` subagent spans.
- Metrics are delta, monotonic sums: `claude_code.token.usage` (`tokens`, `type` is `input`, `output`, `cacheRead`, or `cacheCreation`, plus `model`), `claude_code.cost.usage` (`USD`, with `sce.cost.basis` and `sce.cost.coverage`), and `claude_code.active_time.total` (`s`, `type=cli` only).
- Point `start_time` is the previous checkpoint record time or the baseline time. Point `time` is the last counted record time.
- Active time is the union of closed turn and subagent intervals. An interval already covered is not counted twice.
- Every attribute passes through one allowlist. Keys outside it are dropped. No prompt, response, tool input, tool output, or path content is exported or stored.
- The plan does not emit line, commit, edit-decision, or `type=user` metrics.

## Usage window (`usage`)

`read_usage_window` reads one main transcript, and `read_subagent_usage_window` reads one subagent transcript, from a byte offset. The subagent path comes from `claude_subagent_transcript_path`, which rejects unsafe session and agent ids.

- A record is one newline-terminated JSON line. The reader skips a record larger than 1 MiB and counts it.
- One window reads at most 32 MiB.
- The returned `next_offset` is the end of the last complete record. A trailing record without a newline is never consumed.
- A complete record with a JSON syntax error stops the read. `next_offset` stays before that record. A record with the wrong field types is skipped.
- `WindowStop` reports why reading ended: end of transcript, partial trailing record, syntax error, or byte budget.
- A missing file, an offset beyond the file end, and an unsafe subagent id are typed errors.

Accounting rules come from the Dash0 reference implementation (see [Attribution](#attribution)):

- One API call is one key. The key is the message id, then the request id, then a synthetic `entry-<offset>` key. The last streamed entry for a key wins.
- A call with more than one `usage.iterations` entry sums the iterations. The 5m/1h cache breakdown always comes from the top-level `usage.cache_creation`.
- A new turn starts at a real user message, or at a meta user message with a prompt id not seen before. A tool-result relay or a meta relay does not start a turn.
- A call counted in an earlier turn of the window, or listed in the caller's counted keys, is skipped. This drops history that Claude Code replays.
- Each token field is an `Option`. A field that no call reports stays `None`.
- Calls group by the model on the call. A call without a model uses `unknown`.
- The window reports the last record timestamp that contributed usage, and the slash-command skill of the last turn. A skill command needs both a `<command-name>` tag and a skill base-directory relay whose directory matches the command's last segment.

The reader does not support pretty-printed multi-line entries, because the checkpoint contract requires newline-terminated records.

## Cost estimate (`pricing`)

Cost is a list-price estimate, not billed cost. `PRICE_TABLE` in `pricing.rs` is the single version-controlled table, with the effective date `PRICE_TABLE_EFFECTIVE_DATE`. It changes only through SCE releases.

- Model ids normalize by lowercasing and by removing the cloud routing prefix, the `-v1:0` suffix, a trailing date, and `[1m]`.
- A measurement is `incomplete` when its model is not in the table or when input, output, cache-read, or cache-creation tokens are absent. An incomplete measurement has cost `0`, which is a marker and not a measured cost.
- Cache reads cost 0.1 times the input rate. Cache writes cost 1.25 times the input rate for 5 minutes and 2 times for 1 hour. Cache-creation tokens without a breakdown are priced at the 5-minute rate, which under-estimates cost when 1-hour caching was used.
- Cost is computed once per model in integer microdollars and rounded half up.
- `detect_billing_mode` follows Claude Code's authentication precedence using environment presence only and never reads a secret value. It returns `api`, `metered_external`, or `unknown`. Plan-backed credentials return `unknown`, because the account file is not read.

## Attribution

The transcript rules, billing-mode precedence, and test fixtures are ported from <https://github.com/dash0hq/dash0-agent-plugin> at commit `093fb794a98a04f935eb91d7865aac959cc35eb0` (release `v0.1.34`, Apache-2.0). The fixtures live in `cli/src/services/hooks/claude_telemetry/fixtures/` with the upstream `LICENSE` and a `NOTICE.md`.

## Related context

- [Claude model resolver](../sce/claude-model-resolver.md) owns the transcript bounds and subagent path derivation that `usage` reuses.
- [Claude mutation-scope integration](claude-mutation-scope-integration.md) owns the hook command that calls `observe_hook` after its decision.
