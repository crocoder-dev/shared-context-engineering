use std::path::Path;

use anyhow::{anyhow, Context, Result};
use serde_json::Value;

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservation, AgentObservationPayload, ClaudeModelStateObservation, ObservationKind,
};

use super::{
    current_unix_time_ms, normalize_claude_model_id, prefixed_diff_trace_session_id,
    read_hook_stdin, CLAUDE_TOOL_NAME,
};

const SESSION_START_EVENT: &str = "SessionStart";
const POST_MODEL_SWITCH_EVENT: &str = "PostModelSwitch";
const SESSION_END_EVENT: &str = "SessionEnd";
const PRE_COMPACT_EVENT: &str = "PreCompact";
const POST_COMPACT_EVENT: &str = "PostCompact";
const PERMISSION_REQUEST_EVENT: &str = "PermissionRequest";
const PERMISSION_DENIED_EVENT: &str = "PermissionDenied";
const SUBAGENT_START_EVENT: &str = "SubagentStart";
const SUBAGENT_STOP_EVENT: &str = "SubagentStop";
const ERROR_EVENT: &str = "sce.hooks.claude_observation.error";
const DB_OPEN_FAILED_EVENT: &str = "sce.hooks.claude_observation.agent_trace_db_open_failed";
const DB_WRITE_FAILED_EVENT: &str = "sce.hooks.claude_observation.agent_trace_db_write_failed";
const AGENT_OBSERVATION_WRITE_FAILED_EVENT: &str =
    "sce.hooks.claude_observation.agent_observation_write_failed";

pub(super) async fn run_claude_observation_subcommand<
    L: crate::services::observability::traits::Logger,
>(
    repository_root: &Path,
    logger: Option<&L>,
) -> String {
    crate::services::managed_telemetry::trace_export::record_claude_hook_command(
        crate::services::managed_telemetry::trace_export::ClaudeHookCommand::ClaudeObservation,
    );
    let stdin_payload = match read_hook_stdin() {
        Ok(payload) => payload,
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, None);
            return String::new();
        }
    };
    crate::services::managed_telemetry::trace_export::record_claude_hook_payload(&stdin_payload);

    run_claude_observation_from_payload(
        repository_root,
        &stdin_payload,
        logger,
        current_unix_time_ms,
    )
    .await
}

async fn run_claude_observation_from_payload<L: crate::services::observability::traits::Logger, F>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
    observed_at_ms: F,
) -> String
where
    F: FnOnce() -> Result<i64>,
{
    run_claude_observation_from_payload_with(
        repository_root,
        stdin_payload,
        logger,
        observed_at_ms,
        super::open_agent_trace_db_for_hook_runtime,
    )
    .await
}

async fn run_claude_observation_from_payload_with<
    L: crate::services::observability::traits::Logger,
    F,
    O,
>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
    observed_at_ms: F,
    open_db: O,
) -> String
where
    F: FnOnce() -> Result<i64>,
    O: std::ops::AsyncFnOnce(&Path, &'static str) -> Result<RepositoryAgentTraceDb>,
{
    let parsed = serde_json::from_str::<Value>(stdin_payload)
        .context("Invalid Claude observation payload from STDIN: expected valid JSON.");
    let session_id = parsed.as_ref().ok().and_then(raw_session_id);
    let observed_at_ms = match observed_at_ms() {
        Ok(observed_at_ms) if observed_at_ms >= 0 => observed_at_ms,
        Ok(observed_at_ms) => {
            let error = anyhow!(
                "Invalid Claude observation time: expected a non-negative millisecond value, got {observed_at_ms}."
            );
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
    };

    let parsed = match parsed {
        Ok(parsed) => parsed,
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, None);
            return String::new();
        }
    };
    let observation = match parse_agent_observation(&parsed, observed_at_ms) {
        Ok(Some(observation)) => observation,
        Ok(None) => return String::new(),
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
    };

    let db = match open_db(
        repository_root,
        "Failed to open Agent Trace DB for Claude observation persistence.",
    )
    .await
    {
        Ok(db) => db,
        Err(error) => {
            log_fail_open(
                logger,
                DB_OPEN_FAILED_EVENT,
                &error,
                Some(observation.session_id.as_str()),
            );
            return String::new();
        }
    };

    if let Some(model_state) = model_state_for(&db, &parsed, &observation).await {
        if let Err(error) = persist_claude_model_state(&db, model_state).await {
            log_fail_open(logger, DB_WRITE_FAILED_EVENT, &error, session_id.as_deref());
        }
    }

    if let Err(error) = db
        .insert_agent_observation(observation)
        .await
        .context("Failed to append Claude agent observation.")
    {
        log_fail_open(
            logger,
            AGENT_OBSERVATION_WRITE_FAILED_EVENT,
            &error,
            session_id.as_deref(),
        );
    }

    String::new()
}

async fn model_state_for(
    db: &RepositoryAgentTraceDb,
    parsed: &Value,
    observation: &AgentObservation,
) -> Option<ClaudeModelStateObservation> {
    let (model_id, observation_kind, source) = match &observation.payload {
        AgentObservationPayload::ClaudeSessionStart {
            model_id: Some(model_id),
            source,
        } => (
            model_id.clone(),
            ObservationKind::SessionStart,
            source.clone(),
        ),
        AgentObservationPayload::ClaudeSessionStart { model_id: None, .. } => {
            let transcript_path = parsed
                .get("transcript_path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())?;
            let model_id = newest_bridge_chain_model(db, Path::new(transcript_path)).await?;
            (
                model_id,
                ObservationKind::SessionStart,
                String::from("bridge_inherited"),
            )
        }
        AgentObservationPayload::ClaudeModelSwitch {
            to_model, source, ..
        } => (
            to_model.clone(),
            ObservationKind::PostModelSwitch,
            source.clone(),
        ),
        AgentObservationPayload::ClaudeSessionEnd { .. }
        | AgentObservationPayload::ClaudePreCompact { .. }
        | AgentObservationPayload::ClaudePostCompact { .. }
        | AgentObservationPayload::ClaudePermissionRequest { .. }
        | AgentObservationPayload::ClaudePermissionDenied { .. }
        | AgentObservationPayload::ClaudeSubagentStart { .. }
        | AgentObservationPayload::ClaudeSubagentStop { .. }
        | AgentObservationPayload::ClaudeModelUsage(_) => return None,
    };

    Some(ClaudeModelStateObservation {
        session_id: observation.session_id.clone(),
        agent_id: observation.agent_id.clone().unwrap_or_default(),
        model_id,
        observation_kind,
        source,
        observed_at_ms: observation.observed_at_ms,
    })
}

pub(super) async fn newest_bridge_chain_model(
    db: &RepositoryAgentTraceDb,
    transcript_path: &Path,
) -> Option<String> {
    let bridge_session_id =
        super::claude_bridge_session::extract_claude_bridge_session_id(transcript_path)?;
    let members = super::claude_bridge_session::find_claude_bridge_chain_session_ids(
        transcript_path,
        &bridge_session_id,
    );

    let mut winner: Option<(i64, String, String)> = None;
    for member in members {
        let member_session_id = prefixed_diff_trace_session_id(CLAUDE_TOOL_NAME, &member);
        let Ok(Some(state)) = db
            .claude_model_state_by_session_and_agent(&member_session_id, "")
            .await
        else {
            continue;
        };

        let should_replace = match &winner {
            None => true,
            Some((best_ms, best_session_id, _)) => {
                state.observed_at_ms > *best_ms
                    || (state.observed_at_ms == *best_ms && member_session_id > *best_session_id)
            }
        };
        if should_replace {
            winner = Some((state.observed_at_ms, member_session_id, state.model_id));
        }
    }

    winner.map(|(_, _, model_id)| model_id)
}

async fn persist_claude_model_state(
    db: &RepositoryAgentTraceDb,
    observation: ClaudeModelStateObservation,
) -> Result<()> {
    db.upsert_claude_model_state(observation)
        .await
        .context("Failed to persist Claude model-state observation.")?;
    Ok(())
}

fn parse_agent_observation(
    parsed: &Value,
    observed_at_ms: i64,
) -> Result<Option<AgentObservation>> {
    let payload = parsed.as_object().ok_or_else(|| {
        anyhow!("Invalid Claude observation payload from STDIN: expected a JSON object.")
    })?;

    let event_name = required_non_empty_string(payload, "hook_event_name")?;
    let observation_payload = match event_name.as_str() {
        SESSION_START_EVENT => AgentObservationPayload::ClaudeSessionStart {
            model_id: optional_model_id(payload, "model")?,
            source: required_non_empty_string(payload, "source")?,
        },
        POST_MODEL_SWITCH_EVENT => AgentObservationPayload::ClaudeModelSwitch {
            from_model: required_model_id(payload, "from_model")?,
            to_model: required_model_id(payload, "to_model")?,
            source: required_non_empty_string(payload, "source")?,
        },
        SESSION_END_EVENT => AgentObservationPayload::ClaudeSessionEnd {
            reason: required_non_empty_string(payload, "reason")?,
        },
        PRE_COMPACT_EVENT => AgentObservationPayload::ClaudePreCompact {
            trigger: required_non_empty_string(payload, "trigger")?,
        },
        POST_COMPACT_EVENT => AgentObservationPayload::ClaudePostCompact {
            trigger: required_non_empty_string(payload, "trigger")?,
        },
        PERMISSION_REQUEST_EVENT => AgentObservationPayload::ClaudePermissionRequest {
            tool_name: required_non_empty_string(payload, "tool_name")?,
            permission_mode: optional_non_empty_string(payload, "permission_mode")?,
        },
        PERMISSION_DENIED_EVENT => AgentObservationPayload::ClaudePermissionDenied {
            tool_name: required_non_empty_string(payload, "tool_name")?,
            tool_use_id: required_non_empty_string(payload, "tool_use_id")?,
            reason: required_non_empty_string(payload, "reason")?,
            permission_mode: optional_non_empty_string(payload, "permission_mode")?,
        },
        SUBAGENT_START_EVENT => AgentObservationPayload::ClaudeSubagentStart {
            agent_type: optional_non_empty_string(payload, "agent_type")?,
        },
        SUBAGENT_STOP_EVENT => AgentObservationPayload::ClaudeSubagentStop {
            agent_type: optional_non_empty_string(payload, "agent_type")?,
        },
        _ => return Ok(None),
    };

    let session_id = prefixed_diff_trace_session_id(
        CLAUDE_TOOL_NAME,
        required_non_empty_string(payload, "session_id")?.as_str(),
    );
    let agent_id = match observation_payload {
        AgentObservationPayload::ClaudeSubagentStart { .. }
        | AgentObservationPayload::ClaudeSubagentStop { .. } => {
            Some(required_non_empty_string(payload, "agent_id")?)
        }
        _ => optional_agent_id(payload)?,
    };

    Ok(Some(AgentObservation {
        session_id,
        agent_id,
        harness: CLAUDE_TOOL_NAME,
        observed_at_ms,
        payload: observation_payload,
    }))
}

fn required_model_id(payload: &serde_json::Map<String, Value>, field_name: &str) -> Result<String> {
    let value = required_non_empty_string(payload, field_name)?;
    normalize_claude_model_id(&value).ok_or_else(|| {
        anyhow!(
            "Invalid Claude observation payload from STDIN: field '{field_name}' must be a non-empty model identifier."
        )
    })
}

fn optional_model_id(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
) -> Result<Option<String>> {
    let Some(value) = payload.get(field_name) else {
        return Ok(None);
    };

    if value.is_null() {
        return Ok(None);
    }

    let value = value.as_str().ok_or_else(|| {
        anyhow!(
            "Invalid Claude observation payload from STDIN: field '{field_name}' must be null or a string."
        )
    })?;
    Ok(normalize_claude_model_id(value))
}

fn optional_non_empty_string(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
) -> Result<Option<String>> {
    let Some(value) = payload.get(field_name).filter(|value| !value.is_null()) else {
        return Ok(None);
    };

    let value = value.as_str().ok_or_else(|| {
        anyhow!(
            "Invalid Claude observation payload from STDIN: field '{field_name}' must be null or a string."
        )
    })?;
    let value = value.trim();
    Ok((!value.is_empty()).then(|| value.to_string()))
}

fn optional_agent_id(payload: &serde_json::Map<String, Value>) -> Result<Option<String>> {
    let Some(value) = payload.get("agent_id").filter(|value| !value.is_null()) else {
        return Ok(None);
    };

    let value = value.as_str().ok_or_else(|| {
        anyhow!(
            "Invalid Claude observation payload from STDIN: field 'agent_id' must be null or a non-empty string."
        )
    })?;
    let value = value.trim();
    if value.is_empty() {
        return Err(anyhow!(
            "Invalid Claude observation payload from STDIN: field 'agent_id' must be non-empty when present."
        ));
    }
    Ok(Some(value.to_string()))
}

fn required_non_empty_string(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
) -> Result<String> {
    let value = payload.get(field_name).ok_or_else(|| {
        anyhow!(
            "Invalid Claude observation payload from STDIN: missing required field '{field_name}'."
        )
    })?;
    let value = value.as_str().ok_or_else(|| {
        anyhow!(
            "Invalid Claude observation payload from STDIN: field '{field_name}' must be a non-empty string."
        )
    })?;
    let value = value.trim();
    if value.is_empty() {
        return Err(anyhow!(
            "Invalid Claude observation payload from STDIN: field '{field_name}' must be a non-empty string."
        ));
    }
    Ok(value.to_string())
}

fn raw_session_id(parsed: &Value) -> Option<String> {
    parsed
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn log_fail_open<L: crate::services::observability::traits::Logger>(
    logger: Option<&L>,
    event_id: &str,
    error: &anyhow::Error,
    session_id: Option<&str>,
) {
    if let Some(log) = logger {
        log.error(event_id, &format!("{error:#}"), &[], session_id);
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use anyhow::Result;
    use serde_json::{json, Value};

    use super::{
        run_claude_observation_from_payload_with, AGENT_OBSERVATION_WRITE_FAILED_EVENT,
        DB_WRITE_FAILED_EVENT, ERROR_EVENT,
    };
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::{
        AgentObservationPayload, ClaudeModelStateObservation, ObservationKind,
    };
    use crate::services::error::CliError;
    use crate::services::observability::traits::Logger;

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
            let db_path = self.db_path();
            let output = run_claude_observation_from_payload_with(
                self.dir.path(),
                &payload.to_string(),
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

        async fn observations(&self) -> Vec<ObservationRow> {
            self.db()
                .await
                .query_map(
                    "SELECT session_id, agent_id, harness, observed_at_ms, payload FROM agent_observations ORDER BY id ASC",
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
                    "SELECT session_id, agent_id, harness, payload FROM agent_observations ORDER BY id ASC",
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

        for (payload, expected_agent_id, expected_json) in cases {
            let fixture = Fixture::new(&[]).await;

            fixture.run(&payload).await;

            assert!(fixture.events().is_empty(), "{:?}", fixture.events());
            assert_eq!(
                fixture.raw_observations().await,
                vec![(
                    expected_agent_id.map(str::to_string),
                    expected_json.to_string()
                )]
            );
            assert_eq!(fixture.model_state_row_count().await, 0, "{payload}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_observation_lifecycle_event_missing_required_field_appends_nothing() {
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
            let fixture = Fixture::new(&[]).await;

            fixture.run(&payload).await;

            assert_eq!(fixture.events(), [ERROR_EVENT], "{payload}");
            assert!(fixture.raw_observations().await.is_empty(), "{payload}");
        }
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
            &json!({"hook_event_name": "Stop", "session_id": "session-1"}).to_string(),
            Some(&logger),
            || Ok(OBSERVED_AT_MS),
            async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
                opened = true;
                anyhow::bail!("database must not open for unrecognized events")
            },
        )
        .await;

        assert_eq!(output, "");
        assert!(!opened);
        assert!(logger.0.lock().unwrap().is_empty());
    }
}
