# OpenCode experiment environment

- Date: 2026-12-13. SCE checkout commit 49ca7816 (`research/harness-capability-parity`).
- Harness: `opencode v2.5.1`, npm package `@opencode/cli` 2.5.1 (Bun single-file executable), at
  `~/.bun/install/global/node_modules/@opencode/cli/bin/opencode.exe` (`~/.bun/bin/opencode` symlink).
  Also installed globally: `opencode-ai` 1.18.31 (`node_modules/opencode-ai/bin/opencode.exe`), used only for `OC-E30L`.
- SCE: `/etc/profiles/per-user/<USER>/bin/sce` 0.4.0-pre-alpha-v18. SCE pins `@opencode-ai/plugin` 1.15.4 (`config/lib/package.json`).
- OS: Linux 6.18.37 x86_64 (NixOS). Lab MCP server under Nix `bun` 1.3.13.
- Model: `opencode/deepseek-v4.1-flash-free` (OpenCode Zen free tier, provider `opencode`, no credential needed);
  `opencode/big-pickle` for model switches. `opencode-go` key from user auth was expired (401) and is unused.
- Isolation: `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME` and `HOME` all under scratch
  (verified with `opencode debug paths`); `--standalone` on every run so the user's background service is never used.
  `HOME` must be faked too: the binary honours `OPENCODE_DISABLE_CLAUDE_CODE*`, i.e. it discovers Claude Code skills/CLAUDE.md from HOME.
  SCE: `XDG_STATE_HOME=<scratch>/xdg/state` (2.5.1 lab) and `<scratch>/xdg118/state` (1.18.31 lab); lab `.sce/config.json`
  `{"auth":{"mode":"disabled"},"agent_trace":{"auto_sync":false}}`.
- Credentials: only the `opencode-go` api-key entry (not OAuth) was copied into scratch, never needed, then deleted.
  `~/.local/share/opencode/auth.json` sha256 unchanged; no copy-back required.
- Global state touched: five un-isolated read-only invocations (`--help`, `service status`, `debug paths`) appended
  "cli starting" lines to `~/.local/share/opencode/log/opencode.log`. Nothing else; no sessions in user DBs.
- Capture tooling: [`../../tooling/opencode-v2-capture-plugin.ts`](../../tooling/opencode-v2-capture-plugin.ts),
  driver [`../../tooling/opencode-run-experiment.sh`](../../tooling/opencode-run-experiment.sh) (sources a scratch env file;
  set XDG_*/HOME/OC/S yourself). Legacy-API capture for 1.18.31 reused
  `cli/src/services/hooks/opencode_mutation_scope/fixtures/probe-plugins/capture.ts` plus a module-load marker.
- About 40 model-backed sessions in total.

## Post-port rerun (OC-E30P, 2026-12-15)

- SCE: `sce` built from checkout commit `1658d8d2` with `nix build .#sce` into a scratch out-link (reports
  `0.4.0-pre-alpha-v18`), put first on `PATH` so the plugins' `sce` calls use the same build. The installed
  `/etc/profiles/per-user/<USER>/bin/sce` (built from `49ca7816`) embeds the pre-port plugins and was not used.
- Harness and model as above: `opencode v2.5.1`, `opencode/deepseek-v4.1-flash-free` (free, no credential).
  No auth file was copied.
- Isolation as above: `HOME` and `XDG_*` under a fresh scratch dir, SCE state under `<scratch>/xdg/state`.
  Two runs used `--standalone`; one used a private `opencode serve --hostname 127.0.0.1` started from the lab
  with the same isolated environment, stopped after the run. The user's background service was not used.
- Global state touched: none observed. One stray `sce doctor` ran with the isolated environment from the
  SCE checkout instead of the lab; it is read-only, wrote only under the scratch state dir, and left the
  checkout's `git status` unchanged. Its output was discarded.
- Three model-backed sessions.

## E33/E35/E36 round (2026-12-15)

- `opencode v2.5.1`, `opencode/deepseek-v4.1-flash-free`, no credential; isolated `HOME`/`XDG_*`; installed SCE `0.4.0-pre-alpha-v19` (contains the 2.x-ported plugins) in the SCE lab only.
- 86 `opencode run --standalone` processes: 41 completed, 45 rejected with `provider.free-limit` (HTTP 429, `retryAfterMs` ≈ 64 min). The remaining E33 runs were not attempted with another provider: the only other OpenCode credential on the machine is an expired OAuth token whose refresh would rotate the user's token.
- The user's `~/.local/share/opencode/auth.json` hash was unchanged. No global state outside `<scratch>` was written.
- Round 2: OpenCode 2.x reads credentials from the `credential` table of `opencode.db`, not `auth.json`. Only the active `opencode-go` API-key row was copied into the two scratch databases (standalone lane and server lane). Its value hash was unchanged afterwards. The rows were deleted, and the scratch databases were vacuumed and checkpointed; a search for the key in the scratch tree and the worktree found nothing.
- Round 2 ran 275 measured runs: 195 standalone and 80 through private `opencode serve --hostname 127.0.0.1` processes with a random `OPENCODE_SERVER_PASSWORD`, each stopped with SIGTERM. The user's background `opencode serve --service` was not used or touched. Orphaned `sleep 20` children of interrupted tool calls were killed after each signal run.

## E37 round (2026-12-17)

- `opencode v2.5.1` from `@opencode/cli-linux-x64` 2.5.1 installed only into scratch (`bun add`); the machine's `~/.opencode/bin/opencode` is 2.4.5 and was not used.
- `opencode/deepseek-v4.1-flash-free`, no credential. The `opencode-go` API-key row of round 2 is gone from the user's `opencode.db`; the only remaining credential is OAuth and was not copied or used. The user's `opencode.db` and `auth.json` were read only (credential metadata, no values).
- SCE built from the checkout (`b7876231` plus the staged T01 plugin change) into a scratch out-link, behind a timing shim on `PATH`; see [OC-E37](OC-E37/).
- Isolated `HOME`/`XDG_*` under scratch, `--standalone` for the 20 standalone runs; one private `opencode serve --hostname 127.0.0.1` with a random password for 10 clients, stopped with SIGTERM. The user's background service was not used.
- 31 model-backed sessions (1 trial, 20 standalone, 10 server). Outside scratch, only the package managers' download caches under the real `HOME` (from `npm view` and `bun add`) may have been written.

## E38 round (2026-12-23)

- `opencode v2.6.7` from the machine's `~/.opencode/bin/opencode`, model `opencode/deepseek-v4.1-flash-free`, no credential copied.
- Isolated `HOME`/`XDG_*` under scratch; one private `opencode serve --hostname 127.0.0.1` with a random password, stopped with SIGTERM. SCE was not installed in the lab.
- One isolated `opencode models` call tried to start a managed service and failed, because the user's background service holds the port. The user's service was not used or stopped, and the `auth.json` hash was unchanged.
- Three model-backed sessions (two roots and one child).

## E39 round (2026-12-23)

- `opencode v2.6.7` from the machine's `~/.opencode/bin/opencode`, model `opencode/deepseek-v4.1-flash-free`, no credential copied.
- SCE `0.4.0-pre-alpha-v19`, built with `nix build .#sce` from the checkout (`802312d9` plus uncommitted changes) into a scratch out-link and put first on `PATH`; see [OC-E39](OC-E39/).
- Isolated `HOME`/`XDG_*` under scratch, with a second isolated set for the automatic compaction lab. Lab `.sce/config.json` disabled authentication and automatic sync.
- Two `--standalone` runs through a scratch copy of `opencode-run-experiment.sh` with a 120-second limit; one private `opencode serve --hostname 127.0.0.1` with a random password, stopped with SIGTERM. The user's background service was not used or stopped, and the `auth.json` hash was unchanged.
- Five model-backed sessions (four roots and one child). No quota or authentication limit occurred.
