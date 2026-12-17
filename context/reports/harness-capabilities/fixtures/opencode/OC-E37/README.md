# OC-E37: Synchronous bus-event persistence in the SCE agent-trace plugin

- Harness: opencode v2.5.1 (`@opencode/cli` 2.5.1, platform package `@opencode/cli-linux-x64`, installed only into scratch; the machine's own `opencode` is 2.4.5 and was not used). Date 2026-12-17.
- SCE: `sce` built with `nix build .#sce` from checkout `b7876231` plus the staged T01 change of plan `opencode-sync-conversation-persistence` (reports `0.4.0-pre-alpha-v19`), first on `PATH`. The lab's installed `.opencode/sce-plugins/sce-agent-trace/index.ts` is byte-identical to `config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts`: bus events (`session.step.started`, `session.text.ended`, `session.reasoning.ended`) persist through `spawnSync("sce", ["hooks", "conversation-trace"])` with a 10 000 ms timeout and are not awaited by the event loop.
- Model: `opencode/deepseek-v4.1-flash-free` (OpenCode Zen free tier, no credential). The OpenCode Go API-key credential used in [OC-E33](../OC-E33/) round 2 no longer exists on the machine; the only stored credential is an OAuth token, which was not used (a refresh could rotate it). No credential was copied.
- Isolation: `HOME` and `XDG_*` under scratch (checked with `opencode debug paths`); lab from [`tooling/make-lab-repo.sh`](../../../tooling/make-lab-repo.sh), `.sce/config.json` `{"auth":{"mode":"disabled"},"agent_trace":{"auto_sync":false}}`, then `sce setup --opencode --hooks --non-interactive`. The user's background `opencode serve --service` was not used.
- Delivered events: the observe-only probe [`tooling/opencode-durability-probe.ts`](../../../tooling/opencode-durability-probe.ts) (`OC_DUR_MODE=none`, auto-discovered from `.opencode/plugins/`) appends every tracked bus event on delivery, with `messageID` (`assistantMessageID`), `agent` and `text` added for this experiment.
- Comparison: [`tooling/opencode-durability-compare.py`](../../../tooling/opencode-durability-compare.py) `--sce` now matches **each** delivered step, text and reasoning record of a non-title agent with the Agent Trace DB: steps by `messages(session_id, message_id, role='assistant')`, text and reasoning by `parts(session_id, message_id, type, text)` with exact text. It skips records the plugin also skips (no message id, empty text, `title` agent). `persisted_ids_missing` is meaningless in observe-only mode: the probe persists nothing.
- Negative control: the comparison was run on a copy of one run's `delivered.jsonl` with one step's message id and the final text changed. It reported exactly those 2 records missing out of 4.
- Latency: a bash timing shim sat first on `PATH` as `sce`. Any invocation other than `hooks conversation-trace`, or one without `SCE_TIMING_LOG` set, was passed straight to the real `sce` binary. For `hooks conversation-trace` the shim read the whole stdin payload and classified it by substring, first match wins: `"role":"user"` → `user`, `"part_type":"text"` → `text`, `"part_type":"reasoning"` → `reasoning`, any other `"message.part"` → `other-part`, otherwise `step`. It then piped the unchanged payload to the real `sce` with the same arguments, took nanosecond timestamps immediately before and after that child, appended `{"start_ns", "kind", "ms", "rc"}` to `SCE_TIMING_LOG` and exited with the child's code. The figure is the real child's run time; the shim's own bash startup and stdin read (a few ms) add to what the plugin blocks on, but are not counted.
- Prompt: `Use the read tool on src/greeting.txt, then reply with exactly: pong` (two model steps; the final step carries the text).

## Lanes

| Lane | How |
|---|---|
| Standalone | 20 sequential `opencode run --standalone --format json -m <model> "<prompt>"` processes, 2 s apart, 150 s timeout each |
| Server | one private `opencode serve --hostname 127.0.0.1` (random port, random `OPENCODE_SERVER_PASSWORD`), 10 sequential `opencode run --server http://127.0.0.1:<port> --format json -m <model> "<prompt>"` clients, 2 s apart, 150 s timeout each, 30 s settle, then SIGTERM |

Execution environment, common to both lanes:

- Every `opencode` process ran from the lab repository root, with the isolated `HOME`/`XDG_*`, the timing shim first on `PATH` and the real `sce` behind it, and stdin from `/dev/null`. stdout (`--format json` events) and stderr were kept per run, with the exit code.
- The process that hosts the plugins got `OC_DUR_MODE=none` (the probe observes only), `OC_DUR_DIR=<run dir>` (where the probe writes `delivered.jsonl` and `lifecycle.jsonl`) and `SCE_TIMING_LOG=<run dir>/timing.jsonl`. In the standalone lane that is each `opencode run --standalone` process, so every run has its own probe and timing files. In the server lane it is the `opencode serve` process, so one probe and timing log cover all 10 clients; the clients set none of these variables.
- Standalone: each run also recorded its wall time. A run whose output or stderr contained `free-limit` or `"type":"error"` would have stopped the series as rate-limited; none did.
- Server: the clients started once the server answered HTTP on its port, and the same rate-limit check applied to each client. Lifecycle markers (`server.ready`, `server.sigterm`, `server.exit` with its code) were appended to a lifecycle file in the lane directory. `compare.py --server` matched the shared probe records to each client by the session id in the client's `out.jsonl`.

One earlier trial run, used to learn the event and DB shapes, is not counted.

## Results

| Lane | Runs complete | Delivered records checked | Missing | Steps / text / reasoning | Final-step text kept |
|---|---|---|---|---|---|
| Standalone | **20/20** (exit 0, `session.execution.succeeded` delivered) | 71 | **0** | 40 / 20 / 11 | **20/20** |
| Server (10 clients) | **10/10** | 37 | **0** | 20 / 10 / 7 | **10/10** |

- Each record matched by message id, part type and exact text. Every `session.text.ended` in these runs belongs to the final step, so the text that [OC-E33](../OC-E33/) lost in 13/20 standalone runs (SCE kept it in only 7/20) was kept in 20/20.
- Native `opencode.db`: 40/40 standalone steps completed, `idle` outcome `succeeded` in every session; the SCE DB holds 40 text parts for the standalone lane (20 user prompts, 20 assistant texts).
- Every standalone process reported exit code 143 to `process.on("exit")` listeners, as in OC-E33. The server exited with 143 on SIGTERM.
- The title agent did not deliver `session.step.started` on the bus in any run (all 60 delivered steps were agent `build`), so the title-agent filter was not exercised here; the unit tests cover it.

## Persistence overhead

Per bus-event `sce hooks conversation-trace` call, measured by the shim ([`latency.jsonl`](latency.jsonl)):

| Lane | Calls | Median | p95 | Max | Min | Non-zero exit |
|---|---|---|---|---|---|---|
| Standalone | 71 | 25.8 ms | 50.9 ms | 56.8 ms | 17.2 ms | 0 |
| Server | 37 | 25.8 ms | 40.4 ms | 54.9 ms | 18.0 ms | 0 |

Method: the standalone figures pool the 20 per-run `timing.jsonl` files, and the server figures use the server's single `timing.jsonl`. Only `step`, `text` and `reasoning` rows count as bus-event calls; `user` rows (the asynchronous prompt hook) are reported separately as `user_hook_calls`, and `other-part` rows (none occurred) are excluded. Over the `ms` values sorted ascending, the median is the ordinary median (mean of the two middle values for an even count), p95 is the value at zero-based index `min(n − 1, floor(0.95 · n))` (index 67 of 71 standalone, 35 of 37 server), and min and max are the extremes. Each figure is rounded to 0.1 ms. `nonzero_rc` counts bus-event rows whose `rc` is not 0. The per-run timing files are not committed; `events.jsonl` keeps the four timing rows of run `s01` (one `user`, two `step`, one `text`) as a sample.

The plugin host's event loop blocks for each call. A two-step turn makes 3 or 4 such calls (2 steps, 1 text, 0–1 reasoning; 9 and 11 standalone runs), about 80–105 ms per turn at the median. Standalone runs took 2.2–9.3 s wall time (median 4.2 s), dominated by the model.

## Remaining shutdown limitations

- **Host SIGKILL can still lose the one in-flight record.** A record is persisted only after its event is delivered and its child runs. SIGKILL to the process hosting the plugins during that window (about 26 ms at the median) can lose that record, and any later record is never delivered. [OC-E33](../OC-E33/) did not hit this window in 20 host-kill runs of the `sync-child` strategy; it is not ruled out, and it was not rerun here.
- **The event loop blocks per record, up to the timeout.** The plugin host does no other work while a child runs: about 26 ms normally, and up to 10 000 ms if `sce` hangs. A child that times out is killed, its record is lost, and later records continue.
- **Hook-path records keep the asynchronous behavior.** The prompt hook, `execute.before`/`execute.after` tool records and the diff-trace handoff still use the awaited asynchronous `runSceHook`. This experiment measured only bus-event records; the 30 user-prompt calls (20 standalone, 10 server) were logged but not compared record by record.
- These are counts from finite runs, not reliability guarantees.

## Files

- `compare.jsonl`: one row per run (`lane: standalone|server`): delivered counts, native DB facts, SCE counts, and `sce_records` (`checked`, `missing`, `missing_records`).
- `latency.jsonl`: per-lane latency summary of bus-event persistence calls.
- `events.jsonl`: representative records: standalone run `s01` (delivered events with text, timing per call, probe lifecycle), the first server client's delivered events, and the server lifecycle.

Sanitization: `tooling/sanitize.sh` with the scratch root as `<LAB>` and the fake home as `<FAKE_HOME>`.
