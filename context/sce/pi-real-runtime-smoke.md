# Pi real-runtime smoke

`config/lib/pi-plugin/real-pi-runtime-smoke/run.sh` runs real Pi processes or
sessions against the branch-built `sce` and the extension that the real
`sce setup --pi` installs. It is a manual check. CI does not run it.

| Lane | Command | Pi runtime | Credentials |
|---|---|---|---|
| `mutation-attribution` (default) | `run.sh` | pinned SDK from `config/lib` dependencies, which must be installed | none; scripted provider |
| `execution-observations` | `run.sh execution-observations` | installed `pi` on `PATH` | a real provider login; spends model usage |

Both lanes use a scratch Git repository under `$TMPDIR`, an isolated
`XDG_STATE_HOME` and Pi agent directory, and `agent_trace.auto_sync: false`.
They never run `sce sync`. Both read the scratch Agent Trace DB read-only with
`turso` from the flake's pinned nixpkgs, and exit 1 when stored rows differ from
the expected rows. The scratch repository stays on disk for inspection. It holds
session transcripts and must not be committed.

## Mutation-attribution lane

A throwaway `.pi/extensions/test-provider/` extension scripts one `bash` tool
call with `createFauxCore` from `@earendil-works/pi-ai`. `driver.mjs` runs it
through `createAgentSession()` and `DefaultResourceLoader`, the same extension
discovery that ordinary `pi` uses. The lane requires exactly one closed `pi`
scope, one healthy untainted `ai_exclusive` close event, and one provenance row
with a `pi_` session ID and the scripted model. It covers `bash` only.

## Execution-observation lane

`observation-driver.mjs` runs three real sessions:

1. One RPC session: a prompt that calls a tool and receives a `steer` during the
   call, then a prompt that is aborted during its tool call.
2. One `--mode json --fork` of that session.
3. One single-prompt `--mode json` session.

`observation-check.mjs` takes its expected values from Pi's own session files,
which SCE never reads. It compares exact native entry IDs for turns, inputs,
requests, and links. It also compares request outcomes, usage states, turn
outcomes, and the two parts of each native `toolCallId`. The fork must store only
the entries that are absent from its parent. The check retries for a short time,
because the extension does not wait for its hook processes. It does not assert
`session_started` or `session_ended`.

- **Model.** `openai-codex/gpt-5.6-luna`, or the `provider/id` in
  `SCE_PI_SMOKE_MODEL`.
- **Limitations.** A missing `pi`, missing credentials, or a failed provider
  request prints `LIMITATION: <reason>` and exits 77. A skipped run is therefore
  distinct from a pass and from a mismatch.
- **Credentials.** The scratch `auth.json` holds only the selected provider's
  entry, without the OAuth refresh token. A refresh through a copy could
  invalidate the user's login. The lane deletes the file when it ends.

The lane passed on 2026-12-22 with Pi `1.10.0`, SCE `0.4.0-pre-alpha-v19`, and the
default model. No rows were lost at the `--mode json` exit.

## Interactive guard evidence

On 2026-09-17, ordinary interactive Pi in a real TUI ran `!sh -c 'printf
"guarded\\n" >> human.txt; sleep 60'` with the installed extension. The durable
`<git-dir>/sce/mutation-cursor-tainted` marker was present while the command ran.
Cancelling the command through Pi removed it. This covers the Pi → SCE
`user_bash` → arm → `Armed` → supervisor path and its cancellation cleanup.

## Not covered by a live run

The Windows disposition and the competing-`user_bash`-extension limitation are
tested with a `process.platform` override and a simulated dispatch order. The
capture-replay smoke in `sce-pi-extension.test.ts` replays Pi `0.80.6` lifecycle
captures through the registered handlers. It is not a real Pi session.

## Related context

- [Pi execution observation capture](pi-execution-observations.md)
- [Pi mutation-scope integration](../cli/pi-mutation-scope-integration.md)
- [Pi extension runtime](pi-extension-runtime.md)
