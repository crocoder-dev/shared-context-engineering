use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use serde_json::{json, Value};

use super::execution::OBSERVATION_WRITE_FAILED_EVENT;
use super::run_codex_subcommand_from_payload_with;
use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::error::CliError;
use crate::services::observability::traits::Logger;

const OBSERVED_AT_MS: i64 = 1_797_344_353_056;
const SESSION: &str = "01a27101-311e-7780-bf02-430d172469da";
const TURN: &str = "01a27101-3817-7332-92f8-f3ea7fe5b474";
const CHILD_AGENT: &str = "01a27112-da21-7172-b278-a19320f430d9";

#[derive(Default)]
struct RecordingLogger(Mutex<Vec<String>>);

impl Logger for RecordingLogger {
    fn info(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn debug(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn warn(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn error(&self, event_id: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {
        self.0.lock().unwrap().push(event_id.to_owned());
    }
    fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
}

struct ObservationRow {
    session_id: String,
    agent_id: Option<String>,
    harness: String,
    observed_at_ms: i64,
    payload: Value,
}

struct Fixture {
    dir: tempfile::TempDir,
    logger: RecordingLogger,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
            .await
            .expect("repository database");
        Self {
            dir,
            logger: RecordingLogger::default(),
        }
    }

    fn db_path(&self) -> PathBuf {
        self.dir.path().join("agent-trace.db")
    }

    async fn db(&self) -> RepositoryAgentTraceDb {
        RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(self.db_path())
            .await
            .expect("open repository database")
    }

    async fn dispatch(&self, payload: &Value) -> Result<String> {
        let db_path = self.db_path();
        run_codex_subcommand_from_payload_with(
            self.dir.path(),
            &payload.to_string(),
            Some(&self.logger),
            None,
            || Ok(OBSERVED_AT_MS),
            async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
                RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(&db_path).await
            },
        )
        .await
    }

    fn events(&self) -> Vec<String> {
        self.logger.0.lock().unwrap().clone()
    }

    async fn observations(&self) -> Vec<ObservationRow> {
        self.db()
            .await
            .query_map(
                "SELECT session_id, agent_id, harness, observed_at_ms, payload FROM agent_observations ORDER BY id ASC",
                (),
                |row| {
                    Ok(ObservationRow {
                        session_id: row.get(0)?,
                        agent_id: row.get(1)?,
                        harness: row.get(2)?,
                        observed_at_ms: row.get(3)?,
                        payload: serde_json::from_str(&row.get::<String>(4)?)?,
                    })
                },
            )
            .await
            .expect("agent_observations rows")
    }

    async fn payloads(&self) -> Vec<Value> {
        self.observations()
            .await
            .into_iter()
            .map(|row| row.payload)
            .collect()
    }

    async fn messages(&self) -> Vec<(String, String, String)> {
        self.db()
            .await
            .query_map(
                "SELECT m.session_id, m.message_id, p.text FROM messages m JOIN parts p ON p.message_id = m.message_id ORDER BY m.id ASC",
                (),
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .await
            .expect("message rows")
    }
}

fn root_turn() -> Value {
    json!({"harness": "codex", "thread_id": SESSION, "turn_id": TURN})
}

fn root_request(request_id: &str, attempt_number: u32) -> Value {
    json!({"harness": "codex", "thread_id": SESSION, "request_id": request_id, "attempt_number": attempt_number})
}

fn pre_model_request() -> Value {
    json!({
        "hook_event_name": "PreModelRequest",
        "kind": "sampling",
        "request_id": "ff229909-efbe-410c-adac-a793e1a935fc",
        "attempt_number": 1,
        "session_id": SESSION,
        "thread_id": SESSION,
        "turn_id": TURN,
        "model": "gpt-6-luna"
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn pre_model_request_records_request_start_and_turn_link() {
    let fixture = Fixture::new().await;

    assert_eq!(fixture.dispatch(&pre_model_request()).await.unwrap(), "");

    let rows = fixture.observations().await;
    let request = root_request("ff229909-efbe-410c-adac-a793e1a935fc", 1);
    assert_eq!(
        rows.iter()
            .map(|row| row.payload.clone())
            .collect::<Vec<_>>(),
        vec![
            json!({"type": "request_started", "request": request, "kind": "sampling", "model_id": "gpt-6-luna"}),
            json!({"type": "request_turn_linked", "request": request, "turn": root_turn()}),
        ]
    );
    for row in &rows {
        assert_eq!(row.session_id, format!("cx_{SESSION}"));
        assert_eq!(row.agent_id, None);
        assert_eq!(row.harness, "codex");
        assert_eq!(row.observed_at_ms, OBSERVED_AT_MS);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn post_model_request_records_final_usage_with_renamed_counters() {
    let fixture = Fixture::new().await;
    let payload = json!({
        "hook_event_name": "PostModelRequest",
        "kind": "sampling",
        "request_id": "ff229909-efbe-410c-adac-a793e1a935fc",
        "attempt_number": 1,
        "session_id": SESSION,
        "thread_id": SESSION,
        "turn_id": TURN,
        "model": "gpt-6-luna",
        "status": "completed",
        "error": null,
        "token_usage": {
            "input_tokens": 12177,
            "cached_input_tokens": 9472,
            "cache_write_input_tokens": 0,
            "output_tokens": 100,
            "reasoning_output_tokens": 0,
            "total_tokens": 12277
        },
        "response_id": "resp_02d169eeb72319dc016b1efa2c638c87d2918cc02522bee6fc"
    });

    fixture.dispatch(&payload).await.unwrap();

    let request = root_request("ff229909-efbe-410c-adac-a793e1a935fc", 1);
    assert_eq!(
        fixture.payloads().await,
        vec![
            json!({
                "type": "request_ended",
                "request": request,
                "kind": "sampling",
                "model_id": "gpt-6-luna",
                "outcome": "completed",
                "response_id": "resp_02d169eeb72319dc016b1efa2c638c87d2918cc02522bee6fc",
                "usage": {
                    "state": "final",
                    "input_tokens": 12177,
                    "output_tokens": 100,
                    "cache_read_tokens": 9472,
                    "cache_write_tokens": 0,
                    "reasoning_tokens": 0,
                    "total_tokens": 12277
                }
            }),
            json!({"type": "request_turn_linked", "request": request, "turn": root_turn()}),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn post_model_request_without_usage_or_turn_stores_unreported_end_and_no_link() {
    let fixture = Fixture::new().await;
    let failed = json!({
        "hook_event_name": "PostModelRequest",
        "kind": "sampling",
        "request_id": "8dc53416-00cd-4828-9675-26de996089da",
        "attempt_number": 2,
        "session_id": SESSION,
        "thread_id": SESSION,
        "status": "failed",
        "error": "stream disconnected before completion",
        "token_usage": null,
        "response_id": null
    });
    let unrecognized_status = json!({
        "hook_event_name": "PostModelRequest",
        "kind": "foreground_compaction",
        "request_id": "60912408-3304-47e8-8b42-d4a1491aab64",
        "attempt_number": 1,
        "session_id": SESSION,
        "thread_id": SESSION,
        "status": "rejected"
    });

    fixture.dispatch(&failed).await.unwrap();
    fixture.dispatch(&unrecognized_status).await.unwrap();

    assert_eq!(
        fixture.payloads().await,
        vec![
            json!({
                "type": "request_ended",
                "request": root_request("8dc53416-00cd-4828-9675-26de996089da", 2),
                "kind": "sampling",
                "outcome": "failed",
                "error": "stream disconnected before completion",
                "usage": {"state": "unreported"}
            }),
            json!({
                "type": "request_ended",
                "request": root_request("60912408-3304-47e8-8b42-d4a1491aab64", 1),
                "kind": "foreground_compaction",
                "outcome": "unknown",
                "usage": {"state": "unreported"}
            }),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupt_records_interrupted_child_turn_keyed_by_agent_thread() {
    let fixture = Fixture::new().await;
    let payload = json!({
        "hook_event_name": "Interrupt",
        "session_id": SESSION,
        "agent_id": CHILD_AGENT,
        "turn_id": TURN,
        "model": "gpt-6-luna"
    });

    fixture.dispatch(&payload).await.unwrap();

    let rows = fixture.observations().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, format!("cx_{SESSION}"));
    assert_eq!(rows[0].agent_id.as_deref(), Some(CHILD_AGENT));
    assert_eq!(
        rows[0].payload,
        json!({
            "type": "turn_ended",
            "turn": {"harness": "codex", "thread_id": CHILD_AGENT, "turn_id": TURN},
            "outcome": "interrupted"
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn request_hook_missing_a_required_identifier_writes_nothing_and_fails_open() {
    for missing in [
        "thread_id",
        "request_id",
        "attempt_number",
        "kind",
        "session_id",
    ] {
        let fixture = Fixture::new().await;
        let mut payload = pre_model_request();
        payload.as_object_mut().unwrap().remove(missing);

        let error = fixture.dispatch(&payload).await.unwrap_err();

        assert!(error.to_string().contains(missing), "{missing}: {error}");
        assert!(fixture.payloads().await.is_empty(), "{missing}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn user_prompt_submit_without_prompt_still_records_turn_started() {
    let fixture = Fixture::new().await;
    let payload = json!({
        "hook_event_name": "UserPromptSubmit",
        "session_id": SESSION,
        "turn_id": TURN
    });

    let error = fixture.dispatch(&payload).await.unwrap_err();

    assert!(error.to_string().contains("prompt"), "{error}");
    assert_eq!(
        fixture.payloads().await,
        vec![json!({"type": "turn_started", "turn": root_turn()})]
    );
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_records_turn_ended_whether_last_assistant_message_is_null_or_missing() {
    let fixture = Fixture::new().await;
    let null_message = json!({
        "hook_event_name": "Stop",
        "session_id": SESSION,
        "turn_id": TURN,
        "last_assistant_message": null
    });
    let missing_message = json!({
        "hook_event_name": "Stop",
        "session_id": SESSION,
        "turn_id": "01a27101-9999-7332-92f8-f3ea7fe5b474"
    });

    assert_eq!(fixture.dispatch(&null_message).await.unwrap(), "");
    assert!(fixture.dispatch(&missing_message).await.is_err());

    assert_eq!(
        fixture.payloads().await,
        vec![
            json!({"type": "turn_ended", "turn": root_turn(), "outcome": "completed"}),
            json!({
                "type": "turn_ended",
                "turn": {"harness": "codex", "thread_id": SESSION, "turn_id": "01a27101-9999-7332-92f8-f3ea7fe5b474"},
                "outcome": "completed"
            }),
        ]
    );
    assert!(fixture.messages().await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_hooks_keep_conversation_capture_when_the_observation_insert_fails() {
    let fixture = Fixture::new().await;
    fixture
        .db()
        .await
        .execute("DROP TABLE agent_observations", ())
        .await
        .expect("drop agent_observations");

    fixture
        .dispatch(&json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": SESSION,
            "turn_id": TURN,
            "prompt": "list the files"
        }))
        .await
        .unwrap();
    fixture
        .dispatch(&json!({
            "hook_event_name": "Stop",
            "session_id": SESSION,
            "turn_id": TURN,
            "last_assistant_message": "done"
        }))
        .await
        .unwrap();

    assert_eq!(
        fixture.messages().await,
        vec![
            (
                format!("cx_{SESSION}"),
                format!("cx:{TURN}:user"),
                "list the files".to_string()
            ),
            (
                format!("cx_{SESSION}"),
                format!("cx:{TURN}:assistant"),
                "done".to_string()
            ),
        ]
    );
    assert_eq!(
        fixture.events(),
        vec![
            OBSERVATION_WRITE_FAILED_EVENT,
            OBSERVATION_WRITE_FAILED_EVENT
        ]
    );
}
