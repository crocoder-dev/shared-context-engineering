# Plan: sce-209-claude-turn-request-attribution

## Change summary

SCE-209 is PR 4/9 of the Harness Parity module. The GitHub PR title is "Implement Claude turn and request attribution". Branch: `feat/sce-209-claude-turn-request-attribution`. The PR is stacked on PR #386 (SCE-206, branch `fix/sce-206-claude-usage-capture`, head `01369417`), because SCE-206 has not merged and its fork-copy origin and `model_call` reader are prerequisites. The user approved stacking. The PR targets `fix/sce-206-claude-usage-capture` and is retargeted to `main` after #386 merges. SCE-208 (PR 3) is on `main`.

The design rests on CL-E31, CL-E35, and CL-E36 for Claude Code 2.1.346 (`context/reports/harness-capabilities/execution-contract-validation.md` at `29a478a3`). Those findings are version-bound evidence.

This plan makes Claude a second producer of the SCE-208 execution observations. It adds no table, migration, sync path, or Claude-specific pipeline:

- `TurnKey::Claude { prompt_id }` and `RequestKey::Claude { source, native_id }` join the existing `Codex` variants.
- `sce hooks claude-observation` writes `turn_started` on `UserPromptSubmit`, `turn_ended{completed}` on `Stop`, and `turn_ended{interrupted}` on `Interrupt`, keyed by the hook `prompt_id`. `Interrupt` is newly registered for `claude-observation` (CL-E31 runs C and H delivered it with `prompt_id`).
- On the existing usage-capture events, the transcript reader also resolves each native assistant record's turn structurally. It walks `parentUuid` to the nearest `user` record with `turnPromptId`, or uses the sidechain root `promptId`, with a bounded walk and explicit missing-parent and cycle results. The hook writes one `request_ended` per distinct native usage snapshot and a `request_turn_linked` for each resolved request.
- The SCE-206 `model_call` reader produces `request_ended` facts for compaction calls, keyed by the native `requestId`, with no link.

## Proposed contract additions

- `TurnKey::Claude { prompt_id }`. The hook `prompt_id` equals transcript `turnPromptId` (CL-E31). It is a UUID that is global across sessions, so the key holds no session.
- `RequestKey::Claude { source: ClaudeRequestSource, native_id }`, with `ClaudeRequestSource` = `api_message` | `model_call`:
  - `api_message`: `native_id` is `message.id` (`msg_…`). Parallel-block records share it.
  - `model_call`: `native_id` is `came.requestId` (`req_…`). It has no `msg_` id, and SCE never generates one.
  - A single `Claude` variant keeps the `harness` tag equal to the row harness (`claude`).
- `request_ended` gains three optional fields, omitted when absent, so Codex payloads and their `exec-` IDs are byte-identical:
  - `api_request_id`: the assistant record's `requestRef`, which is the Claude `api-request.id` (the logical request in the research identity matrix).
  - `provider_request_id`: the assistant record's `requestId` (`req_…`). For `model_call` it is absent because the key already holds `came.requestId`.
  - `started_at_ms`: the native `api-request.timestamp`, reached through the record's `requestRef`. It is absent when not linked. Transcript write time stays in the legacy `claude_model_invocation_time` row, which is separate provenance.
- Claude `request_ended`:
  - `kind`: `assistant_message` (SCE label: Claude has no native kind for ordinary messages), or the native `model_call` `source` string (`compact`). When `source` is absent, `kind` is `model_call`.
  - `usage`: `final` when `stop_reason` is present, otherwise `provisional`. A `model_call` with `isAborted: true` is `provisional`.
  - `outcome`: `completed` with `stop_reason`; `cancelled` when `isAborted: true`; `unknown` otherwise.
  - Counters: `input_tokens`, `output_tokens`, `cache_read_input_tokens` → `cache_read_tokens`, and `cache_creation_input_tokens` → `cache_write_tokens`. `reasoning_tokens` and `total_tokens` stay absent because Claude does not report them in this form. The raw 5m/1h split and `iterations` stay in the legacy `claude_model_usage` row.
  - `response_id`: absent. For `api_message` the key already holds `message.id`.
- Fork copies (`requestSessionId != sessionId`) produce no request or link fact.

### Legacy and new overlap for SCE-213

Both `claude_model_usage` and `request_ended{RequestKey::Claude{source: api_message}}` describe one API message. The join key is `message_id` = `native_id`. Usage is counted once per message: `request_ended` carries the state and normalized counters, and the legacy row carries the raw TTL and iteration detail. Compaction has no legacy row. This mapping is recorded in `context/sce/agent-trace-execution-observations.md`.

## Acceptance criteria

- [ ] AC1: CL-E31 attribution holds on fixtures rebuilt from the sanitized transcripts:
  - sequential and identical-text prompts each link to their own `turnPromptId`;
  - parallel blocks of one message yield one request and one link;
  - fork copies yield no request or link fact;
  - a background subagent's messages link to the originating prompt through the sidechain root `promptId`;
  - a compact boundary, a missing parent, a cycle, or an over-bound walk stays unattributed.

  Every prefix ending at a prompt record gives the same links as the full file.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_request_attribution`
- [ ] AC2: Replay is idempotent. Capturing the same transcript twice, or on several hooks, adds no execution row. A repeated `UserPromptSubmit` with the same `prompt_id` stores one `turn_started`. A provisional snapshot and its final snapshot remain two `request_ended` facts with one key. A turn without a delivered `Stop` has no `turn_ended`.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution`
- [ ] AC3: The CL-E36 compaction call becomes one `request_ended` with `source: model_call`, `native_id` `req_…`, `kind: compact`, final usage, the `sent` model, and no link. CL-E36 fork capture stores no request fact for the copied interrupted message.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_execution`
- [ ] AC4: Codex execution rows, IDs, and the `codex.jsonl` export are unchanged. Claude legacy usage and invocation-time capture are unchanged. `claude.jsonl` equals the export reader output for Claude execution rows.
  - Validate: `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml execution_observation`; `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml claude_model_usage`
- [ ] AC5: One bounded real headless multi-prompt Claude run (≤120 s, scratch config, sync disabled, freshly built SCE) gives request counts and links that match the transcript. A missing link or terminal event stays absent. Versions are recorded.
  - Validate: manual run recorded in the T05 result.

### Full validation

- `nix develop -c ./scripts/run-cli-cargo.sh fmt --manifest-path cli/Cargo.toml -- --check`
- `nix develop -c ./scripts/run-cli-cargo.sh clippy --manifest-path cli/Cargo.toml --all-targets -- -D warnings`
- `nix develop -c ./scripts/run-cli-cargo.sh test --manifest-path cli/Cargo.toml`
- `nix run .#pkl-check-generated`
- `nix flake check`

### Context sync

- `context/sce/agent-trace-execution-observations.md`: Claude keys, the two optional `request_ended` fields, the Claude mapping, the overlap mapping for SCE-213, and Claude as a producer.
- `context/sce/agent-trace-hooks-command-routing.md`: Claude turn and request capture; the `model_call` reader now has a caller.
- `cli/src/services/agent_trace_export/fixtures/execution_observations/README.md`: the Claude rows.

## Task context synchronization lifecycle

- **Task context synchronization:** every task carries `pending | synced | blocked`. A completed task must be `synced` before another task can start or the plan can finish.
- For `blocked`, record **Blocker**, **Required action**, and **Retry condition** beside the status.

## Constraints and non-goals

- **In scope:** `agent_trace_db/mod.rs` and `remote_observation.rs` (keys and two optional fields); `hooks/claude_transcript.rs` (attribution and timing); `hooks/claude_observation.rs` (producer); fixtures and tests; the export fixture `execution_observations/claude.jsonl`.
- **Out of scope:**
  - migration of the Claude legacy lifecycle variants to the shared lifecycle variants (SCE-215 coordination; this avoids duplicate lifecycle facts);
  - a `StopFailure` outcome (no payload evidence, and `TurnOutcome` has no `failed`), so a failed turn has no `turn_ended`;
  - `task_notification` classification (the contract has no field; `turnOrigin` evidence exists only in the transcript);
  - `InputObserved` (repeated inputs stay visible as legacy `claude_user_prompt_submit` rows);
  - Control Plane ingestion (SCE-212), accounting (SCE-213), and display (SCE-214);
  - historical repair and cleanup of old rows.
- **Constraints:**
  - no new table, migration, or sync path;
  - no timestamp or text matching;
  - never invent identities, usage, or outcomes;
  - no change to legacy Claude usage serialization or pricing;
  - the release must not ship before SCE-212 is deployed.

## Assumptions

- A `user` record with `turnPromptId` is a prompt record. The rule follows `tooling/claude-request-attribution.py` (rule T, then the sidechain root rule).
- When records of one message resolve to different turns, each distinct link is written and the consumer sees the ambiguity. When any record of the message is unresolved, no link is written.
- The parent walk is bounded at 10 000 steps. Beyond that bound, the request stays unattributed.
- A transcript record over the 1 MiB record cap is skipped by the reader, so a chain through it ends in a missing parent and stays unattributed.
- The sanitized research transcripts dropped the records between each kept chain record and the next assistant record. The rebuilt 2.1.346 fixtures insert one `attachment` bridge per missing `parentUuid`, marked `"sceFixtureBridge": true`, linked to the nearest preceding kept record of the same file. Expected attributions come from `CL-E31/correlation-matrix.json`, which the research computed on the raw transcripts.
- An older Claude Code that does not know `Interrupt` shows a startup warning in the interactive TUI (2.1.337 behavior for unknown events); the event is present in 2.1.346 and 2.1.351.
- Automatic compaction and Claude retries are unverified. A `model_call` with a source other than `compact` is stored with its native source and no further claim.

## Task stack

- [x] T01: `Add Claude turn and request keys to the execution contract` (status:done; context:synced)
  - Scope: `TurnKey::Claude`, `RequestKey::Claude`, `ClaudeRequestSource`, optional `api_request_id`, `provider_request_id`, and `started_at_ms` on `request_ended`, insert validation, and remote projection (ID bound; `started_at_ms` safe integer). Tests show that Codex payload hashes are unchanged.
  - Verify: `… test … agent_observation`; `… test … remote_observation`; `… test … execution_observation`
- [ ] T02: `Resolve request-to-turn links and native timing in the transcript reader` (status:todo)
  - Scope: extend `read_usage_from` with a uuid index, per-record typed turn resolution, and the `requestRef` → `api-request.timestamp` lookup; CL-E31 transcript fixtures; prefix-rescan tests.
  - Verify: `… test … claude_request_attribution`; `… test … claude_transcript`
- [ ] T03: `Write Claude turn, request, and link observations from hooks` (status:todo)
  - Scope: turn facts on `UserPromptSubmit`, `Stop`, and `Interrupt` (with the `Interrupt` registration in `config/pkl/renderers/claude-content.pkl`); request and link facts on the existing usage captures; `model_call` facts on `PostCompact`, the main-transcript captures, and the `SessionEnd` sweep; remove the SCE-206 `expect(dead_code)` attributes; DB-backed tests.
  - Verify: `… test … claude_execution`; `… test … claude_observation`
- [ ] T04: `Publish Claude execution export fixtures and sync context` (status:todo)
  - Scope: `execution_observations/claude.jsonl`, the README, the export test, and the context files listed above.
  - Verify: `… test … execution_observation`
- [ ] T05: `Bounded real headless multi-prompt Claude run` (status:todo)
  - Scope: one scratch run of ≤120 s, with versions and counts recorded here. No raw transcripts are committed.
- [ ] T06: `Final validation` (status:todo)
  - Scope: the full validation list and a review of the complete diff.

## Open questions

None blocking.
