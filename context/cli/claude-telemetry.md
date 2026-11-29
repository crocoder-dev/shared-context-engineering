# Claude telemetry reconstruction

The `claude-sce-owned-telemetry` plan replaces Claude Code's native OpenTelemetry export with telemetry that the SCE CLI reconstructs from hook payloads and transcripts. This file records the parts that exist today. Later tasks of the plan extend it with state, spans, export, gating, and the cutover record.

## Current state

Only two pure building blocks exist. They have no callers, send nothing, and read no state. The module `cli/src/services/hooks/claude_telemetry/` is registered with `#[allow(dead_code)]` until the next task consumes it.

| Module | Owns |
|---|---|
| `usage` | Reading token usage from a Claude transcript window |
| `pricing` | List-price cost estimates and billing-mode detection |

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
- [Claude mutation-scope integration](claude-mutation-scope-integration.md) owns the hook command that later tasks extend with observation.
