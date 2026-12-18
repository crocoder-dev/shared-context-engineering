use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use chrono::DateTime;
use serde_json::{json, Value};

use super::capture_claude_observation_at;
use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::hooks::claude_fixture::claude_transcript_fixture;
use crate::services::hooks::claude_transcript::request_attribution_tests::CORRELATION_MATRIX;

const CL_E31_B_SESSION: &str = "ab49d647-59df-494a-83d1-6bfb7d0840ca";
const CL_E31_B_AGENT: &str = "a2064ec8d17ac8933";
const CL_E36_ORIGINAL_SESSION: &str = "6d82e3ff-8abb-427b-a1ed-bc5f7a8d2a69";
const CL_E36_FORK_SESSION: &str = "9e9439ec-07f3-444f-9a58-f54b8e911b1d";
const CL_E36_COMPACTION_REQUEST: &str = "req_011Ci3e69wkd1JTxkxKb12F1";
const CL_E36_FORK_MESSAGE: &str = "msg_011Ci3e6vUey5pZ3bCTMH1Mn";
const CL_E36_COPIED_MESSAGES: [&str; 2] = [
    "msg_011Ci3e5t2J35jWcWTrFUH19",
    "msg_011Ci3e6nonerrA25RpZErpS",
];

const MAIN_FIXTURES: &[(&str, &str)] = &[
    ("CL-E31-A", "bf9cb259-174f-4970-ba24-7880ff7a0ad2"),
    ("CL-E31-B", CL_E31_B_SESSION),
    ("CL-E31-C", "7baf5eca-29fa-499c-b635-7721374b100b"),
    ("CL-E31-E-fork", "af5f5b50-a931-4d4b-ae62-09dca160ae52"),
    ("CL-E31-I", "f6b45be3-1bd9-46e1-b208-af6517c91df9"),
    ("CL-E36-original", CL_E36_ORIGINAL_SESSION),
    ("CL-E36-fork", CL_E36_FORK_SESSION),
];

#[derive(Debug)]
struct ExecutionRow {
    session_id: String,
    agent_id: Option<String>,
    payload: Value,
}

struct Harness {
    dir: tempfile::TempDir,
    next_observed_at_ms: std::cell::Cell<i64>,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
            .await
            .expect("repository database");
        Self {
            dir,
            next_observed_at_ms: std::cell::Cell::new(1_000),
        }
    }

    fn db_path(&self) -> PathBuf {
        self.dir.path().join("agent-trace.db")
    }

    fn main_transcript(&self, session_id: &str) -> PathBuf {
        self.dir
            .path()
            .join("project")
            .join(format!("{session_id}.jsonl"))
    }

    fn subagents_dir(&self, session_id: &str) -> PathBuf {
        self.dir
            .path()
            .join("project")
            .join(session_id)
            .join("subagents")
    }

    fn write(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        std::fs::write(path, bytes).expect("fixture file");
    }

    fn write_main_fixture(&self, session_id: &str, fixture: &str) {
        Self::write(
            &self.main_transcript(session_id),
            &claude_transcript_fixture(fixture),
        );
    }

    fn write_main_records(&self, session_id: &str, records: &[Value]) {
        Self::write(&self.main_transcript(session_id), &jsonl(records));
    }

    fn write_model_call_records(&self, session_id: &str, name: &str, bytes: &[u8]) {
        let path = self
            .subagents_dir(session_id)
            .join("model-calls")
            .join(format!("{name}.record"));
        Self::write(&path, bytes);
    }

    fn hook(&self, event: &str, session_id: &str) -> Value {
        json!({
            "hook_event_name": event,
            "session_id": session_id,
            "transcript_path": self.main_transcript(session_id).to_string_lossy(),
        })
    }

    fn prompt_hook(&self, event: &str, session_id: &str, prompt_id: &str) -> Value {
        let mut payload = self.hook(event, session_id);
        payload["prompt_id"] = json!(prompt_id);
        payload
    }

    async fn run(&self, payload: &Value) {
        let observed_at_ms = self.next_observed_at_ms.get();
        self.next_observed_at_ms.set(observed_at_ms + 1);
        let output = capture_claude_observation_at(&self.db_path(), payload, observed_at_ms).await;
        assert_eq!(output, "");
    }

    async fn execution_rows(&self) -> Vec<ExecutionRow> {
        RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(self.db_path())
            .await
            .expect("open repository database")
            .query_map(
                "SELECT session_id, agent_id, harness, payload FROM agent_observations \
                 WHERE observation_id LIKE 'exec-%' ORDER BY id ASC",
                (),
                |row| {
                    assert_eq!(row.get::<String>(2)?, "claude");
                    Ok(ExecutionRow {
                        session_id: row.get(0)?,
                        agent_id: row.get(1)?,
                        payload: serde_json::from_str(&row.get::<String>(3)?)?,
                    })
                },
            )
            .await
            .expect("execution rows")
    }

    async fn payloads_of_type(&self, observation_type: &str) -> Vec<Value> {
        self.execution_rows()
            .await
            .into_iter()
            .map(|row| row.payload)
            .filter(|payload| payload["type"] == observation_type)
            .collect()
    }
}

fn jsonl(records: &[Value]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for record in records {
        serde_json::to_writer(&mut bytes, record).expect("record serializes");
        bytes.push(b'\n');
    }
    bytes
}

fn rfc3339_ms(timestamp: &str) -> i64 {
    DateTime::parse_from_rfc3339(timestamp)
        .expect("RFC 3339 timestamp")
        .timestamp_millis()
}

fn api_message(native_id: &str) -> Value {
    json!({"harness": "claude", "source": "api_message", "native_id": native_id})
}

fn claude_turn(prompt_id: &str) -> Value {
    json!({"harness": "claude", "prompt_id": prompt_id})
}

fn native_ids(payloads: &[Value]) -> BTreeSet<String> {
    payloads
        .iter()
        .map(|payload| {
            payload["request"]["native_id"]
                .as_str()
                .expect("native id")
                .to_string()
        })
        .collect()
}

fn links(payloads: &[Value]) -> BTreeSet<(String, String)> {
    payloads
        .iter()
        .map(|payload| {
            (
                payload["request"]["native_id"]
                    .as_str()
                    .expect("native id")
                    .to_string(),
                payload["turn"]["prompt_id"]
                    .as_str()
                    .expect("prompt id")
                    .to_string(),
            )
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_fixture_replays_store_the_correlation_matrix_requests_once() {
    for (fixture, session_id) in MAIN_FIXTURES {
        let harness = Harness::new().await;
        harness.write_main_fixture(session_id, fixture);
        let mut session_end = harness.hook("SessionEnd", session_id);
        session_end["reason"] = json!("other");

        harness.run(&harness.hook("Stop", session_id)).await;
        let first_capture = harness.execution_rows().await.len();
        for payload in [
            harness.hook("Stop", session_id),
            harness.hook("StopFailure", session_id),
            harness.hook("UserPromptSubmit", session_id),
            session_end,
        ] {
            harness.run(&payload).await;
        }
        let rows = harness.execution_rows().await;
        assert_eq!(rows.len(), first_capture, "{fixture}: replays add no row");

        let native: Vec<_> = CORRELATION_MATRIX
            .iter()
            .filter(|expected| expected.fixture == *fixture && expected.fork_copy_of.is_none())
            .collect();
        let ended = harness.payloads_of_type("request_ended").await;
        let linked = harness.payloads_of_type("request_turn_linked").await;
        assert_eq!(
            native_ids(&ended),
            native
                .iter()
                .map(|expected| expected.message_id.to_string())
                .collect(),
            "{fixture}: one request per native message, none for fork copies"
        );
        assert_eq!(
            links(&linked),
            native
                .iter()
                .filter_map(|expected| Some((
                    expected.message_id.to_string(),
                    expected.prompt_id?.to_string()
                )))
                .collect(),
            "{fixture}: links"
        );
        assert_eq!(
            linked.len(),
            links(&linked).len(),
            "{fixture}: one link row per link"
        );
        for expected in native {
            let payload = ended
                .iter()
                .find(|payload| payload["request"] == api_message(expected.message_id))
                .expect("request row");
            let context = format!("{fixture} {}", expected.message_id);
            assert_eq!(payload["kind"], "assistant_message", "{context}");
            assert_eq!(
                payload["api_request_id"], expected.api_request_id,
                "{context}"
            );
            assert_eq!(
                payload["provider_request_id"], expected.provider_request_id,
                "{context}"
            );
            assert_eq!(
                payload.get("started_at_ms").and_then(Value::as_i64),
                expected.started_at.map(rfc3339_ms),
                "{context}"
            );
            assert_eq!(payload.get("response_id"), None, "{context}");
        }
        for row in &rows {
            assert_eq!(row.session_id, format!("cc_{session_id}"), "{fixture}");
            assert_eq!(row.agent_id, None, "{fixture}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_subagent_requests_keep_their_agent_and_link_to_the_spawning_prompt() {
    let harness = Harness::new().await;
    harness.write_main_records(CL_E31_B_SESSION, &[]);
    let subagent_transcript = harness
        .subagents_dir(CL_E31_B_SESSION)
        .join(format!("agent-{CL_E31_B_AGENT}.jsonl"));
    Harness::write(
        &subagent_transcript,
        &claude_transcript_fixture("CL-E31-B-subagent"),
    );
    let mut subagent_stop = harness.prompt_hook(
        "SubagentStop",
        CL_E31_B_SESSION,
        "ee80230a-4969-4ce0-aa35-f71046ddfe0c",
    );
    subagent_stop["agent_id"] = json!(CL_E31_B_AGENT);
    subagent_stop["agent_transcript_path"] = json!(subagent_transcript.to_string_lossy());
    let mut session_end = harness.hook("SessionEnd", CL_E31_B_SESSION);
    session_end["reason"] = json!("other");

    harness.run(&subagent_stop).await;
    harness.run(&session_end).await;

    let expected: Vec<_> = CORRELATION_MATRIX
        .iter()
        .filter(|expected| expected.fixture == "CL-E31-B-subagent")
        .collect();
    let rows = harness.execution_rows().await;
    assert_eq!(rows.len(), 2 * expected.len(), "{rows:?}");
    assert!(rows
        .iter()
        .all(|row| row.agent_id.as_deref() == Some(CL_E31_B_AGENT)));
    assert!(rows.iter().all(|row| row.payload["type"] != "turn_ended"));
    let linked: Vec<_> = rows
        .iter()
        .filter(|row| row.payload["type"] == "request_turn_linked")
        .map(|row| row.payload.clone())
        .collect();
    assert_eq!(
        links(&linked),
        expected
            .iter()
            .map(|expected| (
                expected.message_id.to_string(),
                expected.prompt_id.expect("attributed").to_string()
            ))
            .collect()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_request_fields_follow_the_claude_mapping() {
    let session_id = "session-mapping";
    let harness = Harness::new().await;
    let cache_usage = |output_tokens: u64| {
        json!({
            "input_tokens": 3,
            "output_tokens": output_tokens,
            "cache_read_input_tokens": 100,
            "cache_creation_input_tokens": 50,
            "cache_creation": {"ephemeral_5m_input_tokens": 20, "ephemeral_1h_input_tokens": 30},
            "iterations": [{"input_tokens": 3, "output_tokens": output_tokens}],
        })
    };
    let assistant = |uuid: &str, parent: &str, message_id: &str, stop: Value, output: u64| {
        json!({
            "type": "assistant",
            "uuid": uuid,
            "parentUuid": parent,
            "requestRef": format!("ar-{message_id}"),
            "requestId": format!("req-{message_id}"),
            "message": {
                "id": message_id,
                "model": "claude-opus-5-5",
                "stop_reason": stop,
                "usage": cache_usage(output),
            },
        })
    };
    harness.write_main_records(
        session_id,
        &[
            json!({"type": "user", "uuid": "u-1", "parentUuid": null,
                   "promptId": "prompt-1", "turnPromptId": "prompt-1"}),
            json!({"type": "api-request", "id": "ar-msg_linked",
                   "timestamp": "2026-12-15T14:00:00.250Z"}),
            assistant("a-1", "u-1", "msg_linked", Value::Null, 1),
            assistant("a-2", "a-1", "msg_linked", json!("end_turn"), 9),
            assistant("a-3", "gone", "msg_orphan", json!("end_turn"), 4),
        ],
    );

    harness.run(&harness.hook("Stop", session_id)).await;

    let counters = |output_tokens: u64| {
        json!({
            "input_tokens": 3,
            "output_tokens": output_tokens,
            "cache_read_tokens": 100,
            "cache_write_tokens": 50,
        })
    };
    let ended =
        |native_id: &str, outcome: &str, started_at_ms: Option<i64>, state: &str, output: u64| {
            let mut usage = counters(output);
            usage["state"] = json!(state);
            let mut payload = json!({
                "type": "request_ended",
                "request": api_message(native_id),
                "kind": "assistant_message",
                "model_id": "claude/claude-opus-5-5",
                "outcome": outcome,
                "api_request_id": format!("ar-{native_id}"),
                "provider_request_id": format!("req-{native_id}"),
                "usage": usage,
            });
            if let Some(started_at_ms) = started_at_ms {
                payload["started_at_ms"] = json!(started_at_ms);
            }
            payload
        };
    let started_at_ms = Some(rfc3339_ms("2026-12-15T14:00:00.250Z"));
    let payloads: Vec<Value> = harness
        .execution_rows()
        .await
        .into_iter()
        .map(|row| row.payload)
        .collect();
    assert_eq!(
        payloads,
        vec![
            ended("msg_linked", "unknown", started_at_ms, "provisional", 1),
            ended("msg_linked", "completed", started_at_ms, "final", 9),
            ended("msg_orphan", "completed", None, "final", 4),
            json!({
                "type": "request_turn_linked",
                "request": api_message("msg_linked"),
                "turn": claude_turn("prompt-1"),
            }),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_provisional_and_final_snapshots_share_one_request_key() {
    let session_id = "session-supersession";
    let harness = Harness::new().await;
    let prompt = json!({"type": "user", "uuid": "u-1", "parentUuid": null,
                        "promptId": "prompt-1", "turnPromptId": "prompt-1"});
    let snapshot = |uuid: &str, parent: &str, stop: Value, output_tokens: u64| {
        json!({
            "type": "assistant",
            "uuid": uuid,
            "parentUuid": parent,
            "message": {
                "id": "msg_streamed",
                "model": "claude-opus-5-5",
                "stop_reason": stop,
                "usage": {"input_tokens": 7, "output_tokens": output_tokens},
            },
        })
    };
    let provisional = snapshot("a-1", "u-1", Value::Null, 2);
    let final_snapshot = snapshot("a-2", "a-1", json!("end_turn"), 40);

    harness.write_main_records(session_id, &[prompt.clone(), provisional.clone()]);
    harness
        .run(&harness.prompt_hook("UserPromptSubmit", session_id, "prompt-1"))
        .await;
    harness.write_main_records(session_id, &[prompt, provisional, final_snapshot]);
    harness.run(&harness.hook("Stop", session_id)).await;
    harness.run(&harness.hook("Stop", session_id)).await;

    let ended = harness.payloads_of_type("request_ended").await;
    assert_eq!(ended.len(), 2, "both snapshots stay stored: {ended:#?}");
    let (first, second) = (&ended[0], &ended[1]);
    assert_eq!(first["request"], api_message("msg_streamed"));
    assert_eq!(second["request"], first["request"]);
    assert_eq!(second["kind"], first["kind"]);
    assert_eq!(second["model_id"], first["model_id"]);
    assert_eq!(
        (&first["usage"]["state"], &first["usage"]["output_tokens"]),
        (&json!("provisional"), &json!(2))
    );
    assert_eq!(
        (&second["usage"]["state"], &second["usage"]["output_tokens"]),
        (&json!("final"), &json!(40))
    );
    assert_eq!(
        harness.payloads_of_type("request_turn_linked").await,
        vec![json!({
            "type": "request_turn_linked",
            "request": api_message("msg_streamed"),
            "turn": claude_turn("prompt-1"),
        })]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_turn_facts_come_only_from_prompt_stop_and_interrupt() {
    let session_id = "session-turns";
    let harness = Harness::new().await;
    harness.write_main_records(session_id, &[]);
    let mut interrupt = harness.prompt_hook("Interrupt", session_id, "prompt-2");
    interrupt["source"] = json!("user");
    interrupt["reason"] = json!("stop");
    interrupt["via"] = json!("client");
    let mut subagent_stop = harness.prompt_hook("SubagentStop", session_id, "prompt-1");
    subagent_stop["agent_id"] = json!("agent-1");

    for payload in [
        harness.prompt_hook("UserPromptSubmit", session_id, "prompt-1"),
        harness.prompt_hook("UserPromptSubmit", session_id, "prompt-1"),
        subagent_stop,
        harness.prompt_hook("PostToolUse", session_id, "prompt-1"),
        harness.prompt_hook("Stop", session_id, "prompt-1"),
        harness.prompt_hook("UserPromptSubmit", session_id, "prompt-2"),
        interrupt,
        harness.prompt_hook("UserPromptSubmit", session_id, "prompt-3"),
        harness.prompt_hook("StopFailure", session_id, "prompt-3"),
        harness.hook("UserPromptSubmit", session_id),
        harness.hook("Stop", session_id),
        harness.prompt_hook("UserPromptSubmit", session_id, "  "),
    ] {
        harness.run(&payload).await;
    }

    let rows = harness.execution_rows().await;
    assert!(rows
        .iter()
        .all(|row| row.session_id == "cc_session-turns" && row.agent_id.is_none()));
    assert_eq!(
        rows.into_iter().map(|row| row.payload).collect::<Vec<_>>(),
        vec![
            json!({"type": "turn_started", "turn": claude_turn("prompt-1")}),
            json!({"type": "turn_ended", "turn": claude_turn("prompt-1"), "outcome": "completed"}),
            json!({"type": "turn_started", "turn": claude_turn("prompt-2")}),
            json!({"type": "turn_ended", "turn": claude_turn("prompt-2"), "outcome": "interrupted"}),
            json!({"type": "turn_started", "turn": claude_turn("prompt-3")}),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_compaction_call_is_one_unlinked_model_call_request() {
    let harness = Harness::new().await;
    harness.write_main_fixture(CL_E36_ORIGINAL_SESSION, "CL-E36-original");
    harness.write_model_call_records(
        CL_E36_ORIGINAL_SESSION,
        "compact",
        &claude_transcript_fixture("CL-E36-model-calls"),
    );
    let mut post_compact = harness.hook("PostCompact", CL_E36_ORIGINAL_SESSION);
    post_compact["trigger"] = json!("manual");
    let mut session_end = harness.hook("SessionEnd", CL_E36_ORIGINAL_SESSION);
    session_end["reason"] = json!("other");

    for payload in [
        post_compact.clone(),
        harness.hook("Stop", CL_E36_ORIGINAL_SESSION),
        post_compact,
        session_end,
    ] {
        harness.run(&payload).await;
    }

    let model_call = json!({
        "harness": "claude",
        "source": "model_call",
        "native_id": CL_E36_COMPACTION_REQUEST,
    });
    let rows = harness.execution_rows().await;
    let model_call_rows: Vec<_> = rows
        .iter()
        .filter(|row| row.payload["request"] == model_call)
        .collect();
    assert_eq!(model_call_rows.len(), 1, "{rows:?}");
    assert_eq!(model_call_rows[0].agent_id, None);
    assert_eq!(
        model_call_rows[0].payload,
        json!({
            "type": "request_ended",
            "request": model_call,
            "kind": "compact",
            "model_id": "claude/claude-haiku-5-5",
            "outcome": "completed",
            "usage": {
                "state": "final",
                "input_tokens": 1895,
                "output_tokens": 1775,
                "cache_read_tokens": 18107,
                "cache_write_tokens": 390,
            },
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_model_call_records_keep_native_source_and_never_invent_an_id() {
    let session_id = "session-model-calls";
    let harness = Harness::new().await;
    harness.write_main_records(session_id, &[]);
    let came = |uuid: &str, source: Value, request_id: Value, aborted: Value, stop: Value| {
        let mut attachment = json!({
            "type": "model_call",
            "came": {
                "requestId": request_id,
                "isAborted": aborted,
                "stop_reason": stop,
                "usage": {"input_tokens": 5, "output_tokens": 2},
            },
        });
        if !source.is_null() {
            attachment["source"] = source;
        }
        json!({"type": "attachment", "uuid": uuid, "parentUuid": null, "attachment": attachment})
    };
    harness.write_model_call_records(
        session_id,
        "calls",
        &jsonl(&[
            came(
                "c-1",
                json!("compact"),
                json!("req_aborted"),
                json!(true),
                json!("end_turn"),
            ),
            came(
                "c-2",
                Value::Null,
                json!("req_unsourced"),
                json!(false),
                Value::Null,
            ),
            came(
                "c-3",
                json!("side_question"),
                json!("req_side"),
                Value::Null,
                json!("end_turn"),
            ),
            came(
                "c-4",
                json!("compact"),
                Value::Null,
                json!(false),
                json!("end_turn"),
            ),
        ]),
    );

    harness.run(&harness.hook("Stop", session_id)).await;

    let usage = |state: &str| json!({"state": state, "input_tokens": 5, "output_tokens": 2});
    let ended = |native_id: &str, kind: &str, outcome: &str, state: &str| {
        json!({
            "type": "request_ended",
            "request": {"harness": "claude", "source": "model_call", "native_id": native_id},
            "kind": kind,
            "outcome": outcome,
            "usage": usage(state),
        })
    };
    assert_eq!(
        harness
            .execution_rows()
            .await
            .into_iter()
            .map(|row| row.payload)
            .collect::<Vec<_>>(),
        vec![
            ended("req_aborted", "compact", "cancelled", "provisional"),
            ended("req_unsourced", "model_call", "unknown", "provisional"),
            ended("req_side", "side_question", "completed", "final"),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_execution_fork_capture_stores_no_request_for_copied_messages() {
    let harness = Harness::new().await;
    harness.write_main_fixture(CL_E36_FORK_SESSION, "CL-E36-fork");

    harness
        .run(&harness.hook("Stop", CL_E36_FORK_SESSION))
        .await;

    let rows = harness.execution_rows().await;
    for row in &rows {
        assert_eq!(
            row.payload["request"]["native_id"], CL_E36_FORK_MESSAGE,
            "{rows:?}"
        );
    }
    let serialized =
        serde_json::to_string(&rows.iter().map(|row| &row.payload).collect::<Vec<_>>())
            .expect("rows serialize");
    for copied in CL_E36_COPIED_MESSAGES {
        assert!(!serialized.contains(copied), "{copied} must not be stored");
    }
    assert_eq!(
        rows.iter()
            .map(|row| row.payload["type"].as_str().expect("type"))
            .collect::<Vec<_>>(),
        ["request_ended", "request_turn_linked"]
    );
}
