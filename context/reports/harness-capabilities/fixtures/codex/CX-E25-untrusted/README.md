# CX-E25-untrusted: untrusted hooks in headless exec

- Harness: `codex-cli 0.177.4`, model `gpt-6-luna` low.
- Experiment: E25 supplement. Lab `.codex/hooks.json` registers the capture hook for all 14 events. There is no `[hooks.state]` trust entry and no `--dangerously-bypass-hook-trust`.
- Execution mode: `codex exec --json` (first smoke run).
- Capture: exec JSON stdout. The capture hook log is checked for existence.
- Prompt / action: "Reply with the single word: pong".
- Expected side effect: none.
- Observed:
  - The turn completed normally.
  - No hook ran: the capture log was never created.
  - Exec JSON carries no warning about untrusted hooks. The only hook-related items are the `SessionEnd` and `Interrupt` timeout-clamp notices.
- Missing: any signal that hooks were skipped.
- Sanitization: `tooling/sanitize.sh`, and the scratch path is replaced with `<SCRATCH>`.
