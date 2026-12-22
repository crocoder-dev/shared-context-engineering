# Pi mutation-scope health classification

`cli/src/services/hooks/pi_mutation_scope/health.rs` maps the adapter's
persisted `<git-dir>/sce/pi-mutation-scope-state.json` (see
[pi-mutation-scope-integration.md](pi-mutation-scope-integration.md#durable-state))
onto the shared, doctor-facing `healthy | recovering | blocked | invalid`
vocabulary. The classifier is pure and read-only: it never writes state, and
`doctor` wiring is a separate task.

Every mapping below was proven by driving the adapter's real dispatch and
recovery functions (`admit_or_recover`, `resolve_recovery`,
`normalize_recovery_after_boundary_lock_acquired`), never inferred from
`RecoveryState`/`AttemptPhase` variant names.

## The mapping

| Persisted shape | Status | Why |
| --- | --- | --- |
| No state file | `healthy` | No adapter attempt has ever run; absence is not a problem. |
| `Clear`, any `PendingStart`/`Executed` attempts, no `PendingAbandon` | `healthy` | See [Why a sibling's `PendingStart`/`Executed` never makes this `blocked`](#why-a-siblings-pendingstartexecuted-never-makes-this-blocked). |
| `Clear`, any `PendingAbandon` attempt | `invalid` | Structurally impossible through production behavior: a `PendingAbandon` attempt is only ever created by `begin_terminal_cleanup`, which arms `RecoveryState::Flushing` in the same write, and is only ever removed by `resolve_recovery`'s loop, which runs before `complete_recovery_flush` can transition recovery back to `Clear`. A hand-seeded or corrupted file matching this shape is reported `invalid`. |
| `Pending { generation }`, any attempt composition | `recovering` | A recovery-capable fresh tracked `tool_call` — one whose `(session_id, tool_call_id)` key is not already represented by a nonterminal attempt — claims the flush (`AdmitDecision::FlushClaimed`) and retries every currently outstanding `PendingAbandon` attempt through `resolve_recovery`, regardless of which session performs it and regardless of any co-existing `PendingStart`/`Executed` attempt. A duplicate `tool_call` for an already-tracked `PendingStart`/`Executed` key is instead reused idempotently by `admit_tracked_attempt` *before* `RecoveryState` is ever inspected, so not every individual `tool_call` necessarily advances recovery — but an ordinary future fresh `tool_call` has a proven automatic path, which is why this is `recovering` rather than `blocked`. |
| `Flushing { generation }`, any attempt composition | `recovering` | An orphaned `Flushing` (its owning process crashed between `begin_terminal_cleanup` and `resolve_recovery`) is reclaimed to `Pending` by `normalize_recovery_after_boundary_lock_acquired`, which runs at the very start of every tracked adapter boundary — `tool_call`, `tool_execution_end`, and `ToolExecutionAbandon` alike — before anything else. From `Pending`, a subsequent recovery-capable fresh `tool_call` claims and retries it as above; a duplicate `tool_call` for an already-tracked nonterminal key is not guaranteed to be the one that does so. |
| Read/parse error (missing file aside) | `invalid` | Malformed JSON, unsupported version, or a read failure; the error is surfaced in the health record's detail. |

Unlike Codex and OpenCode, Pi's investigation found **no persisted shape
reachable through ordinary production dispatch that classifies `blocked`**.
The reasons are specific to Pi's design and are explained below.

## Why a sibling's `PendingStart`/`Executed` never makes this `blocked`

OpenCode's `admit_tracked_attempt` denies a brand-new admission
(`UncertainAttemptBlocked`) whenever *any* tracked attempt anywhere in state
is `PendingStart`, because OpenCode's `PendingStart` is a narrow
crash-recovery window — see
[opencode-mutation-scope-health.md](opencode-mutation-scope-health.md). Pi's
`PendingStart` is architecturally different
([pi-mutation-scope-integration.md](pi-mutation-scope-integration.md#why-pendingstart-never-blocks-a-sibling-admission)):
it is the adapter's normal, possibly long-lived resting state for a tool
call's entire execution window, so Pi's `admit_tracked_attempt` never
inspects a sibling attempt's `PendingStart`/`Executed` phase when deciding
whether to admit a different key. Pi's only same-state admission gate is a
`PendingAbandon` attempt (`UncertainAttemptBlocked`), and that combination is
itself proven unreachable under `RecoveryState::Clear` (see the mapping
table above), so in practice `UncertainAttemptBlocked` never fires against
production-reachable state.

An attempt whose recorded owner process is dead is `healthy` for the same reason:
it blocks no admission, and the adapter does not retire it, because its command
may have outlived Pi. The scope it leaves active is reported separately as a
[stale mutation scope](mutation-scope-orphans.md).

## Why `Pending`/`Flushing` are always `recovering`, unrelated attempts included

Unlike Codex, where only a same-`(session_id, turn_id)`-lane successor can
retry a stuck predecessor's abandonment before reaching the global recovery
gate, Pi's `admit_tracked_attempt` lets *any* caller whose key is not already
represented by a nonterminal attempt claim a `Pending` generation's flush,
and `resolve_recovery` retries *every* currently outstanding `PendingAbandon`
attempt in one pass regardless of which session or call originally doomed
it. Every reachable
`Pending`/`Flushing` shape has a proven any-caller resolution path — it is
just not guaranteed to be the very next `tool_call` received, since a
duplicate `tool_call` for an already-tracked `PendingStart`/`Executed` key is
reused idempotently before the recovery-state gate is ever reached (proven
by
`pending_recovery_reuses_a_duplicate_start_for_an_existing_nonterminal_key_without_advancing_recovery_then_a_fresh_start_recovers`
in `health.rs`'s own test module). An unrelated
`PendingStart`/`Executed` attempt sitting alongside such a recovery does not
change this: `resolve_recovery` never inspects it, and (per the section
above) it was never a source of denial for other calls in the first place.

Proven in `health.rs`'s own test module:
`pending_recovery_from_a_failed_terminal_abandon_is_recovering_and_self_heals_on_the_next_start`
(a terminal-abandon seam failure leaves `Pending`, repeated unrelated
`tool_call`s are denied without changing the classification, then a working
seam self-heals) and
`orphaned_flushing_is_recovering_and_reclaimed_by_the_next_boundary` (a
simulated crash between `begin_terminal_cleanup` and `resolve_recovery`
leaves a literal orphaned `Flushing`, reclaimed and resolved by the next
tracked `tool_call`).
