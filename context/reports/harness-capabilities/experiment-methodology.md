# Harness capability experiments: methodology

How the evidence behind the [harness capability report](README.md) was produced,
and how to reproduce it. Each harness report records its own deviations from
this procedure.

## Principles

- **Real sessions only.** Every runtime claim comes from a model-backed session
  driven through the installed harness executable. No direct model API calls,
  mocked harness sessions, or hand-written hook payloads.
- **Separate the evidence layers.** For each capability the reports distinguish:
  upstream documentation, observed runtime behavior, native hook / extension
  data, persistent session artifacts, SCE local capture, SCE local persistence,
  SCE remote-export eligibility, capturable-but-not-captured data, and data that
  cannot be obtained reliably.
- **An SDK type is not a delivered event.** A type or enum member counts as
  `documented-only` until a real session delivers it.
- **A mutation-scope input is not an analytics observation.** An event SCE uses
  internally to open or close a mutation scope is not an `agent_observations`
  row.
- **A transcript is not a pre-execution signal.** Data that appears only in a
  session file after the fact cannot gate or attribute anything synchronously.
- **Missing evidence stays missing.** A missing event is never synthesized. One
  successful run does not establish a guarantee. Conflicting runs are reported.

## Environment isolation

Every experiment runs in a throwaway lab repository created by
[`tooling/make-lab-repo.sh`](tooling/make-lab-repo.sh), under the session scratch
directory, never in this checkout. The lab has a synthetic `origin`
(`https://example.invalid/...`), so SCE repository identity resolves without
touching a real remote.

Each harness runs against isolated user state so nothing global changes
permanently:

| Harness | Isolation mechanism |
|---|---|
| Claude Code | Real config dir, but `--setting-sources project,local` and `--strict-mcp-config`, so only the lab's `.claude/settings.json` hooks and MCP load. Credentials are not copied, because a copied OAuth refresh token could rotate under the live session. Lab transcripts are deleted afterwards. Interactive trust and `/model` still touch user files; see [`fixtures/claude/ENVIRONMENT.md`](fixtures/claude/ENVIRONMENT.md) |
| Codex | `CODEX_HOME=<scratch>/codex-home` with only `auth.json` copied in. Codex keeps hook trust in `config.toml`, so trust is granted in the scratch home, never in `~/.codex` |
| OpenCode | `XDG_CONFIG_HOME` / `XDG_DATA_HOME` / `XDG_STATE_HOME` / `XDG_CACHE_HOME` under scratch, with only provider auth copied in; see [`fixtures/opencode/ENVIRONMENT.md`](fixtures/opencode/ENVIRONMENT.md) |
| Pi | `PI_CODING_AGENT_DIR=<scratch>` (documented in the package) with copies of `auth.json` and `models-store.json`, plus `PI_OFFLINE=1` and `--approve` |
| SCE | `XDG_STATE_HOME=<scratch>/state` so the repository-scoped Agent Trace DB lands in scratch; lab `.sce/config.json` sets `auth.mode: disabled` and `agent_trace.auto_sync: false`, so nothing is sent to a Control Plane |

Copied credentials stay in scratch and are never printed. Their SHA-256 is
compared before and after the experiments, so a refreshed token can be copied
back before scratch is deleted. In practice no hash changed. Global user hooks, plugins, and extensions (for example a
terminal-multiplexer status plugin) are excluded by the isolation, so they don't
contaminate event order.

This checkout's own Bash policy requires `node`, `bun`, `jq`, and `python3` to
run through `nix run nixpkgs#<pkg> --`. Harness-spawned hook processes may use
absolute Nix store paths instead.

## Lab repository

`make-lab-repo.sh` creates:

- `src/greeting.txt`, `src/math.sh`: read and edit targets.
- `tests/run.sh` (passes) and `tests/fail.sh` (exits 3).
- `AGENTS.md` / `CLAUDE.md`: instruction-loading probe.
- `context/`: synthetic SCE context.
- `lab-skills/lab-echo/SKILL.md`: one harness-neutral skill, copied into each
  harness's skill directory per experiment.
- `mcp/lab-mcp-server.ts`: [the lab MCP server](tooling/lab-mcp-server.ts).

The lab MCP server is dependency-free stdio JSON-RPC. It exposes `lab_ok`,
`lab_fail` (`isError: true`), `lab_write` (real file side effect), `lab_sleep`,
one resource (`lab://info`), and one prompt (`lab_prompt`). It appends every
request and completion to `$LAB_MCP_LOG` with server-side timestamps, which is
the ground truth for "did the tool body execute".

## Capture mechanisms

Capture mechanisms, from most to least authoritative for pre-execution
semantics:

1. **Native command hooks** (Claude, Codex): a capture hook that appends the
   raw stdin payload plus a local receive timestamp to a JSONL file and exits 0
   with no output (observe-only), unless the experiment tests blocking.
2. **Plugin / extension APIs** (OpenCode, Pi): a capture plugin that subscribes
   to every documented event and appends `JSON.stringify` of the arguments with
   a local timestamp.
3. **Structured CLI output**: `claude -p --output-format stream-json`,
   `codex exec --json`, `opencode run --format json`, `pi --mode json`, where
   available.
4. **Session artifacts**: each harness's persisted session or transcript files,
   read after the run.
5. **SCE capture**: the real SCE integration installed by
   `sce setup --<harness> --non-interactive` in the lab, then the
   repository-scoped Agent Trace DB inspected after the run.

## Experiment catalog

Experiment IDs are shared across harnesses. Fixtures are named
`<HARNESS>-<ID>` (`CL`, `CX`, `OC`, `PI`). A harness report states when an
experiment is not applicable or was not completed, and why.

| ID | Experiment |
|---|---|
| E01 | Successful file read |
| E02 | Read of a nonexistent file |
| E03 | Successful file edit |
| E04 | Invalid edit (old text absent) |
| E05 | Successful shell command |
| E06 | Shell command with nonzero exit (`tests/fail.sh`) |
| E07 | Shell command denied before execution (repository-local deny rule); prove the side effect is absent |
| E08 | Long-running shell command interrupted |
| E09 | Successful MCP tool call |
| E10 | Failing MCP tool call |
| E11 | Native file creation |
| E12 | Shell-based file deletion |
| E13 | Command that modifies a file and then fails |
| E14 | Concurrent / parallel edits in one turn |
| E15 | Explicit skill invocation (`lab-echo`) |
| E16 | Skill mentioned in conversation but not executed |
| E17 | Generated SCE workflow invocation |
| E18 | Subagent delegation |
| E19 | Mid-session model switch |
| E20 | Manual context compaction |
| E21 | SIGINT during a running turn |
| E22 | SIGKILL during a running turn |
| E23 | Session resume and identity stability across prompts |
| E24 | Test run and Git commit |
| E25 | Hook / plugin failure modes: missing `sce`, failing hook, timeout, malformed output, competing denial |
| E26 | Human file modification during a session |
| E27 | Interactive-mode spot check of hook delivery versus headless |
| E28 | Permission request, approval, denial |
| E29 | Native usage and model reports versus hook-visible usage |
| E30 | Real SCE integration capture in the lab, inspected in the Agent Trace DB |
| E31 | Claude request-to-turn correlation (sequential, parallel, subagent, background, interrupt, resume, fork, compaction, queued input) |
| E32 | Pi turn identity (steering, follow-up, continuation, abort, SIGINT, resume, fork) |
| E33 | OpenCode observation durability at process exit, per persistence strategy |
| E34 | Codex request identity and retry semantics |
| E35 | Token accounting semantics per harness |
| E36 | Auxiliary and compaction request observability |

E31–E36 are reported in [execution-contract-validation.md](execution-contract-validation.md).
Their tooling: [`claude-stream-driver.mjs`](tooling/claude-stream-driver.mjs) (one persistent
stream-json process, SDK interrupts), [`claude-request-attribution.py`](tooling/claude-request-attribution.py)
(structural request-to-prompt attribution with a prefix-rescan check),
[`opencode-durability-probe.ts`](tooling/opencode-durability-probe.ts) and
[`opencode-durability-compare.py`](tooling/opencode-durability-compare.py) (persistence strategies at exit),
[`opencode-signal-run.sh`](tooling/opencode-signal-run.sh) (SIGINT and SIGKILL during a tool call),
and `PI_CAP_CONTINUE_ONCE` in [`pi-capture.ts`](tooling/pi-capture.ts) (one settle continuation).
Codex retries are provoked only through documented provider settings
(`stream_idle_timeout_ms`, `stream_max_retries`), and automatic compaction through
`model_auto_compact_token_limit`, never by exhausting rate limits or context.

## Fixtures

Fixtures live under `fixtures/<harness>/<HARNESS-ID>/`:

- `events.jsonl`: the sanitized native payloads in delivery order, each wrapped
  as `{"seq", "recv_ts", "source", "event", "payload"}` where `payload` is
  byte-for-byte the native shape after sanitization.
- `README.md`: harness, exact version, experiment ID, execution mode, capture
  mechanism, prompt or action, expected side effect, observed side effect,
  actual event sequence, missing events, and sanitization performed.

Large transcripts are cut to the records that establish the finding; the README
says what was omitted. [`tooling/sanitize.sh`](tooling/sanitize.sh) replaces the
lab root, fake home, real home, host, user name, emails, and credential-shaped
strings consistently, and fails if credential-shaped content survives. Session,
message, and tool-call identifiers are random per run and are kept, so
cross-event relationships stay intact.

## Time semantics

The reports keep four times apart:

- **Native event time**: a timestamp field inside the harness payload, if any.
- **Local capture time** (`recv_ts`): when the capture hook or plugin received the event.
- **Persistence time**: when SCE wrote the row (`created_at`-style columns).
- **Export time**: when `sce sync` sent the row. Not exercised; export
  eligibility is established from code and contract fixtures.

## Bounds

Experiments use each harness's configured provider and a low-cost model where a
choice exists, short prompts, a 120-second timeout per headless session,
`lab_sleep` capped at 120 s, and no attempt to force automatic compaction by
consuming tokens. Anything not reproduced within these bounds is marked
unverified.

## Classification

Native capability: `verified`, `conditional`, `documented-only`, `unavailable`,
`unknown`. SCE integration (each of local capture, local persistence, remote
export): `complete`, `partial`, `missing`, `not-applicable`, `unknown`.
Definitions are in [README.md](README.md#classification).
