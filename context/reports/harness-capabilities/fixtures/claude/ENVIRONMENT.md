# Claude Code experiment environment

- Date: 2026-12-13 (UTC 20:03–20:20). SCE checkout commit `49ca7816`, branch `research/harness-capability-parity`.
- Harness: Claude Code `2.1.346` (`claude --version`; stream-json `system:init.claude_code_version`), executable `<HOME>/.bun/bin/claude` → `<HOME>/.bun/install/global/node_modules/@anthropic-ai/claude-code-linux-x64/claude` (single native binary, 305 MB; npm wrapper `@anthropic-ai/claude-code` ships only `cli-wrapper.cjs`, `install.cjs`, `sdk-tools.d.ts`).
- OS: Linux 6.18.37 (NixOS). Hook runtime: bash 5.3, jq 1.8.1 (absolute Nix store path), flock. Lab MCP server: bun 1.3.13.
- Provider / auth: Anthropic first-party, claude.ai login (`apiKeySource: none`, `api-request-route.credential: login`). Models: `claude-haiku-5-5` (alias `haiku`) for all runs except CL-E19 and part of CL-E27 (`claude-sonnet-5-5`). Default effort `medium` reported in payloads.
- SCE: `/etc/profiles/per-user/<USER>/bin/sce` `0.4.0-pre-alpha-v18`, `XDG_STATE_HOME=<SCRATCH>/state`; lab `.sce/config.json` with `auth.mode: disabled`, `agent_trace.auto_sync: false` and one custom bash policy (`argv_prefix ["touch","DENIED.txt"]`). Installed with `sce setup --claude --hooks --non-interactive` (37 files under `.claude/`, git hooks pre-commit / commit-msg / post-commit).
- Labs: `labA` (capture hooks only, all 34 hookable events + bogus `FutureUnknownEventXyz`; `permissions.deny Bash(touch DENIED*)`), `labB` (SCE integration; capture hooks added as an overlay with `--settings <file>`). Both made with `tooling/make-lab-repo.sh`.

## Isolation actually used

- No `CLAUDE_CONFIG_DIR` and no credential copy: runs used the real `~/.claude` config dir with `--setting-sources project,local`, so the user's global hooks, enabled plugins and user settings did not load. Credential copy-back: not applicable (no copy made).
- MCP: `--mcp-config <scratch>/mcp-config-labX.json --strict-mcp-config`.
- Headless permission allow-lists came from `--allowedTools` because `-p` ignores project `permissions.allow` in an untrusted folder (stderr: "Ignoring 11 permissions.allow entries … this workspace has not been trusted"); project `permissions.deny` and project hooks were honored without trust.
- Interactive runs (CL-E27): `tmux` 3.6a from Nix, `--debug-file`. The workspace trust dialog was accepted for `labA` only.

## Global state touched

- `~/.claude/projects/<LAB_ENC>` for labA and labB: session transcripts, `subagents/`, `memory/` — deleted after fixtures were written.
- `~/.claude/file-history/<E27 session id>` and `<CLAUDE_TMP>/<LAB_ENC>/…/tasks` output dirs — deleted.
- `~/.claude.json`: one `projects["<scratch>/labA"]` entry (trust accepted, last-session metrics) added by the interactive run; left in place (not hand-edited), plus rotating `~/.claude/backups/.claude.json.backup.*` written by Claude Code itself.
- `~/.claude/settings.json`: interactive `/model sonnet` and `/model haiku` overwrote the user's `"model": "opus"` even though user settings were not a loaded source ("saved as your default for new sessions"); restored to `"opus"` immediately (the restore produced the `ConfigChange` record in CL-E27).
- The SIGKILL run (CL-E22) orphaned one lab MCP server process; it was killed.

## E31–E36 round (2026-12-15)

- Same Claude Code 2.1.346 and isolation pattern (`--setting-sources project,local`, empty strict MCP config, `--allowedTools`), driven by `tooling/claude-stream-driver.mjs`. SCE `0.4.0-pre-alpha-v19` (installed binary) only in the `labS` runs, with `XDG_STATE_HOME=<scratch>` and lab `.sce/config.json` `auth.mode: disabled`, `agent_trace.auto_sync: false`.
- Global state touched: `~/.claude/projects/<LAB_ENC>` for `lab` and `labS` (transcripts, `subagents/`), empty `~/.claude/file-history/<session>` directories, and `<CLAUDE_TMP>/<LAB_ENC>` task output: all deleted after the fixtures were cut. No `~/.claude.json` project entry was added; settings were not changed.
- About 13 headless sessions on `claude-haiku-5-5`.
