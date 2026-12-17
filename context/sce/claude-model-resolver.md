# Claude Model Resolver

`cli/src/services/hooks/claude_model_resolver.rs` is the one module that resolves
the model of a Claude hook event. Decision:
[`2026-11-23-claude-subagent-attribution`](../decisions/2026-11-23-claude-subagent-attribution.md).

## Evidence

The resolver takes one concrete `ClaudeModelEvidence` struct:

- `session_id`: the canonical `cc_<session_id>`.
- `agent_id`: present only for a subagent event.
- `tool_use_id`, `transcript_path`, and `direct_model_id`: copied from the event.

The module adds no trait, provider interface, or injection seam.

## Entry points

- `resolve_claude_model(db, evidence)` runs the full chain.
- `resolve_claude_model_from_exact_evidence(evidence)` runs only the direct
  model step and the exact-record step. It has no database access.

Each model source is normalized once with the `claude/` prefix.

```mermaid
flowchart TD
    A[direct event model] -->|missing| B[exact tool_use_id record in the event's transcript]
    B -->|missing| C{agent_id present?}
    C -->|yes: subagent| N[NULL]
    C -->|no: main agent| D["(cc_session, '') claude_model_state row"]
    D -->|missing| E[bridge-session chain, seeds a bridge_inherited row]
    E -->|missing| N
```

## Main-agent precedence

An event without `agent_id` resolves in this order:

1. The direct event model.
2. The exact `tool_use_id` record in the main transcript.
3. The exact `(cc_<session_id>, "")` `claude_model_state` row.
4. The bridge-session chain. On a hit, the resolver writes one
   `claude_model_state` row for the session with `source="bridge_inherited"`.
   This is the only write the resolver makes.
5. `NULL`.

## Subagent precedence

An event with `agent_id` resolves in this order:

1. The direct event model.
2. The exact `tool_use_id` record in the subagent transcript.
3. `NULL`.

A subagent event never reads `claude_model_state`, never uses the bridge-session
chain, and writes no state row. A record that does not name the event's
`tool_use_id` never attributes the event. After a model switch, each event
resolves to the model on its own tool-call record. An event whose record is not
yet written resolves to `NULL`.

## Subagent transcript path

`claude_subagent_transcript_path` is the one function that derives the subagent
transcript path:
`<dirname(transcript_path)>/<session_id>/subagents/agent-<agent_id>.jsonl`.
When the event `transcript_path` already names a file under
`<session_id>/subagents/`, the function returns the sibling
`agent-<agent_id>.jsonl` in that directory; this is the event path itself when
it names the matching subagent. A `subagents/` path under a different session
directory yields no path. The function returns no path when the session ID (without `cc_`)
or the `agent_id` contains a character outside `[A-Za-z0-9_-]`.
It derives the directory through `claude_subagents_dir`, which the
`claude-observation` `SessionEnd` usage sweep also uses to list
`agent-*.jsonl` transcripts.

## Transcript bounds

`claude_transcript::find_claude_transcript_tool_use_model` reads the transcript.
Its generic core `find_tool_use_model_in<R: Read + Seek>` serves fixture tests.

- It scans at most the last 4 MiB (`CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES`). The
  scan starts at the first complete record inside that window.
- It skips a record longer than 1 MiB (`CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES`)
  without buffering it, and continues with the next record.
- It skips a record that is not valid UTF-8 JSON and continues.
- It returns the model of the first assistant record whose content has a
  `tool_use` block with the event's `tool_use_id`.
- It reports an open, seek, or read failure as `ClaudeTranscriptReadError`. The
  resolver maps every reader error to `NULL`.

A lookup reads no more than the window plus one capped record. An exact record
more than 4 MiB from the end, or longer than 1 MiB, resolves to `NULL` at the
transcript step. A main-agent event then continues to the state and bridge
steps.

## Transcript usage reader

`claude_transcript::read_claude_transcript_usage(path, kind)` reads Claude
usage snapshots and invocation times in one pass and returns
`ClaudeTranscriptUsage { snapshots, invocation_times }`. It is separate from
the model-resolution reader and does not change that reader's 4 MiB window.
Its generic core `read_usage_from<R: Read>` serves fixture tests.

- It streams the whole transcript one record at a time through the same 1 MiB
  record cap. Memory is bounded by one capped record plus one entry per
  distinct snapshot.
- It skips an oversized record, a malformed record, and an unterminated last
  line. A record that Claude has not finished flushing yields no snapshot until
  its newline is written.
- It reads only `type: "assistant"` records with a non-empty `message.id` and a
  `message.usage` object. It skips `<synthetic>` records.
- It returns one `ClaudeModelUsageSnapshot` per distinct payload, in first-seen
  order. Streamed records of one invocation with identical usage collapse to
  one snapshot. An in-progress record (`stop_reason: null`) and the final record
  yield two snapshots.
- It copies the top-level counters and every `usage.iterations` entry as
  recorded. It never sums them. A missing or non-integer counter stays absent.
  `model_id` is `message.model` normalized with the `claude/` prefix.
- The caller states the `ClaudeTranscriptKind`. `Main` yields
  `agent_id = None`. `Subagent` yields the record `agentId`, and skips every
  record before the first `user` record. A forked subagent transcript copies
  the parent's last invocation there, and that invocation belongs to the
  parent.
- An oversized record still ends that fork context when its top-level `type`
  is `user`. The reader parses the record's first 1 MiB for the top-level `type`
  key and yields no snapshot from the record. A `type` key that is nested, or
  that starts after the first 1 MiB, does not end the fork context.
- Each snapshot carries a `ClaudeUsageRecordOrigin`. A record is a fork copy
  (`ForkCopy { origin_session_id }`) when its `sessionId` and
  `requestSessionId` are both non-empty after trimming and differ. Claude
  `--fork-session` writes these copies of the origin session's assistant
  records, sometimes with rewritten counters (CL-E36, Claude Code 2.1.346).
  Every other record is `Native`. The reader returns a fork copy with its
  counters as recorded, as evidence only.
- It reports an open or read failure as `ClaudeTranscriptReadError`.
- For every `Native` record that yields a snapshot, it parses the top-level
  `timestamp` as RFC 3339 and keeps the earliest non-negative Unix-millisecond
  value per `message_id`, with that record's `agent_id`, in first-seen order.
  A missing, non-string, unparseable, or pre-1970 `timestamp` yields no time
  and never drops the snapshot. Skipped records (fork context, `<synthetic>`,
  no usage) and fork copies yield no time.

The usage snapshot and invocation time payloads and their storage are described in
[agent-trace-db.md](./agent-trace-db.md).

## Model-call record reader

`claude_transcript::model_call::read_claude_model_call_records(path)` reads one
`model_call` record file and returns one `ClaudeModelCallFact` per `came`
attachment, in file order. Claude Code 2.1.346 writes compaction requests only
to these files (CL-E31, CL-E36). Its generic core
`read_model_call_records_from<R: Read>` serves fixture tests.

- It uses the same 1 MiB record cap. It skips an oversized record, a malformed
  record, an unterminated last line, and every record that is not a
  `type: "attachment"` record with `attachment.type: "model_call"`.
- A fact carries `source` (`Compact` for `compact`, otherwise
  `Other(source)`), `request_id`, `is_aborted`, `stop_reason`, the counters and
  `iterations` of `came.usage`, and `model_id`. A missing value stays absent.
  Claude assigns these requests no message id, so a fact has none.
- `model_id` is the `sent.model` of the nearest `sent` attachment reached
  through `parentUuid` links in the same file, normalized with the `claude/`
  prefix. The walk ends without a model at an earlier `came` attachment, a
  missing parent, or after one step per record in the file, which bounds a
  cycle. A call therefore never takes the model of an earlier call.
- Record `uuid`s are assumed unique within one file. The reader keeps one
  uuid-keyed map of nodes (`sent` with its model, `came`, or another record
  with its `parentUuid`) and resolves every
  `came` attachment after the whole file is read, so a later record that reuses
  a uuid with a different `parentUuid` or `sent.model` would replace the earlier
  entry and could give an earlier call the wrong model. Conflicting duplicate
  uuids are unsupported input. The reader does not detect or handle them, and
  no test covers them. PR #381 found no repeated uuid within any one transcript
  (CL-E31): fork copies keep their `uuid` but live in the fork's own file, and
  `api-request` records are not copied. Revisit this if a real transcript shows
  a reused uuid.
- It reports an open or read failure as `ClaudeTranscriptReadError`.
- No hook path calls it yet. The module carries
  `cfg_attr(not(test), expect(dead_code))` until its first caller exists.

## Patch-part attribution

`resolve_claude_patch_attribution(evidence, event_agent_type)` builds the
`attribution` object of a Claude conversation-trace patch part. It has no
database access.

- A main-agent event gets `tool_use_id` from the event. `agent_id`,
  `agent_type`, and `parent_tool_use_id` are `null`.
- A subagent event gets `agent_id` and `tool_use_id` from the event.
  `agent_type` comes from the event `agent_type`, or else from `agentType` in
  the subagent meta file. `parent_tool_use_id` comes from `toolUseId` in the
  meta file. That value is the `tool_use_id` of the parent `Agent` call that
  spawned the subagent.

The subagent meta file is
`<session_id>/subagents/agent-<agent_id>.meta.json`, next to the subagent
transcript. `claude_subagent_meta_path` derives it from
`claude_subagent_transcript_path`, so the same path-component rules apply.
`claude_transcript::read_claude_subagent_meta` reads at most 1 MiB
(`CLAUDE_SUBAGENT_META_MAX_BYTES`). It reports an open failure, a read failure,
an oversized file, or a non-object file as `ClaudeSubagentMetaReadError`. The
resolver maps every meta error to `null` meta fields.

## Consumers

- Structured Claude `diff-trace` keeps only the direct model at parse time. At
  persist time it calls `resolve_claude_model` once per event. See
  [agent-trace-hooks-command-routing.md](./agent-trace-hooks-command-routing.md).
- Claude mutation-scope provenance admission calls `resolve_claude_model` once
  per admitted event. The `PostToolUse` / `PostToolUseFailure` completion fill
  calls `resolve_claude_model_from_exact_evidence` only when the stored model is
  `NULL`. See
  [claude-mutation-scope-integration.md](../cli/claude-mutation-scope-integration.md).
- Claude `conversation-trace` `PostToolUse` `Write` / `Edit` patch parts call
  `resolve_claude_model` and `resolve_claude_patch_attribution` once per event.
  See [agent-trace-hooks-command-routing.md](./agent-trace-hooks-command-routing.md).
