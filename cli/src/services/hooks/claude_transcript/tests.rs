use std::io::{self, Cursor, Read, Seek, SeekFrom};

use serde_json::{json, Value};

use super::model_call::{
    read_claude_model_call_records, read_model_call_records_from, ClaudeModelCallFact,
    ClaudeModelCallSource,
};
use super::{
    find_claude_transcript_tool_use_model, find_tool_use_model_in, read_claude_subagent_meta,
    read_claude_transcript_usage, read_subagent_meta_from, read_usage_from, ClaudeSubagentMeta,
    ClaudeSubagentMetaReadError, ClaudeTranscriptInvocationTime, ClaudeTranscriptKind,
    ClaudeTranscriptReadError, ClaudeTranscriptUsageSnapshot, ClaudeUsageRecordOrigin,
    CLAUDE_SUBAGENT_META_MAX_BYTES, CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES,
    CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES,
};
use crate::services::agent_trace_db::{
    AgentObservationPayload, ClaudeModelUsageCounters, ClaudeModelUsageSnapshot,
};
use crate::services::hooks::claude_fixture::claude_transcript_fixture;

const MIB: usize = 1024 * 1024;

fn tool_use_record(tool_use_id: &str, model: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": {
            "role": "assistant",
            "model": model,
            "content": [{"type": "tool_use", "id": tool_use_id, "name": "Write"}]
        }
    })
    .to_string()
}

fn tool_use_record_of_length(tool_use_id: &str, model: &str, length: usize) -> String {
    let empty = serde_json::json!({
        "type": "assistant",
        "pad": "",
        "message": {
            "role": "assistant",
            "model": model,
            "content": [{"type": "tool_use", "id": tool_use_id, "name": "Write"}]
        }
    })
    .to_string();
    let record = empty.replacen(
        "\"pad\":\"\"",
        &format!("\"pad\":\"{}\"", "x".repeat(length - empty.len())),
        1,
    );
    assert_eq!(record.len(), length);
    record
}

fn filler(length: usize) -> String {
    let mut out = String::new();
    while out.len() < length {
        let remaining = length - out.len();
        let record = if remaining > 1100 {
            format!("{{\"type\":\"user\",\"pad\":\"{}\"}}\n", "y".repeat(1000))
        } else {
            let overhead = "{\"type\":\"user\",\"pad\":\"\"}\n".len();
            if remaining > overhead {
                format!(
                    "{{\"type\":\"user\",\"pad\":\"{}\"}}\n",
                    "y".repeat(remaining - overhead)
                )
            } else {
                format!("{}\n", " ".repeat(remaining - 1))
            }
        };
        out.push_str(&record);
    }
    assert_eq!(out.len(), length);
    out
}

fn lookup(bytes: Vec<u8>, tool_use_id: &str) -> Option<String> {
    find_tool_use_model_in(Cursor::new(bytes), tool_use_id).expect("in-memory read succeeds")
}

struct CountingReader<R> {
    inner: R,
    bytes_read: u64,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.bytes_read += read as u64;
        Ok(read)
    }
}

impl<R: Seek> Seek for CountingReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("disk gone"))
    }
}

impl Seek for FailingReader {
    fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
        Ok(64)
    }
}

#[test]
fn claude_transcript_bounds_record_starting_exactly_at_window_start_is_found() {
    let record = tool_use_record("toolu_edge", "claude-opus-5-5");
    let window = usize::try_from(CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES).unwrap();
    let tail = filler(window - record.len() - 1);
    let transcript = format!("{}{record}\n{tail}", filler(MIB));

    assert_eq!(transcript.len() - transcript.find(&record).unwrap(), window);
    assert_eq!(
        lookup(transcript.into_bytes(), "toolu_edge").as_deref(),
        Some("claude-opus-5-5")
    );
}

#[test]
fn claude_transcript_bounds_record_starting_one_byte_before_window_is_skipped() {
    let record = tool_use_record("toolu_edge", "claude-opus-5-5");
    let window = usize::try_from(CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES).unwrap();
    let tail = filler(window - record.len());
    let transcript = format!("{}{record}\n{tail}", filler(MIB));

    assert_eq!(
        transcript.len() - transcript.find(&record).unwrap(),
        window + 1
    );
    assert_eq!(lookup(transcript.into_bytes(), "toolu_edge"), None);
}

#[test]
fn claude_transcript_bounds_record_at_cap_is_found_and_one_byte_over_is_skipped() {
    let at_cap = tool_use_record_of_length(
        "toolu_cap",
        "claude-opus-5-5",
        CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES,
    );
    let over_cap = tool_use_record_of_length(
        "toolu_over",
        "claude-opus-5-5",
        CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 1,
    );
    let transcript = format!("{at_cap}\n{over_cap}\n");

    assert_eq!(
        lookup(transcript.clone().into_bytes(), "toolu_cap").as_deref(),
        Some("claude-opus-5-5")
    );
    assert_eq!(lookup(transcript.into_bytes(), "toolu_over"), None);
}

#[test]
fn claude_transcript_bounds_skips_oversized_and_malformed_records_and_continues() {
    let oversized = tool_use_record_of_length(
        "toolu_target",
        "claude-haiku-5-5",
        CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 10,
    );
    let mut transcript = Vec::new();
    transcript.extend_from_slice(oversized.as_bytes());
    transcript.push(b'\n');
    transcript
        .extend_from_slice(b"{\"type\":\"assistant\",\"message\":{\"model\":\"\xff\xfe\"}}\n");
    transcript.extend_from_slice(b"{not json\n");
    transcript.extend_from_slice(tool_use_record("toolu_target", "claude-opus-5-5").as_bytes());
    transcript.push(b'\n');

    assert_eq!(
        lookup(transcript, "toolu_target").as_deref(),
        Some("claude-opus-5-5")
    );
}

#[test]
fn claude_transcript_bounds_missing_id_in_32_mib_transcript_reads_at_most_5_mib() {
    let transcript = filler(32 * MIB).into_bytes();
    let mut reader = CountingReader {
        inner: Cursor::new(transcript),
        bytes_read: 0,
    };

    let model = find_tool_use_model_in(&mut reader, "toolu_missing").expect("read succeeds");

    assert_eq!(model, None);
    assert!(
        reader.bytes_read <= 5 * MIB as u64,
        "read {} bytes",
        reader.bytes_read
    );
}

#[test]
fn claude_transcript_open_failure_is_a_typed_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let missing = dir.path().join("missing.jsonl");

    let errors = [
        find_claude_transcript_tool_use_model(&missing, "toolu_a")
            .expect_err("missing transcript must fail to open"),
        read_claude_transcript_usage(&missing, ClaudeTranscriptKind::Main)
            .expect_err("missing transcript must fail to open"),
    ];

    for error in errors {
        assert!(
            matches!(&error, ClaudeTranscriptReadError::Open { path, .. } if path == &missing),
            "unexpected error: {error:?}"
        );
    }
}

#[test]
fn claude_transcript_bounds_read_failure_is_a_typed_error() {
    let error = find_tool_use_model_in(FailingReader, "toolu_a")
        .expect_err("failing reader must surface an error");

    assert!(
        matches!(error, ClaudeTranscriptReadError::Read(_)),
        "unexpected error: {error:?}"
    );
}

fn meta_of_length(agent_type: &str, tool_use_id: &str, length: usize) -> Vec<u8> {
    let empty = serde_json::json!({"agentType": agent_type, "toolUseId": tool_use_id, "pad": ""})
        .to_string();
    let pad = "x".repeat(length - empty.len());
    serde_json::json!({"agentType": agent_type, "toolUseId": tool_use_id, "pad": pad})
        .to_string()
        .into_bytes()
}

#[test]
fn claude_subagent_meta_reads_agent_type_and_parent_tool_use_id() {
    let meta = read_subagent_meta_from(Cursor::new(
        br#"{"agentType":"general-purpose","toolUseId":"toolu_parent","description":"x"}"#,
    ))
    .unwrap();

    assert_eq!(
        meta,
        ClaudeSubagentMeta {
            agent_type: Some(String::from("general-purpose")),
            parent_tool_use_id: Some(String::from("toolu_parent")),
        }
    );
}

#[test]
fn claude_subagent_meta_missing_or_non_string_fields_are_none() {
    let meta =
        read_subagent_meta_from(Cursor::new(br#"{"agentType":7,"toolUseId":"  "}"#)).unwrap();

    assert_eq!(meta, ClaudeSubagentMeta::default());
}

#[test]
fn claude_subagent_meta_at_cap_is_read_and_one_byte_over_is_rejected() {
    let cap = usize::try_from(CLAUDE_SUBAGENT_META_MAX_BYTES).unwrap();

    let at_cap = read_subagent_meta_from(Cursor::new(meta_of_length("Explore", "toolu_p", cap)))
        .expect("meta at the cap is read");
    assert_eq!(at_cap.parent_tool_use_id.as_deref(), Some("toolu_p"));

    let over_cap =
        read_subagent_meta_from(Cursor::new(meta_of_length("Explore", "toolu_p", cap + 1)))
            .expect_err("meta over the cap is rejected");
    assert!(matches!(over_cap, ClaudeSubagentMetaReadError::Oversized));
}

#[test]
fn claude_subagent_meta_malformed_and_missing_files_are_typed_errors() {
    let malformed = read_subagent_meta_from(Cursor::new(b"[\"not an object\"]"))
        .expect_err("non-object meta is rejected");
    assert!(matches!(
        malformed,
        ClaudeSubagentMetaReadError::Malformed(_)
    ));

    let dir = tempfile::tempdir().expect("temp dir");
    let missing = dir.path().join("agent-a.meta.json");
    let error = read_claude_subagent_meta(&missing).expect_err("missing meta fails to open");
    assert!(
        matches!(&error, ClaudeSubagentMetaReadError::Open { path, .. } if path == &missing),
        "unexpected error: {error:?}"
    );
}

fn usage_record(
    message_id: &str,
    request_id: Option<&str>,
    stop_reason: Option<&str>,
    usage: &Value,
) -> Value {
    let mut record = json!({
        "type": "assistant",
        "uuid": format!("uuid-{message_id}"),
        "sessionId": "session-a",
        "timestamp": "2026-12-04T10:00:00.000Z",
        "message": {
            "id": message_id,
            "role": "assistant",
            "model": "claude-opus-5-5",
            "stop_reason": stop_reason,
            "content": [{"type": "text", "text": "hello"}],
            "usage": usage,
        }
    });
    if let Some(request_id) = request_id {
        record["requestId"] = json!(request_id);
    }
    record
}

fn full_usage(output_tokens: u64) -> Value {
    json!({
        "input_tokens": 12,
        "output_tokens": output_tokens,
        "cache_read_input_tokens": 3400,
        "cache_creation_input_tokens": 560,
        "cache_creation": {
            "ephemeral_5m_input_tokens": 60,
            "ephemeral_1h_input_tokens": 500,
        },
    })
}

fn user_record() -> Value {
    json!({"type": "user", "message": {"role": "user", "content": "go on"}})
}

fn jsonl(records: &[Value]) -> Vec<u8> {
    let mut out = String::new();
    for record in records {
        out.push_str(&record.to_string());
        out.push('\n');
    }
    out.into_bytes()
}

fn usage_snapshots(
    bytes: Vec<u8>,
    kind: ClaudeTranscriptKind,
) -> Vec<ClaudeTranscriptUsageSnapshot> {
    read_usage_from(Cursor::new(bytes), kind)
        .expect("in-memory read succeeds")
        .snapshots
}

fn main_snapshots(bytes: Vec<u8>) -> Vec<ClaudeModelUsageSnapshot> {
    usage_snapshots(bytes, ClaudeTranscriptKind::Main)
        .into_iter()
        .map(|entry| {
            assert_eq!(entry.agent_id, None);
            assert_eq!(entry.origin, ClaudeUsageRecordOrigin::Native);
            entry.snapshot
        })
        .collect()
}

fn opus_snapshot(
    message_id: &str,
    request_id: Option<&str>,
    stop_reason: Option<&str>,
    output_tokens: u64,
) -> ClaudeModelUsageSnapshot {
    ClaudeModelUsageSnapshot {
        message_id: message_id.to_string(),
        request_id: request_id.map(str::to_string),
        model_id: Some(String::from("claude/claude-opus-5-5")),
        stop_reason: stop_reason.map(str::to_string),
        counters: ClaudeModelUsageCounters {
            input_tokens: Some(12),
            output_tokens: Some(output_tokens),
            cache_read_input_tokens: Some(3400),
            cache_creation_input_tokens: Some(560),
            cache_creation_5m_input_tokens: Some(60),
            cache_creation_1h_input_tokens: Some(500),
        },
        iterations: None,
    }
}

#[test]
fn claude_model_usage_streamed_replayed_and_copied_records_collapse_to_one_snapshot() {
    let mut second_block = usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250));
    second_block["uuid"] = json!("uuid-second-block");
    second_block["timestamp"] = json!("2026-12-04T10:00:01.000Z");
    second_block["message"]["content"] = json!([{"type": "tool_use", "id": "toolu_1"}]);
    let mut compaction_replay =
        usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250));
    compaction_replay["uuid"] = json!("uuid-replayed");
    compaction_replay["timestamp"] = json!("2026-12-04T11:00:00.000Z");
    let records = [
        usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250)),
        second_block,
        user_record(),
        json!({"type": "system", "subtype": "compact_boundary"}),
        json!({
            "type": "user",
            "isCompactSummary": true,
            "message": {"role": "user", "content": "This session is being continued..."},
        }),
        compaction_replay,
        usage_record("msg_b", Some("req_b"), Some("end_turn"), &full_usage(30)),
    ];
    let copied_session = records.clone().map(|mut record| {
        record["sessionId"] = json!("session-copy");
        record
    });
    let expected = vec![
        opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250),
        opus_snapshot("msg_b", Some("req_b"), Some("end_turn"), 30),
    ];

    assert_eq!(main_snapshots(jsonl(&records)), expected);
    assert_eq!(main_snapshots(jsonl(&copied_session)), expected);
}

#[test]
fn claude_model_usage_progressive_records_yield_in_progress_and_final_snapshots() {
    let transcript = jsonl(&[
        usage_record("msg_a", Some("req_a"), None, &full_usage(3)),
        usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(250)),
    ]);

    assert_eq!(
        main_snapshots(transcript),
        vec![
            opus_snapshot("msg_a", Some("req_a"), None, 3),
            opus_snapshot("msg_a", Some("req_a"), Some("end_turn"), 250),
        ]
    );
}

#[test]
fn claude_model_usage_absent_request_id_and_cache_creation_stay_absent() {
    let usage = json!({
        "input_tokens": 0,
        "output_tokens": 7,
        "cache_read_input_tokens": 0,
    });
    let transcript = jsonl(&[usage_record("msg_a", None, Some("end_turn"), &usage)]);

    let snapshots = main_snapshots(transcript);

    let expected = ClaudeModelUsageSnapshot {
        message_id: String::from("msg_a"),
        request_id: None,
        model_id: Some(String::from("claude/claude-opus-5-5")),
        stop_reason: Some(String::from("end_turn")),
        counters: ClaudeModelUsageCounters {
            input_tokens: Some(0),
            output_tokens: Some(7),
            cache_read_input_tokens: Some(0),
            ..ClaudeModelUsageCounters::default()
        },
        iterations: None,
    };
    assert_eq!(snapshots, vec![expected]);
    let payload = serde_json::to_string(&AgentObservationPayload::ClaudeModelUsage(
        snapshots[0].clone(),
    ))
    .unwrap();
    assert_eq!(
        payload,
        r#"{"type":"claude_model_usage","message_id":"msg_a","model_id":"claude/claude-opus-5-5","stop_reason":"end_turn","input_tokens":0,"output_tokens":7,"cache_read_input_tokens":0}"#
    );
}

#[test]
fn claude_model_usage_multiple_iterations_are_kept_unsummed_beside_top_level_counters() {
    let usage = json!({
        "input_tokens": 40,
        "output_tokens": 90,
        "cache_read_input_tokens": 1000,
        "cache_creation_input_tokens": 20,
        "iterations": [
            {
                "type": "message",
                "input_tokens": 35,
                "output_tokens": 11,
                "cache_read_input_tokens": 900,
                "cache_creation_input_tokens": 0,
                "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
            },
            {
                "type": "message",
                "input_tokens": 40,
                "output_tokens": 90,
                "cache_read_input_tokens": 1000,
                "cache_creation_input_tokens": 20,
            },
        ],
    });
    let transcript = jsonl(&[usage_record(
        "msg_a",
        Some("req_a"),
        Some("end_turn"),
        &usage,
    )]);

    let snapshots = main_snapshots(transcript);

    assert_eq!(snapshots.len(), 1);
    assert_eq!(
        snapshots[0].counters,
        ClaudeModelUsageCounters {
            input_tokens: Some(40),
            output_tokens: Some(90),
            cache_read_input_tokens: Some(1000),
            cache_creation_input_tokens: Some(20),
            ..ClaudeModelUsageCounters::default()
        }
    );
    assert_eq!(
        snapshots[0].iterations,
        Some(vec![
            ClaudeModelUsageCounters {
                input_tokens: Some(35),
                output_tokens: Some(11),
                cache_read_input_tokens: Some(900),
                cache_creation_input_tokens: Some(0),
                cache_creation_5m_input_tokens: Some(0),
                cache_creation_1h_input_tokens: Some(0),
            },
            ClaudeModelUsageCounters {
                input_tokens: Some(40),
                output_tokens: Some(90),
                cache_read_input_tokens: Some(1000),
                cache_creation_input_tokens: Some(20),
                ..ClaudeModelUsageCounters::default()
            },
        ])
    );
    assert_eq!(
        snapshots[0].model_id.as_deref(),
        Some("claude/claude-opus-5-5")
    );
}

#[test]
fn claude_model_usage_skips_records_that_are_not_model_invocations() {
    let mut without_id = usage_record("msg_x", Some("req_x"), Some("end_turn"), &full_usage(1));
    without_id["message"].as_object_mut().unwrap().remove("id");
    let mut blank_id = usage_record("  ", Some("req_x"), Some("end_turn"), &full_usage(1));
    blank_id["message"]["id"] = json!("  ");
    let mut synthetic = usage_record(
        "0b7c4f8e-6a8f-4f0e-9a0e-3d0f6f9e8a11",
        None,
        Some("stop_sequence"),
        &json!({"input_tokens": 0, "output_tokens": 0}),
    );
    synthetic["message"]["model"] = json!("<synthetic>");
    let mut without_usage = usage_record("msg_y", Some("req_y"), Some("end_turn"), &json!({}));
    without_usage["message"]
        .as_object_mut()
        .unwrap()
        .remove("usage");
    let mut user_with_usage =
        usage_record("msg_z", Some("req_z"), Some("end_turn"), &full_usage(5));
    user_with_usage["type"] = json!("user");

    let mut transcript = jsonl(&[
        without_id,
        blank_id,
        synthetic,
        without_usage,
        user_with_usage,
    ]);
    transcript.extend_from_slice(b"{not json\n");
    transcript.extend_from_slice(b"{\"type\":\"assistant\",\"message\":{\"id\":\"\xff\xfe\"}}\n");
    transcript.extend_from_slice(&jsonl(&[usage_record(
        "msg_kept",
        Some("req_kept"),
        Some("end_turn"),
        &full_usage(42),
    )]));

    assert_eq!(
        main_snapshots(transcript),
        vec![opus_snapshot(
            "msg_kept",
            Some("req_kept"),
            Some("end_turn"),
            42
        )]
    );
}

fn usage_record_of_length(message_id: &str, length: usize) -> String {
    let mut record = usage_record(
        message_id,
        Some("req_pad"),
        Some("end_turn"),
        &full_usage(9),
    );
    record["pad"] = json!("");
    let empty = record.to_string();
    record["pad"] = json!("x".repeat(length - empty.len()));
    let record = record.to_string();
    assert_eq!(record.len(), length);
    record
}

#[test]
fn claude_model_usage_record_at_cap_is_read_and_one_byte_over_is_skipped() {
    let transcript = format!(
        "{}\n{}\n",
        usage_record_of_length("msg_at_cap", CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES),
        usage_record_of_length("msg_over_cap", CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 1),
    );

    let ids: Vec<String> = main_snapshots(transcript.into_bytes())
        .into_iter()
        .map(|snapshot| snapshot.message_id)
        .collect();

    assert_eq!(ids, vec![String::from("msg_at_cap")]);
}

#[test]
fn claude_model_usage_unterminated_last_line_is_skipped_until_flushed() {
    let complete = usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250));
    let partial = usage_record("msg_b", Some("req_b"), Some("end_turn"), &full_usage(70));
    let mut transcript = jsonl(&[complete]);
    transcript.extend_from_slice(partial.to_string().as_bytes());

    assert_eq!(
        main_snapshots(transcript.clone()),
        vec![opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250)]
    );

    transcript.push(b'\n');
    assert_eq!(
        main_snapshots(transcript),
        vec![
            opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250),
            opus_snapshot("msg_b", Some("req_b"), Some("end_turn"), 70),
        ]
    );
}

#[test]
fn claude_transcript_bounds_unterminated_last_line_still_resolves_tool_use_model() {
    let transcript = tool_use_record("toolu_last", "claude-opus-5-5");

    assert_eq!(
        lookup(transcript.into_bytes(), "toolu_last").as_deref(),
        Some("claude-opus-5-5")
    );
}

#[test]
fn claude_model_usage_record_beyond_old_tail_window_is_read() {
    let mut transcript = jsonl(&[usage_record(
        "msg_early",
        Some("req_early"),
        Some("end_turn"),
        &full_usage(11),
    )]);
    let window = usize::try_from(CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES).unwrap();
    transcript.extend_from_slice(filler(window + MIB).as_bytes());

    assert_eq!(
        main_snapshots(transcript),
        vec![opus_snapshot(
            "msg_early",
            Some("req_early"),
            Some("end_turn"),
            11
        )]
    );
}

fn with_agent(mut record: Value, agent_id: &str) -> Value {
    record["agentId"] = json!(agent_id);
    record["isSidechain"] = json!(true);
    record
}

#[test]
fn claude_model_usage_forked_subagent_skips_copied_parent_invocation() {
    let fork_ref = json!({
        "type": "fork-context-ref",
        "agentId": "a730b7f5",
        "parentSessionId": "session-a",
        "parentLastUuid": "uuid-parent-last",
    });
    let mut copied_parent = with_agent(
        usage_record(
            "msg_parent",
            Some("req_parent"),
            Some("tool_use"),
            &full_usage(2608),
        ),
        "a730b7f5",
    );
    copied_parent["parentUuid"] = Value::Null;
    let transcript = jsonl(&[
        fork_ref,
        copied_parent,
        with_agent(user_record(), "a730b7f5"),
        with_agent(
            usage_record(
                "msg_child",
                Some("req_child"),
                Some("tool_use"),
                &full_usage(185),
            ),
            "a730b7f5",
        ),
        with_agent(
            usage_record(
                "msg_child",
                Some("req_child"),
                Some("tool_use"),
                &full_usage(185),
            ),
            "a730b7f5",
        ),
        with_agent(user_record(), "a730b7f5"),
    ]);

    assert_eq!(
        usage_snapshots(transcript, ClaudeTranscriptKind::Subagent),
        vec![ClaudeTranscriptUsageSnapshot {
            agent_id: Some(String::from("a730b7f5")),
            origin: ClaudeUsageRecordOrigin::Native,
            snapshot: opus_snapshot("msg_child", Some("req_child"), Some("tool_use"), 185),
        }]
    );
}

#[test]
fn claude_model_usage_subagent_starting_with_user_record_keeps_every_invocation() {
    let transcript = jsonl(&[
        with_agent(user_record(), "agent-b"),
        with_agent(
            usage_record("msg_one", Some("req_one"), Some("tool_use"), &full_usage(5)),
            "agent-b",
        ),
        with_agent(user_record(), "agent-b"),
        with_agent(
            usage_record("msg_two", Some("req_two"), Some("end_turn"), &full_usage(6)),
            "agent-b",
        ),
    ]);

    let snapshots = usage_snapshots(transcript, ClaudeTranscriptKind::Subagent);

    assert_eq!(
        snapshots,
        vec![
            ClaudeTranscriptUsageSnapshot {
                agent_id: Some(String::from("agent-b")),
                origin: ClaudeUsageRecordOrigin::Native,
                snapshot: opus_snapshot("msg_one", Some("req_one"), Some("tool_use"), 5),
            },
            ClaudeTranscriptUsageSnapshot {
                agent_id: Some(String::from("agent-b")),
                origin: ClaudeUsageRecordOrigin::Native,
                snapshot: opus_snapshot("msg_two", Some("req_two"), Some("end_turn"), 6),
            },
        ]
    );
}

fn oversized_user_record(agent_id: &str) -> String {
    let pad = "u".repeat(CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES);
    let record = format!(
        r#"{{"parentUuid":null,"isSidechain":true,"agentId":"{agent_id}","type":"user","message":{{"role":"user","content":"{pad}"}}}}"#
    );
    assert!(record.len() > CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES);
    record
}

fn subagent_transcript(lines: &[String]) -> Vec<u8> {
    let mut out = String::new();
    for line in lines {
        out.push_str(line);
        out.push('\n');
    }
    out.into_bytes()
}

fn fork_context_ref(agent_id: &str) -> String {
    json!({
        "type": "fork-context-ref",
        "agentId": agent_id,
        "parentSessionId": "session-a",
        "parentLastUuid": "uuid-parent-last",
    })
    .to_string()
}

#[test]
fn claude_model_usage_subagent_with_oversized_first_user_record_keeps_its_invocations() {
    let transcript = subagent_transcript(&[
        oversized_user_record("agent-b"),
        with_agent(
            usage_record("msg_one", Some("req_one"), Some("tool_use"), &full_usage(5)),
            "agent-b",
        )
        .to_string(),
        with_agent(user_record(), "agent-b").to_string(),
        with_agent(
            usage_record("msg_two", Some("req_two"), Some("end_turn"), &full_usage(6)),
            "agent-b",
        )
        .to_string(),
    ]);

    let ids: Vec<(Option<String>, String)> =
        usage_snapshots(transcript, ClaudeTranscriptKind::Subagent)
            .into_iter()
            .map(|entry| (entry.agent_id, entry.snapshot.message_id))
            .collect();

    assert_eq!(
        ids,
        vec![
            (Some(String::from("agent-b")), String::from("msg_one")),
            (Some(String::from("agent-b")), String::from("msg_two")),
        ]
    );
}

#[test]
fn claude_model_usage_forked_subagent_with_oversized_first_user_record_skips_parent_only() {
    let transcript = subagent_transcript(&[
        fork_context_ref("a730b7f5"),
        with_agent(
            usage_record(
                "msg_parent",
                Some("req_parent"),
                Some("tool_use"),
                &full_usage(2608),
            ),
            "a730b7f5",
        )
        .to_string(),
        oversized_user_record("a730b7f5"),
        with_agent(
            usage_record(
                "msg_child",
                Some("req_child"),
                Some("tool_use"),
                &full_usage(185),
            ),
            "a730b7f5",
        )
        .to_string(),
    ]);

    assert_eq!(
        usage_snapshots(transcript, ClaudeTranscriptKind::Subagent),
        vec![ClaudeTranscriptUsageSnapshot {
            agent_id: Some(String::from("a730b7f5")),
            origin: ClaudeUsageRecordOrigin::Native,
            snapshot: opus_snapshot("msg_child", Some("req_child"), Some("tool_use"), 185),
        }]
    );
}

#[test]
fn claude_model_usage_oversized_copied_parent_record_does_not_end_fork_context() {
    let pad = "p".repeat(CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES);
    let oversized_parent_block = format!(
        r#"{{"agentId":"a730b7f5","message":{{"id":"msg_parent","role":"assistant","content":[{{"type":"tool_use","input":{{"type":"user","pad":"{pad}"}}}}]}},"type":"assistant"}}"#
    );
    let transcript = subagent_transcript(&[
        fork_context_ref("a730b7f5"),
        oversized_parent_block,
        with_agent(
            usage_record(
                "msg_parent",
                Some("req_parent"),
                Some("tool_use"),
                &full_usage(2608),
            ),
            "a730b7f5",
        )
        .to_string(),
        with_agent(user_record(), "a730b7f5").to_string(),
        with_agent(
            usage_record(
                "msg_child",
                Some("req_child"),
                Some("end_turn"),
                &full_usage(185),
            ),
            "a730b7f5",
        )
        .to_string(),
    ]);

    let ids: Vec<String> = usage_snapshots(transcript, ClaudeTranscriptKind::Subagent)
        .into_iter()
        .map(|entry| entry.snapshot.message_id)
        .collect();

    assert_eq!(ids, vec![String::from("msg_child")]);
}

#[test]
fn claude_model_usage_main_transcript_keeps_leading_invocation_without_agent_id() {
    let transcript = jsonl(&[
        with_agent(
            usage_record(
                "msg_lead",
                Some("req_lead"),
                Some("end_turn"),
                &full_usage(8),
            ),
            "stray-agent",
        ),
        user_record(),
    ]);

    assert_eq!(
        main_snapshots(transcript),
        vec![opus_snapshot(
            "msg_lead",
            Some("req_lead"),
            Some("end_turn"),
            8
        )]
    );
}

#[test]
fn claude_model_usage_read_failure_is_a_typed_error() {
    let error = read_usage_from(FailingReader, ClaudeTranscriptKind::Main)
        .expect_err("failing reader must surface an error");

    assert!(
        matches!(error, ClaudeTranscriptReadError::Read(_)),
        "unexpected error: {error:?}"
    );
}

const T0_MS: i64 = 1_796_378_400_000;

fn at(mut record: Value, timestamp: Value) -> Value {
    record["timestamp"] = timestamp;
    record
}

fn invocation_times(
    bytes: Vec<u8>,
    kind: ClaudeTranscriptKind,
) -> Vec<(Option<String>, String, i64)> {
    read_usage_from(Cursor::new(bytes), kind)
        .expect("in-memory read succeeds")
        .invocation_times
        .into_iter()
        .map(
            |ClaudeTranscriptInvocationTime {
                 agent_id,
                 message_id,
                 invocation_at_ms,
             }| (agent_id, message_id, invocation_at_ms),
        )
        .collect()
}

fn main_time(message_id: &str, invocation_at_ms: i64) -> (Option<String>, String, i64) {
    (None, message_id.to_string(), invocation_at_ms)
}

#[test]
fn claude_invocation_time_is_the_earliest_transcript_timestamp_per_message() {
    let records = [
        at(
            usage_record("msg_a", Some("req_a"), None, &full_usage(3)),
            json!("2026-12-04T10:00:00.250Z"),
        ),
        at(
            usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250)),
            json!("2026-12-04T10:00:01.000Z"),
        ),
        user_record(),
        json!({"type": "system", "subtype": "compact_boundary"}),
        at(
            usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250)),
            json!("2026-12-04T11:00:00.000Z"),
        ),
        at(
            usage_record("msg_b", Some("req_b"), Some("end_turn"), &full_usage(30)),
            json!("2026-12-04T12:00:00+02:00"),
        ),
    ];
    let copied_session = records.clone().map(|mut record| {
        record["sessionId"] = json!("session-copy");
        record
    });
    let expected = vec![main_time("msg_a", T0_MS + 250), main_time("msg_b", T0_MS)];

    assert_eq!(
        invocation_times(jsonl(&records), ClaudeTranscriptKind::Main),
        expected
    );
    assert_eq!(
        invocation_times(jsonl(&copied_session), ClaudeTranscriptKind::Main),
        expected
    );
    assert_eq!(
        main_snapshots(jsonl(&records)),
        vec![
            opus_snapshot("msg_a", Some("req_a"), None, 3),
            opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250),
            opus_snapshot("msg_b", Some("req_b"), Some("end_turn"), 30),
        ]
    );
}

#[test]
fn claude_invocation_time_earlier_record_later_in_the_file_wins() {
    let transcript = jsonl(&[
        at(
            usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(250)),
            json!("2026-12-04T11:00:00.000Z"),
        ),
        at(
            usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(250)),
            json!("2026-12-04T10:00:00.000Z"),
        ),
    ]);

    assert_eq!(
        invocation_times(transcript, ClaudeTranscriptKind::Main),
        vec![main_time("msg_a", T0_MS)]
    );
}

#[test]
fn claude_invocation_time_missing_or_invalid_timestamps_are_skipped_without_losing_usage() {
    let invalid = [
        None,
        Some(Value::Null),
        Some(json!("")),
        Some(json!("not a timestamp")),
        Some(json!("2026-12-04 10:00:00")),
        Some(json!(1_796_378_400_000_i64)),
        Some(json!({"at": "2026-12-04T10:00:00.000Z"})),
        Some(json!("1969-12-31T23:59:59.999Z")),
    ];

    for timestamp in invalid {
        let mut record = usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(9));
        match &timestamp {
            Some(timestamp) => record["timestamp"] = timestamp.clone(),
            None => {
                record.as_object_mut().expect("object").remove("timestamp");
            }
        }
        let transcript = jsonl(&[record.clone()]);

        assert_eq!(
            invocation_times(transcript.clone(), ClaudeTranscriptKind::Main),
            vec![],
            "{timestamp:?}"
        );
        assert_eq!(
            main_snapshots(transcript),
            vec![opus_snapshot("msg_a", Some("req_a"), Some("end_turn"), 9)],
            "{timestamp:?}"
        );

        let with_valid_copy = jsonl(&[
            record,
            at(
                usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(9)),
                json!("2026-12-04T10:00:00.000Z"),
            ),
        ]);
        assert_eq!(
            invocation_times(with_valid_copy, ClaudeTranscriptKind::Main),
            vec![main_time("msg_a", T0_MS)],
            "{timestamp:?}"
        );
    }
}

#[test]
fn claude_invocation_time_skips_records_that_are_not_model_invocations() {
    let mut synthetic = at(
        usage_record("msg_synthetic", None, Some("end_turn"), &full_usage(0)),
        json!("2026-12-04T09:00:00.000Z"),
    );
    synthetic["message"]["model"] = json!("<synthetic>");
    let mut without_usage = at(
        usage_record("msg_a", None, None, &full_usage(0)),
        json!("2026-12-04T09:00:00.000Z"),
    );
    without_usage["message"]
        .as_object_mut()
        .expect("message")
        .remove("usage");
    let transcript = jsonl(&[
        at(user_record(), json!("2026-12-04T08:00:00.000Z")),
        synthetic,
        without_usage,
        usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(9)),
    ]);

    assert_eq!(
        invocation_times(transcript, ClaudeTranscriptKind::Main),
        vec![main_time("msg_a", T0_MS)]
    );
}

#[test]
fn claude_invocation_time_forked_subagent_skips_copied_parent_and_keeps_agent() {
    let mut copied_parent = with_agent(
        at(
            usage_record(
                "msg_parent",
                Some("req_parent"),
                Some("tool_use"),
                &full_usage(9),
            ),
            json!("2026-12-04T09:00:00.000Z"),
        ),
        "a730b7f5",
    );
    copied_parent["parentUuid"] = Value::Null;
    let transcript = jsonl(&[
        json!({
            "type": "fork-context-ref",
            "agentId": "a730b7f5",
            "parentSessionId": "session-a",
        }),
        copied_parent,
        with_agent(user_record(), "a730b7f5"),
        with_agent(
            at(
                usage_record("msg_child", Some("req_child"), None, &full_usage(1)),
                json!("2026-12-04T10:00:00.000Z"),
            ),
            "a730b7f5",
        ),
        with_agent(
            at(
                usage_record(
                    "msg_child",
                    Some("req_child"),
                    Some("end_turn"),
                    &full_usage(185),
                ),
                json!("2026-12-04T10:00:05.000Z"),
            ),
            "a730b7f5",
        ),
    ]);

    assert_eq!(
        invocation_times(transcript, ClaudeTranscriptKind::Subagent),
        vec![(
            Some(String::from("a730b7f5")),
            String::from("msg_child"),
            T0_MS
        )]
    );
}

const CL_E36_ORIGINAL_SESSION: &str = "6d82e3ff-8abb-427b-a1ed-bc5f7a8d2a69";
const CL_E36_INTERRUPTED: &str = "msg_011Ci3e5t2J35jWcWTrFUH19";
const CL_E36_INTERRUPTED_REQUEST: &str = "req_011Ci3e5su6hJ28ZVhVgdifW";
const CL_E36_COMPLETED: &str = "msg_011Ci3e6nonerrA25RpZErpS";
const CL_E36_FORK_MESSAGE: &str = "msg_011Ci3e6vUey5pZ3bCTMH1Mn";

fn haiku_snapshot(
    message_id: &str,
    request_id: &str,
    stop_reason: Option<&str>,
    counters: ClaudeModelUsageCounters,
    iterations: Option<Vec<ClaudeModelUsageCounters>>,
) -> ClaudeModelUsageSnapshot {
    ClaudeModelUsageSnapshot {
        message_id: message_id.to_string(),
        request_id: Some(request_id.to_string()),
        model_id: Some(String::from("claude/claude-haiku-5-5")),
        stop_reason: stop_reason.map(str::to_string),
        counters,
        iterations,
    }
}

fn counters(
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
    five_minute_cache_write: u64,
    one_hour_cache_write: u64,
) -> ClaudeModelUsageCounters {
    ClaudeModelUsageCounters {
        input_tokens: Some(input),
        output_tokens: Some(output),
        cache_read_input_tokens: Some(cache_read),
        cache_creation_input_tokens: Some(cache_creation),
        cache_creation_5m_input_tokens: Some(five_minute_cache_write),
        cache_creation_1h_input_tokens: Some(one_hour_cache_write),
    }
}

fn cl_e36_fork_copy() -> ClaudeUsageRecordOrigin {
    ClaudeUsageRecordOrigin::ForkCopy {
        origin_session_id: CL_E36_ORIGINAL_SESSION.to_string(),
    }
}

#[test]
fn claude_model_usage_fork_copy_cl_e36_original_keeps_the_provisional_interrupted_snapshot() {
    let snapshots = usage_snapshots(
        claude_transcript_fixture("CL-E36-original"),
        ClaudeTranscriptKind::Main,
    );

    assert!(snapshots
        .iter()
        .all(|entry| entry.origin == ClaudeUsageRecordOrigin::Native));
    let interrupted: Vec<_> = snapshots
        .iter()
        .filter(|entry| entry.snapshot.message_id == CL_E36_INTERRUPTED)
        .map(|entry| entry.snapshot.clone())
        .collect();
    assert_eq!(
        interrupted,
        vec![haiku_snapshot(
            CL_E36_INTERRUPTED,
            CL_E36_INTERRUPTED_REQUEST,
            None,
            counters(2, 2, 18014, 93, 0, 93),
            None,
        )]
    );
}

#[test]
fn claude_model_usage_fork_copy_cl_e36_fork_keeps_copies_as_evidence_with_copied_counters() {
    let usage = read_usage_from(
        Cursor::new(claude_transcript_fixture("CL-E36-fork")),
        ClaudeTranscriptKind::Main,
    )
    .expect("fixture read succeeds");

    assert_eq!(
        usage.snapshots,
        vec![
            ClaudeTranscriptUsageSnapshot {
                agent_id: None,
                origin: cl_e36_fork_copy(),
                snapshot: haiku_snapshot(
                    CL_E36_INTERRUPTED,
                    CL_E36_INTERRUPTED_REQUEST,
                    None,
                    counters(0, 0, 0, 0, 0, 93),
                    None,
                ),
            },
            ClaudeTranscriptUsageSnapshot {
                agent_id: None,
                origin: cl_e36_fork_copy(),
                snapshot: haiku_snapshot(
                    CL_E36_COMPLETED,
                    "req_011Ci3e6nf7CJ7Er69UPzU2x",
                    Some("end_turn"),
                    counters(2, 3, 12350, 7932, 0, 7932),
                    Some(vec![counters(2, 3, 12350, 7932, 0, 7932)]),
                ),
            },
            ClaudeTranscriptUsageSnapshot {
                agent_id: None,
                origin: ClaudeUsageRecordOrigin::Native,
                snapshot: haiku_snapshot(
                    CL_E36_FORK_MESSAGE,
                    "req_011Ci3e6vPhN8XjYYXfXZ4cJ",
                    Some("end_turn"),
                    counters(2, 4, 15517, 4804, 0, 4804),
                    Some(vec![counters(2, 4, 15517, 4804, 0, 4804)]),
                ),
            },
        ]
    );
    assert_eq!(
        usage
            .invocation_times
            .into_iter()
            .map(|time| (time.agent_id, time.message_id, time.invocation_at_ms))
            .collect::<Vec<_>>(),
        vec![main_time(CL_E36_FORK_MESSAGE, 1_797_343_592_978)]
    );
}

fn with_session_ids(
    mut record: Value,
    session_id: Option<&str>,
    request_session_id: Option<&str>,
) -> Value {
    let object = record.as_object_mut().expect("record object");
    object.remove("sessionId");
    if let Some(session_id) = session_id {
        object.insert(String::from("sessionId"), json!(session_id));
    }
    if let Some(request_session_id) = request_session_id {
        object.insert(String::from("requestSessionId"), json!(request_session_id));
    }
    record
}

#[test]
fn claude_model_usage_fork_copy_requires_both_session_ids_present_and_different() {
    let native = ClaudeUsageRecordOrigin::Native;
    let copy_of = |session: &str| ClaudeUsageRecordOrigin::ForkCopy {
        origin_session_id: session.to_string(),
    };
    let cases = [
        (None, None, native.clone()),
        (Some("session-b"), None, native.clone()),
        (None, Some("session-a"), native.clone()),
        (Some("session-b"), Some("session-b"), native.clone()),
        (Some("session-b"), Some(" session-b "), native.clone()),
        (Some("session-b"), Some(""), native.clone()),
        (Some("  "), Some("session-a"), native.clone()),
        (Some("session-b"), Some("session-a"), copy_of("session-a")),
        (Some("session-b"), Some(" session-a "), copy_of("session-a")),
    ];

    for (session_id, request_session_id, expected) in cases {
        let record = with_session_ids(
            usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(9)),
            session_id,
            request_session_id,
        );
        let snapshots = usage_snapshots(jsonl(&[record]), ClaudeTranscriptKind::Main);

        assert_eq!(
            snapshots,
            vec![ClaudeTranscriptUsageSnapshot {
                agent_id: None,
                origin: expected,
                snapshot: opus_snapshot("msg_a", Some("req_a"), Some("end_turn"), 9),
            }],
            "sessionId {session_id:?}, requestSessionId {request_session_id:?}"
        );
    }
}

#[test]
fn claude_model_usage_fork_copy_records_yield_no_invocation_time_even_when_earlier() {
    let copy = at(
        with_session_ids(
            usage_record("msg_a", Some("req_a"), None, &full_usage(2)),
            Some("session-b"),
            Some("session-a"),
        ),
        json!("2026-12-04T10:00:00.000Z"),
    );
    let native = at(
        usage_record("msg_b", Some("req_b"), Some("end_turn"), &full_usage(5)),
        json!("2026-12-04T10:00:05.000Z"),
    );

    assert_eq!(
        invocation_times(jsonl(&[copy, native]), ClaudeTranscriptKind::Main),
        vec![main_time("msg_b", T0_MS + 5_000)]
    );
}

fn model_call_facts(transcript: Vec<u8>) -> Vec<ClaudeModelCallFact> {
    read_model_call_records_from(Cursor::new(transcript)).expect("model_call records")
}

fn sent_record(uuid: &str, parent_uuid: Option<&str>, model: &str) -> Value {
    json!({
        "type": "attachment",
        "uuid": uuid,
        "parentUuid": parent_uuid,
        "attachment": {"type": "model_call", "source": "compact", "sent": {"model": model}}
    })
}

fn prompt_record(uuid: &str, parent_uuid: &str) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "parentUuid": parent_uuid,
        "message": {"content": "summarize"}
    })
}

fn came_record(uuid: &str, parent_uuid: &str, came: &Value) -> Value {
    json!({
        "type": "attachment",
        "uuid": uuid,
        "parentUuid": parent_uuid,
        "attachment": {"type": "model_call", "source": "compact", "came": came}
    })
}

fn answered(request_id: &str, output: u64) -> Value {
    json!({
        "requestId": request_id,
        "isAborted": false,
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": output}
    })
}

fn compaction_fact(
    request_id: Option<&str>,
    model_id: Option<&str>,
    counters: ClaudeModelUsageCounters,
) -> ClaudeModelCallFact {
    ClaudeModelCallFact {
        source: Some(ClaudeModelCallSource::Compact),
        request_id: request_id.map(str::to_string),
        is_aborted: Some(false),
        stop_reason: Some(String::from("end_turn")),
        model_id: model_id.map(str::to_string),
        counters,
        iterations: None,
    }
}

fn input_output(input: u64, output: u64) -> ClaudeModelUsageCounters {
    ClaudeModelUsageCounters {
        input_tokens: Some(input),
        output_tokens: Some(output),
        ..ClaudeModelUsageCounters::default()
    }
}

const HAIKU: &str = "claude/claude-haiku-5-5";
const OPUS: &str = "claude/claude-opus-5-5";

#[test]
fn claude_model_call_cl_e36_and_cl_e31_compaction_records_yield_one_fact_per_came() {
    for (fixture, request_id, usage) in [
        (
            "CL-E36-model-calls",
            "req_011Ci3e69wkd1JTxkxKb12F1",
            counters(1895, 1775, 18107, 390, 390, 0),
        ),
        (
            "CL-E31-model-calls",
            "req_011Ci3dt4obkYBF1mfw6ZcHd",
            counters(1895, 1107, 19867, 29, 29, 0),
        ),
    ] {
        assert_eq!(
            model_call_facts(claude_transcript_fixture(fixture)),
            vec![ClaudeModelCallFact {
                source: Some(ClaudeModelCallSource::Compact),
                request_id: Some(request_id.to_string()),
                is_aborted: Some(false),
                stop_reason: Some(String::from("end_turn")),
                model_id: Some(HAIKU.to_string()),
                counters: usage.clone(),
                iterations: Some(vec![usage]),
            }],
            "fixture {fixture}"
        );
    }
}

#[test]
fn claude_model_call_without_reachable_sent_record_keeps_model_absent() {
    let facts = model_call_facts(jsonl(&[
        prompt_record("u1", "missing-sent"),
        came_record("c1", "u1", &answered("req_1", 3)),
    ]));

    assert_eq!(
        facts,
        vec![compaction_fact(Some("req_1"), None, input_output(10, 3))]
    );
}

#[test]
fn claude_model_call_with_missing_sent_record_does_not_borrow_the_previous_call_model() {
    let facts = model_call_facts(jsonl(&[
        sent_record("s1", None, "claude-haiku-5-5"),
        prompt_record("u1", "s1"),
        came_record("c1", "u1", &answered("req_1", 3)),
        prompt_record("u2", "c1"),
        came_record("c2", "u2", &answered("req_2", 4)),
    ]));

    assert_eq!(
        facts,
        vec![
            compaction_fact(Some("req_1"), Some(HAIKU), input_output(10, 3)),
            compaction_fact(Some("req_2"), None, input_output(10, 4)),
        ]
    );
}

#[test]
fn claude_model_call_follows_the_nearest_sent_record_per_call() {
    let facts = model_call_facts(jsonl(&[
        sent_record("s1", None, "claude-haiku-5-5"),
        prompt_record("u1", "s1"),
        came_record("c1", "u1", &answered("req_1", 3)),
        sent_record("s2", Some("c1"), "claude-opus-5-5"),
        prompt_record("u2", "s2"),
        came_record("c2", "u2", &answered("req_2", 4)),
    ]));

    assert_eq!(
        facts,
        vec![
            compaction_fact(Some("req_1"), Some(HAIKU), input_output(10, 3)),
            compaction_fact(Some("req_2"), Some(OPUS), input_output(10, 4)),
        ]
    );
}

#[test]
fn claude_model_call_parent_cycle_ends_without_a_model() {
    let facts = model_call_facts(jsonl(&[
        prompt_record("u1", "u2"),
        prompt_record("u2", "u1"),
        came_record("c1", "u1", &answered("req_1", 3)),
    ]));

    assert_eq!(
        facts,
        vec![compaction_fact(Some("req_1"), None, input_output(10, 3))]
    );
}

#[test]
fn claude_model_call_missing_request_id_outcome_and_counters_stay_absent() {
    let facts = model_call_facts(jsonl(&[
        sent_record("s1", None, "claude-haiku-5-5"),
        came_record(
            "c1",
            "s1",
            &json!({"usage": {"output_tokens": 7, "cache_creation": {"ephemeral_1h_input_tokens": 4}}}),
        ),
        came_record("c2", "s1", &json!({"requestId": "  ", "isAborted": true})),
    ]));

    assert_eq!(
        facts,
        vec![
            ClaudeModelCallFact {
                source: Some(ClaudeModelCallSource::Compact),
                request_id: None,
                is_aborted: None,
                stop_reason: None,
                model_id: Some(HAIKU.to_string()),
                counters: ClaudeModelUsageCounters {
                    output_tokens: Some(7),
                    cache_creation_1h_input_tokens: Some(4),
                    ..ClaudeModelUsageCounters::default()
                },
                iterations: None,
            },
            ClaudeModelCallFact {
                source: Some(ClaudeModelCallSource::Compact),
                request_id: None,
                is_aborted: Some(true),
                stop_reason: None,
                model_id: Some(HAIKU.to_string()),
                counters: ClaudeModelUsageCounters::default(),
                iterations: None,
            },
        ]
    );
}

#[test]
fn claude_model_call_source_other_than_compact_is_kept_and_missing_source_stays_absent() {
    let mut other = came_record("c1", "none", &answered("req_1", 3));
    other["attachment"]["source"] = json!("title");
    let mut unsourced = came_record("c2", "none", &answered("req_2", 4));
    unsourced["attachment"]
        .as_object_mut()
        .expect("attachment")
        .remove("source");

    let sources: Vec<_> = model_call_facts(jsonl(&[other, unsourced]))
        .into_iter()
        .map(|fact| fact.source)
        .collect();

    assert_eq!(
        sources,
        vec![
            Some(ClaudeModelCallSource::Other(String::from("title"))),
            None
        ]
    );
}

fn padded_came_record(uuid: &str, request_id: &str, length: usize) -> String {
    let mut record = came_record(uuid, "none", &answered(request_id, 1));
    record["pad"] = json!("");
    let empty = record.to_string();
    record["pad"] = json!("x".repeat(length - empty.len()));
    let record = record.to_string();
    assert_eq!(record.len(), length);
    record
}

#[test]
fn claude_model_call_skips_unreadable_and_foreign_records_and_keeps_reading() {
    let mut not_an_attachment = came_record("c0", "none", &answered("req_assistant", 1));
    not_an_attachment["type"] = json!("assistant");
    let mut queued_command = came_record("q1", "none", &answered("req_queued", 1));
    queued_command["attachment"]["type"] = json!("queued_command");
    let lines = [
        String::from("{not json"),
        padded_came_record("c_over", "req_over", CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 1),
        padded_came_record("c_cap", "req_cap", CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES),
        not_an_attachment.to_string(),
        queued_command.to_string(),
        json!({"type": "attachment", "uuid": "bad", "attachment": {"type": "model_call", "came": "not an object"}})
            .to_string(),
        came_record("c1", "none", &answered("req_1", 3)).to_string(),
    ];
    let mut transcript = lines.join("\n").into_bytes();
    transcript.push(b'\n');
    transcript.extend_from_slice(
        came_record("c_partial", "none", &answered("req_partial", 1))
            .to_string()
            .as_bytes(),
    );

    let request_ids: Vec<_> = model_call_facts(transcript)
        .into_iter()
        .map(|fact| fact.request_id)
        .collect();

    assert_eq!(
        request_ids,
        vec![Some(String::from("req_cap")), Some(String::from("req_1"))]
    );
}

#[test]
fn claude_model_call_open_and_read_failures_are_typed_errors() {
    let dir = tempfile::tempdir().expect("temp dir");
    let missing = dir.path().join("calls.jsonl.record");
    let open_error =
        read_claude_model_call_records(&missing).expect_err("missing file must surface an error");
    assert!(
        matches!(&open_error, ClaudeTranscriptReadError::Open { path, .. } if *path == missing),
        "unexpected error: {open_error:?}"
    );

    let read_error = read_model_call_records_from(FailingReader)
        .expect_err("failing reader must surface an error");
    assert!(
        matches!(read_error, ClaudeTranscriptReadError::Read(_)),
        "unexpected error: {read_error:?}"
    );
}
