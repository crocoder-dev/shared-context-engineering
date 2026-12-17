use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};

use super::{
    command_version, model_call_records_in, parse_agent_observation,
    run_claude_observation_from_payload_with, AGENT_OBSERVATION_WRITE_FAILED_EVENT,
    DB_WRITE_FAILED_EVENT, ERROR_EVENT, SUBAGENT_RESPONSE_WRITE_FAILED_EVENT,
    USAGE_CAPTURE_FAILED_EVENT,
};
use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservationPayload, ClaudeModelStateObservation, ClaudeModelSwitchLocal,
    ClaudeModelUsageCounters, ClaudeModelUsageInsert, ClaudeModelUsageSnapshot,
    ClaudePermissionDeniedLocal, ClaudePermissionRequestLocal, ClaudeSessionStartLocal,
    ClaudeSubagentStopLocal, ObservationKind,
};
use crate::services::error::CliError;
use crate::services::hooks::claude_fixture::claude_fixture;
use crate::services::observability::traits::Logger;
use crate::services::version::PACKAGE_VERSION;

const OBSERVED_AT_MS: i64 = 1_700;
const OPUS: &str = "claude/claude-opus-5-5";

type ObservationRow = (Option<String>, AgentObservationPayload);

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

struct Fixture {
    dir: tempfile::TempDir,
    logger: RecordingLogger,
}

impl Fixture {
    async fn new(dropped_tables: &[&str]) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
            .await
            .expect("repository database");
        for table in dropped_tables {
            db.execute(&format!("DROP TABLE {table}"), ())
                .await
                .expect("drop table");
        }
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

    async fn run(&self, payload: &Value) {
        self.run_with_claude_version(payload, async || None).await;
    }

    async fn run_with_claude_version(
        &self,
        payload: &Value,
        claude_version: impl std::ops::AsyncFnOnce() -> Option<String>,
    ) {
        let db_path = self.db_path();
        let output = run_claude_observation_from_payload_with(
            self.dir.path(),
            &payload.to_string(),
            Some(&self.logger),
            || Ok(OBSERVED_AT_MS),
            async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
                RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(&db_path).await
            },
            claude_version,
        )
        .await;
        assert_eq!(output, "");
    }

    fn events(&self) -> Vec<String> {
        self.logger.0.lock().unwrap().clone()
    }

    async fn observations(&self) -> Vec<ObservationRow> {
        self.db()
            .await
            .query_map(
                "SELECT session_id, agent_id, harness, observed_at_ms, payload FROM agent_observations \
                 WHERE observation_id NOT LIKE 'exec-%' ORDER BY id ASC",
                (),
                |row| {
                    assert_eq!(row.get::<String>(0)?, "cc_session-1");
                    assert_eq!(row.get::<String>(2)?, "claude");
                    assert_eq!(row.get::<i64>(3)?, OBSERVED_AT_MS);
                    Ok((row.get(1)?, serde_json::from_str(&row.get::<String>(4)?)?))
                },
            )
            .await
            .expect("agent_observations rows")
    }

    async fn raw_observations(&self) -> Vec<(Option<String>, String)> {
        self.db()
            .await
            .query_map(
                "SELECT session_id, agent_id, harness, payload FROM agent_observations \
                 WHERE observation_id NOT LIKE 'exec-%' ORDER BY id ASC",
                (),
                |row| {
                    assert_eq!(row.get::<String>(0)?, "cc_session-1");
                    assert_eq!(row.get::<String>(2)?, "claude");
                    Ok((row.get(1)?, row.get(3)?))
                },
            )
            .await
            .expect("agent_observations rows")
    }

    async fn model_state_row_count(&self) -> usize {
        self.db()
            .await
            .query_map("SELECT session_id FROM claude_model_state", (), |row| {
                row.get::<String>(0).map_err(Into::into)
            })
            .await
            .expect("claude_model_state rows")
            .len()
    }

    async fn model_state(&self, agent_id: &str) -> Option<ClaudeModelStateObservation> {
        self.db()
            .await
            .claude_model_state_by_session_and_agent("cc_session-1", agent_id)
            .await
            .expect("claude_model_state lookup")
    }
}

fn existing_fields(payload: &AgentObservationPayload) -> AgentObservationPayload {
    let mut payload = payload.clone();
    match &mut payload {
        AgentObservationPayload::ClaudeSessionStart { local, .. } => {
            *local = ClaudeSessionStartLocal::default();
        }
        AgentObservationPayload::ClaudeModelSwitch { local, .. } => {
            *local = ClaudeModelSwitchLocal::default();
        }
        AgentObservationPayload::ClaudePreCompact {
            custom_instructions,
            prompt_id,
            ..
        } => (*custom_instructions, *prompt_id) = (None, None),
        AgentObservationPayload::ClaudePostCompact {
            compact_summary,
            prompt_id,
            ..
        } => (*compact_summary, *prompt_id) = (None, None),
        AgentObservationPayload::ClaudeSessionEnd { prompt_id, .. }
        | AgentObservationPayload::ClaudeSubagentStart { prompt_id, .. } => *prompt_id = None,
        AgentObservationPayload::ClaudePermissionRequest { local, .. } => {
            *local = ClaudePermissionRequestLocal::default();
        }
        AgentObservationPayload::ClaudePermissionDenied { local, .. } => {
            *local = ClaudePermissionDeniedLocal::default();
        }
        AgentObservationPayload::ClaudeSubagentStop { local, .. } => {
            *local = ClaudeSubagentStopLocal::default();
        }
        _ => {}
    }
    payload
}

fn existing_fields_json(rows: Vec<(Option<String>, String)>) -> Vec<(Option<String>, String)> {
    rows.into_iter()
        .map(|(agent_id, payload)| {
            let payload = serde_json::from_str(&payload).expect("stored payload");
            let payload = serde_json::to_string(&existing_fields(&payload)).expect("payload JSON");
            (agent_id, payload)
        })
        .collect()
}

fn session_start(model: Option<&str>) -> Value {
    let mut payload = json!({
        "hook_event_name": "SessionStart",
        "session_id": "session-1",
        "source": "startup",
    });
    if let Some(model) = model {
        payload["model"] = json!(model);
    }
    payload
}

fn session_start_payload(model_id: Option<&str>) -> AgentObservationPayload {
    AgentObservationPayload::ClaudeSessionStart {
        model_id: model_id.map(str::to_string),
        source: String::from("startup"),
        local: ClaudeSessionStartLocal {
            sce_version: Some(PACKAGE_VERSION.to_string()),
            ..Default::default()
        },
    }
}

fn state(
    agent_id: &str,
    model_id: &str,
    observation_kind: ObservationKind,
    source: &str,
) -> ClaudeModelStateObservation {
    ClaudeModelStateObservation {
        session_id: String::from("cc_session-1"),
        agent_id: agent_id.to_string(),
        model_id: model_id.to_string(),
        observation_kind,
        source: source.to_string(),
        observed_at_ms: OBSERVED_AT_MS,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_records_observation_and_state_and_replay_appends() {
    let model_switch = json!({
        "hook_event_name": "PostModelSwitch",
        "session_id": "session-1",
        "agent_id": "agent-7",
        "source": "user",
        "from_model": "claude-haiku-5-5",
        "to_model": "claude/claude-sonnet-5-5",
    });
    let cases = [
        (
            session_start(Some("claude-opus-5-5")),
            (None, session_start_payload(Some(OPUS))),
            "",
            Some(state("", OPUS, ObservationKind::SessionStart, "startup")),
        ),
        (
            session_start(None),
            (None, session_start_payload(None)),
            "",
            None,
        ),
        (
            model_switch,
            (
                Some(String::from("agent-7")),
                AgentObservationPayload::ClaudeModelSwitch {
                    from_model: String::from("claude/claude-haiku-5-5"),
                    to_model: String::from("claude/claude-sonnet-5-5"),
                    source: String::from("user"),
                    local: ClaudeModelSwitchLocal::default(),
                },
            ),
            "agent-7",
            Some(state(
                "agent-7",
                "claude/claude-sonnet-5-5",
                ObservationKind::PostModelSwitch,
                "user",
            )),
        ),
    ];

    for (payload, expected_observation, state_agent_id, expected_state) in cases {
        let fixture = Fixture::new(&[]).await;

        fixture.run(&payload).await;
        fixture.run(&payload).await;

        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
        assert_eq!(
            fixture.observations().await,
            vec![expected_observation.clone(), expected_observation]
        );
        assert_eq!(fixture.model_state(state_agent_id).await, expected_state);
        if !state_agent_id.is_empty() {
            assert_eq!(fixture.model_state("").await, None);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn claude_observation_lifecycle_events_append_typed_observation_only() {
    let cases = [
        (
            json!({
                "hook_event_name": "SessionEnd",
                "session_id": "session-1",
                "transcript_path": "/tmp/session-1.jsonl",
                "reason": "prompt_input_exit",
            }),
            None,
            r#"{"type":"claude_session_end","reason":"prompt_input_exit"}"#,
        ),
        (
            json!({
                "hook_event_name": "PreCompact",
                "session_id": "session-1",
                "trigger": "manual",
                "custom_instructions": "keep the plan",
            }),
            None,
            r#"{"type":"claude_pre_compact","trigger":"manual"}"#,
        ),
        (
            json!({
                "hook_event_name": "PostCompact",
                "session_id": "session-1",
                "transcript_path": "/tmp/session-1.jsonl",
                "agent_id": "agent-3",
                "trigger": "auto",
                "compact_summary": "summary text",
            }),
            Some("agent-3"),
            r#"{"type":"claude_post_compact","trigger":"auto"}"#,
        ),
        (
            json!({
                "hook_event_name": "PermissionRequest",
                "session_id": "session-1",
                "permission_mode": "default",
                "tool_name": "Bash",
                "tool_input": {"command": "rm -rf build"},
                "permission_suggestions": [{"type": "addRules"}],
            }),
            None,
            r#"{"type":"claude_permission_request","tool_name":"Bash","permission_mode":"default"}"#,
        ),
        (
            json!({
                "hook_event_name": "PermissionRequest",
                "session_id": "session-1",
                "tool_name": "mcp__memory__create",
                "mcp_server": {"name": "memory"},
            }),
            None,
            r#"{"type":"claude_permission_request","tool_name":"mcp__memory__create"}"#,
        ),
        (
            json!({
                "hook_event_name": "PermissionDenied",
                "session_id": "session-1",
                "permission_mode": "auto",
                "tool_name": "Bash",
                "tool_input": {"command": "curl example.com"},
                "tool_use_id": "toolu_012skwnrdeAgJHsjxzuhefU6",
                "reason": "Blocked by classifier",
            }),
            None,
            r#"{"type":"claude_permission_denied","tool_name":"Bash","tool_use_id":"toolu_012skwnrdeAgJHsjxzuhefU6","reason":"Blocked by classifier","permission_mode":"auto"}"#,
        ),
        (
            json!({
                "hook_event_name": "SubagentStart",
                "session_id": "session-1",
                "agent_id": "ab7e37cd55658e6c6",
                "agent_type": "general-purpose",
            }),
            Some("ab7e37cd55658e6c6"),
            r#"{"type":"claude_subagent_start","agent_type":"general-purpose"}"#,
        ),
        (
            json!({
                "hook_event_name": "SubagentStart",
                "session_id": "session-1",
                "agent_id": "a1",
                "agent_type": "",
            }),
            Some("a1"),
            r#"{"type":"claude_subagent_start"}"#,
        ),
        (
            json!({
                "hook_event_name": "SubagentStop",
                "session_id": "session-1",
                "permission_mode": "auto",
                "agent_id": "ab7e37cd55658e6c6",
                "agent_type": "general-purpose",
                "stop_hook_active": false,
                "agent_transcript_path": "/tmp/subagents/agent-ab7e37cd55658e6c6.jsonl",
                "last_assistant_message": "Wrote the file successfully.",
                "background_tasks": [],
                "session_crons": [],
            }),
            Some("ab7e37cd55658e6c6"),
            r#"{"type":"claude_subagent_stop","agent_type":"general-purpose"}"#,
        ),
    ];

    for (mut payload, expected_agent_id, expected_json) in cases {
        let fixture = Fixture::new(&[]).await;
        for field in ["transcript_path", "agent_transcript_path"] {
            if payload.get(field).is_some() {
                let path = fixture.dir.path().join(format!("{field}.jsonl"));
                std::fs::write(&path, "").expect("empty transcript");
                payload[field] = json!(path.to_string_lossy());
            }
        }

        fixture.run(&payload).await;

        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
        assert_eq!(
            existing_fields_json(fixture.raw_observations().await),
            vec![(
                expected_agent_id.map(str::to_string),
                expected_json.to_string()
            )]
        );
        assert_eq!(fixture.model_state_row_count().await, 0, "{payload}");
    }
}

#[test]
fn claude_observation_lifecycle_event_missing_required_field_is_rejected() {
    let cases = [
        json!({"hook_event_name": "SessionEnd", "session_id": "session-1"}),
        json!({"hook_event_name": "PreCompact", "session_id": "session-1", "trigger": ""}),
        json!({"hook_event_name": "PostCompact", "session_id": "session-1"}),
        json!({"hook_event_name": "PermissionRequest", "session_id": "session-1"}),
        json!({
            "hook_event_name": "PermissionDenied",
            "session_id": "session-1",
            "tool_name": "Bash",
            "reason": "Blocked by classifier",
        }),
        json!({
            "hook_event_name": "SubagentStart",
            "session_id": "session-1",
            "agent_type": "general-purpose",
        }),
        json!({"hook_event_name": "SubagentStop", "session_id": "session-1", "agent_id": " "}),
    ];

    for payload in cases {
        assert!(
            parse_agent_observation(&payload, OBSERVED_AT_MS).is_err(),
            "{payload}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_invalid_payload_appends_nothing() {
    let fixture = Fixture::new(&[]).await;

    fixture
        .run(&json!({"hook_event_name": "SessionEnd", "session_id": "session-1"}))
        .await;

    assert_eq!(fixture.events(), [ERROR_EVENT]);
    assert!(fixture.raw_observations().await.is_empty());
    assert_eq!(fixture.model_state_row_count().await, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_bridge_inherited_state_is_not_stored_in_observation() {
    let fixture = Fixture::new(&[]).await;
    let project_dir = fixture.dir.path().join("project");
    std::fs::create_dir_all(&project_dir).expect("project dir");
    let bridge_record = json!({"type": "bridge-session", "bridgeSessionId": "bridge-1"});
    let main_transcript = project_dir.join("session-1.jsonl");
    for transcript in [main_transcript.clone(), project_dir.join("member-1.jsonl")] {
        std::fs::write(transcript, format!("{bridge_record}\n")).expect("transcript");
    }
    let mut member_state = state("", OPUS, ObservationKind::SessionStart, "startup");
    member_state.session_id = String::from("cc_member-1");
    member_state.observed_at_ms = 5;
    fixture
        .db()
        .await
        .upsert_claude_model_state(member_state)
        .await
        .expect("seed bridge member state");
    let mut payload = session_start(None);
    payload["transcript_path"] = json!(main_transcript.to_string_lossy());

    fixture.run(&payload).await;

    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    assert_eq!(
        fixture.model_state("").await,
        Some(state(
            "",
            OPUS,
            ObservationKind::SessionStart,
            "bridge_inherited"
        ))
    );
    assert_eq!(
        fixture.observations().await,
        vec![(None, session_start_payload(None))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_writes_are_ordered_and_fail_independently() {
    let cases: [(&[&str], &[&str]); 3] = [
        (
            &["agent_observations"],
            &[AGENT_OBSERVATION_WRITE_FAILED_EVENT],
        ),
        (&["claude_model_state"], &[DB_WRITE_FAILED_EVENT]),
        (
            &["claude_model_state", "agent_observations"],
            &[DB_WRITE_FAILED_EVENT, AGENT_OBSERVATION_WRITE_FAILED_EVENT],
        ),
    ];

    for (dropped_tables, expected_events) in cases {
        let fixture = Fixture::new(dropped_tables).await;

        fixture.run(&session_start(Some("claude-opus-5-5"))).await;

        assert_eq!(fixture.events(), expected_events);
        if !dropped_tables.contains(&"claude_model_state") {
            assert_eq!(
                fixture.model_state("").await,
                Some(state("", OPUS, ObservationKind::SessionStart, "startup"))
            );
        }
        if !dropped_tables.contains(&"agent_observations") {
            assert_eq!(
                fixture.observations().await,
                vec![(None, session_start_payload(Some(OPUS)))]
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_unrecognized_event_does_not_open_database() {
    let dir = tempfile::tempdir().expect("temp dir");
    let logger = RecordingLogger::default();
    let mut opened = false;

    let output = run_claude_observation_from_payload_with(
        dir.path(),
        &json!({"hook_event_name": "FutureUnknownEvent", "session_id": "session-1"}).to_string(),
        Some(&logger),
        || Ok(OBSERVED_AT_MS),
        async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
            opened = true;
            anyhow::bail!("database must not open for unrecognized events")
        },
        async || panic!("version discovery runs only on SessionStart"),
    )
    .await;

    assert_eq!(output, "");
    assert!(!opened);
    assert!(logger.0.lock().unwrap().is_empty());
}

const SUBAGENT_A: &str = "a1f0c2";

type UsageRow = (Option<String>, ClaudeModelUsageSnapshot);
type InvocationTimeRow = (Option<String>, String, i64);
type PayloadFor = fn(&Fixture) -> Value;
const SUBAGENT_B: &str = "b2e1d3";

impl Fixture {
    fn main_transcript(&self) -> PathBuf {
        self.dir.path().join("project").join("session-1.jsonl")
    }

    fn subagent_transcript(&self, agent_id: &str) -> PathBuf {
        self.dir
            .path()
            .join("project")
            .join("session-1")
            .join("subagents")
            .join(format!("agent-{agent_id}.jsonl"))
    }

    fn hook(&self, event: &str) -> Value {
        json!({
            "hook_event_name": event,
            "session_id": "session-1",
            "transcript_path": self.main_transcript().to_string_lossy(),
        })
    }

    fn subagent_stop(&self, agent_id: &str) -> Value {
        let mut payload = self.hook("SubagentStop");
        payload["agent_id"] = json!(agent_id);
        payload["agent_transcript_path"] =
            json!(self.subagent_transcript(agent_id).to_string_lossy());
        payload
    }

    fn session_end(&self) -> Value {
        let mut payload = self.hook("SessionEnd");
        payload["reason"] = json!("prompt_input_exit");
        payload
    }

    async fn usage_rows(&self) -> Vec<UsageRow> {
        self.observations()
            .await
            .into_iter()
            .filter_map(|(agent_id, payload)| match payload {
                AgentObservationPayload::ClaudeModelUsage(snapshot) => Some((agent_id, snapshot)),
                _ => None,
            })
            .collect()
    }

    async fn invocation_time_rows(&self) -> Vec<InvocationTimeRow> {
        self.observations()
            .await
            .into_iter()
            .filter_map(|(agent_id, payload)| match payload {
                AgentObservationPayload::ClaudeModelInvocationTime {
                    message_id,
                    invocation_at_ms,
                } => Some((agent_id, message_id, invocation_at_ms)),
                _ => None,
            })
            .collect()
    }

    async fn lifecycle_rows(&self) -> Vec<ObservationRow> {
        self.observations()
            .await
            .into_iter()
            .filter(|(_, payload)| {
                !matches!(
                    payload,
                    AgentObservationPayload::ClaudeModelUsage(_)
                        | AgentObservationPayload::ClaudeModelInvocationTime { .. }
                )
            })
            .map(|(agent_id, payload)| (agent_id, existing_fields(&payload)))
            .collect()
    }
}

fn assert_plain_uuidv7(observation_id: &str) {
    let id = uuid::Uuid::parse_str(observation_id).expect("plain UUID observation ID");
    assert_eq!(id.get_version_num(), 7, "{observation_id}");
    assert_eq!(id.to_string(), observation_id);
}

fn without(mut payload: Value, field: &str) -> Value {
    payload.as_object_mut().expect("object").remove(field);
    payload
}

fn write_transcript(path: &Path, records: &[Value]) {
    std::fs::create_dir_all(path.parent().expect("transcript parent")).expect("transcript dir");
    let mut contents = String::new();
    for record in records {
        contents.push_str(&record.to_string());
        contents.push('\n');
    }
    std::fs::write(path, contents).expect("transcript");
}

fn assistant(
    message_id: &str,
    stop_reason: Option<&str>,
    output_tokens: u64,
    agent_id: Option<&str>,
) -> Value {
    let mut record = json!({
        "type": "assistant",
        "requestId": format!("req_{message_id}"),
        "message": {
            "id": message_id,
            "model": "claude-opus-5-5",
            "stop_reason": stop_reason,
            "usage": {"input_tokens": 10, "output_tokens": output_tokens},
        },
    });
    if let Some(agent_id) = agent_id {
        record["agentId"] = json!(agent_id);
    }
    record
}

fn user(agent_id: Option<&str>) -> Value {
    let mut record = json!({"type": "user", "message": {"role": "user", "content": "go"}});
    if let Some(agent_id) = agent_id {
        record["agentId"] = json!(agent_id);
    }
    record
}

fn usage(
    agent_id: Option<&str>,
    message_id: &str,
    stop_reason: Option<&str>,
    output_tokens: u64,
) -> UsageRow {
    (
        agent_id.map(str::to_string),
        ClaudeModelUsageSnapshot {
            message_id: message_id.to_string(),
            request_id: Some(format!("req_{message_id}")),
            model_id: Some(String::from(OPUS)),
            stop_reason: stop_reason.map(str::to_string),
            counters: ClaudeModelUsageCounters {
                input_tokens: Some(10),
                output_tokens: Some(output_tokens),
                ..ClaudeModelUsageCounters::default()
            },
            iterations: None,
        },
    )
}

fn subagent_stop_row(agent_id: &str) -> ObservationRow {
    (
        Some(agent_id.to_string()),
        AgentObservationPayload::ClaudeSubagentStop {
            agent_type: None,
            local: ClaudeSubagentStopLocal::default(),
        },
    )
}

fn session_end_row() -> ObservationRow {
    (
        None,
        AgentObservationPayload::ClaudeSessionEnd {
            reason: String::from("prompt_input_exit"),
            prompt_id: None,
        },
    )
}

fn stop_row() -> ObservationRow {
    (
        None,
        AgentObservationPayload::ClaudeStop {
            stop_hook_active: None,
            background_tasks: None,
            session_crons: None,
            permission_mode: None,
            effort_level: None,
            prompt_id: None,
        },
    )
}

fn user_prompt_submit_row() -> ObservationRow {
    (
        None,
        AgentObservationPayload::ClaudeUserPromptSubmit {
            prompt_id: None,
            session_title: None,
            permission_mode: None,
        },
    )
}

async fn session_with_two_subagents() -> Fixture {
    let fixture = Fixture::new(&[]).await;
    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            assistant("msg_main", Some("end_turn"), 40, None),
        ],
    );
    for (agent_id, message_id) in [(SUBAGENT_A, "msg_a"), (SUBAGENT_B, "msg_b")] {
        write_transcript(
            &fixture.subagent_transcript(agent_id),
            &[
                user(Some(agent_id)),
                assistant(message_id, Some("end_turn"), 7, Some(agent_id)),
            ],
        );
    }
    fixture
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_usage_events_read_their_own_transcripts_and_replay_adds_nothing() {
    let main = usage(None, "msg_main", Some("end_turn"), 40);
    let sub_a = usage(Some(SUBAGENT_A), "msg_a", Some("end_turn"), 7);
    let sub_b = usage(Some(SUBAGENT_B), "msg_b", Some("end_turn"), 7);
    let cases: [(PayloadFor, Vec<ObservationRow>, Vec<UsageRow>); 6] = [
        (|f| f.hook("Stop"), vec![stop_row()], vec![main.clone()]),
        (|f| f.hook("StopFailure"), vec![], vec![main.clone()]),
        (
            |f| f.hook("UserPromptSubmit"),
            vec![user_prompt_submit_row()],
            vec![main.clone()],
        ),
        (
            |f| f.subagent_stop(SUBAGENT_A),
            vec![subagent_stop_row(SUBAGENT_A)],
            vec![sub_a.clone()],
        ),
        (
            |f| without(f.subagent_stop(SUBAGENT_B), "agent_transcript_path"),
            vec![subagent_stop_row(SUBAGENT_B)],
            vec![sub_b.clone()],
        ),
        (
            Fixture::session_end,
            vec![session_end_row()],
            vec![main, sub_a, sub_b],
        ),
    ];

    for (payload_for, expected_lifecycle, expected_usage) in cases {
        let fixture = session_with_two_subagents().await;
        let payload = payload_for(&fixture);

        fixture.run(&payload).await;
        fixture.run(&payload).await;

        assert!(
            fixture.events().is_empty(),
            "{payload}: {:?}",
            fixture.events()
        );
        assert_eq!(fixture.usage_rows().await, expected_usage, "{payload}");
        let mut replayed_lifecycle = expected_lifecycle.clone();
        replayed_lifecycle.extend(expected_lifecycle);
        assert_eq!(
            fixture.lifecycle_rows().await,
            replayed_lifecycle,
            "{payload}"
        );
        assert_eq!(fixture.model_state_row_count().await, 0, "{payload}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_usage_late_flush_and_resumed_rescan_add_only_new_snapshots() {
    let fixture = Fixture::new(&[]).await;
    let mut history = vec![
        user(None),
        assistant("msg_1", Some("tool_use"), 25, None),
        user(None),
        assistant("msg_2", None, 3, None),
    ];
    write_transcript(&fixture.main_transcript(), &history);

    fixture.run(&fixture.hook("Stop")).await;

    assert_eq!(
        fixture.usage_rows().await,
        vec![
            usage(None, "msg_1", Some("tool_use"), 25),
            usage(None, "msg_2", None, 3),
        ]
    );

    history.push(assistant("msg_2", Some("end_turn"), 90, None));
    write_transcript(&fixture.main_transcript(), &history);
    fixture.run(&fixture.hook("UserPromptSubmit")).await;

    let after_late_flush = vec![
        usage(None, "msg_1", Some("tool_use"), 25),
        usage(None, "msg_2", None, 3),
        usage(None, "msg_2", Some("end_turn"), 90),
    ];
    assert_eq!(fixture.usage_rows().await, after_late_flush);

    fixture.run(&fixture.hook("UserPromptSubmit")).await;
    assert_eq!(fixture.usage_rows().await, after_late_flush);

    history.extend([user(None), assistant("msg_3", Some("end_turn"), 11, None)]);
    write_transcript(&fixture.main_transcript(), &history);
    fixture.run(&fixture.hook("Stop")).await;

    let mut after_resume = after_late_flush;
    after_resume.push(usage(None, "msg_3", Some("end_turn"), 11));
    assert_eq!(fixture.usage_rows().await, after_resume);
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_interrupted_subagent_is_captured_only_by_session_end_sweep() {
    let fixture = Fixture::new(&[]).await;
    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            assistant("msg_main", Some("tool_use"), 40, None),
        ],
    );
    write_transcript(
        &fixture.subagent_transcript(SUBAGENT_A),
        &[
            user(Some(SUBAGENT_A)),
            assistant("msg_interrupted", None, 3, Some(SUBAGENT_A)),
        ],
    );
    let main_only = vec![usage(None, "msg_main", Some("tool_use"), 40)];

    fixture.run(&fixture.hook("UserPromptSubmit")).await;
    fixture.run(&fixture.hook("Stop")).await;

    assert_eq!(fixture.usage_rows().await, main_only);

    fixture.run(&fixture.session_end()).await;

    let mut swept = main_only;
    swept.push(usage(Some(SUBAGENT_A), "msg_interrupted", None, 3));
    assert_eq!(fixture.usage_rows().await, swept);
    assert_eq!(
        fixture.lifecycle_rows().await,
        vec![user_prompt_submit_row(), stop_row(), session_end_row()]
    );
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_parallel_subagent_stops_store_each_agent_once() {
    let fixture = session_with_two_subagents().await;
    let runtime = tokio::runtime::Handle::current();
    let start = std::sync::Barrier::new(2);
    tokio::task::block_in_place(|| {
        std::thread::scope(|scope| {
            for agent_id in [SUBAGENT_A, SUBAGENT_B] {
                let payload = fixture.subagent_stop(agent_id);
                let (runtime, start, fixture) = (&runtime, &start, &fixture);
                scope.spawn(move || {
                    start.wait();
                    runtime.block_on(fixture.run(&payload));
                });
            }
        });
    });
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());

    let mut usage_rows = fixture.usage_rows().await;
    usage_rows.sort_by(|left, right| left.1.message_id.cmp(&right.1.message_id));
    assert_eq!(
        usage_rows,
        vec![
            usage(Some(SUBAGENT_A), "msg_a", Some("end_turn"), 7),
            usage(Some(SUBAGENT_B), "msg_b", Some("end_turn"), 7),
        ]
    );
    let mut lifecycle_rows = fixture.lifecycle_rows().await;
    lifecycle_rows.sort_by(|left, right| left.0.cmp(&right.0));
    assert_eq!(
        lifecycle_rows,
        vec![subagent_stop_row(SUBAGENT_A), subagent_stop_row(SUBAGENT_B)]
    );

    fixture.run(&fixture.session_end()).await;

    assert_eq!(fixture.usage_rows().await.len(), 3);
    assert!(fixture
        .usage_rows()
        .await
        .contains(&usage(None, "msg_main", Some("end_turn"), 40)));
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_session_end_keeps_main_usage_when_subagent_discovery_fails() {
    let fixture = Fixture::new(&[]).await;
    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            assistant("msg_main", Some("end_turn"), 40, None),
        ],
    );
    let subagents_dir = fixture
        .subagent_transcript(SUBAGENT_A)
        .parent()
        .expect("subagents dir")
        .to_path_buf();
    std::fs::create_dir_all(subagents_dir.parent().expect("session dir")).expect("session dir");
    std::fs::write(&subagents_dir, "not a directory").expect("subagents file");

    fixture.run(&fixture.session_end()).await;

    assert_eq!(
        fixture.events(),
        [USAGE_CAPTURE_FAILED_EVENT, USAGE_CAPTURE_FAILED_EVENT],
        "model-call and subagent discovery each fail once"
    );
    assert_eq!(
        fixture.usage_rows().await,
        vec![usage(None, "msg_main", Some("end_turn"), 40)]
    );
    assert_eq!(fixture.lifecycle_rows().await, vec![session_end_row()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_session_end_persists_each_transcript_despite_failures() {
    let unreadable_subagent = "a9bad0";
    let fixture = session_with_two_subagents().await;
    std::fs::create_dir_all(fixture.subagent_transcript(unreadable_subagent))
        .expect("unreadable subagent transcript");

    fixture.run(&fixture.session_end()).await;

    assert_eq!(fixture.events(), [USAGE_CAPTURE_FAILED_EVENT]);
    assert_eq!(
        fixture.usage_rows().await,
        vec![
            usage(None, "msg_main", Some("end_turn"), 40),
            usage(Some(SUBAGENT_A), "msg_a", Some("end_turn"), 7),
            usage(Some(SUBAGENT_B), "msg_b", Some("end_turn"), 7),
        ]
    );

    let fixture = session_with_two_subagents().await;
    std::fs::remove_file(fixture.main_transcript()).expect("remove main transcript");

    fixture.run(&fixture.session_end()).await;

    assert_eq!(fixture.events(), [USAGE_CAPTURE_FAILED_EVENT]);
    assert_eq!(
        fixture.usage_rows().await,
        vec![
            usage(Some(SUBAGENT_A), "msg_a", Some("end_turn"), 7),
            usage(Some(SUBAGENT_B), "msg_b", Some("end_turn"), 7),
        ]
    );
    assert_eq!(fixture.lifecycle_rows().await, vec![session_end_row()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_forked_subagent_stop_before_parent_stop_keeps_parent_on_main_agent() {
    let fixture = Fixture::new(&[]).await;
    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            assistant("msg_parent", Some("tool_use"), 60, None),
        ],
    );
    let mut copied_parent = assistant("msg_parent", Some("tool_use"), 60, Some(SUBAGENT_A));
    copied_parent["parentUuid"] = Value::Null;
    write_transcript(
        &fixture.subagent_transcript(SUBAGENT_A),
        &[
            json!({
                "type": "fork-context-ref",
                "agentId": SUBAGENT_A,
                "parentSessionId": "session-1",
                "parentLastUuid": "uuid-parent",
            }),
            copied_parent,
            user(Some(SUBAGENT_A)),
            assistant("msg_child", Some("end_turn"), 8, Some(SUBAGENT_A)),
        ],
    );

    fixture.run(&fixture.subagent_stop(SUBAGENT_A)).await;

    assert_eq!(
        fixture.usage_rows().await,
        vec![usage(Some(SUBAGENT_A), "msg_child", Some("end_turn"), 8)]
    );

    fixture.run(&fixture.hook("Stop")).await;
    fixture.run(&fixture.session_end()).await;

    assert_eq!(
        fixture.usage_rows().await,
        vec![
            usage(Some(SUBAGENT_A), "msg_child", Some("end_turn"), 8),
            usage(None, "msg_parent", Some("tool_use"), 60),
        ]
    );
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_usage_capture_fails_open_and_keeps_lifecycle_observation() {
    let cases: [(PayloadFor, Vec<ObservationRow>); 4] = [
        (|f| f.hook("Stop"), vec![stop_row()]),
        (
            |f| without(f.hook("Stop"), "transcript_path"),
            vec![stop_row()],
        ),
        (Fixture::session_end, vec![session_end_row()]),
        (
            |f| f.subagent_stop(SUBAGENT_A),
            vec![subagent_stop_row(SUBAGENT_A)],
        ),
    ];

    for (payload_for, expected_lifecycle) in cases {
        let fixture = Fixture::new(&[]).await;
        let payload = payload_for(&fixture);

        fixture.run(&payload).await;

        assert_eq!(fixture.events(), [USAGE_CAPTURE_FAILED_EVENT], "{payload}");
        assert!(fixture.usage_rows().await.is_empty(), "{payload}");
        assert_eq!(
            fixture.lifecycle_rows().await,
            expected_lifecycle,
            "{payload}"
        );
    }
}

const HISTORICAL_MS: i64 = 1_735_689_600_000;

fn at_ms(mut record: Value, unix_ms: i64) -> Value {
    let timestamp = chrono::DateTime::from_timestamp_millis(unix_ms).expect("valid timestamp");
    record["timestamp"] = json!(timestamp.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    record
}

fn invocation_time(
    agent_id: Option<&str>,
    message_id: &str,
    invocation_at_ms: i64,
) -> InvocationTimeRow {
    (
        agent_id.map(str::to_string),
        message_id.to_string(),
        invocation_at_ms,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_historical_transcript_records_transcript_time_not_hook_time() {
    let fixture = Fixture::new(&[]).await;
    let history = vec![
        user(None),
        at_ms(assistant("msg_1", None, 2, None), HISTORICAL_MS),
        at_ms(
            assistant("msg_1", Some("tool_use"), 25, None),
            HISTORICAL_MS + 1_500,
        ),
        user(None),
        at_ms(
            assistant("msg_2", Some("end_turn"), 9, None),
            HISTORICAL_MS + 60_000,
        ),
        json!({"type": "system", "subtype": "compact_boundary"}),
        at_ms(
            assistant("msg_1", Some("tool_use"), 25, None),
            HISTORICAL_MS + 3_600_000,
        ),
    ];
    write_transcript(&fixture.main_transcript(), &history);

    for payload in [
        fixture.hook("Stop"),
        fixture.hook("UserPromptSubmit"),
        fixture.session_end(),
        fixture.hook("Stop"),
    ] {
        fixture.run(&payload).await;
    }

    assert_eq!(
        fixture.usage_rows().await,
        vec![
            usage(None, "msg_1", None, 2),
            usage(None, "msg_1", Some("tool_use"), 25),
            usage(None, "msg_2", Some("end_turn"), 9),
        ]
    );
    assert_eq!(
        fixture.invocation_time_rows().await,
        vec![
            invocation_time(None, "msg_1", HISTORICAL_MS),
            invocation_time(None, "msg_2", HISTORICAL_MS + 60_000),
        ]
    );
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_rescan_recovers_invocation_time_without_duplicating_usage() {
    let fixture = Fixture::new(&[]).await;
    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            at_ms(
                assistant("msg_1", Some("end_turn"), 25, None),
                HISTORICAL_MS,
            ),
        ],
    );
    let (agent_id, snapshot) = usage(None, "msg_1", Some("end_turn"), 25);
    fixture
        .db()
        .await
        .insert_claude_model_usage_snapshots(vec![ClaudeModelUsageInsert {
            session_id: String::from("cc_session-1"),
            agent_id,
            observed_at_ms: OBSERVED_AT_MS,
            snapshot,
        }])
        .await
        .expect("previously captured usage");
    let captured_usage = fixture.raw_observations().await;

    fixture.run(&fixture.hook("Stop")).await;
    fixture.run(&fixture.hook("Stop")).await;

    let rows = fixture.raw_observations().await;
    assert_eq!(&rows[..captured_usage.len()], &captured_usage[..]);
    assert_eq!(
        fixture.usage_rows().await,
        vec![usage(None, "msg_1", Some("end_turn"), 25)]
    );
    assert_eq!(
        fixture.invocation_time_rows().await,
        vec![invocation_time(None, "msg_1", HISTORICAL_MS)]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_earlier_invocation_time_found_later_appends_a_row() {
    let fixture = Fixture::new(&[]).await;
    let later = at_ms(
        assistant("msg_1", Some("end_turn"), 25, None),
        HISTORICAL_MS + 5_000,
    );
    write_transcript(&fixture.main_transcript(), &[user(None), later.clone()]);
    fixture.run(&fixture.hook("Stop")).await;

    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            at_ms(
                assistant("msg_1", Some("end_turn"), 25, None),
                HISTORICAL_MS,
            ),
            later,
        ],
    );
    fixture.run(&fixture.hook("Stop")).await;
    fixture.run(&fixture.hook("Stop")).await;

    assert_eq!(
        fixture.usage_rows().await,
        vec![usage(None, "msg_1", Some("end_turn"), 25)]
    );
    assert_eq!(
        fixture.invocation_time_rows().await,
        vec![
            invocation_time(None, "msg_1", HISTORICAL_MS + 5_000),
            invocation_time(None, "msg_1", HISTORICAL_MS),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_missing_or_invalid_transcript_time_is_not_replaced_by_hook_time() {
    let fixture = Fixture::new(&[]).await;
    let mut invalid = assistant("msg_2", Some("end_turn"), 9, None);
    invalid["timestamp"] = json!("yesterday");
    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            assistant("msg_1", Some("end_turn"), 25, None),
            invalid,
        ],
    );

    fixture.run(&fixture.hook("Stop")).await;

    assert_eq!(
        fixture.usage_rows().await,
        vec![
            usage(None, "msg_1", Some("end_turn"), 25),
            usage(None, "msg_2", Some("end_turn"), 9),
        ]
    );
    assert!(fixture.invocation_time_rows().await.is_empty());
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_subagent_invocation_times_keep_agent_and_skip_copied_parent() {
    let fixture = Fixture::new(&[]).await;
    write_transcript(
        &fixture.main_transcript(),
        &[
            user(None),
            at_ms(
                assistant("msg_parent", Some("tool_use"), 60, None),
                HISTORICAL_MS,
            ),
        ],
    );
    let mut copied_parent = at_ms(
        assistant("msg_parent", Some("tool_use"), 60, Some(SUBAGENT_A)),
        HISTORICAL_MS,
    );
    copied_parent["parentUuid"] = Value::Null;
    write_transcript(
        &fixture.subagent_transcript(SUBAGENT_A),
        &[
            json!({
                "type": "fork-context-ref",
                "agentId": SUBAGENT_A,
                "parentSessionId": "session-1",
            }),
            copied_parent,
            user(Some(SUBAGENT_A)),
            at_ms(
                assistant("msg_child", Some("end_turn"), 8, Some(SUBAGENT_A)),
                HISTORICAL_MS + 2_000,
            ),
        ],
    );

    fixture.run(&fixture.subagent_stop(SUBAGENT_A)).await;
    fixture.run(&fixture.session_end()).await;

    assert_eq!(
        fixture.invocation_time_rows().await,
        vec![
            invocation_time(Some(SUBAGENT_A), "msg_child", HISTORICAL_MS + 2_000),
            invocation_time(None, "msg_parent", HISTORICAL_MS),
        ]
    );
    assert_eq!(
        fixture.usage_rows().await,
        vec![
            usage(Some(SUBAGENT_A), "msg_child", Some("end_turn"), 8),
            usage(None, "msg_parent", Some("tool_use"), 60),
        ]
    );
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

#[tokio::test(flavor = "multi_thread")]
async fn claude_observation_copied_session_adds_no_usage_or_invocation_time_rows() {
    let fixture = Fixture::new(&[]).await;
    let history = vec![
        user(None),
        at_ms(
            assistant("msg_1", Some("end_turn"), 25, None),
            HISTORICAL_MS,
        ),
    ];
    write_transcript(&fixture.main_transcript(), &history);
    fixture.run(&fixture.hook("Stop")).await;
    assert_eq!(
        fixture.invocation_time_rows().await,
        vec![invocation_time(None, "msg_1", HISTORICAL_MS)]
    );
    let before = transcript_derived_observation_ids(&fixture).await;

    let copy_path = fixture.dir.path().join("project").join("session-2.jsonl");
    write_transcript(&copy_path, &history);
    let mut copy_stop = fixture.hook("Stop");
    copy_stop["session_id"] = json!("session-2");
    copy_stop["transcript_path"] = json!(copy_path.to_string_lossy());
    fixture.run(&copy_stop).await;

    assert_eq!(transcript_derived_observation_ids(&fixture).await, before);
    assert!(fixture.events().is_empty(), "{:?}", fixture.events());
}

async fn transcript_derived_observation_ids(fixture: &Fixture) -> Vec<String> {
    fixture
        .db()
        .await
        .query_map(
            "SELECT observation_id FROM agent_observations \
             WHERE observation_id LIKE 'claude-%' ORDER BY id ASC",
            (),
            |row| row.get::<String>(0).map_err(Into::into),
        )
        .await
        .expect("transcript-derived observation rows")
}

mod stop_and_prompt_lifecycle {
    use serde_json::{json, Value};

    use super::{assert_plain_uuidv7, usage, user, write_transcript, Fixture};
    use crate::services::agent_trace_export::AgentTraceExportReader;
    use crate::services::hooks::claude_fixture::claude_fixture;

    fn real(fixture: &Fixture, name: &str) -> Value {
        let mut payload = claude_fixture(name);
        write_transcript(&fixture.main_transcript(), &[]);
        payload["session_id"] = json!("session-1");
        payload["transcript_path"] = json!(fixture.main_transcript().to_string_lossy());
        payload
    }

    async fn stored(fixture: &Fixture) -> Vec<(String, Value)> {
        fixture
            .db()
            .await
            .query_map(
                "SELECT observation_id, payload FROM agent_observations \
                 WHERE observation_id NOT LIKE 'exec-%' ORDER BY id ASC",
                (),
                |row| {
                    Ok((
                        row.get::<String>(0)?,
                        serde_json::from_str(&row.get::<String>(1)?)?,
                    ))
                },
            )
            .await
            .expect("agent_observations rows")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn real_payloads_append_one_exportable_row_without_conversation_text() {
        let cases = [
            (
                "Stop",
                json!({
                    "type": "claude_stop",
                    "stop_hook_active": false,
                    "background_tasks": [],
                    "session_crons": [],
                    "permission_mode": "default",
                    "effort_level": "medium",
                    "prompt_id": "11ed5ab6-4ee2-46ee-af90-361b4d7f5bbf",
                }),
            ),
            (
                "Stop-background_tasks",
                json!({
                    "type": "claude_stop",
                    "stop_hook_active": false,
                    "background_tasks": [{
                        "id": "afcffb688b1e171ac",
                        "type": "subagent",
                        "status": "running",
                        "description": "Reply ONE",
                        "agent_type": "general-purpose",
                    }],
                    "session_crons": [],
                    "permission_mode": "default",
                    "effort_level": "medium",
                    "prompt_id": "2cbedd3b-7621-485a-ae8f-d90f4c66e26e",
                }),
            ),
            (
                "UserPromptSubmit",
                json!({
                    "type": "claude_user_prompt_submit",
                    "permission_mode": "default",
                    "prompt_id": "6ec9be50-12fd-43eb-8416-9d0eae1c9372",
                }),
            ),
        ];

        for (name, expected) in cases {
            let fixture = Fixture::new(&[]).await;

            fixture.run(&real(&fixture, name)).await;

            let rows = stored(&fixture).await;
            assert_eq!(rows.len(), 1, "{name}");
            let (observation_id, payload) = &rows[0];
            assert_plain_uuidv7(observation_id);
            assert_eq!(payload, &expected, "{name}");
            let db = fixture.db().await;
            let exported: Vec<_> = AgentTraceExportReader::new(&db, &fixture.logger)
                .read_agent_observations_after(0, 100)
                .await
                .expect("export")
                .into_iter()
                .filter(|row| !row.observation_id.starts_with("exec-"))
                .collect();
            assert_eq!(exported.len(), 1, "{name}");
            assert_eq!(&exported[0].observation_id, observation_id);
            assert_eq!(
                &serde_json::from_str::<Value>(&exported[0].payload).unwrap(),
                &expected
            );
            assert!(fixture.events().is_empty(), "{:?}", fixture.events());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn session_title_is_stored_and_invalid_optional_fields_keep_usage_capture() {
        for event in ["Stop", "UserPromptSubmit"] {
            let fixture = Fixture::new(&[]).await;
            write_transcript(
                &fixture.main_transcript(),
                &[
                    user(None),
                    super::assistant("msg_main", Some("end_turn"), 40, None),
                ],
            );
            let mut payload = fixture.hook(event);
            payload["agent_id"] = json!("");
            payload["permission_mode"] = json!(7);
            payload["session_title"] = json!("Title");

            fixture.run(&payload).await;

            assert_eq!(
                fixture.usage_rows().await,
                vec![usage(None, "msg_main", Some("end_turn"), 40)]
            );
            let expected = if event == "Stop" {
                json!({"type": "claude_stop"})
            } else {
                json!({"type": "claude_user_prompt_submit", "session_title": "Title"})
            };
            assert_eq!(stored(&fixture).await[0].1, expected);
            assert!(fixture.events().is_empty(), "{:?}", fixture.events());
        }
    }
}

mod subagent_response {
    use serde_json::{json, Value};

    use super::{
        assistant, usage, user, without, write_transcript, Fixture, OBSERVED_AT_MS,
        SUBAGENT_RESPONSE_WRITE_FAILED_EVENT,
    };
    use crate::services::agent_trace_db::{AgentObservationPayload, ClaudeSubagentStopLocal};
    use crate::services::hooks::claude_fixture::claude_fixture;

    pub(super) fn stop(fixture: &Fixture, name: &str) -> Value {
        let mut payload = claude_fixture(name);
        let agent_id = payload["agent_id"].as_str().expect("agent_id").to_string();
        let transcript = fixture.subagent_transcript(&agent_id);
        write_transcript(
            &transcript,
            &[
                user(Some(&agent_id)),
                assistant("msg_sub", Some("end_turn"), 7, Some(&agent_id)),
            ],
        );
        payload["session_id"] = json!("session-1");
        payload["transcript_path"] = json!(fixture.main_transcript().to_string_lossy());
        payload["agent_transcript_path"] = json!(transcript.to_string_lossy());
        payload
    }

    async fn responses(fixture: &Fixture) -> Vec<(String, String)> {
        fixture
            .db()
            .await
            .query_map(
                "SELECT p.message_id, p.text, p.type, p.session_id, m.role, \
                 p.generated_at_unix_ms FROM parts p JOIN messages m \
                 ON m.session_id = p.session_id AND m.message_id = p.message_id \
                 ORDER BY p.id ASC",
                (),
                |row| {
                    assert_eq!(row.get::<String>(2)?, "text");
                    assert_eq!(row.get::<String>(3)?, "cc_session-1");
                    assert_eq!(row.get::<String>(4)?, "assistant");
                    assert_eq!(row.get::<i64>(5)?, OBSERVED_AT_MS);
                    Ok((row.get::<String>(0)?, row.get::<String>(1)?))
                },
            )
            .await
            .expect("parts")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resumed_subagent_keeps_every_completion() {
        const PREFIX: &str = "cc:subagent:afcffb688b1e171ac:";
        let fixture = Fixture::new(&[]).await;
        for name in [
            "SubagentStop-resumed-1",
            "SubagentStop-resumed-2",
            "SubagentStop-resumed-3",
        ] {
            fixture.run(&stop(&fixture, name)).await;
        }

        let responses = responses(&fixture).await;
        let texts: Vec<&str> = responses.iter().map(|(_, text)| text.as_str()).collect();
        assert_eq!(texts, ["ONE", "TWO", "THREE"]);
        let mut completions: Vec<uuid::Uuid> = responses
            .iter()
            .map(|(id, _)| {
                let completion = id.strip_prefix(PREFIX).expect("subagent message ID");
                uuid::Uuid::parse_str(completion).expect("uuid")
            })
            .collect();
        assert!(completions.iter().all(|id| id.get_version_num() == 7));
        completions.sort();
        completions.dedup();
        assert_eq!(completions.len(), 3);
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn subagent_response_part_stores_native_agent_metadata() {
        let fixture = Fixture::new(&[]).await;
        let mut payload = stop(&fixture, "SubagentStop-resumed-1");
        payload["agent_type"] = json!("Explore");

        fixture.run(&payload).await;

        let metadata = fixture
            .db()
            .await
            .query_map(
                "SELECT tool_call_id, agent_id, agent_type FROM parts",
                (),
                |row| {
                    Ok((
                        row.get::<Option<String>>(0)?,
                        row.get::<Option<String>>(1)?,
                        row.get::<Option<String>>(2)?,
                    ))
                },
            )
            .await
            .expect("parts");
        assert_eq!(
            metadata,
            [(
                None,
                Some("afcffb688b1e171ac".to_owned()),
                Some("Explore".to_owned())
            )]
        );
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn internal_agents_keep_lifecycle_and_usage_without_a_response() {
        for (name, drop_agent_type) in [
            ("SubagentStop-compaction", false),
            ("SubagentStop-internal_after_stop", false),
            ("SubagentStop", true),
        ] {
            let fixture = Fixture::new(&[]).await;
            let mut payload = stop(&fixture, name);
            if drop_agent_type {
                payload = without(payload, "agent_type");
            }
            let agent_id = payload["agent_id"].as_str().expect("agent_id").to_string();

            fixture.run(&payload).await;

            assert_eq!(responses(&fixture).await, [], "{name}");
            assert_eq!(
                fixture.lifecycle_rows().await,
                [(
                    Some(agent_id.clone()),
                    AgentObservationPayload::ClaudeSubagentStop {
                        agent_type: None,
                        local: ClaudeSubagentStopLocal::default(),
                    },
                )],
                "{name}"
            );
            assert_eq!(
                fixture.usage_rows().await,
                [usage(Some(&agent_id), "msg_sub", Some("end_turn"), 7)],
                "{name}"
            );
            assert!(fixture.events().is_empty(), "{:?}", fixture.events());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn response_is_stored_as_received_and_empty_response_is_skipped() {
        let fixture = Fixture::new(&[]).await;
        let mut payload = stop(&fixture, "SubagentStop");
        for response in [json!(""), json!(" \n "), json!(null)] {
            payload["last_assistant_message"] = response;
            fixture.run(&payload).await;
        }
        fixture
            .run(&without(payload.clone(), "last_assistant_message"))
            .await;
        assert_eq!(responses(&fixture).await, []);

        payload["last_assistant_message"] = json!("  indented\n");
        fixture.run(&payload).await;

        let responses = responses(&fixture).await;
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].1, "  indented\n");
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn response_and_observation_writes_fail_independently() {
        let fixture = Fixture::new(&["parts"]).await;
        fixture.run(&stop(&fixture, "SubagentStop")).await;
        assert_eq!(fixture.events(), [SUBAGENT_RESPONSE_WRITE_FAILED_EVENT]);
        assert_eq!(fixture.lifecycle_rows().await.len(), 1);
        assert_eq!(fixture.usage_rows().await.len(), 1);

        let fixture = Fixture::new(&["agent_observations"]).await;
        fixture.run(&stop(&fixture, "SubagentStop")).await;
        assert_eq!(responses(&fixture).await.len(), 1);
    }
}

mod tool_call_lifecycle {
    use serde_json::{json, Value};

    use super::Fixture;
    use crate::services::agent_trace_db::AgentObservationPayload;
    use crate::services::hooks::claude_fixture::claude_fixture;
    use crate::services::hooks::conversation_trace::{
        parse_conversation_trace_request, persist_conversation_trace_request,
    };

    async fn conversation_trace(fixture: &Fixture, event: &Value) {
        let mut db = fixture.db().await;
        let request = parse_conversation_trace_request(&event.to_string()).expect("request");
        let output = persist_conversation_trace_request(&mut db, &request, Some(&fixture.logger))
            .await
            .expect("persist");
        assert_eq!(output, "");
    }

    fn tool_event(event_name: &str, tool_name: &str, tool_use_id: &str) -> Value {
        json!({
            "hook_event_name": event_name,
            "session_id": "session-1",
            "tool_name": tool_name,
            "tool_use_id": tool_use_id,
            "tool_input": {"command": tool_use_id},
            "tool_response": {"ok": true},
            "error": "boom",
            "reason": "denied by classifier",
        })
    }

    async fn parts_of(fixture: &Fixture, tool_use_id: &str) -> Vec<(String, String, Value)> {
        fixture
            .db()
            .await
            .query_map(
                "SELECT message_id, type, text FROM parts ORDER BY id ASC",
                (),
                |row| {
                    let text: Value = serde_json::from_str(&row.get::<String>(2)?)?;
                    Ok((row.get::<String>(0)?, row.get::<String>(1)?, text))
                },
            )
            .await
            .expect("parts")
            .into_iter()
            .filter(|(_, _, text)| text["tool_use_id"] == tool_use_id)
            .map(|(message_id, part_type, text)| (message_id, part_type, text["status"].clone()))
            .collect()
    }

    #[tokio::test]
    async fn attempts_and_completions_are_classified_by_tool_use_id() {
        let fixture = Fixture::new(&[]).await;
        let completions = [
            ("Bash", "ok", Some("PostToolUse")),
            ("Bash", "failed", Some("PostToolUseFailure")),
            ("mcp__dash0__getSpans", "mcp_ok", Some("PostToolUse")),
            (
                "mcp__dash0__getSpans",
                "mcp_failed",
                Some("PostToolUseFailure"),
            ),
            ("Bash", "denied", None),
            ("FutureTool", "unfinished", None),
        ];
        for (tool_name, tool_use_id, completion) in completions {
            conversation_trace(&fixture, &tool_event("PreToolUse", tool_name, tool_use_id)).await;
            if let Some(event_name) = completion {
                conversation_trace(&fixture, &tool_event(event_name, tool_name, tool_use_id)).await;
            }
        }
        fixture
            .run(&tool_event("PermissionDenied", "Bash", "denied"))
            .await;

        for (tool_use_id, completion) in [
            ("ok", Some(("cc:result", "tool_result", "success"))),
            ("failed", Some(("cc:tool", "tool_failure", "error"))),
            ("mcp_ok", Some(("cc:mcp", "mcp_tool", "success"))),
            ("mcp_failed", Some(("cc:mcp", "mcp_tool", "error"))),
            ("denied", None),
            ("unfinished", None),
        ] {
            let expected: Vec<_> = std::iter::once(("cc:attempt", "tool_call", "requested"))
                .chain(completion)
                .map(|(namespace, part_type, status)| {
                    (
                        format!("{namespace}:{tool_use_id}"),
                        part_type.to_owned(),
                        Value::from(status),
                    )
                })
                .collect();
            assert_eq!(parts_of(&fixture, tool_use_id).await, expected);
        }

        let denied: Vec<_> = fixture
            .observations()
            .await
            .into_iter()
            .map(|(_, payload)| match payload {
                AgentObservationPayload::ClaudePermissionDenied { tool_use_id, .. } => tool_use_id,
                other => panic!("unexpected observation {other:?}"),
            })
            .collect();
        assert_eq!(denied, ["denied"]);
    }

    #[tokio::test]
    async fn attempt_keeps_the_complete_input_and_metadata_once() {
        let fixture = Fixture::new(&[]).await;
        let mut event = claude_fixture("PreToolUse-Bash-subagent");
        event["session_id"] = "session-1".into();

        conversation_trace(&fixture, &event).await;
        conversation_trace(&fixture, &event).await;

        let parts: Vec<(String, Value)> = fixture
            .db()
            .await
            .query_map("SELECT message_id, text FROM parts", (), |row| {
                Ok((
                    row.get::<String>(0)?,
                    serde_json::from_str(&row.get::<String>(1)?)?,
                ))
            })
            .await
            .expect("parts");
        let expected = json!({
            "tool_use_id": event["tool_use_id"],
            "tool_name": "Bash",
            "input": event["tool_input"],
            "input_truncated": false,
            "input_original_bytes": event["tool_input"].to_string().len(),
            "status": "requested",
            "permission_mode": event["permission_mode"],
            "truncated": false,
            "original_bytes": 0,
            "agent_id": event["agent_id"],
            "agent_type": event["agent_type"],
            "effort_level": event["effort"]["level"],
            "prompt_id": event["prompt_id"],
        });
        let message_id = format!(
            "cc:attempt:{}",
            event["tool_use_id"].as_str().expect("tool_use_id")
        );
        assert_eq!(parts, [(message_id, expected)]);
    }
}

fn session_fixture(name: &str) -> Value {
    let mut payload = claude_fixture(name);
    payload["session_id"] = json!("session-1");
    payload
}

async fn stored_and_remote(payload: &Value) -> (Value, Value) {
    let fixture = Fixture::new(&[]).await;
    fixture
        .run_with_claude_version(payload, async || Some(String::from("9.9.9")))
        .await;
    let mut rows = fixture.observations().await;
    assert_eq!(rows.len(), 1, "{payload}");
    let (_, stored) = rows.remove(0);
    (
        serde_json::to_value(&stored).expect("stored JSON"),
        serde_json::to_value(stored.to_remote()).expect("remote JSON"),
    )
}

#[allow(clippy::too_many_lines)]
fn real_payload_cases() -> Vec<(&'static str, Value)> {
    vec![
        (
            "SessionStart-resume",
            json!({
                "type": "claude_session_start",
                "source": "resume",
                "cwd": "/workspace/repo",
                "seconds_since_last_response": 1,
                "context_tokens": 21539,
                "prompt_cache_likely_expired": false,
                "estimated_cache_write_usd": 0.1723,
                "sce_version": PACKAGE_VERSION,
                "claude_path_version": "9.9.9",
            }),
        ),
        (
            "PostModelSwitch-command",
            json!({
                "type": "claude_model_switch",
                "from_model": OPUS,
                "to_model": "claude/claude-sonnet-5-5",
                "source": "command",
                "requested_model": "sonnet",
                "context_tokens": 0,
                "prompt_cache_warm": false,
                "cache_ttl": "1h",
                "estimated_cache_write_usd": 0,
                "pricing": "catalog",
                "prompt_id": claude_fixture("PostModelSwitch-command")["prompt_id"],
            }),
        ),
        (
            "PreCompact-manual",
            json!({
                "type": "claude_pre_compact",
                "trigger": "manual",
                "custom_instructions": "keep it short",
                "prompt_id": claude_fixture("PreCompact-manual")["prompt_id"],
            }),
        ),
        (
            "PreCompact-manual-no_instructions",
            json!({
                "type": "claude_pre_compact",
                "trigger": "manual",
                "prompt_id": claude_fixture("PreCompact-manual-no_instructions")["prompt_id"],
            }),
        ),
        (
            "PostCompact-manual",
            json!({
                "type": "claude_post_compact",
                "trigger": "manual",
                "compact_summary": claude_fixture("PostCompact-manual")["compact_summary"],
                "prompt_id": claude_fixture("PostCompact-manual")["prompt_id"],
            }),
        ),
        (
            "PermissionRequest-Write",
            json!({
                "type": "claude_permission_request",
                "tool_name": "Write",
                "permission_mode": "default",
                "tool_input": {"file_path": "/workspace/repo/perm.txt", "content": "x"},
                "permission_suggestions": [
                    {"type": "setMode", "mode": "acceptEdits", "destination": "session"}
                ],
                "effort_level": "medium",
                "prompt_id": claude_fixture("PermissionRequest-Write")["prompt_id"],
            }),
        ),
        (
            "SessionEnd-other",
            json!({
                "type": "claude_session_end",
                "reason": "other",
                "prompt_id": claude_fixture("SessionEnd-other")["prompt_id"],
            }),
        ),
        (
            "SubagentStart",
            json!({
                "type": "claude_subagent_start",
                "agent_type": "general-purpose",
                "prompt_id": claude_fixture("SubagentStart")["prompt_id"],
            }),
        ),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_observation_real_payloads_store_local_fields_and_export_them_unchanged() {
    for (name, stored) in real_payload_cases() {
        assert_eq!(
            stored_and_remote(&session_fixture(name)).await,
            (stored.clone(), stored),
            "{name}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_observation_subagent_stop_and_denial_keep_complete_local_values() {
    let tasks = claude_fixture("Stop-background_tasks")["background_tasks"].clone();
    let crons = json!([{"id": "c1", "schedule": "* * * * *", "recurring": true, "prompt": "p"}]);
    let mut subagent_stop = session_fixture("SubagentStop");
    subagent_stop["background_tasks"] = tasks.clone();
    subagent_stop["session_crons"] = crons.clone();
    let parsed = parse_agent_observation(&subagent_stop, OBSERVED_AT_MS)
        .expect("parse")
        .expect("observation");

    assert_eq!(
        serde_json::to_value(&parsed.payload).expect("JSON"),
        json!({
            "type": "claude_subagent_stop",
            "agent_type": "general-purpose",
            "agent_transcript_path": subagent_stop["agent_transcript_path"],
            "stop_hook_active": false,
            "effort_level": "medium",
            "background_tasks": tasks,
            "session_crons": crons,
            "prompt_id": subagent_stop["prompt_id"],
        })
    );
    assert_eq!(
        serde_json::to_value(parsed.payload.to_remote()).expect("JSON"),
        serde_json::to_value(&parsed.payload).expect("JSON")
    );

    let denial = json!({
        "hook_event_name": "PermissionDenied",
        "session_id": "session-1",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "reason": "blocked",
        "tool_input": {"command": "x".repeat(32 * 1024)},
        "mcp_server": {"name": "srv"},
        "effort": {"level": "high"},
        "prompt_id": "prompt-1",
    });
    let (stored, remote) = stored_and_remote(&denial).await;
    assert_eq!(stored["tool_input"], denial["tool_input"]);
    assert_eq!(stored["mcp_server"], denial["mcp_server"]);
    assert_eq!(stored["effort_level"], "high");
    assert_eq!(stored["prompt_id"], "prompt-1");
    let input_text = denial["tool_input"].to_string();
    let cut = remote["tool_input"].as_str().expect("truncated tool_input");
    assert!(input_text.starts_with(cut));
    assert!(remote["tool_input"].to_string().len() <= 16 * 1024);
    assert_eq!(
        without(remote, "tool_input"),
        json!({
            "type": "claude_permission_denied",
            "tool_name": "Bash",
            "tool_use_id": "toolu_1",
            "reason": "blocked",
            "mcp_server": {"name": "srv"},
            "effort_level": "high",
            "prompt_id": "prompt-1",
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_observation_unexpected_optional_values_are_omitted() {
    let mut payload = session_start(None);
    payload["context_tokens"] = json!("many");
    payload["prompt_cache_likely_expired"] = json!(1);
    payload["session_title"] = Value::Null;
    payload["effort"] = json!("high");

    let (stored, _) = stored_and_remote(&payload).await;

    assert_eq!(
        stored,
        json!({
            "type": "claude_session_start",
            "source": "startup",
            "sce_version": PACKAGE_VERSION,
            "claude_path_version": "9.9.9",
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_observation_invalid_or_missing_prompt_id_is_omitted() {
    let names = [
        "PostModelSwitch-command",
        "PreCompact-manual",
        "PostCompact-manual",
        "PermissionRequest-Write",
        "SubagentStart",
        "SubagentStop",
        "SessionEnd-other",
    ];
    let denial = json!({
        "hook_event_name": "PermissionDenied",
        "session_id": "session-1",
        "tool_name": "Bash",
        "tool_use_id": "toolu_1",
        "reason": "blocked",
    });
    for payload in names.map(session_fixture).into_iter().chain([denial]) {
        for prompt_id in [None, Some(json!(7)), Some(json!("")), Some(Value::Null)] {
            let mut payload = without(payload.clone(), "prompt_id");
            if let Some(prompt_id) = prompt_id {
                payload["prompt_id"] = prompt_id;
            }

            let (stored, _) = stored_and_remote(&payload).await;

            assert_eq!(stored.get("prompt_id"), None, "{payload}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn session_start_versions_stores_sce_version_when_discovery_fails() {
    let fixture = Fixture::new(&[]).await;

    fixture.run(&session_start(None)).await;

    assert_eq!(
        fixture.observations().await,
        [(None, session_start_payload(None))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn session_start_versions_discovery_runs_only_for_session_start() {
    let fixture = Fixture::new(&[]).await;
    for name in [
        "PreCompact-manual",
        "PostModelSwitch-command",
        "SessionEnd-other",
    ] {
        fixture
            .run_with_claude_version(&session_fixture(name), async || {
                panic!("version discovery ran for {name}")
            })
            .await;
    }
    assert_eq!(fixture.observations().await.len(), 3);
}

#[tokio::test]
async fn session_start_versions_command_version_is_bounded_and_fails_open() {
    let shell = |script: &str| {
        let mut command = tokio::process::Command::new("sh");
        command.args(["-c", script]);
        command
    };
    let limit = Duration::from_secs(10);

    assert_eq!(
        command_version(shell("echo '2.1.337 (Claude Code)'"), limit).await,
        Some(String::from("2.1.337"))
    );
    assert_eq!(
        command_version(shell("echo 1.0; exit 1"), limit).await,
        None
    );
    assert_eq!(command_version(shell("true"), limit).await, None);
    assert_eq!(
        command_version(tokio::process::Command::new("sce-no-such-program"), limit).await,
        None
    );
    assert_eq!(
        command_version(shell("exec sleep 30"), Duration::from_millis(50)).await,
        None
    );
}

mod additional_lifecycle {
    use serde_json::{json, Value};

    use super::{assert_plain_uuidv7, session_fixture, without, Fixture};
    use crate::services::agent_trace_export::AgentTraceExportReader;

    fn cases() -> Vec<(&'static str, &'static str, Value)> {
        let shell = |invoked_by: &str, tool_use_id: &str, prompt_id: &str| {
            json!({
                "type": "claude_pre_skill_shell_command",
                "tool_name": "Bash",
                "tool_use_id": tool_use_id,
                "tool_input": {"command": "echo SHELL_OK"},
                "command_name": "shelly",
                "command_source": "projectSettings",
                "invoked_by": invoked_by,
                "permission_mode": "default",
                "effort_level": "medium",
                "prompt_id": prompt_id,
            })
        };
        let task = |kind: &str| {
            json!({
                "type": kind,
                "task_id": "1",
                "task_subject": "demo task",
                "task_description": "demo task",
                "prompt_id": "6b1c95d0-e1c5-418c-8411-2d3b44f26000",
            })
        };
        let notification = |kind: &str, message: &str, prompt_id: &str| {
            json!({
                "type": "claude_notification",
                "notification_type": kind,
                "message": message,
                "prompt_id": prompt_id,
            })
        };
        vec![
            (
                "ConfigChange-local_settings",
                "source",
                json!({
                    "type": "claude_config_change",
                    "source": "local_settings",
                    "file_path": "/workspace/repo/.claude/settings.local.json",
                    "prompt_id": "20184e66-bedd-4866-96b2-3bc5e440b174",
                }),
            ),
            (
                "CwdChanged",
                "new_cwd",
                json!({
                    "type": "claude_cwd_changed",
                    "old_cwd": "/workspace/repo",
                    "new_cwd": "/workspace/repo/sub",
                    "prompt_id": "6b1c95d0-e1c5-418c-8411-2d3b44f26000",
                }),
            ),
            (
                "PreSkillShellCommand-claude",
                "tool_use_id",
                shell(
                    "claude",
                    "toolu_01KxGq52RMiNJXKgTJ7iFKd1:preamble-0",
                    "78381a2e-78ad-425c-9022-6cf2e42a0866",
                ),
            ),
            (
                "PreSkillShellCommand-user",
                "tool_name",
                shell(
                    "user",
                    "9e5a9dd3-adbf-436c-9e48-b52087da5494:inner:preamble-0",
                    "4fdb436f-7bfb-491d-a39c-f9ca9840baad",
                ),
            ),
            ("TaskCreated", "task_id", task("claude_task_created")),
            ("TaskCompleted", "task_id", task("claude_task_completed")),
            (
                "Notification-idle_prompt",
                "notification_type",
                notification(
                    "idle_prompt",
                    "Claude is waiting for your input",
                    "90cca64a-777f-48ec-aac0-24c29f1fd900",
                ),
            ),
            (
                "Notification-permission_prompt",
                "notification_type",
                notification(
                    "permission_prompt",
                    "Claude needs your permission",
                    "3c0748eb-4bcb-45c4-82d0-1fd754c390de",
                ),
            ),
            (
                "Setup-init",
                "trigger",
                json!({"type": "claude_setup", "trigger": "init"}),
            ),
        ]
    }

    async fn stored(fixture: &Fixture) -> Vec<(String, Value)> {
        fixture
            .db()
            .await
            .query_map(
                "SELECT observation_id, payload FROM agent_observations \
                 WHERE observation_id NOT LIKE 'exec-%' ORDER BY id ASC",
                (),
                |row| {
                    Ok((
                        row.get::<String>(0)?,
                        serde_json::from_str(&row.get::<String>(1)?)?,
                    ))
                },
            )
            .await
            .expect("agent_observations rows")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn real_payloads_append_one_row_that_exports_with_a_plain_uuidv7() {
        for (name, _, expected) in cases() {
            let fixture = Fixture::new(&[]).await;

            fixture.run(&session_fixture(name)).await;

            let rows = stored(&fixture).await;
            assert_eq!(rows.len(), 1, "{name}");
            assert_plain_uuidv7(&rows[0].0);
            assert_eq!(rows[0].1, expected, "{name}");
            assert_eq!(fixture.model_state_row_count().await, 0, "{name}");
            let db = fixture.db().await;
            let exported: Vec<_> = AgentTraceExportReader::new(&db, &fixture.logger)
                .read_agent_observations_after(0, 100)
                .await
                .expect("export")
                .into_iter()
                .filter(|row| !row.observation_id.starts_with("exec-"))
                .collect();
            assert_eq!(exported.len(), 1, "{name}");
            assert_eq!(exported[0].observation_id, rows[0].0, "{name}");
            assert_eq!(
                serde_json::from_str::<Value>(&exported[0].payload).unwrap(),
                expected,
                "{name}"
            );
            assert!(fixture.events().is_empty(), "{:?}", fixture.events());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fail_open_when_an_identifying_field_is_missing() {
        for (name, field, _) in cases() {
            let fixture = Fixture::new(&[]).await;

            fixture.run(&without(session_fixture(name), field)).await;

            assert!(stored(&fixture).await.is_empty(), "{name}");
            assert_eq!(fixture.events(), [super::ERROR_EVENT], "{name}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn invalid_optional_fields_are_omitted() {
        let fixture = Fixture::new(&[]).await;
        let mut payload = session_fixture("Notification-idle_prompt");
        payload["agent_id"] = json!("");
        payload["message"] = json!(7);
        payload["title"] = json!("Title");
        payload["prompt_id"] = Value::Null;

        fixture.run(&payload).await;

        assert_eq!(
            stored(&fixture).await[0].1,
            json!({
                "type": "claude_notification",
                "notification_type": "idle_prompt",
                "title": "Title",
            })
        );
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }
}

#[test]
fn remote_observation_real_fixtures_of_existing_variants_project_unchanged_and_conform() {
    use crate::services::agent_trace_export::control_plane_contract::check_observation_payload;
    use crate::services::hooks::claude_fixture::claude_fixture_names;

    let existing_events = [
        "SessionStart",
        "PostModelSwitch",
        "SessionEnd",
        "PreCompact",
        "PostCompact",
        "PermissionRequest",
        "PermissionDenied",
        "SubagentStart",
        "SubagentStop",
    ];
    let mut projected = Vec::new();
    for name in claude_fixture_names() {
        let payload = session_fixture(&name);
        if !existing_events.contains(&payload["hook_event_name"].as_str().expect("event")) {
            continue;
        }
        let observation = parse_agent_observation(&payload, OBSERVED_AT_MS)
            .expect("parse")
            .expect("observation");
        let stored = serde_json::to_value(&observation.payload).expect("stored JSON");
        let remote =
            serde_json::to_value(observation.payload.to_remote().expect("remote")).expect("JSON");

        assert_eq!(check_observation_payload(&remote), [], "{name}");
        assert_eq!(remote, stored, "{name}");
        projected.push(name);
    }
    assert!(projected.len() >= 15, "{projected:?}");
}

#[test]
fn remote_observation_real_fixtures_of_new_variants_project_unchanged_and_conform() {
    use crate::services::agent_trace_export::control_plane_contract::check_observation_payload;
    use crate::services::hooks::claude_fixture::claude_fixture_names;

    let mut projected_types = std::collections::BTreeSet::new();
    for name in claude_fixture_names() {
        let payload = session_fixture(&name);
        let Ok(Some(observation)) = parse_agent_observation(&payload, OBSERVED_AT_MS) else {
            continue;
        };
        if !observation.payload.is_extended_lifecycle_event() {
            continue;
        }
        let stored = serde_json::to_value(&observation.payload).expect("stored JSON");
        let remote =
            serde_json::to_value(observation.payload.to_remote().expect("remote")).expect("JSON");

        assert_eq!(check_observation_payload(&remote), [], "{name}");
        assert_eq!(remote, stored, "{name}");
        projected_types.insert(stored["type"].as_str().expect("type").to_owned());
    }
    assert_eq!(projected_types.len(), 9, "{projected_types:?}");
}

mod remote_identity {
    use std::collections::BTreeSet;

    use serde_json::{json, Value};

    use super::subagent_response::stop;
    use super::{assert_plain_uuidv7, session_fixture, write_transcript, Fixture};
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_export::control_plane_contract::{
        check_message_row, check_observation_row, check_part_row, take_proposed_part_metadata,
    };
    use crate::services::agent_trace_export::AgentTraceExportReader;

    const NEW_TYPE_FIXTURES: [&str; 9] = [
        "Stop",
        "UserPromptSubmit",
        "ConfigChange-local_settings",
        "CwdChanged",
        "PreSkillShellCommand-claude",
        "TaskCreated",
        "TaskCompleted",
        "Notification-idle_prompt",
        "Setup-init",
    ];
    const HISTORICAL_OBSERVATION_ID: &str = "local-0198c0de-0000-7000-8000-000000000001";
    const HISTORICAL_SUBAGENT_MESSAGE_ID: &str =
        "cc:local:subagent:afcffb688b1e171ac:0198c0de-0000-7000-8000-000000000002";

    fn lifecycle_event(fixture: &Fixture, name: &str) -> Value {
        let mut payload = session_fixture(name);
        write_transcript(&fixture.main_transcript(), &[]);
        payload["transcript_path"] = json!(fixture.main_transcript().to_string_lossy());
        payload
    }

    async fn seed_historical(db: &RepositoryAgentTraceDb) {
        db.execute(
            "INSERT INTO agent_observations
             (observation_id, session_id, agent_id, harness, observed_at_ms, payload)
             VALUES (?1, 'cc_session-1', NULL, 'claude', 1, '{\"type\":\"claude_stop\"}')",
            [HISTORICAL_OBSERVATION_ID],
        )
        .await
        .expect("historical observation");
        db.execute(
            "INSERT INTO messages (session_id, message_id, role, generated_at_unix_ms)
             VALUES ('cc_session-1', ?1, 'assistant', 1)",
            [HISTORICAL_SUBAGENT_MESSAGE_ID],
        )
        .await
        .expect("historical message");
        db.execute(
            "INSERT INTO parts (type, text, message_id, session_id, generated_at_unix_ms)
             VALUES ('text', 'secret', ?1, 'cc_session-1', 1)",
            [HISTORICAL_SUBAGENT_MESSAGE_ID],
        )
        .await
        .expect("historical part");
    }

    async fn new_type_observation_ids(db: &RepositoryAgentTraceDb) -> Vec<(String, String)> {
        db.query_map(
            "SELECT observation_id, json_extract(payload, '$.type') FROM agent_observations
             WHERE observation_id <> ?1 AND observation_id NOT LIKE 'exec-%' ORDER BY id",
            [HISTORICAL_OBSERVATION_ID],
            |row| Ok((row.get::<String>(0)?, row.get::<String>(1)?)),
        )
        .await
        .expect("observation rows")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn new_observation_types_get_fresh_plain_uuidv7_ids_that_export_next_to_historical_rows()
    {
        let fixture = Fixture::new(&[]).await;
        let db = fixture.db().await;
        seed_historical(&db).await;
        for name in NEW_TYPE_FIXTURES {
            let event = lifecycle_event(&fixture, name);
            fixture.run(&event).await;
            fixture.run(&event).await;
        }

        let stored = new_type_observation_ids(&db).await;
        assert_eq!(stored.len(), 2 * NEW_TYPE_FIXTURES.len(), "{stored:?}");
        for (observation_id, _) in &stored {
            assert_plain_uuidv7(observation_id);
        }
        let distinct: BTreeSet<&str> = stored.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(distinct.len(), stored.len());
        assert_eq!(
            stored
                .iter()
                .map(|(_, kind)| kind.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            NEW_TYPE_FIXTURES.len()
        );

        let exported = AgentTraceExportReader::new(&db, &fixture.logger)
            .read_agent_observations_after(0, 100)
            .await
            .expect("export");
        let exported_ids: BTreeSet<&str> = exported
            .iter()
            .map(|row| row.observation_id.as_str())
            .filter(|observation_id| !observation_id.starts_with("exec-"))
            .collect();
        assert_eq!(exported_ids, distinct);
        for row in exported
            .iter()
            .filter(|row| !row.observation_id.starts_with("exec-"))
        {
            let row_json = serde_json::to_value(row).expect("observation row");
            assert_eq!(check_observation_row(&row_json), [], "{row_json}");
        }
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn subagent_completions_get_fresh_remote_ids_that_pair_and_export_without_history() {
        let fixture = Fixture::new(&[]).await;
        let db = fixture.db().await;
        seed_historical(&db).await;
        let completion = stop(&fixture, "SubagentStop-resumed-1");
        fixture.run(&completion).await;
        fixture.run(&completion).await;
        fixture.run(&stop(&fixture, "SubagentStop-resumed-2")).await;

        let reader = AgentTraceExportReader::new(&db, &fixture.logger);
        let messages = reader.read_messages_after(0, 100).await.expect("messages");
        let parts = reader.read_parts_after(0, 100).await.expect("parts");

        let exported: Vec<&str> = parts.iter().map(|row| row.message_id.as_str()).collect();
        assert_eq!(exported.len(), 3, "{exported:?}");
        let completions: BTreeSet<uuid::Uuid> = exported
            .iter()
            .map(|id| {
                let completion = id
                    .strip_prefix("cc:subagent:afcffb688b1e171ac:")
                    .expect("remote subagent ID");
                let uuid = uuid::Uuid::parse_str(completion).expect("UUID");
                assert_eq!(uuid.get_version_num(), 7, "{id}");
                uuid
            })
            .collect();
        assert_eq!(completions.len(), 3);
        assert_eq!(
            messages
                .iter()
                .map(|row| row.message_id.as_str())
                .collect::<Vec<_>>(),
            exported
        );
        for part in &parts {
            let mut part_row = serde_json::to_value(part).expect("part row");
            assert_eq!(
                take_proposed_part_metadata(&mut part_row),
                [
                    None,
                    Some("afcffb688b1e171ac".to_owned()),
                    Some("general-purpose".to_owned())
                ],
                "{}",
                part.message_id
            );
            assert_eq!(check_part_row(&part_row), [], "{}", part.message_id);
            let paired: Vec<_> = messages
                .iter()
                .filter(|message| {
                    message.session_id == part.session_id && message.message_id == part.message_id
                })
                .collect();
            assert_eq!(paired.len(), 1, "{}", part.message_id);
            let message_row = serde_json::to_value(paired[0]).expect("message row");
            assert_eq!(
                check_message_row(&message_row, &part_row),
                [],
                "{}",
                part.message_id
            );
        }
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }
}

mod fork_copy_usage {
    use serde_json::{json, Value};

    use super::Fixture;
    use crate::services::agent_trace_db::{
        AgentObservationPayload, ClaudeModelUsageCounters, ClaudeModelUsageSnapshot,
    };
    use crate::services::hooks::claude_fixture::claude_transcript_fixture;

    const ORIGINAL_SESSION: &str = "6d82e3ff-8abb-427b-a1ed-bc5f7a8d2a69";
    const FORK_SESSION: &str = "9e9439ec-07f3-444f-9a58-f54b8e911b1d";
    const INTERRUPTED: &str = "msg_011Ci3e5t2J35jWcWTrFUH19";
    const COMPLETED_COPY: &str = "msg_011Ci3e6nonerrA25RpZErpS";
    const FORK_MESSAGE: &str = "msg_011Ci3e6vUey5pZ3bCTMH1Mn";
    const FORK_MESSAGE_AT_MS: i64 = 1_797_343_592_978;

    type SessionRow = (String, AgentObservationPayload);

    fn capture_stop(fixture: &Fixture, session_id: &str, transcript: &str) -> Value {
        let path = fixture
            .dir
            .path()
            .join("project")
            .join(format!("{session_id}.jsonl"));
        std::fs::create_dir_all(path.parent().expect("transcript parent")).expect("project dir");
        std::fs::write(&path, claude_transcript_fixture(transcript)).expect("transcript");
        json!({
            "hook_event_name": "Stop",
            "session_id": session_id,
            "transcript_path": path.to_string_lossy(),
        })
    }

    async fn transcript_rows(fixture: &Fixture) -> Vec<SessionRow> {
        fixture
            .db()
            .await
            .query_map(
                "SELECT session_id, payload FROM agent_observations \
                 WHERE observation_id LIKE 'claude-%' ORDER BY id ASC",
                (),
                |row| {
                    Ok((
                        row.get::<String>(0)?,
                        serde_json::from_str(&row.get::<String>(1)?)?,
                    ))
                },
            )
            .await
            .expect("transcript-derived rows")
    }

    fn message_id_of(payload: &AgentObservationPayload) -> &str {
        match payload {
            AgentObservationPayload::ClaudeModelUsage(snapshot) => &snapshot.message_id,
            AgentObservationPayload::ClaudeModelInvocationTime { message_id, .. } => message_id,
            other => panic!("unexpected transcript-derived row: {other:?}"),
        }
    }

    fn rows_for<'a>(rows: &'a [SessionRow], message_id: &str) -> Vec<&'a SessionRow> {
        rows.iter()
            .filter(|(_, payload)| message_id_of(payload) == message_id)
            .collect()
    }

    fn fork_message_rows() -> Vec<SessionRow> {
        let counters = ClaudeModelUsageCounters {
            input_tokens: Some(2),
            output_tokens: Some(4),
            cache_read_input_tokens: Some(15517),
            cache_creation_input_tokens: Some(4804),
            cache_creation_5m_input_tokens: Some(0),
            cache_creation_1h_input_tokens: Some(4804),
        };
        let session = format!("cc_{FORK_SESSION}");
        vec![
            (
                session.clone(),
                AgentObservationPayload::ClaudeModelUsage(ClaudeModelUsageSnapshot {
                    message_id: FORK_MESSAGE.to_string(),
                    request_id: Some(String::from("req_011Ci3e6vPhN8XjYYXfXZ4cJ")),
                    model_id: Some(String::from("claude/claude-haiku-5-5")),
                    stop_reason: Some(String::from("end_turn")),
                    counters: counters.clone(),
                    iterations: Some(vec![counters]),
                }),
            ),
            (
                session,
                AgentObservationPayload::ClaudeModelInvocationTime {
                    message_id: FORK_MESSAGE.to_string(),
                    invocation_at_ms: FORK_MESSAGE_AT_MS,
                },
            ),
        ]
    }

    fn provisional_interrupted_usage() -> AgentObservationPayload {
        AgentObservationPayload::ClaudeModelUsage(ClaudeModelUsageSnapshot {
            message_id: INTERRUPTED.to_string(),
            request_id: Some(String::from("req_011Ci3e5su6hJ28ZVhVgdifW")),
            model_id: Some(String::from("claude/claude-haiku-5-5")),
            stop_reason: None,
            counters: ClaudeModelUsageCounters {
                input_tokens: Some(2),
                output_tokens: Some(2),
                cache_read_input_tokens: Some(18014),
                cache_creation_input_tokens: Some(93),
                cache_creation_5m_input_tokens: Some(0),
                cache_creation_1h_input_tokens: Some(93),
            },
            iterations: None,
        })
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_usage_fork_copy_original_then_fork_adds_only_the_fork_message() {
        let fixture = Fixture::new(&[]).await;
        fixture
            .run(&capture_stop(&fixture, ORIGINAL_SESSION, "CL-E36-original"))
            .await;
        let original_rows = transcript_rows(&fixture).await;
        let original_session = format!("cc_{ORIGINAL_SESSION}");
        let interrupted_usage: Vec<_> = rows_for(&original_rows, INTERRUPTED)
            .into_iter()
            .filter(|(_, payload)| matches!(payload, AgentObservationPayload::ClaudeModelUsage(_)))
            .cloned()
            .collect();
        assert_eq!(
            interrupted_usage,
            vec![(original_session.clone(), provisional_interrupted_usage())]
        );
        assert_eq!(rows_for(&original_rows, COMPLETED_COPY).len(), 2);

        fixture
            .run(&capture_stop(&fixture, FORK_SESSION, "CL-E36-fork"))
            .await;

        let rows = transcript_rows(&fixture).await;
        assert_eq!(rows[..original_rows.len()], original_rows[..]);
        assert_eq!(rows[original_rows.len()..], fork_message_rows()[..]);
        for message_id in [INTERRUPTED, COMPLETED_COPY] {
            assert!(rows_for(&rows, message_id)
                .iter()
                .all(|(session, _)| *session == original_session));
        }
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_usage_fork_copy_fork_only_stores_no_copied_usage() {
        let fixture = Fixture::new(&[]).await;

        fixture
            .run(&capture_stop(&fixture, FORK_SESSION, "CL-E36-fork"))
            .await;

        assert_eq!(transcript_rows(&fixture).await, fork_message_rows());
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_usage_fork_copy_repeated_scans_add_no_rows() {
        let fixture = Fixture::new(&[]).await;
        let original = capture_stop(&fixture, ORIGINAL_SESSION, "CL-E36-original");
        let fork = capture_stop(&fixture, FORK_SESSION, "CL-E36-fork");
        fixture.run(&original).await;
        fixture.run(&fork).await;
        let first_scan = transcript_rows(&fixture).await;

        fixture.run(&fork).await;
        fixture.run(&original).await;
        let mut fork_end = fork.clone();
        fork_end["hook_event_name"] = json!("SessionEnd");
        fork_end["reason"] = json!("other");
        fixture.run(&fork_end).await;

        assert_eq!(transcript_rows(&fixture).await, first_scan);
        assert!(fixture.events().is_empty(), "{:?}", fixture.events());
    }
}

#[test]
fn claude_model_call_discovery_lists_only_record_files_in_sorted_order() {
    let dir = tempfile::tempdir().expect("temp dir");
    let subagents_dir = dir.path().join("subagents");
    let model_calls_dir = subagents_dir.join("model-calls");
    std::fs::create_dir_all(model_calls_dir.join("nested.record")).expect("model-calls dir");
    for name in [
        "b.jsonl.record",
        "a.record",
        ".record",
        "notes.txt",
        "a.record.bak",
        "agent-x.jsonl",
    ] {
        std::fs::write(model_calls_dir.join(name), "").expect("model-calls file");
    }
    std::fs::write(subagents_dir.join("stray.record"), "").expect("subagents file");

    assert_eq!(
        model_call_records_in(&subagents_dir).expect("discovery"),
        vec![
            model_calls_dir.join("a.record"),
            model_calls_dir.join("b.jsonl.record"),
        ]
    );
}

#[test]
fn claude_model_call_discovery_without_directory_is_empty() {
    let dir = tempfile::tempdir().expect("temp dir");

    assert_eq!(
        model_call_records_in(&dir.path().join("subagents")).expect("discovery"),
        Vec::<PathBuf>::new()
    );
    std::fs::create_dir_all(dir.path().join("subagents")).expect("subagents dir");
    assert_eq!(
        model_call_records_in(&dir.path().join("subagents")).expect("discovery"),
        Vec::<PathBuf>::new()
    );
}

#[test]
fn claude_model_call_discovery_unlistable_directory_is_an_error() {
    let dir = tempfile::tempdir().expect("temp dir");
    let subagents_dir = dir.path().join("subagents");
    std::fs::create_dir_all(&subagents_dir).expect("subagents dir");
    std::fs::write(subagents_dir.join("model-calls"), "not a directory").expect("file");

    assert!(model_call_records_in(&subagents_dir).is_err());
}
