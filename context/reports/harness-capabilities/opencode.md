# OpenCode capability report

Current-state evidence for OpenCode as installed on 2026-12-13. Fixtures live in
[`fixtures/opencode/`](fixtures/opencode/); method in [experiment-methodology.md](experiment-methodology.md).

## 1. Verified environment

| Item | Value |
|---|---|
| Harness | `opencode v2.5.1`, npm package `@opencode/cli` 2.5.1 (Bun single-file executable, `~/.bun/install/global/node_modules/@opencode/cli/bin/opencode.exe`) |
| Secondary | `opencode-ai` 1.18.31 (also installed globally), used only for [OC-E30L](fixtures/opencode/OC-E30L/) |
| SCE pins | `@opencode-ai/plugin` 1.15.4 (`config/lib/package.json`); prior evidence pinned CLI `opencode-ai` 1.15.4 |
| OS / runtime | Linux 6.18.37 x86_64 (NixOS); lab MCP server on Nix bun 1.3.13 |
| SCE | `sce` 0.4.0-pre-alpha-v18, checkout commit 49ca7816 |
| Modes | headless `opencode run --standalone --format json`; `opencode serve` + `/api/event` SSE; interactive TUI in tmux |
| Model / provider | `opencode/deepseek-v4.1-flash-free` (OpenCode Zen, free, no credential); `opencode/big-pickle` for switches |
| Isolation | XDG_* and `HOME` under scratch, `--standalone`; see [ENVIRONMENT.md](fixtures/opencode/ENVIRONMENT.md) |

**Headline: SCE's OpenCode integration does not load on 2.5.1.** The plugin API, tool names and
event vocabulary all changed in the 2.x line. Details in §8.

> Follow-up (2026-12-15): the generated plugins were ported to the 2.x API and installed as directory
> entries under `.opencode/sce-plugins/`; a real 2.5.1 session now persists messages, parts, diff traces,
> closed mutation scopes with model provenance, and an attributed Agent Trace on commit. The findings
> below describe the pre-port state. Current contract:
> [`../../sce/generated-opencode-plugin-registration.md`](../../sce/generated-opencode-plugin-registration.md).

## 2. Integration interfaces (2.5.1)

- **Server plugins**: `plugins` (legacy `plugin` key auto-migrated) entries in `opencode.json`; a module must
  `export default { id, setup(ctx) }` or `{ id, effect }`. A module without a default export is imported (side
  effects run) and then rejected with `PluginModule.LoadError` ([OC-E30](fixtures/opencode/OC-E30/)).
- `setup(ctx)` receives (observed key list, [OC-E25](fixtures/opencode/OC-E25/) README / capture tooling):
  `app` (`{name:"cli",version:"2.5.1"}`), `location`, `event.subscribe()` (async iterable of all bus events),
  `tool.hook("execute.before"|"execute.after", fn)` (mutable `tool`/`input`; throwing blocks),
  `shell.hook("create.before")` (command, cwd, timeout, shell, mutable `env`), `permission.hook("evaluate")`
  (mutable `effect`/`message`), `session.hook(name)` for `prompt`, `context`, `compaction`, `title`, `fork`,
  `retry`, `generate`, `model.request`, `experimental.idle`; `aisdk.hook`; plus RPC clients (`session.compact`,
  `session.switchModel`, …). Hook names were taken from the bundled built-in plugins; unknown names are accepted
  silently (no validation).
- **Legacy hooks are gone**: strings `tool.execute.before`, `shell.env`, `chat.params` do not occur in the binary.
- **Structured output**: `opencode run --format json` (step_start, text, tool_use, step_finish, error lines).
- **HTTP API**: `opencode serve` serves `/openapi.json` (HttpApi 3.1) and `/api/event` SSE with a `types` filter.
- **Session store**: `$XDG_DATA_HOME/opencode/opencode.db` (SQLite): `session_v2`, `session_message`,
  `session_part`, `event` (0 rows observed), `event_sequence`, `session_inbox`, …
- **Config permissions**: legacy `permission.bash` patterns migrate to `permissions: [{action:"shell",resource,effect}]`.
- No type definitions or docs ship in the installed package; the authoritative installed docs are the served
  OpenAPI document and the runtime-observed `ctx` shape.

## 3. Native event inventory

| event | source | trigger | blocks? | modifies? | on failure | on cancel | interactive | headless | evidence |
|---|---|---|---|---|---|---|---|---|---|
| `tool.hook execute.before` | plugin hook | before any tool, incl. inner Code Mode calls | yes (throw) | `tool`,`input` | throw → `session.tool.failed` type `unknown` | n/a | yes | yes | [E07](fixtures/opencode/OC-E07/), [E09](fixtures/opencode/OC-E09/) |
| `tool.hook execute.after` | plugin hook | after tool settles | no | `result`/`error` | status `error` + `_tag` | status `error` | yes | yes | [E02](fixtures/opencode/OC-E02/), [E21](fixtures/opencode/OC-E21/) |
| `shell.hook create.before` | plugin hook | before shell spawn, **before permission check** | yes | `env` | fires even when then denied | n/a | yes | yes | [E07](fixtures/opencode/OC-E07/) |
| `permission.hook evaluate` | plugin hook | dynamic permission evaluation | yes | `effect` | not called for static deny | n/a | yes | yes | [E05](fixtures/opencode/OC-E05/), [E28](fixtures/opencode/OC-E28/) |
| `session.hook prompt` | plugin hook | user prompt accepted | — | — | — | — | yes | yes | [E01](fixtures/opencode/OC-E01/) |
| `session.hook context` / `model.request` | plugin hook | each model call (incl. title agent) | — | headers | — | — | yes | yes | [E01](fixtures/opencode/OC-E01/) |
| `session.hook compaction` / `fork` / `title` / `experimental.idle` | plugin hook | compaction, fork, titling, idle | — | — | — | — | yes | yes | [E20](fixtures/opencode/OC-E20/), [E23](fixtures/opencode/OC-E23/) |
| `session.created` | bus | session create | no | no | — | — | yes (root) | child only | [E18](fixtures/opencode/OC-E18/), [E27](fixtures/opencode/OC-E27/) |
| `session.execution.started/succeeded/interrupted` | bus | turn lifecycle | no | no | — | `interrupted` reason `user` | yes | yes | [E21](fixtures/opencode/OC-E21/) |
| `session.step.started/ended/failed` | bus | each model step | no | no | `step.failed` | `aborted` | yes | yes | [E29](fixtures/opencode/OC-E29/) |
| `session.tool.called/success/failed/progress` | bus | tool lifecycle | no | no | `failed.error.type` | failed | yes | yes | [E07](fixtures/opencode/OC-E07/) |
| `shell.created/exited` | bus | shell process | no | no | `exit` code | `status killed` | yes | yes | [E06](fixtures/opencode/OC-E06/) |
| `permission.asked/replied` | bus | ask flow | no | no | `reject` | — | yes | yes (auto-reject) | [E28](fixtures/opencode/OC-E28/) |
| `session.usage.updated` | bus | after each step | no | no | — | — | yes | yes | [E29](fixtures/opencode/OC-E29/) |
| `session.model.selected` | bus | API/TUI/fork model switch | no | no | — | — | yes | not on `run -m` resume | [E19](fixtures/opencode/OC-E19/), [E20](fixtures/opencode/OC-E20/) |
| `session.compaction.started/ended` | bus | manual compaction | no | no | `compaction.failed` (unverified) | — | yes | API | [E20](fixtures/opencode/OC-E20/) |
| `session.renamed`, `session.text/reasoning.*`, `location.shutdown` | bus | title, content, shutdown | no | no | — | — | yes | yes | [E01](fixtures/opencode/OC-E01/) |
| `message.updated`, `message.part.updated`, `session.diff` | schema only | — | — | — | — | — | not delivered | not delivered | documented-only (strings in binary; never seen in any capture or SSE) |

## 4. Experiment results

| ID | Outcome | Fixture |
|---|---|---|
| E01 | read: before→permission(read)→after(completed)→tool.success | [OC-E01](fixtures/opencode/OC-E01/) |
| E02 | missing file: after `status:error`, `session.tool.failed` type `tool.execution` | [OC-E02](fixtures/opencode/OC-E02/) |
| E03 | edit: unified patch in `execute.after.result.metadata.files[].patch`; `step.ended.files` | [OC-E03](fixtures/opencode/OC-E03/) |
| E04 | invalid edit: `Could not find oldString`, tool.failed | [OC-E04](fixtures/opencode/OC-E04/) |
| E05 | shell success: `shell.created`→`shell.exited(exit 0)`, `exitCode` in result | [OC-E05](fixtures/opencode/OC-E05/) |
| E06 | exit 3 = tool **success** with `exitCode:3`; reproduced twice | [OC-E06](fixtures/opencode/OC-E06/) |
| E07 | static deny (twice) → `permission.rejected`, file absent; plugin throw → type `unknown`, file absent | [OC-E07](fixtures/opencode/OC-E07/) |
| E08 | not run separately: long shell interruption is covered by E21 (shell `killed`) | — |
| E09 | MCP via Code Mode `execute`; inner `lab_lab_ok` hooks with own call id; MCP `_meta` carries session id | [OC-E09](fixtures/opencode/OC-E09/) |
| E10 | MCP error only on inner hook (`status:error`); outer `execute` completed | [OC-E10](fixtures/opencode/OC-E10/) |
| E11 | write → permission action `edit`; `step.ended.files` | [OC-E11](fixtures/opencode/OC-E11/) |
| E12 | shell `rm` visible only via `step.ended.files` (snapshot diff) | [OC-E12](fixtures/opencode/OC-E12/) |
| E13 | append then fail: exit 1 tool success; file in `step.ended.files` | [OC-E13](fixtures/opencode/OC-E13/) |
| E14 | parallel edits: two `before`s back-to-back, afters out of order, one step file list | [OC-E14](fixtures/opencode/OC-E14/) |
| E15 | `skill` tool, `input.id`, `<skill_content>` result; skill then ran shell | [OC-E15](fixtures/opencode/OC-E15/) |
| E16 | mention only: no tool event | [OC-E16](fixtures/opencode/OC-E16/) |
| E17 | generated `sce-handover` skill loads via `skill` tool; SCE DB unchanged | [OC-E17](fixtures/opencode/OC-E17/) |
| E18 | `subagent` tool, background by default; child `session.created.parentID`; separate usage | [OC-E18](fixtures/opencode/OC-E18/) |
| E19 | `run -s <id> -m big-pickle`: model only in `step.started`; no `model.selected` delivered | [OC-E19](fixtures/opencode/OC-E19/) |
| E20 | API switch → `session.model.selected{previous}`; `/compact` → `compaction.started(manual)/ended(summary)`; TUI `/compact` too | [OC-E20](fixtures/opencode/OC-E20/), [OC-E27](fixtures/opencode/OC-E27/) |
| E21 | SIGINT (twice): shell killed, tool.failed, step.failed aborted, `execution.interrupted(user)`, no orphan | [OC-E21](fixtures/opencode/OC-E21/) |
| E22 | SIGKILL: no terminal events; DB session busy (`time_idle` null); message `finish:error` | [OC-E22](fixtures/opencode/OC-E22/) |
| E23 | `-s` keeps `ses_` id across runs; `--fork` new id + `session.fork` hook | [OC-E23](fixtures/opencode/OC-E23/) |
| E24 | test + `git commit` are ordinary shell calls | [OC-E24](fixtures/opencode/OC-E24/) |
| E25 | setup throw / syntax error: WARN log only, session runs; 15 s async hook blocks 15 s, no timeout | [OC-E25](fixtures/opencode/OC-E25/) |
| E26 | human edit during a step is listed in that step's `files` | [OC-E26](fixtures/opencode/OC-E26/) |
| E27 | TUI: same hooks; root `session.created` delivered; Esc interrupt; `/compact` | [OC-E27](fixtures/opencode/OC-E27/) |
| E28 | `ask` headless auto-rejected (`permission.replied reject`); `--auto` → `once` | [OC-E28](fixtures/opencode/OC-E28/) |
| E29 | per-step vs cumulative tokens; DB totals include title call | [OC-E29](fixtures/opencode/OC-E29/) |
| E30 | real `sce setup --opencode --hooks`: all 3 plugins rejected; 0 SCE rows; doctor `ok` | [OC-E30](fixtures/opencode/OC-E30/) |
| E30L | same SCE plugins on 1.18.31: persist rows; patch envelope rejected (`tool_name`); no part duplicates | [OC-E30L](fixtures/opencode/OC-E30L/) |

## 5. Identifier & timestamp semantics

- Session `ses_…`, message `msg_…`, part `prt_…`, bus event `evt_…`, shell `sh_…`, permission request `per_…`.
  IDs are time-ordered (monotonic prefix). Resume (`-s`) keeps the session id; `--fork` mints a new one ([E23](fixtures/opencode/OC-E23/)).
- **Every model step is its own assistant message** (`assistantMessageID` changes per step); there is no turn id.
  A turn = user `messageID` from `session.prompt` + `session.execution.started … succeeded|interrupted`.
- Tool call id = provider call id (`call_…`) on hooks (`id`), bus events (`data.id`) and DB `session_part.call_id`;
  Code Mode inner calls get synthetic ids (`call_<ts>…`) different from the model's call id ([E09](fixtures/opencode/OC-E09/)).
- Durable bus events carry `created` (native ms) and `durable.{aggregateID,seq,version}` — a per-session monotonic
  sequence usable for ordering/dedup. Hook payloads carry no native timestamp (only `recv_ts`).
- DB timestamps: `time_created/updated` (ms); assistant message `time.{created,firstToken,streamed,completed}`;
  tool part `time.{created,ran,completed}` give tool duration; shell result `wallTimeSeconds`.
- Project id is derived from the repository and kept across directories; `project.updated.canonical` named the
  first lab dir for later labs with the same id ([E20](fixtures/opencode/OC-E20/) SSE) — do not use it as cwd.

## 6. Usage accounting semantics

- `session.step.ended.tokens` / `run --format json` `step_finish.tokens` / `session_message(assistant).data.tokens`
  are **per step** (`input`, `output`, `reasoning`, `cache.read`, `cache.write`, `cost`).
- `session.usage.updated` and `session_v2.tokens_*`/`cost` are **cumulative per session** and **include the
  title-generation call** (E05: steps sum 4385 input; session total 4477) ([E29](fixtures/opencode/OC-E29/)).
- Subagent usage is cumulative on the child session only ([E18](fixtures/opencode/OC-E18/)).
- Dedup key: assistant `messageID` (one step each) or bus `evt_` id. Double-count risk: summing
  `usage.updated` values, or summing steps and session totals. Cost is 0 on the free model (unverified for paid).

## 7. Lifecycle & reliability limitations

- Plugin load failures (no default export, syntax error, throw in setup) are WARN log lines only; no event, no
  TUI/CLI error, `plugin.list` returns `[]` ([E25](fixtures/opencode/OC-E25/), [E30](fixtures/opencode/OC-E30/)).
- Headless `run` does not deliver the root `session.created` to plugins; interactive TUI does ([E27](fixtures/opencode/OC-E27/)).
- SIGKILL: no terminal events, session left busy ([E22](fixtures/opencode/OC-E22/)). SIGINT is clean ([E21](fixtures/opencode/OC-E21/)).
- Hooks are awaited without an observed timeout (15 s, [E25](fixtures/opencode/OC-E25/)).
- `shell.create.before` precedes permission checking; static denies skip `permission.evaluate` ([E07](fixtures/opencode/OC-E07/)).
- Snapshot file lists (`step.ended.files`) include concurrent human edits ([E26](fixtures/opencode/OC-E26/)) and cannot split parallel calls ([E14](fixtures/opencode/OC-E14/)).
- Code Mode: catalog/MCP tools run inside `execute`; consumers must handle nested hook pairs ([E09](fixtures/opencode/OC-E09/), [E10](fixtures/opencode/OC-E10/)).
- Auto-compaction: unverified (not forced, per bounds).

## 8. Current SCE coverage

**On 2.5.1: capture, persistence and export are all missing.** `sce setup --opencode` writes
`.opencode/opencode.json` `plugin: [sce-bash-policy, sce-agent-trace, sce-mutation-scope]` (`config/pkl/base/opencode.pkl:14-20`).
All three are named-export legacy plugins (`config/lib/agent-trace-plugin/opencode-sce-agent-trace-plugin.ts:373`,
`config/lib/bash-policy-plugin/opencode-bash-policy-plugin.ts:51`, `config/lib/mutation-scope-plugin/opencode-sce-mutation-scope-plugin.ts:166`)
and 2.5.1 rejects each one ([OC-E30](fixtures/opencode/OC-E30/)). Agent Trace DB after E30+E17: `messages 0`, `parts 0`,
`diff_traces 0`, `mutation_trace_* 0`, `agent_observations 0`. `sce doctor --format json` reports `status ok`,
mutation scope `healthy` ([doctor.json](fixtures/opencode/OC-E30/doctor.json)). Consequences:
- bash policy is not enforced; mutation-scope fail-closed is bypassed (edits proceed with no scope).
- Even if loaded, the code targets removed surfaces: events `message.updated`/`message.part.updated`
  (`opencode-sce-agent-trace-plugin.ts:10-15`) are never delivered; `summary.diffs` is gone; hook names
  `tool.execute.before`/`shell.env`/`chat.params` do not exist; tool ids `bash` (`opencode-bash-policy-plugin.ts:54`,
  `opencode-sce-mutation-scope-plugin.ts:92-93`) are now `shell`; `chat.params`-based model attribution (`:174-190`) has no equivalent hook name.

**Legacy API (1.18.31, [OC-E30L](fixtures/opencode/OC-E30L/)) — verdicts on the coordinator's questions:**
- (a) Plugins load/fire on 2.5.1: **no** (above). On 1.18.31 they fire; the loader also calls every exported
  function, so the exported helper `recordConversationTrace` (`opencode-sce-agent-trace-plugin.ts:262`) errors at load
  (`evaluating 'event.type'`) while `SceAgentTracePlugin` still works.
- (b) Patch envelope without `tool_name` (`opencode-sce-agent-trace-plugin.ts:259` returns `{ payloads }`) is
  **confirmed**: SCE log `sce.hooks.conversation_trace.error … missing required field 'tool_name'`
  (`cli/src/services/hooks/conversation_trace.rs:495-501`). No `<id>-patch` message or `patch` parts persisted;
  `diff_traces` (separate hook) persisted 2 rows. The user message itself persisted via an earlier no-diff update.
- (c) Parts dedupe: code has none (`cli/src/services/agent_trace_db/mod.rs:923-925`; messages use
  `ON CONFLICT DO NOTHING`, `:895`). **Not reproduced** at runtime: 1.18.31 emitted exactly one non-empty
  `message.part.updated` per text/reasoning part (first update has empty text and is skipped), so 5 parts / 5
  distinct rows. Duplicates remain possible if a part is updated twice with non-empty text.
- Export: `messages`, `parts`, `agent_observations` are read for remote export (`cli/src/services/agent_trace_export/mod.rs:106-129`);
  on 2.5.1 nothing reaches those tables.

## 9. Potential additional capture paths (2.5.1)

- A v2 plugin (`export default {id, setup}`) using `tool.hook execute.before` (blocking bash policy on tool `shell`,
  mutation-scope start), `execute.after` (per-file `metadata.files[].patch` for edit/write — replaces `summary.diffs`),
  `event.subscribe()` for `session.step.ended` (tokens, model via `step.started`, `files`), `session.usage.updated`,
  `session.model.selected`, `session.compaction.*`, `session.execution.*`, `permission.asked/replied`,
  `session.tool.failed` (`error.type` distinguishes permission vs execution vs plugin denial), `shell.exited` (exit code).
- `session.hook prompt` for prompt text + user message id; `session.text.ended`/`reasoning.ended` for full text.
- `OPENCODE_SESSION_ID`, `AGENT=1`, `OPENCODE=1` in shell env ([E25](fixtures/opencode/OC-E25/)) for git-hook-side attribution.
- Post-hoc: `opencode.db` (`session_v2` totals, `session_part` tool data with timings) or `/api/event` SSE.
- Doctor: detect `.opencode` plugins without a default export / installed major version ≥ 2.

## 10. References

- Fixtures: [`fixtures/opencode/`](fixtures/opencode/) (OC-E01…OC-E30, OC-E30L, [ENVIRONMENT.md](fixtures/opencode/ENVIRONMENT.md)).
- Tooling: [`tooling/opencode-v2-capture-plugin.ts`](tooling/opencode-v2-capture-plugin.ts), [`tooling/opencode-run-experiment.sh`](tooling/opencode-run-experiment.sh).
- Upstream (installed): `@opencode/cli` 2.5.1 binary — plugin loader message `Plugin must export a default definition…`,
  hook names from bundled built-in plugins; `opencode serve` → `/openapi.json` (paths `/api/event`,
  `/api/session/{id}/compact`, `/api/session/{id}/model`); `opencode --help`, `opencode run --help`, `opencode debug paths|config`.
- Prior SCE evidence (1.15.4, now stale for 2.x): `cli/src/services/hooks/opencode_mutation_scope/fixtures/NOTES.md`,
  `context/sce/opencode-agent-trace-plugin-runtime.md`, `context/sce/generated-opencode-plugin-registration.md`.
