# Pi experiment environment

| Item | Value |
|---|---|
| Date | 2026-12-13 |
| SCE checkout | branch `research/harness-capability-parity`, commit `49ca7816` |
| Harness | `@earendil-works/pi-coding-agent` **1.10.0** (`pi --version`), package CHANGELOG top entry `[1.10.0] - 2026-12-11` |
| Executable | `<HOME>/.bun/bin/pi` → `<HOME>/.bun/install/global/node_modules/@earendil-works/pi-coding-agent/dist/bundle/cli.js` (`#!/usr/bin/env node`) |
| Runtime | Node.js 24.16.0 (nixpkgs); Linux 6.18.37 x86_64 (NixOS) |
| SCE CLI | `/etc/profiles/per-user/<USER>/bin/sce`, `0.4.0-pre-alpha-v18` |
| SCE pin for Pi | `config/lib/package.json` pins `@earendil-works/pi-coding-agent` `0.80.6` (drift: installed 1.10.0) |
| Provider / model | `openai-codex` (ChatGPT subscription OAuth), `gpt-5.6-luna`, thinking `low`; `gpt-5.6-terra` for the model-switch probes |
| Lab MCP server | `tooling/lab-mcp-server.ts` under nixpkgs bun 1.3.13, declared in project `.pi/mcp.json` with `exposure: direct` |
| Modes used | `--mode json` (headless one-shot), `--mode rpc` (via `tooling/pi-rpc-driver.mjs`), interactive TUI under tmux 3.6a |

## Isolation

- `PI_CODING_AGENT_DIR=<SCRATCH>/agent` (documented in `docs/environment-variables.md`; replaces the
  earlier fake-`HOME` method). The scratch agent dir contained a minimal `settings.json`
  (`defaultProvider openai-codex`, `defaultModel gpt-5.6-luna`, `defaultThinkingLevel low`),
  a lab agent definition `agents/labscout.md`, and copies of `auth.json` and `models-store.json`.
  This excludes the user's global `settings.json` packages (`npm:pi-opencode-bridge`) and
  `~/.pi/agent/extensions/*`, plus the user's `trust.json`.
- `PI_OFFLINE=1` (no pi.dev version / catalog requests).
- `XDG_STATE_HOME=<SCRATCH>/state` for every Pi and `sce` process.
- Project trust was granted per process with `--approve` (no `trust.json` written). One run
  (`PI-E30/events-untrusted-headless.jsonl`) deliberately omitted it.
- stdin redirected from `/dev/null`: Pi reads piped stdin until EOF before starting.
- Labs created with `tooling/make-lab-repo.sh` (`lab`, `lab30` with `sce setup --pi --non-interactive
  --hooks`, copies `labc`/`labd`/`labi` with project `.pi/settings.json` compaction overrides).
  Lab `.sce/config.json`: `auth.mode disabled`, `agent_trace.auto_sync false`, plus a custom
  bash policy `lab-deny-touch`.

## Credentials

- sha256 of `~/.pi/agent/auth.json` and `models-store.json` recorded before copying.
- After all runs the scratch copies had identical hashes (no token rotation), so **no copy-back
  was needed**; the scratch copies were deleted.

## Global state touched

- `~/.pi/agent/` unchanged (session directory count 265 before and after; no new files).
- One `git commit` in `lab30` was made from a shell without `XDG_STATE_HOME`, so the SCE git
  hooks created an empty directory `~/.local/state/sce/repos/74d88334…/` (0-byte DB files).
  It was removed immediately.
- No harness session artifacts were written outside `<SCRATCH>`.

## Sessions

About 45 model-backed sessions in total (headless json, RPC, and two interactive TUI sessions).

## E32/E35/E36 round (2026-12-15)

- Pi `1.10.0` with `PI_CODING_AGENT_DIR=<scratch>/agent` holding copies of `auth.json` and `models-store.json`; both originals and copies matched the hashes recorded before the runs, nothing was copied back, and the copies were deleted.
- About 10 RPC/JSON processes on `openai-codex/gpt-5.6-luna`. No global state outside `<scratch>` was written.
