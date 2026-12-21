# Claude Transcript Readers

`cli/src/services/hooks/claude_transcript.rs` reads Claude transcripts for
usage capture. The model-resolution lookup in the same module is described in
[claude-model-resolver.md](./claude-model-resolver.md#transcript-bounds).

## Transcript usage reader

`claude_transcript::read_claude_transcript_usage(path, kind)` reads Claude
usage snapshots, invocation times, and request entries in one pass and returns
`ClaudeTranscriptUsage { snapshots, invocation_times, requests }`. It is separate from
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

## Request-to-turn attribution

`claude_transcript::request_attribution` owns the request entries. The reader
returns a `HashMap` from `message_id` to one `ClaudeTranscriptRequest` for the
records that yield a snapshot. The entries have no order: execution observation
IDs are content hashes and downstream readers treat request links as a set.

- `api_request_id` is the record `requestRef`. `provider_request_id` is the
  record `requestId`. The first non-empty value of each wins.
- `started_at_ms` is the RFC 3339 `timestamp` of the `api-request` record whose
  `id` equals `api_request_id`. It is absent when that record is not in the
  file. Fork copies have no such record. It is also absent when the record
  `timestamp` is missing, is not a string, is not RFC 3339, or is before
  1970. In each case `api_request_id` is kept.
- `agent_id` and `origin` match the snapshot. Fork copies are returned, so a
  caller must drop them.
- `attribution` is a `Result<BTreeSet<String>, WalkError>`. The walk never
  matches by timestamp or text.

The reader treats each attribution field as absent when it has an unexpected
JSON type. These fields are `id`, `uuid`, `parentUuid`, `promptId`,
`turnPromptId`, and `requestRef`, which must be strings, and `isSidechain`,
which must be a boolean. A wrongly typed attribution field never drops the
record. The record still yields its usage snapshot, its invocation time, and
its request entry.

The walk starts at each record's `parentUuid` and follows `parentUuid` through
a uuid index of every complete record in the file. A walk that does not resolve
ends with one `WalkError`:

1. A `user` record with `turnPromptId` is a prompt record. The walk returns its
   `turnPromptId`. `turnPromptId` on any other record type is ignored.
2. A uuid that is not in the index (a missing or oversized record) ends the walk
   with `MissingParent`.
3. A uuid that the walk already visited ends it with `Cycle`.
4. A walk resolves only when its full chain, from the first visited record to
   the resolving record, has at most `CLAUDE_TURN_WALK_MAX_STEPS` (10 000)
   records. A longer chain ends the walk with `BoundExceeded`.
5. A record without `parentUuid` is the chain root. When the root has
   `isSidechain: true` and a `promptId`, the walk returns that `promptId`.
   This links a subagent message to the prompt that spawned it. Otherwise the
   walk ends with `ChainRoot`, for example at a `compact_boundary`.

The reader walks the records of a message in record order. When every record
resolves, `attribution` is `Ok` with every distinct prompt ID. When a record
does not resolve, `attribution` is `Err` with that record's `WalkError`, and the
reader does not walk the remaining records of the message. A caller writes no
link for an `Err` attribution. The walk runs after the whole file is read.

One read memoizes each successful walk. The memo maps every uuid on the
resolved path to its prompt ID and its distance, which is the number of records
from that uuid to the resolving record, both included. A walk that reaches a
memoized uuid adds that distance to the records it already visited and applies
the step limit to the sum. The reader does not memoize failures, and the memo
does not outlive the read. A memoized walk therefore returns the same result as
an unmemoized walk. Claude writes a parent
record before its child (CL-E31), so a prefix of the transcript that ends at a prompt record yields the same
attribution for each message it contains.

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
- `sce hooks claude-observation` calls it on the `model_call` captures; see
  [Claude execution observation capture](claude-execution-observations.md#model-call-requests).
