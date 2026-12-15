# OC-E33: Observation durability at process exit

- Harness: opencode v2.5.1 (`@opencode/cli`). Date 2026-12-15. SCE `0.4.0-pre-alpha-v19` installed binary (contains the 2.x-ported plugins).
- Models: round 1 (feasibility + first main runs) `opencode/deepseek-v4.1-flash-free` (OpenCode Zen free tier, no credential); round 2 (`-go` files) `opencode-go/deepseek-v4.1-flash` through the user's OpenCode Go subscription (API-key credential row copied into the scratch `opencode.db`, hash unchanged, removed afterwards).
- Mode: headless `opencode run --standalone --format json` in isolated `HOME` / `XDG_*`; one process per session, run sequentially.
- Labs: `labP` with only the research plugin [`tooling/opencode-durability-probe.ts`](../../../tooling/opencode-durability-probe.ts) (auto-discovered from `.opencode/plugins/`); `labS` with `sce setup --opencode --hooks` plus the probe in observe-only mode (`OC_DUR_MODE=none`).
- Comparison: [`tooling/opencode-durability-compare.py`](../../../tooling/opencode-durability-compare.py) reads the probe files, the native `opencode.db` and the SCE Agent Trace DB.
- Prompts: feasibility round `Reply with exactly: pong` (one step); main rounds `Use the read tool on src/greeting.txt, then reply with exactly: pong` (two steps); signal runs `Run the shell command: bash tests/slow.sh   then reply with exactly: done` (tool sleeps 20 s).
- Signals ([`tooling/opencode-signal-run.sh`](../../../tooling/opencode-signal-run.sh)), sent 5 s after the first `session.step.started`, while the tool runs: `INT-group` (SIGINT to the process group, as a terminal Ctrl-C), `KILL-host` (SIGKILL to the process hosting the plugins), `KILL-parent` (SIGKILL to the `opencode run` CLI only). `opencode run` hosts plugins in a **child** process, so the last two differ.
- Server baseline: a private `opencode serve --hostname 127.0.0.1` (password from `OPENCODE_SERVER_PASSWORD`) per candidate, 20 sequential `opencode run --server … --format json` clients, 30 s settle, then SIGTERM to the server. `compare.py --server` attributes the shared probe records to each client by session id.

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

## Results: round 1 (free tier)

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
- `--standalone` completion is the "immediate exit" case.

## Results: round 2 (OpenCode Go, 275 runs)

Counts are runs in which every delivered probe record was persisted ("complete"), and the records lost over all runs. 20 runs per cell unless noted.

| Candidate | Normal completion (standalone) | SIGINT to group | SIGKILL plugin host | SIGKILL CLI only (5 runs) | Long-lived server |
|---|---|---|---|---|---|
| `async-child` (SCE pattern) | (round 1: delivery truncated) | not run | not run | not run | 19/19 complete, 0 lost of 202 (1 client produced no output and timed out; no session was created) |
| `sync-child` | 20/20, 0 of 225 | 20/20, 0 of 140 | **20/20, 0 of 82** | 5/5, 0 of 25 | 20/20, 0 of 212 |
| `exit-flush` | 20/20, 0 of 230 | 20/20, 0 of 142 | **0/20, 86 of 86 lost** | 5/5, 0 of 25 | 20/20, but **nothing was written until the server stopped** (0 records before SIGTERM, 216 after) |
| SCE agent-trace | final text kept **7/20** (lost 13/20); assistant messages 40/40 | assistant messages 20/20 | assistant messages 23/23 | assistant messages 5/5 | final text kept **20/20** |

- `sync-child` could still lose the one record whose persistence is in flight when the host is killed (delivery is recorded before the synchronous write). That window was not hit in 20 runs; it is not ruled out.
- The probe's `process.on("exit")` listener ran in every normal, SIGINT and CLI-only-kill run (120 with code 143, 15 with code 0), and in **no** `KILL-host` run.
- SIGINT to the group: `session.execution.interrupted` and `location.shutdown` delivered in 60/60, DB `idle{outcome: interrupted}` in 60/60.
- SIGKILL to the CLI only: the plugin host survives the parent, delivers `location.shutdown` and exits with code 0, but emits **no** `execution.interrupted` and the DB gets **no** `idle` row: the turn is left without an outcome, although nothing the plugin received was lost.
- SIGKILL to the plugin host: no terminal event, no `idle` row; the in-flight assistant row has no `finish`, no `time.completed` and no `tokens` (steps with tokens 7/67 across the 60 runs, the rest in flight). `session_v2` keeps only the title request's usage. Native recovery yields the turn's existence, not its outcome or the in-flight usage.
- Server mode: the current SCE pattern (`async-child`) lost nothing, and SCE kept the final text in 20/20. The standalone loss is specific to process exit.
- The 150 s timeout hit one standalone `sync-child` normal run (SIGTERM: `execution.interrupted`, records complete).

These are counts from finite runs, not reliability guarantees.

## Files

- `compare.jsonl`: round 1, one row per valid run: delivered counts, probe records missing, native DB facts, SCE facts.
- `compare-go.jsonl`: round 2, one row per run (`lane: standalone|server`), plus the signal target and whether the exit listener ran.
- `events-go.jsonl`: round 2 probe records, signal metadata, `opencode run` lines and the native `session_message` rows for representative runs (each `sync-child` scenario, `exit-flush` SIGINT and host kill, SCE normal and host kill), and the server probe records for the first `async-child` and `exit-flush` client plus the server lifecycle.
- `events.jsonl`: probe `lifecycle`, `delivered`, `persisted` records and reduced `opencode run --format json` lines for representative runs (one per candidate, two SCE runs, and the first 429 run).

Sanitization: `tooling/sanitize.sh` with the scratch root as `<LAB>`.
