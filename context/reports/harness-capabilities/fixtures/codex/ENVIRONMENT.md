# Codex experiment environment

- Date: 2026-12-13. SCE checkout commit `49ca7816` (branch `research/harness-capability-parity`).
- OS: NixOS 26.05 (Yarara), Linux 6.18.37 x86_64.
- Harness: `codex-cli 0.177.4`. `~/.bun/bin/codex` is a symlink to the npm launcher
  `@openai/codex/bin/codex.js`. The launcher spawns the native binary
  `@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex`, which reports
  `codex-cli 0.177.4`.
  - sha256 `3a06dba71debee8e224a2456767df20081b94478eae5341af05a8ba5f132885f`, 300,694,200 bytes.
  - Bundled resources: `codex-resources/bwrap` and `codex-path/rg`.
- The installed npm package has no docs, types or schema files. The upstream evidence comes from:
  - `codex --help`, `codex exec --help` and `codex features list`.
  - The TUI `/hooks` dialog, which lists each event with a one-line description.
  - Strings embedded in the native binary.
- Model and provider: `gpt-6-luna` at effort `low`, provider `openai` (ChatGPT login). One interactive turn used
  `gpt-5.6-luna` at `low` after `/model`. The user's default, `gpt-6.2-sol` at `high`, was not used.
  The model catalog marks both luna models as `tool_mode: code_mode_only`, `shell_type: unified_exec` and
  `apply_patch_tool_type: freeform`.
- Feature flags (`codex features list`): `hooks` stable/true; `plugin_hooks` removed; `multi_agent` deprecated/true;
  `multi_agent_v2` stable/false. The model still received multi-agent v2 tools.
- SCE: `/etc/profiles/per-user/<USER>/bin/sce`, `0.4.0-pre-alpha-v18`.
- Helpers, all from Nix: bun 1.3.13 (lab MCP server), jq 1.8.1 (capture hook), sqlite 3.51.2 (read-only DB
  inspection) and tmux 3.6a (TUI driver).

## Isolation

- `CODEX_HOME=<scratch>/codex-home` contained a copy of `auth.json` and a minimal `config.toml`:
  - model and effort
  - `approval_policy="never"` and `sandbox_mode="workspace-write"`
  - `[features] hooks=true`
  - project trust for the two lab repos
  - `[mcp_servers.lab]` using bun with `default_tools_approval_mode="approve"`
- Codex warned that it "could not create PATH aliases" because `CODEX_HOME` is under `/tmp`. Hooks, `apply_patch`
  and MCP all worked regardless.
- Hook trust:
  - Headless runs in the capture lab used `--dangerously-bypass-hook-trust`.
  - The TUI "Hooks need review → Trust all" dialog wrote
    `[hooks.state."<abs hooks.json>:<event_snake>:<group>:<handler>"] trusted_hash = "sha256:…"` into the scratch
    `config.toml` only.
  - The SCE lab hooks were trusted the same way, and its headless runs did not use the bypass flag.
- The real `~/.codex` was read only, for the model catalog and the shape of its config keys. It was never written.
- `XDG_STATE_HOME=<scratch>/state` was set for every `sce` and `codex` process, and lab `.sce/config.json` has
  `auth.mode: disabled` and `agent_trace.auto_sync: false`.
- Interactive `codex` starts an app-server daemon under `$CODEX_HOME/packages/app-server-daemon`. That daemon
  executes the hooks and inherits the environment of the first TUI launch. It kept running after `/quit` and was
  terminated explicitly. The second TUI run used `--no-daemon`.

## Global state touched

- One lab `git commit` ran without `XDG_STATE_HOME` exported. The lab's SCE post-commit hook then created an empty
  `~/.local/state/sce/repos/<lab repository id>/` directory holding `agent-trace.db`, `-wal` and `-tshm` files, and
  reported an "incomplete schema" error. The directory belongs only to the synthetic lab repository id and was
  deleted immediately.
- No other real user directory was written.

## Credentials

- The sha256 of `~/.codex/auth.json` was recorded before copying it to scratch.
- At the end, the scratch copy and the original both still matched the recorded hash. No token refresh happened,
  so nothing was copied back.
- The scratch copy was deleted.
- Credentials were never printed.

## Session count

About 35 model-backed sessions or turns:

- 31 `codex exec` runs, including `resume` and `fork`
- one interactive TUI session with 4 turns plus `/compact`
- one TUI session used only for trust

## E34–E36 round (2026-12-15)

- Same `codex-cli 0.177.4`; `CODEX_HOME=<scratch>/home` with a copied `auth.json` and a `config.toml` defining the research provider `labretry` (same ChatGPT endpoint and auth, short `stream_idle_timeout_ms`, `request_max_retries = 0`, `stream_max_retries = 2`, `supports_websockets = false`).
- The original `~/.codex/auth.json` and the scratch copy matched the hash recorded before the runs; nothing was copied back. The copy was deleted.
- 13 `codex exec` runs (27 request attempts, 17 completed). No global state outside `<scratch>` was written.
