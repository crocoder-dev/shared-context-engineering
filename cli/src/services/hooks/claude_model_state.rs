use std::path::{Path, PathBuf};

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
const ERROR_EVENT: &str = "sce.hooks.claude_model_state.error";
const DB_OPEN_FAILED_EVENT: &str = "sce.hooks.claude_model_state.agent_trace_db_open_failed";
const DB_WRITE_FAILED_EVENT: &str = "sce.hooks.claude_model_state.agent_trace_db_write_failed";
const AGENT_OBSERVATION_WRITE_FAILED_EVENT: &str =
    "sce.hooks.claude_model_state.agent_observation_write_failed";

#[derive(Clone, Debug, Eq, PartialEq)]
struct ClaudeLifecycleEvent {
    session_id: String,
    agent_id: String,
    source: String,
    kind: ClaudeLifecycleEventKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ClaudeLifecycleEventKind {
    SessionStart {
        model_id: Option<String>,
    },
    ModelSwitch {
        from_model: String,
        to_model: String,
    },
}

impl ClaudeLifecycleEvent {
    fn model_state_observation(&self, observed_at_ms: i64) -> Option<ClaudeModelStateObservation> {
        let (model_id, observation_kind) = match &self.kind {
            ClaudeLifecycleEventKind::SessionStart { model_id } => {
                (model_id.clone()?, ObservationKind::SessionStart)
            }
            ClaudeLifecycleEventKind::ModelSwitch { to_model, .. } => {
                (to_model.clone(), ObservationKind::PostModelSwitch)
            }
        };

        Some(ClaudeModelStateObservation {
            session_id: self.session_id.clone(),
            agent_id: self.agent_id.clone(),
            model_id,
            observation_kind,
            source: self.source.clone(),
            observed_at_ms,
        })
    }

    fn into_agent_observation(self, observed_at_ms: i64) -> AgentObservation {
        let payload = match self.kind {
            ClaudeLifecycleEventKind::SessionStart { model_id } => {
                AgentObservationPayload::ClaudeSessionStart {
                    model_id,
                    source: self.source,
                }
            }
            ClaudeLifecycleEventKind::ModelSwitch {
                from_model,
                to_model,
            } => AgentObservationPayload::ClaudeModelSwitch {
                from_model,
                to_model,
                source: self.source,
            },
        };

        AgentObservation {
            session_id: self.session_id,
            agent_id: (!self.agent_id.is_empty()).then_some(self.agent_id),
            harness: CLAUDE_TOOL_NAME,
            observed_at_ms,
            payload,
        }
    }
}

struct BridgeInheritanceCandidate {
    session: String,
    agent: String,
    transcript_path: PathBuf,
}

pub(super) async fn run_claude_model_state_subcommand<
    L: crate::services::observability::traits::Logger,
>(
    repository_root: &Path,
    logger: Option<&L>,
) -> String {
    crate::services::managed_telemetry::trace_export::record_claude_hook_command(
        crate::services::managed_telemetry::trace_export::ClaudeHookCommand::ClaudeModelState,
    );
    let stdin_payload = match read_hook_stdin() {
        Ok(payload) => payload,
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, None);
            return String::new();
        }
    };
    crate::services::managed_telemetry::trace_export::record_claude_hook_payload(&stdin_payload);
    let session_id = fail_open_session_id(&stdin_payload);

    let observed_at_ms = match current_unix_time_ms() {
        Ok(observed_at_ms) => observed_at_ms,
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
    };

    run_claude_model_state_from_payload(repository_root, &stdin_payload, logger, || {
        Ok(observed_at_ms)
    })
    .await
}

async fn run_claude_model_state_from_payload<L: crate::services::observability::traits::Logger, F>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
    observed_at_ms: F,
) -> String
where
    F: FnOnce() -> Result<i64>,
{
    run_claude_model_state_from_payload_with(
        repository_root,
        stdin_payload,
        logger,
        observed_at_ms,
        super::open_agent_trace_db_for_hook_runtime,
    )
    .await
}

async fn run_claude_model_state_from_payload_with<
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
    let session_id = fail_open_session_id(stdin_payload);
    let observed_at_ms = match observed_at_ms() {
        Ok(observed_at_ms) if observed_at_ms >= 0 => observed_at_ms,
        Ok(observed_at_ms) => {
            let error = anyhow!(
                "Invalid Claude model-state observation time: expected a non-negative millisecond value, got {observed_at_ms}."
            );
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
    };

    let event = match parse_claude_lifecycle_event(stdin_payload) {
        Ok(Some(event)) => event,
        Ok(None) => return String::new(),
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
    };

    let db = match open_db(
        repository_root,
        "Failed to open Agent Trace DB for Claude model-state persistence.",
    )
    .await
    {
        Ok(db) => db,
        Err(error) => {
            log_fail_open(
                logger,
                DB_OPEN_FAILED_EVENT,
                &error,
                Some(event.session_id.as_str()),
            );
            return String::new();
        }
    };

    let model_state = match event.model_state_observation(observed_at_ms) {
        Some(model_state) => Some(model_state),
        None => match bridge_inheritance_candidate(stdin_payload) {
            Ok(Some(candidate)) => newest_bridge_chain_model(&db, &candidate.transcript_path)
                .await
                .map(|model_id| ClaudeModelStateObservation {
                    session_id: candidate.session,
                    agent_id: candidate.agent,
                    model_id,
                    observation_kind: ObservationKind::SessionStart,
                    source: String::from("bridge_inherited"),
                    observed_at_ms,
                }),
            Ok(None) => None,
            Err(error) => {
                log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
                None
            }
        },
    };

    if let Some(model_state) = model_state {
        if let Err(error) = persist_claude_model_state(&db, model_state).await {
            log_fail_open(logger, DB_WRITE_FAILED_EVENT, &error, session_id.as_deref());
        }
    }

    if let Err(error) = db
        .insert_agent_observation(event.into_agent_observation(observed_at_ms))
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

fn bridge_inheritance_candidate(stdin_payload: &str) -> Result<Option<BridgeInheritanceCandidate>> {
    let parsed: Value = serde_json::from_str(stdin_payload)
        .context("Invalid Claude model-state payload from STDIN: expected valid JSON.")?;
    let payload = parsed.as_object().ok_or_else(|| {
        anyhow!("Invalid Claude model-state payload from STDIN: expected a JSON object.")
    })?;

    if required_non_empty_string(payload, "hook_event_name")?.as_str() != SESSION_START_EVENT {
        return Ok(None);
    }
    if optional_model_id(payload, "model")?.is_some() {
        return Ok(None);
    }

    required_non_empty_string(payload, "source")?;
    let session_id = prefixed_diff_trace_session_id(
        CLAUDE_TOOL_NAME,
        required_non_empty_string(payload, "session_id")?.as_str(),
    );
    let agent_id = optional_agent_id(payload)?;
    let Some(transcript_path) = payload
        .get("transcript_path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
    else {
        return Ok(None);
    };
    if super::claude_bridge_session::extract_claude_bridge_session_id(&transcript_path).is_none() {
        return Ok(None);
    }

    Ok(Some(BridgeInheritanceCandidate {
        session: session_id,
        agent: agent_id,
        transcript_path,
    }))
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

fn parse_claude_lifecycle_event(stdin_payload: &str) -> Result<Option<ClaudeLifecycleEvent>> {
    let parsed: Value = serde_json::from_str(stdin_payload)
        .context("Invalid Claude model-state payload from STDIN: expected valid JSON.")?;
    let payload = parsed.as_object().ok_or_else(|| {
        anyhow!("Invalid Claude model-state payload from STDIN: expected a JSON object.")
    })?;

    let event_name = required_non_empty_string(payload, "hook_event_name")?;
    if event_name != SESSION_START_EVENT && event_name != POST_MODEL_SWITCH_EVENT {
        return Ok(None);
    }

    let session_id = prefixed_diff_trace_session_id(
        CLAUDE_TOOL_NAME,
        required_non_empty_string(payload, "session_id")?.as_str(),
    );
    let agent_id = optional_agent_id(payload)?;

    let kind = if event_name == SESSION_START_EVENT {
        ClaudeLifecycleEventKind::SessionStart {
            model_id: optional_model_id(payload, "model")?,
        }
    } else {
        ClaudeLifecycleEventKind::ModelSwitch {
            from_model: required_model_id(payload, "from_model")?,
            to_model: required_model_id(payload, "to_model")?,
        }
    };
    let source = required_non_empty_string(payload, "source")?;

    Ok(Some(ClaudeLifecycleEvent {
        session_id,
        agent_id,
        source,
        kind,
    }))
}

fn required_model_id(payload: &serde_json::Map<String, Value>, field_name: &str) -> Result<String> {
    let value = required_non_empty_string(payload, field_name)?;
    normalize_claude_model_id(&value).ok_or_else(|| {
        anyhow!(
            "Invalid Claude model-state payload from STDIN: field '{field_name}' must be a non-empty model identifier."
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
            "Invalid Claude model-state payload from STDIN: field '{field_name}' must be null or a string."
        )
    })?;
    Ok(normalize_claude_model_id(value))
}

fn optional_agent_id(payload: &serde_json::Map<String, Value>) -> Result<String> {
    let Some(value) = payload.get("agent_id") else {
        return Ok(String::new());
    };
    if value.is_null() {
        return Ok(String::new());
    }

    let value = value.as_str().ok_or_else(|| {
        anyhow!(
            "Invalid Claude model-state payload from STDIN: field 'agent_id' must be null or a non-empty string."
        )
    })?;
    let value = value.trim();
    if value.is_empty() {
        return Err(anyhow!(
            "Invalid Claude model-state payload from STDIN: field 'agent_id' must be non-empty when present."
        ));
    }
    Ok(value.to_string())
}

fn required_non_empty_string(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
) -> Result<String> {
    let value = payload.get(field_name).ok_or_else(|| {
        anyhow!(
            "Invalid Claude model-state payload from STDIN: missing required field '{field_name}'."
        )
    })?;
    let value = value.as_str().ok_or_else(|| {
        anyhow!(
            "Invalid Claude model-state payload from STDIN: field '{field_name}' must be a non-empty string."
        )
    })?;
    let value = value.trim();
    if value.is_empty() {
        return Err(anyhow!(
            "Invalid Claude model-state payload from STDIN: field '{field_name}' must be a non-empty string."
        ));
    }
    Ok(value.to_string())
}

fn fail_open_session_id(stdin_payload: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(stdin_payload).ok()?;
    let payload = payload.as_object()?;
    payload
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
    use serde_json::json;

    use super::{
        run_claude_model_state_from_payload_with, AGENT_OBSERVATION_WRITE_FAILED_EVENT,
        DB_WRITE_FAILED_EVENT,
    };
    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::{
        AgentObservationPayload, ClaudeModelStateObservation, ObservationKind,
    };
    use crate::services::error::CliError;
    use crate::services::observability::traits::Logger;

    const OBSERVED_AT_MS: i64 = 1_700;

    type ObservationRow = (String, Option<String>, String, i64, AgentObservationPayload);

    #[derive(Default)]
    struct RecordingLogger {
        error_events: Mutex<Vec<String>>,
    }

    impl Logger for RecordingLogger {
        fn info(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn debug(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn warn(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn error(&self, event_id: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {
            self.error_events.lock().unwrap().push(event_id.to_owned());
        }
        fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
    }

    impl RecordingLogger {
        fn events(&self) -> Vec<String> {
            self.error_events.lock().unwrap().clone()
        }
    }

    struct Fixture {
        dir: tempfile::TempDir,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
                .await
                .expect("repository database");
            Self { dir }
        }

        fn db_path(&self) -> PathBuf {
            self.dir.path().join("agent-trace.db")
        }

        async fn db(&self) -> RepositoryAgentTraceDb {
            RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(self.db_path())
                .await
                .expect("open repository database")
        }

        async fn drop_table(&self, table: &str) {
            self.db()
                .await
                .execute(&format!("DROP TABLE {table}"), ())
                .await
                .expect("drop table");
        }

        async fn run(&self, payload: &serde_json::Value, logger: &RecordingLogger) -> String {
            let db_path = self.db_path();
            run_claude_model_state_from_payload_with(
                self.dir.path(),
                &payload.to_string(),
                Some(logger),
                || Ok(OBSERVED_AT_MS),
                async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
                    RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(&db_path).await
                },
            )
            .await
        }

        async fn observations(&self) -> Vec<ObservationRow> {
            self.db()
                .await
                .query_map(
                    "SELECT session_id, agent_id, harness, observed_at_ms, payload FROM agent_observations ORDER BY id ASC",
                    (),
                    |row| {
                        let payload: String = row.get(4)?;
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            serde_json::from_str(&payload)?,
                        ))
                    },
                )
                .await
                .expect("agent_observations rows")
        }

        async fn model_state(
            &self,
            session_id: &str,
            agent_id: &str,
        ) -> Option<ClaudeModelStateObservation> {
            self.db()
                .await
                .claude_model_state_by_session_and_agent(session_id, agent_id)
                .await
                .expect("claude_model_state lookup")
        }
    }

    fn session_start(model: Option<&str>) -> serde_json::Value {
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

    fn model_switch() -> serde_json::Value {
        json!({
            "hook_event_name": "PostModelSwitch",
            "session_id": "session-1",
            "agent_id": "agent-7",
            "source": "user",
            "from_model": "claude-haiku-5-5",
            "to_model": "claude/claude-sonnet-5-5",
        })
    }

    fn main_session_start_state(model_id: &str, source: &str) -> ClaudeModelStateObservation {
        ClaudeModelStateObservation {
            session_id: String::from("cc_session-1"),
            agent_id: String::new(),
            model_id: model_id.to_string(),
            observation_kind: ObservationKind::SessionStart,
            source: source.to_string(),
            observed_at_ms: OBSERVED_AT_MS,
        }
    }

    fn session_start_observation(model_id: Option<&str>) -> ObservationRow {
        (
            String::from("cc_session-1"),
            None,
            String::from("claude"),
            OBSERVED_AT_MS,
            AgentObservationPayload::ClaudeSessionStart {
                model_id: model_id.map(str::to_string),
                source: String::from("startup"),
            },
        )
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_session_start_with_model_appends_observation_and_upserts_state() {
        let fixture = Fixture::new().await;
        let logger = RecordingLogger::default();

        let output = fixture
            .run(&session_start(Some("claude-opus-5-5")), &logger)
            .await;

        assert_eq!(output, "");
        assert!(logger.events().is_empty(), "{:?}", logger.events());
        assert_eq!(
            fixture.observations().await,
            vec![session_start_observation(Some("claude/claude-opus-5-5"))]
        );
        assert_eq!(
            fixture.model_state("cc_session-1", "").await,
            Some(main_session_start_state(
                "claude/claude-opus-5-5",
                "startup"
            ))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_model_less_session_start_appends_observation_without_model() {
        let fixture = Fixture::new().await;
        let logger = RecordingLogger::default();

        let output = fixture.run(&session_start(None), &logger).await;

        assert_eq!(output, "");
        assert!(logger.events().is_empty(), "{:?}", logger.events());
        assert_eq!(
            fixture.observations().await,
            vec![session_start_observation(None)]
        );
        assert_eq!(fixture.model_state("cc_session-1", "").await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_post_model_switch_appends_from_and_to_models() {
        let fixture = Fixture::new().await;
        let logger = RecordingLogger::default();

        let output = fixture.run(&model_switch(), &logger).await;

        assert_eq!(output, "");
        assert!(logger.events().is_empty(), "{:?}", logger.events());
        assert_eq!(
            fixture.observations().await,
            vec![(
                String::from("cc_session-1"),
                Some(String::from("agent-7")),
                String::from("claude"),
                OBSERVED_AT_MS,
                AgentObservationPayload::ClaudeModelSwitch {
                    from_model: String::from("claude/claude-haiku-5-5"),
                    to_model: String::from("claude/claude-sonnet-5-5"),
                    source: String::from("user"),
                },
            )]
        );
        assert_eq!(
            fixture.model_state("cc_session-1", "agent-7").await,
            Some(ClaudeModelStateObservation {
                session_id: String::from("cc_session-1"),
                agent_id: String::from("agent-7"),
                model_id: String::from("claude/claude-sonnet-5-5"),
                observation_kind: ObservationKind::PostModelSwitch,
                source: String::from("user"),
                observed_at_ms: OBSERVED_AT_MS,
            })
        );
        assert_eq!(fixture.model_state("cc_session-1", "").await, None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_replay_appends_second_observation_and_keeps_state_row() {
        let fixture = Fixture::new().await;
        let logger = RecordingLogger::default();
        let payload = session_start(Some("claude-opus-5-5"));

        fixture.run(&payload, &logger).await;
        fixture.run(&payload, &logger).await;

        assert!(logger.events().is_empty(), "{:?}", logger.events());
        let expected = session_start_observation(Some("claude/claude-opus-5-5"));
        assert_eq!(
            fixture.observations().await,
            vec![expected.clone(), expected]
        );
        assert_eq!(
            fixture.model_state("cc_session-1", "").await,
            Some(main_session_start_state(
                "claude/claude-opus-5-5",
                "startup"
            ))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_bridge_inherited_state_is_not_stored_in_observation() {
        let fixture = Fixture::new().await;
        let logger = RecordingLogger::default();
        let project_dir = fixture.dir.path().join("project");
        std::fs::create_dir_all(&project_dir).expect("project dir");
        let bridge_record =
            json!({"type": "bridge-session", "bridgeSessionId": "bridge-1"}).to_string();
        let main_transcript = project_dir.join("session-1.jsonl");
        std::fs::write(&main_transcript, format!("{bridge_record}\n")).expect("main transcript");
        std::fs::write(
            project_dir.join("member-1.jsonl"),
            format!("{bridge_record}\n"),
        )
        .expect("member transcript");
        fixture
            .db()
            .await
            .upsert_claude_model_state(ClaudeModelStateObservation {
                session_id: String::from("cc_member-1"),
                agent_id: String::new(),
                model_id: String::from("claude/claude-opus-5-5"),
                observation_kind: ObservationKind::SessionStart,
                source: String::from("startup"),
                observed_at_ms: 5,
            })
            .await
            .expect("seed bridge member state");
        let mut payload = session_start(None);
        payload["transcript_path"] = json!(main_transcript.to_string_lossy());

        let output = fixture.run(&payload, &logger).await;

        assert_eq!(output, "");
        assert!(logger.events().is_empty(), "{:?}", logger.events());
        assert_eq!(
            fixture.model_state("cc_session-1", "").await,
            Some(main_session_start_state(
                "claude/claude-opus-5-5",
                "bridge_inherited"
            ))
        );
        assert_eq!(
            fixture.observations().await,
            vec![session_start_observation(None)]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_observation_write_failure_keeps_upsert() {
        let fixture = Fixture::new().await;
        fixture.drop_table("agent_observations").await;
        let logger = RecordingLogger::default();

        let output = fixture
            .run(&session_start(Some("claude-opus-5-5")), &logger)
            .await;

        assert_eq!(output, "");
        assert_eq!(
            logger.events(),
            vec![String::from(AGENT_OBSERVATION_WRITE_FAILED_EVENT)]
        );
        assert_eq!(
            fixture.model_state("cc_session-1", "").await,
            Some(main_session_start_state(
                "claude/claude-opus-5-5",
                "startup"
            ))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_upsert_failure_still_appends_observation() {
        let fixture = Fixture::new().await;
        fixture.drop_table("claude_model_state").await;
        let logger = RecordingLogger::default();

        let output = fixture
            .run(&session_start(Some("claude-opus-5-5")), &logger)
            .await;

        assert_eq!(output, "");
        assert_eq!(logger.events(), vec![String::from(DB_WRITE_FAILED_EVENT)]);
        assert_eq!(
            fixture.observations().await,
            vec![session_start_observation(Some("claude/claude-opus-5-5"))]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_upsert_is_attempted_before_observation_append() {
        let fixture = Fixture::new().await;
        fixture.drop_table("claude_model_state").await;
        fixture.drop_table("agent_observations").await;
        let logger = RecordingLogger::default();

        let output = fixture.run(&model_switch(), &logger).await;

        assert_eq!(output, "");
        assert_eq!(
            logger.events(),
            vec![
                String::from(DB_WRITE_FAILED_EVENT),
                String::from(AGENT_OBSERVATION_WRITE_FAILED_EVENT),
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn claude_model_state_unrecognized_event_does_not_open_database() {
        let dir = tempfile::tempdir().expect("temp dir");
        let logger = RecordingLogger::default();
        let mut opened = false;

        let output = run_claude_model_state_from_payload_with(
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
        assert!(logger.events().is_empty(), "{:?}", logger.events());
    }
}
