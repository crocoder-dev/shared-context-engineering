# Claude telemetry reconstruction

The `claude-sce-owned-telemetry` plan replaces Claude Code's native OpenTelemetry export with telemetry that the SCE CLI reconstructs from hook payloads and transcripts. This file records the module ownership, the parity and cutover records, and the production wiring.

## Current state

The module `cli/src/services/hooks/claude_telemetry/` holds the reconstruction core, the authorization gate, the sender, and the hook entry point. The hook call in `sce hooks claude-mutation-scope` builds its runtime with `production::production_runtime`, which targets the pinned managed endpoints and is active only for commands carrying `SCE_CLAUDE_TELEMETRY_HOOK=1`.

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
| `production` | The runtime for the pinned managed endpoints and the production legacy-settings status |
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

`observe_hook` runs after the mutation-scope decision and its output are fixed. It returns nothing, logs every error at debug level through the existing logger, and never changes the hook result. `run_claude_mutation_scope_observed` composes the two steps. The production entry point passes `production_runtime()`, which requires the activation marker.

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
- `SubagentStart` records a subagent only when session state exists. Its baseline is the current end of its transcript, and it records the parent trace and span. `SubagentStop` accounts the subagent from its own checkpoint, emits its `invoke_agent` span, and keeps the entry as stopped. The next three main completions (`Stop`, `StopFailure`, `SessionEnd`, or an interrupted-turn close) read the stopped entry's transcript again, because Claude can write the final records after the hook runs. They count each call once and then drop the entry. A repeated `SubagentStop` emits nothing. A subagent without an observed start is not accounted.
- A fingerprint mismatch or expired state deletes the state. At `UserPromptSubmit` the session then baselines at once. Other events export nothing.
- A main window with usage but no open turn, because the usage was written after `Stop`, emits its `chat` span under the last closed turn. The turn span is not emitted again.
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

## Parity record (T04)

Eight real Claude Code 2.1.329 sessions ran in an isolated `CLAUDE_CONFIG_DIR` with `claude-haiku-5-5` (and `claude-sonnet-5-5` for the resume run). Native telemetry went to one loopback OTLP receiver and reconstructed telemetry, through the test-only hook shim, to another. The transcript is the independent token reference. No run configured or contacted the production collector.

The scrubbed sessions replay as `fixtures/real/<scenario>` through `claude_telemetry::parity`. `real_process_shim.rs` holds the `#[ignore]` test functions that act as the hook command, a loopback receiver, and a capture summarizer for such real runs. The shim builds its `TelemetryRuntime` from `SCE_T04_*` variables that only a test harness sets, because production never builds one. Each fixture keeps the hook events with the transcript length visible at each hook, so a replay reproduces what the hook saw.

| Scenario | Fixture | Token, cache, and model totals vs native receiver | Notes |
|---|---|---|---|
| Simple prompt | `simple_prompt` | equal | |
| Read, failing Bash, two turns | `tools_multi_turn` | equal | `execute_tool Bash` has `Error` status |
| Slash-command skill and Skill tool | `skill_routes` | equal | |
| Two parallel subagents | `parallel_subagents` | equal | two `invoke_agent` spans parented to the turn |
| MCP tool | `mcp_tool` | equal | tool span `mcp__t04mcp__echo` |
| Resume with a model change | `resumed_model_change` | equal per model | the second process baselines at the transcript end |
| Interrupted turn, then resume | `interrupted_turn` | equal | the next prompt closes the open turn |
| Linked worktree | `linked_worktree` | equal | the repository identity equals the main checkout's |

Every span and point carries the session id and the same repository identity. Every metric matches the warehouse contract names, units, dimensions, and delta temporality. No two replayed points share a `point_id`.

Agreement and discrepancies by measurement:

- **Tokens, cache, model:** equal in every scenario after the fixes below.
- **Cost:** not comparable. Native reports a cost; SCE emits an `incomplete` marker with value `0` because `claude-haiku-5-5` and `claude-sonnet-5-5` are not in the price table. This is the specified behavior. It is reconstructable only by adding verified prices in an SCE release. Native costs were 0.0009 to 0.0186 USD per run.
- **Active time (`type=cli`):** SCE is 0.4 to 0.9 s lower than native in every run (for example 3.23 s against 3.72 s for the simple prompt). SCE sums the union of prompt-to-stop intervals and does not see Claude's internal processing outside them. This is the accepted approximation, not reconstructable from hooks.
- **Tool and subagent counts:** tool spans equal `PreToolUse` events, and subagent spans equal `SubagentStop` events. Native metrics carry no tool or subagent counts to compare.
- **Not emitted by design:** user active time, line, commit, and edit-decision metrics.

Discrepancies the real runs exposed, each fixed with a regression test:

1. **Interrupted turns.** Claude writes a `<synthetic>` assistant record with zero usage. It produced zero-valued token points, an `incomplete` cost point, and a `chat <synthetic>` span. `usage` now skips it (`fixtures/real/synthetic_interrupt.jsonl`).
2. **Transcript flush lag.** Hooks run before Claude finishes writing the transcript. At `Stop` the main transcript often held only the user record, and at `SubagentStop` the subagent transcript held only its first record, so the final window arrived later. Two consequences, both fixed: a subagent's usage written after its `SubagentStop` was never counted (one real run lost it), and usage counted after `Stop` produced no `chat` span. A stopped subagent now stays in state and is drained at the next three completions, and late main usage gets a `chat` span under the last closed turn. Both are covered by `accounting` tests and by `parity` replays of the recorded hook-time transcript lengths.

Residual risk: the drain is bounded to three later completions. Usage that Claude flushes after that is lost, which the plan accepts as an undercount. No run lost usage after the fix.

## Cutover record (T04)

The same Claude 2.1.329 setup ran the stopped-process cutover against loopback receivers, with a local receiver standing in for the SCE destination and a stub `sce` on `PATH` for the legacy helper. Request counts are in `fixtures/real_cutover/observations.json`. `claude_telemetry::cutover` replays them. The `c2_resume` fixture is the scrubbed resumed session.

| Case | Native requests | Reconstructed requests |
|---|---|---|
| Legacy native settings, old unmarked hook | arrive at the SCE-destination receiver | 0, no state |
| Legacy native settings, marked hook (preflight blocks) | arrive | 0, no state |
| Process 1: legacy settings, unmarked hooks | 2 | 0 |
| Claude exits; legacy entries removed; marked hooks installed; same session resumed (process 2: a Bash call and a subagent) | 0 | 6 |
| Legacy entries recreated, marked hooks, process 3 | 2 | 0, state deleted |
| Fresh profile, no native telemetry | none | exported |
| User-owned native telemetry to a different loopback host, `CLAUDE_CODE_ENABLE_TELEMETRY=1`, marked hooks | 4 at the user receiver | exported |

Process 2 exported exactly the usage written after its first `UserPromptSubmit` baseline: 10 input, 254 output, 70334 cache-read, and 16053 cache-creation tokens, equal to the transcript after that offset. The history before the baseline (2 input, 5 output, 14420 cache-read, and 3893 cache-creation tokens) was never exported.

The real cleanup used an exact-value removal equivalent to `remove_claude_telemetry`, because the existing removal path matches the production endpoint value and the experiment used a loopback endpoint. `cutover::the_existing_install_and_removal_paths_agree_with_the_runtime_preflight` runs the real install and removal code on a production-shaped file and checks the preflight before and after.

**Negative live-edit experiment.** Claude was started with the legacy settings and unmarked hooks, so reconstructed export was off. A hook subprocess saw `CLAUDE_CODE_ENABLE_TELEMETRY=1` and no `OTEL_*` variable, in every event. About 25 s into the session the settings file was edited to remove the helper and every legacy entry. A native request still reached the SCE-destination receiver afterwards, so removing the entries from disk does not stop a running exporter. Live migration is therefore unsupported; the supported path is the stopped-process sequence. The run recorded one native request after the edit and none before it, so it is weak but unambiguous evidence that the exporter outlives the settings it was started with.

## Migration and activation (T05)

- `sce setup` (Claude target) and `sce doctor --fix` call the same exact-value removal (`setup::claude_telemetry::remove_claude_telemetry`) and then the shared preflight (`production_legacy_settings_status`). Both report `ready` or `not ready` with remediation and the restart prerequisite. Neither installs native telemetry, and neither writes managed settings. `sce auth telemetry-headers` is removed.
- Generated mutation-scope hook commands are `SCE_CLAUDE_TELEMETRY_HOOK=1 bash "<hook script>" sce hooks claude-mutation-scope`, and `SubagentStart` is registered on the same command. The assignment prefix is plain shell syntax, so it reaches the `sce` process of a direct Claude launch. Older binaries ignore the variable; older unmarked commands never export.
- User cutover procedure: (1) exit every Claude process sharing the user settings, including each `CLAUDE_CONFIG_DIR` profile, before replacing the CLI on PATH; (2) upgrade SCE, then run Claude-target `sce setup` or `sce doctor --fix` for each affected profile and repository, and repair reported leftovers manually (managed settings are never modified); do not restart Claude until the preflight passes and the new hooks are installed; (3) start or resume Claude. The first `UserPromptSubmit` baselines at the transcript end, so history is not counted. Repeat the stopped-process sequence after any old-CLI rewrite or manual reintroduction of SCE native configuration. Live migration is unsupported.
- Scope boundary: the warehouse migration and production release coordination are separate from this plan. Production export is implemented but not released or deployed by it.

### Cutover replays through setup and doctor

`claude_telemetry::cutover` adds replay cases that perform step 2 with the production code instead of an equivalent removal: `setup_cleanup_between_processes_enables_export_without_recounting_history` runs `migrate_claude_telemetry` between two processes of the resumed fixture and shows the exported total equals the usage after the new baseline; `failed_cleanup_leaves_visible_legacy_settings_and_blocks_export` shows a cleanup that leaves legacy settings keeps the preflight blocked for every event. `claude_telemetry_migration` (setup), the doctor `legacy_claude_telemetry` tests, and `claude_telemetry::production` cover the report text, `doctor --fix`, byte-identical preservation of user-owned, modified, malformed, symlinked, and read-only settings, and the pinned production endpoints.

These are replay and configuration tests against local receivers. They were not re-run with a real Claude process in this task, because the Factory run did not repeat the isolated real-session harness; the T04 real-process evidence above stands for the process-level behavior, and the regenerated hook commands were verified as generated assets (`nix run .#pkl-check-generated`) rather than by launching Claude.

## Attribution

The transcript rules, billing-mode precedence, and test fixtures are ported from <https://github.com/dash0hq/dash0-agent-plugin> at commit `093fb794a98a04f935eb91d7865aac959cc35eb0` (release `v0.1.34`, Apache-2.0). The fixtures live in `cli/src/services/hooks/claude_telemetry/fixtures/` with the upstream `LICENSE` and a `NOTICE.md`.

## Related context

- [Claude model resolver](../sce/claude-model-resolver.md) owns the transcript bounds and subagent path derivation that `usage` reuses.
- [Claude mutation-scope integration](claude-mutation-scope-integration.md) owns the hook command that calls `observe_hook` after its decision.
