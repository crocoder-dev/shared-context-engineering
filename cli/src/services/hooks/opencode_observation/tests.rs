use std::sync::Mutex;

use serde_json::{json, Value};

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_export::AgentTraceExportReader;
use crate::services::error::CliError;
use crate::services::hooks::{
    parse_conversation_trace_request, persist_conversation_trace_request,
};
use crate::services::observability::traits::Logger;

const OPENCODE_FIXTURE: &str =
    include_str!("../../agent_trace_export/fixtures/execution_observations/opencode.jsonl");

const ROOT: &str = "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ";
const ROOT_USER: &str = "msg_27107f4360018AimcfpYM67krP";
const ROOT_STEP: &str = "msg_27107f587001tEg2OxfcyAwLa7";
const CHILD: &str = "ses_d8ef8002dffexERRuE2b6CdcDz";
const CHILD_STEP: &str = "msg_271081391001HO7JIIF3y8lBkb";
const COMPACTED: &str = "ses_d8eef9d63ffeDHpBrz3NL7olXe";
const AUTO_COMPACTED: &str = "ses_d5b16ac4cffeBakSz4LlyXf05U";
const INTERRUPTED: &str = "ses_d8ef43764ffeBY3L3e702TSQND";
const INTERRUPTED_USER: &str = "msg_2710bc8b4001RNKlhr7Hp1Vr3j";
const INTERRUPTED_STEP: &str = "msg_2710bca0d0010ojsZgZQ7OUUD5";

#[derive(Default)]
struct RecordingLogger(Mutex<Vec<String>>);

impl RecordingLogger {
    fn record(&self, event_id: &str, fields: &[(&str, &str)], session_id: Option<&str>) {
        let fields: Vec<&str> = fields.iter().map(|(_, value)| *value).collect();
        self.0.lock().expect("log lock").push(format!(
            "{} {} {}",
            event_id.trim_start_matches("sce.hooks.conversation_trace."),
            fields.join(" "),
            session_id.unwrap_or("-")
        ));
    }
}

impl Logger for RecordingLogger {
    fn info(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn debug(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn warn(&self, event_id: &str, _: &str, fields: &[(&str, &str)], session_id: Option<&str>) {
        self.record(event_id, fields, session_id);
    }
    fn error(&self, event_id: &str, _: &str, fields: &[(&str, &str)], session_id: Option<&str>) {
        self.record(event_id, fields, session_id);
    }
    fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
}

struct Fixture {
    _dir: tempfile::TempDir,
    db: RepositoryAgentTraceDb,
    logger: RecordingLogger,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
            .await
            .expect("repository database");
        Self {
            _dir: dir,
            db,
            logger: RecordingLogger::default(),
        }
    }

    async fn send(&mut self, tool_name: &str, payloads: &[Value]) -> String {
        let envelope = json!({"tool_name": tool_name, "payloads": payloads});
        let request = parse_conversation_trace_request(&envelope.to_string()).expect("request");
        persist_conversation_trace_request(&mut self.db, &request, Some(&self.logger))
            .await
            .expect("batch")
    }

    fn log(&self) -> Vec<String> {
        self.logger.0.lock().expect("log lock").clone()
    }

    async fn exported_rows(&self) -> Vec<Value> {
        AgentTraceExportReader::new(&self.db, &self.logger)
            .read_agent_observations_after(0, 100)
            .await
            .expect("exported observations")
            .into_iter()
            .map(|row| without_capture_columns(serde_json::to_value(row).expect("row JSON")))
            .collect()
    }

    async fn payloads(&self) -> Vec<Value> {
        self.db
            .query_map(
                "SELECT payload FROM agent_observations ORDER BY id ASC",
                (),
                |row| row.get::<String>(0).map_err(Into::into),
            )
            .await
            .expect("agent_observations rows")
            .iter()
            .map(|payload| serde_json::from_str(payload).expect("JSON"))
            .collect()
    }

    async fn message_ids(&self) -> Vec<String> {
        self.db
            .query_map("SELECT message_id FROM messages ORDER BY id", (), |row| {
                row.get::<String>(0).map_err(Into::into)
            })
            .await
            .expect("messages rows")
    }
}

fn fact(session_id: &str, kind: &str, fields: &Value) -> Value {
    let mut item = json!({"type": "execution", "session_id": session_id, "kind": kind});
    for (key, value) in fields.as_object().expect("fact fields") {
        item[key] = value.clone();
    }
    item
}

fn message(message_id: &str) -> Value {
    json!({
        "type": "message", "session_id": ROOT, "message_id": message_id,
        "role": "assistant", "generated_at_unix_ms": 1,
    })
}

fn turn(session_id: &str, first_user_message_id: &str) -> Value {
    json!({"session_id": session_id, "first_user_message_id": first_user_message_id})
}

fn tokens(input: u64, output: u64, reasoning: u64, cache_read: u64) -> Value {
    json!({
        "input": input, "output": output, "reasoning": reasoning,
        "cache": {"read": cache_read, "write": 0},
    })
}

/// The facts of the native OC-E18, OC-E20, OC-E21, and OC-E39 events that `opencode.jsonl`
/// describes, in row order.
#[allow(clippy::too_many_lines)]
fn fixture_facts() -> Vec<Value> {
    let flash =
        json!({"id": "deepseek-v4.1-flash-free", "providerID": "opencode", "variant": "default"});
    let pickle = json!({"id": "big-pickle", "providerID": "opencode", "variant": "default"});
    let root_turn = turn(ROOT, ROOT_USER);
    let interrupted_turn = turn(INTERRUPTED, INTERRUPTED_USER);
    vec![
        fact(ROOT, "turn_started", &json!({"turn": root_turn})),
        fact(
            ROOT,
            "input",
            &json!({"turn": root_turn, "entry_id": ROOT_USER, "delivery": "steer"}),
        ),
        fact(
            ROOT,
            "step_started",
            &json!({"assistant_message_id": ROOT_STEP, "model": flash}),
        ),
        fact(
            ROOT,
            "step_linked",
            &json!({"assistant_message_id": ROOT_STEP, "turn": root_turn}),
        ),
        fact(
            ROOT,
            "step_ended",
            &json!({
                "assistant_message_id": ROOT_STEP, "model": flash,
                "started_at_ms": 1_797_192_676_747_i64, "tokens": tokens(4303, 152, 0, 768),
            }),
        ),
        fact(
            ROOT,
            "usage_snapshot",
            &json!({"event_id": "evt_27107ffec001FmRYsHt8BS9nHe", "tokens": tokens(4424, 162, 107, 1152)}),
        ),
        fact(
            CHILD,
            "step_ended",
            &json!({
                "assistant_message_id": CHILD_STEP, "model": flash,
                "started_at_ms": 1_797_192_684_437_i64, "tokens": tokens(265, 50, 0, 4224),
            }),
        ),
        fact(
            CHILD,
            "step_linked",
            &json!({"assistant_message_id": CHILD_STEP, "turn": root_turn}),
        ),
        fact(
            CHILD,
            "usage_snapshot",
            &json!({"event_id": "evt_271081c02001DQfl6ckISeGMsi", "tokens": tokens(3849, 205, 85, 9088)}),
        ),
        fact(
            ROOT,
            "turn_ended",
            &json!({"turn": root_turn, "outcome": "completed"}),
        ),
        fact(
            COMPACTED,
            "usage_snapshot",
            &json!({"event_id": "evt_271108eae001Ubvb60J29VDIDZ", "tokens": tokens(9605, 307, 209, 6912)}),
        ),
        fact(
            COMPACTED,
            "compaction",
            &json!({
                "event_id": "evt_271108eae002Re1iscpjw9pahX",
                "input_id": "msg_2711085cb0010274HZULdS6Cfp", "reason": "manual",
                "model": pickle, "tokens": tokens(5017, 200, 0, 768),
            }),
        ),
        fact(
            INTERRUPTED,
            "turn_started",
            &json!({"turn": interrupted_turn}),
        ),
        fact(
            INTERRUPTED,
            "step_failed",
            &json!({
                "assistant_message_id": INTERRUPTED_STEP, "model": flash,
                "started_at_ms": 1_797_192_927_761_i64, "tokens": tokens(4281, 66, 147, 768),
                "error": {"type": "aborted", "message": "Step interrupted"},
            }),
        ),
        fact(
            INTERRUPTED,
            "step_linked",
            &json!({"assistant_message_id": INTERRUPTED_STEP, "turn": interrupted_turn}),
        ),
        fact(
            INTERRUPTED,
            "turn_ended",
            &json!({"turn": interrupted_turn, "outcome": "interrupted"}),
        ),
        fact(
            AUTO_COMPACTED,
            "compaction",
            &json!({
                "event_id": "evt_2a4e96eb30013bSrTPEgQsTSzn", "reason": "auto",
                "model": flash, "tokens": tokens(4792, 233, 278, 2560),
            }),
        ),
    ]
}

fn without_capture_columns(mut row: Value) -> Value {
    let columns = row.as_object_mut().expect("row columns");
    columns.remove("sourceRowId");
    columns.remove("observedAtMs");
    row
}

fn fixture_rows() -> Vec<Value> {
    OPENCODE_FIXTURE
        .lines()
        .map(|line| without_capture_columns(serde_json::from_str(line).expect("fixture row")))
        .collect()
}

#[tokio::test]
async fn native_facts_export_the_contract_rows_next_to_conversation_rows_once() {
    let mut fixture = Fixture::new().await;
    let mut payloads = fixture_facts();
    payloads.insert(3, message(ROOT_STEP));

    let first = fixture.send("opencode", &payloads).await;
    let replay = fixture.send("opencode", &payloads).await;

    assert!(
        first.contains("attempted=18, persisted_messages=1, persisted_parts=0, skipped=0, persisted_executions=17"),
        "{first}"
    );
    assert!(
        replay.contains("skipped=0, persisted_executions=0"),
        "{replay}"
    );
    assert_eq!(fixture.exported_rows().await, fixture_rows());
    assert_eq!(fixture.message_ids().await, [ROOT_STEP]);
    assert_eq!(fixture.log(), Vec::<String>::new());
}

#[tokio::test]
async fn missing_usage_is_unreported_and_reported_zero_stays_zero() {
    let mut fixture = Fixture::new().await;
    let zero = json!({"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}});
    fixture
        .send(
            "opencode",
            &[
                fact(ROOT, "step_ended", &json!({"assistant_message_id": "a"})),
                fact(
                    ROOT,
                    "step_failed",
                    &json!({
                        "assistant_message_id": "b", "tokens": null,
                        "error": {"type": "provider.auth", "message": "denied", "responseBody": "secret"},
                    }),
                ),
                fact(
                    ROOT,
                    "step_ended",
                    &json!({"assistant_message_id": "c", "tokens": zero}),
                ),
            ],
        )
        .await;

    let payloads = fixture.payloads().await;
    assert_eq!(payloads.len(), 3);
    assert_eq!(payloads[0]["outcome"], "completed");
    assert_eq!(payloads[0]["usage"], json!({"state": "unreported"}));
    assert_eq!(payloads[1]["outcome"], "failed");
    assert_eq!(payloads[1]["error"], "provider.auth: denied");
    assert_eq!(payloads[1]["usage"], json!({"state": "unreported"}));
    assert_eq!(
        payloads[2]["usage"],
        json!({
            "state": "final", "input_tokens": 0, "output_tokens": 0,
            "cache_read_tokens": 0, "cache_write_tokens": 0, "reasoning_tokens": 0,
        })
    );
}

#[tokio::test]
async fn each_compaction_stores_one_consumption_row_with_its_input_and_outcome() {
    let mut fixture = Fixture::new().await;
    let compaction = |event_id: &str, extra: &Value| {
        let mut item = fact(
            COMPACTED,
            "compaction",
            &json!({"event_id": event_id, "reason": "manual", "tokens": {"input": 7}}),
        );
        for (key, value) in extra.as_object().expect("fields") {
            item[key] = value.clone();
        }
        item
    };
    fixture
        .send(
            "opencode",
            &[
                compaction("evt_ended", &json!({"input_id": "msg_1"})),
                compaction(
                    "evt_aborted",
                    &json!({"input_id": "msg_2", "error": {"type": "aborted"}}),
                ),
                compaction(
                    "evt_failed",
                    &json!({"error": {"type": "provider.auth", "message": "denied"}}),
                ),
            ],
        )
        .await;

    let stored = |event_id: &str, extra: &Value| {
        let mut payload = json!({
            "type": "session_consumption_observed",
            "consumption": {"harness": "opencode", "session_id": COMPACTED, "event_id": event_id},
            "kind": "compaction", "trigger": "manual",
            "usage": {"state": "final", "input_tokens": 7},
        });
        for (key, value) in extra.as_object().expect("fields") {
            payload[key] = value.clone();
        }
        payload
    };
    assert_eq!(
        fixture.payloads().await,
        [
            stored(
                "evt_ended",
                &json!({"input_id": "msg_1", "outcome": "completed"})
            ),
            stored(
                "evt_aborted",
                &json!({"input_id": "msg_2", "outcome": "cancelled"})
            ),
            stored("evt_failed", &json!({"outcome": "failed"})),
        ]
    );
}

#[tokio::test]
async fn compaction_without_tokens_is_valid_and_stores_nothing() {
    let mut fixture = Fixture::new().await;
    let output = fixture
        .send(
            "opencode",
            &[
                fact(COMPACTED, "compaction", &json!({"event_id": "evt_1"})),
                fact(
                    COMPACTED,
                    "compaction",
                    &json!({"event_id": "evt_2", "reason": "auto", "tokens": null}),
                ),
            ],
        )
        .await;

    assert!(
        output.contains("skipped=0, persisted_executions=0"),
        "{output}"
    );
    assert_eq!(fixture.payloads().await, Vec::<Value>::new());
    assert_eq!(fixture.log(), Vec::<String>::new());
}

#[tokio::test]
async fn each_malformed_fact_is_skipped_without_its_siblings() {
    let malformed = [
        fact(ROOT, "tool_started", &json!({})),
        fact(" ", "turn_started", &json!({"turn": turn(ROOT, ROOT_USER)})),
        fact(ROOT, "turn_started", &json!({"turn": turn(ROOT, "")})),
        fact(ROOT, "turn_started", &json!({"turn": turn("", ROOT_USER)})),
        fact(
            ROOT,
            "turn_ended",
            &json!({"turn": turn(ROOT, ROOT_USER), "outcome": "failed"}),
        ),
        fact(
            ROOT,
            "input",
            &json!({"turn": turn(ROOT, ROOT_USER), "entry_id": ""}),
        ),
        fact(ROOT, "step_started", &json!({"assistant_message_id": ""})),
        fact(
            ROOT,
            "step_failed",
            &json!({"assistant_message_id": ROOT_STEP}),
        ),
        fact(
            ROOT,
            "step_ended",
            &json!({"assistant_message_id": ROOT_STEP, "tokens": {"input": -1}}),
        ),
        fact(
            ROOT,
            "compaction",
            &json!({"event_id": "", "tokens": tokens(1, 1, 1, 1)}),
        ),
        fact(
            ROOT,
            "compaction",
            &json!({"event_id": "evt_1", "input_id": "", "tokens": tokens(1, 1, 1, 1)}),
        ),
        fact(
            ROOT,
            "compaction",
            &json!({"event_id": "evt_1", "tokens": tokens(1, 1, 1, 1), "error": {}}),
        ),
        fact(
            ROOT,
            "usage_snapshot",
            &json!({"event_id": "evt_1", "tokens": null}),
        ),
        fact(
            CHILD,
            "turn_started",
            &json!({"turn": turn(ROOT, ROOT_USER)}),
        ),
        fact(
            CHILD,
            "turn_ended",
            &json!({"turn": turn(ROOT, ROOT_USER), "outcome": "completed"}),
        ),
    ];
    let mut fixture = Fixture::new().await;
    let mut payloads = malformed.to_vec();
    payloads.insert(
        0,
        fact(
            ROOT,
            "step_started",
            &json!({"assistant_message_id": "first"}),
        ),
    );
    payloads.push(fact(
        ROOT,
        "step_started",
        &json!({"assistant_message_id": "last"}),
    ));
    payloads.push(message(ROOT_STEP));

    let output = fixture.send("opencode", &payloads).await;

    assert!(
        output.contains(
            "persisted_messages=1, persisted_parts=0, skipped=15, persisted_executions=2"
        ),
        "{output}"
    );
    let stored: Vec<Value> = fixture
        .payloads()
        .await
        .iter()
        .map(|payload| payload["request"]["native_id"].clone())
        .collect();
    assert_eq!(stored, ["first", "last"]);
    let expected_log: Vec<String> = (1..=malformed.len())
        .map(|index| {
            let session_id = match index {
                2 => "-",
                14 | 15 => CHILD,
                _ => ROOT,
            };
            format!("payload_skipped execution {index} {session_id}")
        })
        .collect();
    assert_eq!(fixture.log(), expected_log);
}

#[tokio::test]
async fn pi_envelopes_reject_execution_facts_and_keep_their_messages() {
    let mut fixture = Fixture::new().await;
    let output = fixture
        .send(
            "pi",
            &[
                fact(
                    ROOT,
                    "turn_started",
                    &json!({"turn": turn(ROOT, ROOT_USER)}),
                ),
                message("m1"),
            ],
        )
        .await;

    assert!(
        output
            .contains("persisted_messages=1, persisted_parts=0, skipped=1, persisted_executions=0"),
        "{output}"
    );
    assert_eq!(fixture.payloads().await, Vec::<Value>::new());
    assert_eq!(
        fixture.log(),
        [format!("payload_skipped unsupported 0 {ROOT}")]
    );
}

#[tokio::test]
async fn execution_write_failure_is_logged_and_keeps_conversation_rows() {
    let mut fixture = Fixture::new().await;
    fixture
        .db
        .execute("DROP TABLE agent_observations", ())
        .await
        .expect("drop observations");

    let output = fixture
        .send(
            "opencode",
            &[
                fact(
                    ROOT,
                    "turn_started",
                    &json!({"turn": turn(ROOT, ROOT_USER)}),
                ),
                message("m1"),
            ],
        )
        .await;

    assert!(
        output
            .contains("persisted_messages=1, persisted_parts=0, skipped=1, persisted_executions=0"),
        "{output}"
    );
    assert_eq!(fixture.message_ids().await, ["m1"]);
    assert_eq!(
        fixture.log(),
        [format!("agent_trace_db_batch_failed execution 1 {ROOT}")]
    );
}
