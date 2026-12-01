# Agent Trace commit-msg co-author policy

## Status
- Plan: `commit-msg-coauthor-gated-by-ai-trace`
- Task: `T07`
- Implementation state: done
- Runtime hook wiring: `agent-trace-local-hooks-production-mvp` `T04` (done)

## Canonical contract
- Policy entrypoint: `cli/src/services/hooks/commit_hooks.rs` -> `apply_commit_msg_coauthor_policy(runtime, author_email, ai_contribution_present, commit_message)`.
- Runtime entrypoint: `cli/src/services/hooks/commit_hooks.rs` -> `run_commit_msg_subcommand_in_repo`.
- Canonical trailer string: `Co-authored-by: SCE <sce@crocoder.dev>`. `cli/src/services/hooks/mod.rs` defines `CANONICAL_SCE_COAUTHOR_TRAILER` and `SCE_IDENTITY_EMAIL` from one email literal, so the trailer identity and the exempt author cannot diverge.
- Runtime gating conditions (all must pass for trailer insertion):
  - `attribution_hooks_enabled = true` (opt-out default; resolved from `SCE_ATTRIBUTION_HOOKS_DISABLED` env over `policies.attribution_hooks.enabled` config, default `true`)
  - `sce_disabled = false` (resolved from `SCE_DISABLED` truthy evaluation)
  - The commit author is not the SCE identity (author exemption)
  - `ai_contribution_present = true` (resolved from staged-diff AI-overlap preflight)
- Runtime gate source mapping:
  - `attribution_hooks_enabled` resolves from opt-out env `SCE_ATTRIBUTION_HOOKS_DISABLED` over config key `policies.attribution_hooks.enabled`, default `true`; the env value is inverted on read, so truthy disables attribution.
  - `sce_disabled` resolves from `SCE_DISABLED` truthy evaluation.
  - The author exemption resolves the commit author email with `resolve_commit_author_email` (`cli/src/services/hooks/runtime.rs`), which runs `git var GIT_AUTHOR_IDENT` from the repository root. `git commit` exports `--author` through `GIT_AUTHOR_*` before it runs hooks, so `--author`, `GIT_AUTHOR_EMAIL`, and `user.email` are honored with Git's precedence. The author is exempt when the email equals `sce@crocoder.dev` after trimming and ASCII case-folding. The author name and the committer are ignored.
  - `ai_contribution_present` resolves from `staged_diff_has_ai_overlap(repository_root, logger)`, which returns `StagedDiffAiOverlapResult::Overlap` when the staged diff overlaps with at least one recent AI/editor diff trace, `NoOverlap` when no overlap is found, or `Error` when any preflight error occurs. Both `NoOverlap` and `Error` map to `ai_contribution_present = false`.
- When all gate conditions pass, output commit message MUST contain exactly one canonical SCE trailer.
- When any gate condition fails, commit message is returned unchanged.

## Behavior details
- Hook runtime reads commit message file content as UTF-8 and returns deterministic actionable errors for missing/non-file/non-UTF-8 paths.
- Canonical trailer dedupe removes duplicate canonical lines before final insertion.
- Trailer insertion is idempotent: applying the policy repeatedly yields the same message.
- Existing trailing newline is preserved when present.
- Commit-msg runtime writes the file only when policy gates pass and transformed content differs from original content.
- Human author/committer identity is not rewritten; only commit message trailer content is affected.
- The preflight is invoked only when the policy gate passes (`attribution_hooks_enabled && !sce_disabled`) and the author is not the SCE identity; otherwise no DB read or staged-diff capture occurs.
- Author resolution runs only when the policy gate passes. A resolution failure (`CommitAuthorResolutionError`: `GitUnavailable`, `GitFailed`, or `MalformedIdent`) is logged at debug level via `sce.hooks.commit_msg.author_unresolved` and keeps the policy for a non-exempt author.
- For the SCE author, the message is returned unchanged, including any canonical trailer it already contains.
- Errors during the preflight (DB open failure, schema not ready, query error, staged diff read failure, malformed/no rows, zero overlap) are collapsed to `ai_contribution_present = false` and the trailer is never appended. Errors are logged via `sce.hooks.commit_msg.ai_overlap_error` for diagnostics but never escalate to applying the trailer.

## Staged AI-overlap evidence gate

- `cli/src/services/agent_trace.rs` owns the pure direct-evidence predicate `has_direct_evidence`, which reports whether at least one staged touched line has accepted direct evidence: repository file identity anchored at the repository root, an exact `(kind, line_number, content)` match, and a single claiming session. Historical `(kind, content)`-only similarity, suffix-only path similarity, Claude structured relative paths without a recorded absolute `cwd`, and lines claimed by conflicting sessions are not evidence.
- `cli/src/services/hooks/commit_hooks.rs` owns the staged-diff AI-overlap evidence gate, which is wired into `run_commit_msg_subcommand_in_repo`:
  - `StagedDiffAiOverlapResult` enum (`Overlap`/`NoOverlap`/`Error`) is the three-valued result from the injectable `_with` variant, enabling testable branch coverage and caller-side error logging.
  - `staged_diff_has_ai_overlap_with` is the injectable variant that accepts staged-patch, `HEAD` commit time, clock, and recent-trace dependencies and returns `StagedDiffAiOverlapResult`; `hooks/commit_hooks/attribution_tests.rs` covers stale, historical-only, fresh exact, conflicting-session, and repository-file-identity rows.
  - `staged_patch_ai_overlap` combines both evidence sources for one captured staged patch: direct evidence through `_with` first, then AI-exclusive mutation lineage when direct evidence reports `NoOverlap`.
  - `staged_diff_has_ai_overlap` is the live wrapper that opens Agent Trace DB through the no-migration hook path, captures the staged patch once, delegates to `staged_patch_ai_overlap`, and logs `sce.hooks.commit_msg.ai_overlap_error` on `Error` results.
- Live helper path:
  - opens Agent Trace DB through `RepositoryAgentTraceDb::open_for_hooks_without_migrations_at()` and `ensure_schema_ready_for_hooks()`;
  - captures the staged patch with `git diff --cached --patch --no-ext-diff`;
  - queries diff traces recorded after the current `HEAD` commit's committer-time second, bounded by 7 days (`direct_evidence_cutoff_ms`; with no `HEAD`, just the 7-day bound), so rows describing already-committed work are ignored;
  - reports `Overlap` when a fresh row supplies accepted direct evidence for a staged touched line through `agent_trace::has_direct_evidence`;
  - otherwise reports `Overlap` when `mutation_trace::runtime::resolve_staged_mutation_attribution` resolves at least one staged touched line to AI-exclusive mutation lineage. Mutation lineage is the only evidence for agent edits made through shell commands, such as `python3` or `perl` rewrites in a Claude `Bash` call, because those edits emit mutation events but no `diff_traces` rows. The resolver replays the same bounded mutation window as post-commit. It uses the staged tree as the commit tree and the `HEAD` tree as the parent.
- Staged tree capture: `GitSnapshotService::staged_trees` copies the active index into `<git-dir>/sce/tmp` and runs `git write-tree` on the copy. It finds the active index with `git rev-parse --git-path index`, which honors the `GIT_INDEX_FILE` that `git commit` exports to hooks. `git write-tree` refreshes the cache-tree of the index it reads, so the hook never runs it on the index that `git commit` holds locked.
- Patch text decoding: git classifies some binary blobs as text and emits their raw bytes, for example raw protobuf fixtures without NUL bytes. The staged diff, the post-commit patch, and mutation replay diffs (`GitSnapshotService::diff_trees`) are therefore decoded lossily. A blob that is not valid UTF-8 no longer fails the whole preflight or the whole post-commit trace.
- No-evidence/error posture: DB open/readiness failure, staged-diff capture/parse failure, clock/query failure, empty staged diff, no recent rows, malformed-only rows, or zero overlap from both evidence sources all return `StagedDiffAiOverlapResult::Error` or `NoOverlap`, both mapping to `ai_contribution_present = false`. Mutation-lineage resolution failures degrade to no lineage evidence. There is no fail-open mode.

## Verification evidence
- `nix flake check`

## Setup configuration

Interactive setup can persist the attribution gate at `policies.attribution_hooks.enabled` through the existing repo-local JSON merge. The confirmation defaults to enabled and is independent from `agent_trace.auto_sync`; non-interactive setup preserves an existing value or omission, while a newly created config explicitly stores `enabled: true`. Runtime precedence and trailer semantics remain unchanged: `SCE_ATTRIBUTION_HOOKS_DISABLED` overrides config, `SCE_DISABLED` still disables the hook, and staged-diff AI-overlap evidence is still required.
