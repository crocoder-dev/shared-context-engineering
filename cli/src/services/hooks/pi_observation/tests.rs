use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use serde_json::{json, Value};

use super::{run_pi_observation_from_payload_with, ERROR_EVENT};
use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::error::CliError;
use crate::services::observability::traits::Logger;

const PI_FIXTURE: &str =
    include_str!("../../agent_trace_export/fixtures/execution_observations/pi.jsonl");

const P1_SESSION: &str = "01a27a07-a668-74c2-8b1c-75757ab62ccd";
const P6_SESSION: &str = "01a27a09-a604-73d1-9788-8a18501a5ef7";
const E20_SESSION: &str = "01a2710c-8403-70e3-8dec-17354e16c608";
const E19_SESSION: &str = "01a27104-97e4-7095-b82b-918050e6443f";
const OBSERVED_AT_MS: i64 = 1_797_343_660_430;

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

#[derive(Debug, PartialEq)]
struct Row {
    observation_id: String,
    session_id: String,
    agent_id: Option<String>,
    harness: String,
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

    async fn send(&self, batch: &Value) {
        self.send_raw(&batch.to_string()).await;
    }

    async fn send_raw(&self, payload: &str) {
        let db_path = self.db_path();
        let output = run_pi_observation_from_payload_with(
            self.dir.path(),
            payload,
            Some(&self.logger),
            || Ok(OBSERVED_AT_MS),
            async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
                RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(&db_path).await
            },
        )
        .await;
        assert_eq!(output, "");
    }

    fn events(&self) -> Vec<String> {
        self.logger.0.lock().unwrap().clone()
    }

    async fn rows(&self) -> Vec<Row> {
        RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(self.db_path())
            .await
            .expect("open repository database")
            .query_map(
                "SELECT observation_id, session_id, agent_id, harness, payload \
                 FROM agent_observations ORDER BY id ASC",
                (),
                |row| {
                    Ok(Row {
                        observation_id: row.get(0)?,
                        session_id: row.get(1)?,
                        agent_id: row.get(2)?,
                        harness: row.get(3)?,
                        payload: serde_json::from_str(&row.get::<String>(4)?)?,
                    })
                },
            )
            .await
            .expect("agent_observations rows")
    }

    async fn payloads(&self) -> Vec<Value> {
        self.rows()
            .await
            .into_iter()
            .map(|row| row.payload)
            .collect()
    }
}

fn message(response_id: Option<&str>, stop_reason: &str, timestamp: i64, usage: Value) -> Value {
    let mut message = json!({
        "role": "assistant",
        "provider": "openai-codex",
        "model": "gpt-5.6-luna",
        "responseId": response_id,
        "stopReason": stop_reason,
        "timestamp": timestamp,
        "usage": Value::Null,
    });
    message["usage"] = usage;
    message
}

fn usage(input: u64, output: u64, cache_read: u64, reasoning: u64, total: u64) -> Value {
    json!({
        "input": input, "output": output, "cacheRead": cache_read, "cacheWrite": 0,
        "reasoning": reasoning, "totalTokens": total,
        "cost": {"input": 0.0, "output": 0.0, "total": 0.0},
    })
}

fn turn_end(turn: &str, entry: &str, message: Value) -> Value {
    let mut fact = json!({"kind": "turn_end", "turnEntryId": turn, "messageEntryId": entry});
    fact["message"] = message;
    fact
}

fn batch(session_id: &str, facts: Vec<Value>) -> Value {
    let mut batch = json!({"sessionId": session_id});
    batch["facts"] = Value::Array(facts);
    batch
}

/// The batches the extension sends for the native PI-E32 P1, PI-E32 P6, and PI-E20 runs
/// that `pi.jsonl` describes: one per `turn_end`, one at `agent_settled`.
fn fixture_batches() -> Vec<Value> {
    [
        p1_steered_batches(),
        p1_aborted_batches(),
        p6_fork_and_e20_compaction_batches(),
    ]
    .concat()
}

fn p1_steered_batches() -> Vec<Value> {
    vec![
        batch(
            P1_SESSION,
            vec![
                json!({"kind": "execution_started", "turnEntryId": "e222544b"}),
                json!({"kind": "input", "turnEntryId": "e222544b", "entryId": "e222544b"}),
                turn_end(
                    "e222544b",
                    "d8cb7761",
                    message(
                        Some("resp_057cc735f7939493016b2149ad186487d2ad2245d72e83a4c5"),
                        "toolUse",
                        1_797_343_660_431,
                        usage(28, 26, 1409, 0, 1463),
                    ),
                ),
            ],
        ),
        batch(
            P1_SESSION,
            vec![
                json!({"kind": "input", "turnEntryId": "e222544b", "entryId": "8424db2b", "streamingBehavior": "steer"}),
                turn_end(
                    "e222544b",
                    "18993daa",
                    message(
                        Some("resp_057cc735f7939493016b2149c292b087d2a54ce33deb83a09a"),
                        "stop",
                        1_797_343_682_226,
                        usage(61, 7, 1434, 0, 1502),
                    ),
                ),
            ],
        ),
        batch(
            P1_SESSION,
            vec![json!({"kind": "agent_settled", "turnEntryId": "e222544b", "aborted": false})],
        ),
    ]
}

fn p1_aborted_batches() -> Vec<Value> {
    vec![
        batch(
            P1_SESSION,
            vec![
                json!({"kind": "execution_started", "turnEntryId": "4da380c2"}),
                json!({"kind": "input", "turnEntryId": "4da380c2", "entryId": "4da380c2"}),
                turn_end(
                    "4da380c2",
                    "23426073",
                    message(
                        Some("resp_057cc735f7939493016b2149d7de9c87d28be5a4dcaa10feb3"),
                        "toolUse",
                        1_797_343_703_586,
                        usage(29, 36, 1589, 8, 1654),
                    ),
                ),
            ],
        ),
        batch(
            P1_SESSION,
            vec![
                turn_end(
                    "4da380c2",
                    "63634d6e",
                    message(
                        None,
                        "aborted",
                        1_797_343_708_590,
                        json!({"input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 0}),
                    ),
                ),
                json!({"kind": "agent_settled", "turnEntryId": "4da380c2", "aborted": true}),
            ],
        ),
    ]
}

fn p6_fork_and_e20_compaction_batches() -> Vec<Value> {
    vec![
        batch(
            P6_SESSION,
            vec![
                json!({"kind": "execution_started", "turnEntryId": "8a84ce8e"}),
                json!({"kind": "input", "turnEntryId": "8a84ce8e", "entryId": "8a84ce8e"}),
                turn_end(
                    "8a84ce8e",
                    "e52c3262",
                    message(
                        Some("resp_057cc735f7939493016b214a276aa887d2a21ce4e1879cc1bb"),
                        "stop",
                        1_797_343_782_490,
                        usage(1716, 16, 0, 8, 1732),
                    ),
                ),
                json!({"kind": "agent_settled", "turnEntryId": "8a84ce8e", "aborted": false}),
            ],
        ),
        batch(
            E20_SESSION,
            vec![json!({
                "kind": "session_compact",
                "reason": "manual",
                "compactionEntry": {
                    "type": "compaction",
                    "id": "ec9240af",
                    "parentId": "103cdbe7",
                    "tokensBefore": 1524,
                    "usage": usage(245, 87, 0, 33, 332),
                },
            })],
        ),
    ]
}

fn fixture_rows() -> Vec<Row> {
    PI_FIXTURE
        .lines()
        .map(|line| {
            let row: Value = serde_json::from_str(line).expect("fixture row is JSON");
            Row {
                observation_id: row["observationId"].as_str().unwrap().to_owned(),
                session_id: row["sessionId"].as_str().unwrap().to_owned(),
                agent_id: None,
                harness: row["harness"].as_str().unwrap().to_owned(),
                payload: serde_json::from_str(row["payload"].as_str().unwrap()).unwrap(),
            }
        })
        .collect()
}

async fn execution_rows(fixture: &Fixture) -> Vec<Row> {
    fixture
        .rows()
        .await
        .into_iter()
        .filter(|row| row.observation_id.starts_with("exec-"))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn native_execution_facts_store_the_pi_contract_rows_and_replay_adds_none() {
    let fixture = Fixture::new().await;
    for batch in fixture_batches() {
        fixture.send(&batch).await;
    }

    assert_eq!(execution_rows(&fixture).await, fixture_rows());
    assert_eq!(fixture.events(), Vec::<String>::new());

    for batch in fixture_batches() {
        fixture.send(&batch).await;
    }
    assert_eq!(execution_rows(&fixture).await, fixture_rows());
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_end_stop_reason_and_usage_select_outcome_and_usage_state() {
    let partial_usage = json!({"input": 12, "totalTokens": 12});
    let cases = [
        (
            "length",
            Some(partial_usage.clone()),
            "completed",
            json!({"state": "final", "input_tokens": 12, "total_tokens": 12}),
        ),
        (
            "error",
            Some(partial_usage.clone()),
            "failed",
            json!({"state": "provisional", "input_tokens": 12, "total_tokens": 12}),
        ),
        ("aborted", None, "cancelled", json!({"state": "unreported"})),
        ("stop", None, "completed", json!({"state": "unreported"})),
        (
            "refusal",
            Some(partial_usage),
            "unknown",
            json!({"state": "provisional", "input_tokens": 12, "total_tokens": 12}),
        ),
    ];

    for (stop_reason, usage, outcome, expected_usage) in cases {
        let fixture = Fixture::new().await;
        let mut message =
            json!({"provider": "openai-codex", "model": "gpt-5.6-luna", "stopReason": stop_reason});
        if let Some(usage) = usage {
            message["usage"] = usage;
        }
        fixture
            .send(&batch(
                P1_SESSION,
                vec![turn_end("e222544b", "d8cb7761", message)],
            ))
            .await;

        let request = json!({"harness": "pi", "session_id": P1_SESSION, "entry_id": "d8cb7761"});
        assert_eq!(
            fixture.payloads().await,
            vec![
                json!({
                    "type": "request_ended",
                    "request": request,
                    "kind": "assistant_message",
                    "model_id": "openai-codex/gpt-5.6-luna",
                    "outcome": outcome,
                    "usage": expected_usage,
                }),
                json!({
                    "type": "request_turn_linked",
                    "request": request,
                    "turn": {"harness": "pi", "session_id": P1_SESSION, "entry_id": "e222544b"},
                }),
            ],
            "{stop_reason}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_end_without_provider_omits_model_id() {
    let fixture = Fixture::new().await;
    fixture
        .send(&batch(
            P1_SESSION,
            vec![turn_end(
                "e222544b",
                "d8cb7761",
                json!({"model": "gpt-5.6-luna", "stopReason": "stop", "responseId": ""}),
            )],
        ))
        .await;

    let payload = &fixture.payloads().await[0];
    assert_eq!(payload.get("model_id"), None);
    assert_eq!(payload.get("response_id"), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn turn_end_without_turn_entry_stores_the_request_without_a_link() {
    let fixture = Fixture::new().await;
    fixture
        .send(&batch(
            P1_SESSION,
            vec![json!({
                "kind": "turn_end",
                "messageEntryId": "d8cb7761",
                "message": {"stopReason": "toolUse"},
            })],
        ))
        .await;

    let payloads = fixture.payloads().await;
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0]["type"], "request_ended");
    assert_eq!(payloads[0]["request"]["entry_id"], "d8cb7761");
}

#[tokio::test(flavor = "multi_thread")]
async fn lifecycle_facts_store_native_fields_on_the_pi_session() {
    let fixture = Fixture::new().await;
    fixture
        .send(&batch(
            E20_SESSION,
            vec![
                json!({"kind": "session_start", "reason": "startup"}),
                json!({"kind": "session_compact", "reason": "threshold", "compactionEntry": {"id": "b31c0a77"}}),
                json!({"kind": "session_shutdown", "reason": "quit"}),
            ],
        ))
        .await;
    fixture
        .send(&batch(
            E19_SESSION,
            vec![json!({
                "kind": "model_select",
                "model": {"id": "gpt-5.6-terra", "provider": "openai-codex", "contextWindow": 272_000},
                "previousModel": {"id": "gpt-5.6-luna", "provider": "openai-codex"},
                "source": "set",
            })],
        ))
        .await;

    let rows = fixture.rows().await;
    let summary: Vec<_> = rows
        .iter()
        .map(|row| {
            assert!(!row.observation_id.starts_with("exec-"));
            assert_eq!(row.agent_id, None);
            assert_eq!(row.harness, "pi");
            (row.session_id.as_str(), row.payload.clone())
        })
        .collect();
    let e20 = format!("pi_{E20_SESSION}");
    let e19 = format!("pi_{E19_SESSION}");
    assert_eq!(
        summary,
        vec![
            (
                e20.as_str(),
                json!({"type": "session_started", "source": "startup"})
            ),
            (
                e20.as_str(),
                json!({"type": "compaction_ended", "trigger": "threshold"})
            ),
            (
                e20.as_str(),
                json!({"type": "session_ended", "reason": "quit"})
            ),
            (
                e19.as_str(),
                json!({
                    "type": "model_changed",
                    "from_model": "openai-codex/gpt-5.6-luna",
                    "to_model": "openai-codex/gpt-5.6-terra",
                    "source": "set",
                })
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn compaction_with_usage_stores_consumption_and_compaction_end() {
    let fixture = Fixture::new().await;
    fixture.send(&fixture_batches()[6]).await;

    assert_eq!(
        fixture.payloads().await,
        vec![
            fixture_rows()[20].payload.clone(),
            json!({"type": "compaction_ended", "trigger": "manual"}),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_batch_writes_nothing_and_fails_open() {
    let valid = || {
        vec![
            json!({"kind": "execution_started", "turnEntryId": "e222544b"}),
            json!({"kind": "session_start", "reason": "startup"}),
        ]
    };
    let with = |fact: Value| {
        let mut facts = valid();
        facts.push(fact);
        batch(P1_SESSION, facts).to_string()
    };
    let cases = [
        "not json".to_owned(),
        json!({"facts": valid()}).to_string(),
        batch(" ", valid()).to_string(),
        with(json!({"kind": "session_before_compact", "reason": "manual"})),
        with(json!({"kind": "input", "turnEntryId": "e222544b", "entryId": ""})),
        with(json!({"kind": "agent_settled", "turnEntryId": "e222544b"})),
        with(turn_end("e222544b", " ", json!({"stopReason": "stop"}))),
        with(turn_end("", "d8cb7761", json!({"stopReason": "stop"}))),
        with(turn_end(
            "e222544b",
            "d8cb7761",
            json!({"stopReason": "stop", "usage": {"input": -1}}),
        )),
        with(json!({"kind": "session_compact", "compactionEntry": {"id": ""}})),
    ];

    for payload in cases {
        let fixture = Fixture::new().await;
        fixture.send_raw(&payload).await;
        assert_eq!(fixture.rows().await, Vec::<Row>::new(), "{payload}");
        assert_eq!(fixture.events(), vec![ERROR_EVENT.to_owned()], "{payload}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn empty_batch_does_not_open_the_database() {
    let logger = RecordingLogger::default();
    let output = run_pi_observation_from_payload_with(
        Path::new("/nonexistent"),
        &batch(P1_SESSION, vec![]).to_string(),
        Some(&logger),
        || Ok(OBSERVED_AT_MS),
        async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
            panic!("an empty batch must not open the database")
        },
    )
    .await;

    assert_eq!(output, "");
    assert_eq!(logger.0.lock().unwrap().len(), 0);
}
