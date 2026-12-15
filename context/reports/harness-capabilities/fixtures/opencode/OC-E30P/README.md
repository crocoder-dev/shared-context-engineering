# OC-E30P

- Harness: opencode v2.5.1 (`@opencode/cli`)
- Experiment: E30, rerun against the ported 2.x plugins (P = post-port). Date 2026-12-15.
- SCE: `sce` built from commit `1658d8d2` (`nix build .#sce`, reports `0.4.0-pre-alpha-v18`). Setup: `sce setup --opencode --hooks --non-interactive` in a fresh lab (`<LAB>/labP`), which wrote `plugins: ["./sce-plugins/sce-bash-policy", "./sce-plugins/sce-agent-trace", "./sce-plugins/sce-mutation-scope"]` and the three `sce-plugins/<name>/index.ts` directories. The lab `.sce/config.json` adds one custom Bash policy, `lab-deny-python` (`argv_prefix: ["python3"]`).
- Mode: headless `opencode run --standalone --print-logs --log-level debug --format json -m opencode/deepseek-v4.1-flash-free`. Lab MCP server configured under `mcp.lab` in `.opencode/opencode.json`; `lab-echo` skill copied to `.opencode/skills/`.
- Capture: lab capture plugin (`tooling/opencode-v2-capture-plugin.ts`, observe-only) auto-discovered from `.opencode/plugins/lab-capture.ts`, so it loads before the SCE plugins; plus `opencode run --format json` lines (`source: opencode-run-json`, `recv_ts: null`).
- Prompt / action: one tool call each: read `src/greeting.txt`; edit `hello`→`hi`; write `src/new.txt`; shell `bash tests/run.sh`; shell `python3 --version`; MCP `lab_ok` (text `e30p`); `lab-echo` skill; reply `done`. Then a human `git commit` of the agent's changes.
- Expected side effect: SCE rows in every integrated table; `python3` blocked by policy; commit attributed to the model.
- Observed side effect: edit and write landed; `python3` blocked; MCP returned `LAB_OK:e30p`; skill ran `echo LAB_ECHO_SKILL_RAN`. All three SCE plugins loaded (debug log `loading plugin` for each, no `failed to load`).

## Key events

- Bash policy: `tool.execute.before(shell, "python3 --version")` → `session.tool.failed{error.type: "unknown", message: "Blocked by SCE bash-tool policy 'lab-deny-python': …", executed: false}`. The policy throw is indistinguishable by `error.type` from any other plugin throw.
- Mutation scopes: 4 closed scopes (`edit`, `write`, `shell bash tests/run.sh`, `shell echo LAB_ECHO_SKILL_RAN`), each with provenance model `opencode/deepseek-v4.1-flash-free`. The blocked `python3` call opened no scope (the policy plugin throws first). `read`, `execute` (Code Mode), inner `lab_lab_ok` and `skill` are untracked. Only `edit` and `write` produced `mutation_trace_events` (`ai_exclusive`, `healthy`); the two shell calls changed no files.
- Diff traces: 2 rows (`edit` from `metadata.files[].patch` in `Index:` format; `write` from the before/after `git diff` fallback), `model_id: opencode/deepseek-v4.1-flash-free`, `tool_name: opencode`, `tool_version: 2.5.1`.
- Agent Trace for the agent commit: `tool {name: opencode, version: 2.5.1}`, both files `contributor {type: ai, model_id: opencode/deepseek-v4.1-flash-free}` with a `related` session link to `oc_ses_…`; `line_changes.ai` added 2, removed 1.
- Conversation: 1 user message + text part, 10 assistant messages (one per `session.step.started`), 2 `reasoning` parts (one per `session.reasoning.ended`), 2 `patch` parts. **The final assistant text `done` was not persisted**, although `session.text.ended` was delivered at `10:37:43.218Z`. `location.shutdown` followed at `10:37:43.245Z`: the standalone process exits before the agent-trace plugin's `sce hooks conversation-trace` child finishes.
- Observations: 0 `agent_observations`, as expected (none are implemented for OpenCode).

## Follow-up runs in the same lab (DB rows only)

- `E30P-b`: headless `--standalone`, prompt "Reply with exactly the word pong…": user text persisted, assistant message persisted **without** its text part. Reproduces the lost final text.
- `E30P-c`: `opencode serve` (private, lab-isolated) + `opencode run --server …` (password from `OPENCODE_SERVER_PASSWORD`), prompt "…kiwi…": user text **and** assistant text `kiwi` persisted. With a long-lived server process the final text is kept, so the loss is specific to processes that exit right after the turn (`--standalone`). Normal use runs plugins in the background service, like this run.

## Extra files

- `db.jsonl`: read-only dump (Turso, `--experimental-multiprocess-wal --readonly`) of the repository Agent Trace DB after E30P, E30P-b and E30P-c and both lab commits: row counts, messages joined with parts (text cut at 400 chars), `diff_traces`, `mutation_trace_scopes`, `mutation_trace_scope_provenance`, `mutation_trace_events`, and the agent commit's `agent_traces` JSON. The setup commit's trace (49 setup files, all `contributor: unknown`) is summarized, not included.
- `doctor.json`: `sce doctor --format json` in the lab after the runs (`status ok`, `readiness ready`, mutation scope `healthy`).

## Sanitization

`tooling/sanitize.sh --lab <scratch> --home <fake-home>` (`<LAB>` = scratch root). Omitted from `events.jsonl`: `*.delta` streaming events, config/catalog refresh events (`mcp.*`, `provider/model/agent/command/skill/reference/plugin/integration/artifact/websearch.updated`, `experimental.job.updated`, `session.instructions.updated`), `session.inbox.*`, `step.first-token/streamed`, `tool.input.*`; hook payload fields `info`, `system`, `messages`, `tools`, `options`, `codemode`; strings cut at 600 chars (`…[cut]`). Session, message, part and call ids are kept.
