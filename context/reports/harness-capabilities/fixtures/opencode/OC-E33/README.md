# OC-E33: Observation durability at process exit

- Harness: opencode v2.5.1 (`@opencode/cli`). Date 2026-12-15. SCE `0.4.0-pre-alpha-v19` installed binary (contains the 2.x-ported plugins).
- Model: `opencode/deepseek-v4.1-flash-free` (OpenCode Zen free tier, no credential).
- Mode: headless `opencode run --standalone --format json` in isolated `HOME` / `XDG_*`; one process per session, run sequentially.
- Labs: `labP` with only the research plugin [`tooling/opencode-durability-probe.ts`](../../../tooling/opencode-durability-probe.ts) (auto-discovered from `.opencode/plugins/`); `labS` with `sce setup --opencode --hooks` plus the probe in observe-only mode (`OC_DUR_MODE=none`).
- Comparison: [`tooling/opencode-durability-compare.py`](../../../tooling/opencode-durability-compare.py) reads the probe files, the native `opencode.db` and the SCE Agent Trace DB.
- Prompts: feasibility round `Reply with exactly: pong` (one step); main round `Use the read tool on src/greeting.txt, then reply with exactly: pong` (two steps).

## Candidates

The probe appends every tracked bus event to `delivered.jsonl` synchronously on delivery, then tries to persist it with a 300 ms per-record cost. That cost is pessimistic: one `sce hooks conversation-trace` call with an empty payload took ~10 ms.

| Mode | Strategy |
|---|---|
| `async-child` | spawn `sh -c 'sleep; append'` and await it inside the `for await` loop (the SCE agent-trace plugin's pattern) |
| `timer` | await `setTimeout`, then append |
| `sync-child` | `execFileSync` of the same command |
| `idle-hook` | async `session.hook("experimental.idle")` that sleeps 300 ms, then appends |
| `idle-flush` | buffer on delivery; the idle hook persists the buffer through one async child |
| `shutdown` | on `location.shutdown`, sleep then append |
| `exit-flush` | buffer on delivery; a synchronous `process.on("exit")` listener appends the buffer |
| SCE | the real `sce-agent-trace` plugin; persisted rows read from the Agent Trace DB |

## Results

Valid runs only. 45 of 86 processes failed with `provider.free-limit` (HTTP 429) once the Zen free quota ran out; they are excluded.

| Candidate | Feasibility (3 runs) | Main round | Lost |
|---|---|---|---|
| `async-child` | 3/3 lossy | not run | only 2–3 of 7–9 tracked events were **delivered**: the loop awaiting persistence stops pulling from `event.subscribe()`, and the process exits with the rest unread |
| `timer` | 3/3 lossy | not run | same as `async-child` |
| `sync-child` | 3/3 complete | 6/6 complete | none |
| `idle-hook` | hook awaited 3/3 | not run | `experimental.idle` is awaited: `session.execution.succeeded` was delivered only after the 300 ms hook body finished |
| `idle-flush` | 3/3 lossy | not run | the idle hook runs **before** `session.step.ended`, the final `session.usage.updated` and `session.execution.succeeded` reach subscribers, so a flush there misses the request usage and the terminal event |
| `shutdown` | 3/3 lossy | not run | async work started on `location.shutdown` never completed |
| `exit-flush` | 3/3 complete | 5/5 complete | none; the exit listener ran in all 41 valid runs and in the 45 failed ones |
| SCE agent-trace | final assistant text lost 2/3 | lost 4/6 | final text part, sometimes the reasoning part, of the last step |
| native `opencode.db` | complete 24/24 | complete 17/17 | none: every assistant step row had tokens and `time.completed`, every text part was present, and the session had an `idle` message with `outcome: succeeded` |

- Every standalone process reported exit code **143** to `process.on("exit")` listeners, while `opencode run` returned 0 (or 1 on the 429).
- Native bus events carry their own id (`evt_…`), and `session.step.ended` carries `assistantMessageID`. That is the key of the `session_message` row, so recovery from the DB can deduplicate against live capture by message id.
- `--standalone` completion is the "immediate exit" case. **Not run** after the quota was exhausted: interruption (SIGINT), forced termination (SIGKILL), and the long-lived `opencode serve` baseline. Earlier evidence: [OC-E21](../OC-E21/) (SIGINT: `execution.interrupted`, clean), [OC-E22](../OC-E22/) (SIGKILL: no terminal events, DB message `finish: error`, session left busy), [OC-E30P](../OC-E30P/) run c (server: final text kept, one run).

## Files

- `compare.jsonl`: one row per valid run: delivered counts, probe records missing, native DB facts, SCE facts.
- `events.jsonl`: probe `lifecycle`, `delivered`, `persisted` records and reduced `opencode run --format json` lines for representative runs (one per candidate, two SCE runs, and the first 429 run).

Sanitization: `tooling/sanitize.sh` with the scratch root as `<LAB>`.
