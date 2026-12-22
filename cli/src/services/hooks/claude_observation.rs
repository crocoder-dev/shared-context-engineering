use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use serde_json::{Number, Value};
use tokio::process::Command;

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservation, AgentObservationPayload, ClaudeModelInvocationTimeInsert,
    ClaudeModelStateObservation, ClaudeModelSwitchLocal, ClaudeModelUsageInsert,
    ClaudePermissionDeniedLocal, ClaudePermissionRequestLocal, ClaudeSessionStartLocal,
    ClaudeSubagentStopLocal, MessageRole, ObservationKind, PartType, TurnOutcome,
    SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX,
};
use crate::services::version::PACKAGE_VERSION;

use super::claude_model_resolver::{claude_subagent_transcript_path, claude_subagents_dir};
use super::claude_transcript::model_call::read_claude_model_call_records;
use super::claude_transcript::{
    read_claude_transcript_usage, ClaudeTranscriptKind, ClaudeUsageRecordOrigin,
};
use super::claude_transforms::ConversationEvent;
use super::{
    current_unix_time_ms, normalize_claude_model_id, prefixed_diff_trace_session_id,
    read_hook_stdin, CLAUDE_TOOL_NAME,
};
use execution::TurnEvent;

const SESSION_START_EVENT: &str = "SessionStart";
const POST_MODEL_SWITCH_EVENT: &str = "PostModelSwitch";
const SESSION_END_EVENT: &str = "SessionEnd";
const PRE_COMPACT_EVENT: &str = "PreCompact";
const POST_COMPACT_EVENT: &str = "PostCompact";
const PERMISSION_REQUEST_EVENT: &str = "PermissionRequest";
const PERMISSION_DENIED_EVENT: &str = "PermissionDenied";
const SUBAGENT_START_EVENT: &str = "SubagentStart";
const SUBAGENT_STOP_EVENT: &str = "SubagentStop";
const STOP_EVENT: &str = "Stop";
const STOP_FAILURE_EVENT: &str = "StopFailure";
const INTERRUPT_EVENT: &str = "Interrupt";
const USER_PROMPT_SUBMIT_EVENT: &str = "UserPromptSubmit";
const CONFIG_CHANGE_EVENT: &str = "ConfigChange";
const CWD_CHANGED_EVENT: &str = "CwdChanged";
const PRE_SKILL_SHELL_COMMAND_EVENT: &str = "PreSkillShellCommand";
const TASK_CREATED_EVENT: &str = "TaskCreated";
const TASK_COMPLETED_EVENT: &str = "TaskCompleted";
const NOTIFICATION_EVENT: &str = "Notification";
const SETUP_EVENT: &str = "Setup";
const ERROR_EVENT: &str = "sce.hooks.claude_observation.error";
const DB_OPEN_FAILED_EVENT: &str = "sce.hooks.claude_observation.agent_trace_db_open_failed";
const DB_WRITE_FAILED_EVENT: &str = "sce.hooks.claude_observation.agent_trace_db_write_failed";
const AGENT_OBSERVATION_WRITE_FAILED_EVENT: &str =
    "sce.hooks.claude_observation.agent_observation_write_failed";
const SUBAGENT_RESPONSE_WRITE_FAILED_EVENT: &str =
    "sce.hooks.claude_observation.subagent_response_write_failed";
const USAGE_CAPTURE_FAILED_EVENT: &str = "sce.hooks.claude_observation.usage_capture_failed";
const EXECUTION_OBSERVATION_WRITE_FAILED_EVENT: &str =
    "sce.hooks.claude_observation.execution_observation_write_failed";

const CLAUDE_VERSION_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UsageCapture {
    MainTranscript,
    SubagentTranscript,
    SessionSweep,
    ModelCalls,
}

pub(super) async fn run_claude_observation_subcommand<
    L: crate::services::observability::traits::Logger,
>(
    repository_root: &Path,
    logger: Option<&L>,
) -> String {
    let stdin_payload = match read_hook_stdin() {
        Ok(payload) => payload,
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, None);
            return String::new();
        }
    };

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
        async || command_version(claude_version_command(), CLAUDE_VERSION_TIMEOUT).await,
    )
    .await
}

async fn run_claude_observation_from_payload_with<
    L: crate::services::observability::traits::Logger,
    F,
    O,
    V,
>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
    observed_at_ms: F,
    open_db: O,
    claude_version: V,
) -> String
where
    F: FnOnce() -> Result<i64>,
    O: std::ops::AsyncFnOnce(&Path, &'static str) -> Result<RepositoryAgentTraceDb>,
    V: std::ops::AsyncFnOnce() -> Option<String>,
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
    let mut observation = match parse_agent_observation(&parsed, observed_at_ms) {
        Ok(observation) => observation,
        Err(error) => {
            log_fail_open(logger, ERROR_EVENT, &error, session_id.as_deref());
            return String::new();
        }
    };
    record_claude_path_version(observation.as_mut(), claude_version).await;
    let usage_capture = usage_capture_for(&parsed);
    let turn_event = turn_event_for(&parsed);
    let hook_session_id = match (
        &observation,
        usage_capture.is_some() || turn_event.is_some(),
    ) {
        (Some(observation), _) => observation.session_id.clone(),
        (None, true) => match prefixed_session_id(&parsed) {
            Ok(hook_session_id) => hook_session_id,
            Err(error) => {
                log_fail_open(logger, ERROR_EVENT, &error, None);
                return String::new();
            }
        },
        (None, false) => return String::new(),
    };

    let subagent_response = observation
        .as_ref()
        .and_then(|observation| subagent_response_event(&parsed, observation));

    let mut db = match open_db(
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
                Some(hook_session_id.as_str()),
            );
            return String::new();
        }
    };

    if let Some(observation) = observation {
        append_lifecycle_observation(&db, &parsed, observation, logger, session_id.as_deref())
            .await;
    }

    if let Some(event) = subagent_response {
        append_subagent_response(&mut db, event, logger, session_id.as_deref()).await;
    }

    append_turn_observation(
        &db,
        &parsed,
        turn_event,
        &hook_session_id,
        observed_at_ms,
        logger,
    )
    .await;

    if let Some(usage_capture) = usage_capture {
        capture_claude_model_usage(
            &db,
            &parsed,
            usage_capture,
            &hook_session_id,
            observed_at_ms,
            logger,
        )
        .await;
    }

    String::new()
}

async fn append_subagent_response<L: crate::services::observability::traits::Logger>(
    db: &mut RepositoryAgentTraceDb,
    event: ConversationEvent,
    logger: Option<&L>,
    session_id: Option<&str>,
) {
    if let Err(error) = db
        .insert_conversation_events(vec![event.into_inserts()])
        .await
        .context("Failed to persist Claude subagent response.")
    {
        log_fail_open(
            logger,
            SUBAGENT_RESPONSE_WRITE_FAILED_EVENT,
            &error,
            session_id,
        );
    }
}

async fn append_turn_observation<L: crate::services::observability::traits::Logger>(
    db: &RepositoryAgentTraceDb,
    parsed: &Value,
    turn_event: Option<TurnEvent>,
    hook_session_id: &str,
    observed_at_ms: i64,
    logger: Option<&L>,
) {
    let Some(turn_observation) = turn_event.and_then(|turn_event| {
        execution::turn_observation(parsed, turn_event, hook_session_id, observed_at_ms)
    }) else {
        return;
    };
    if let Err(error) = db
        .insert_execution_observations(vec![turn_observation])
        .await
        .context("Failed to append Claude turn observation.")
    {
        log_fail_open(
            logger,
            EXECUTION_OBSERVATION_WRITE_FAILED_EVENT,
            &error,
            Some(hook_session_id),
        );
    }
}

async fn record_claude_path_version(
    observation: Option<&mut AgentObservation>,
    claude_version: impl std::ops::AsyncFnOnce() -> Option<String>,
) {
    if let Some(AgentObservationPayload::ClaudeSessionStart { local, .. }) =
        observation.map(|observation| &mut observation.payload)
    {
        local.claude_path_version = claude_version().await;
    }
}

async fn append_lifecycle_observation<L: crate::services::observability::traits::Logger>(
    db: &RepositoryAgentTraceDb,
    parsed: &Value,
    observation: AgentObservation,
    logger: Option<&L>,
    session_id: Option<&str>,
) {
    if let Some(model_state) = model_state_for(db, parsed, &observation).await {
        if let Err(error) = persist_claude_model_state(db, model_state).await {
            log_fail_open(logger, DB_WRITE_FAILED_EVENT, &error, session_id);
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
            session_id,
        );
    }
}

fn subagent_response_event(
    parsed: &Value,
    observation: &AgentObservation,
) -> Option<ConversationEvent> {
    let AgentObservationPayload::ClaudeSubagentStop {
        agent_type: Some(agent_type),
        ..
    } = &observation.payload
    else {
        return None;
    };
    let agent_id = observation.agent_id.as_deref()?;
    let response = parsed
        .get("last_assistant_message")
        .and_then(Value::as_str)
        .filter(|response| !response.trim().is_empty())?;

    Some(
        ConversationEvent::new(
            &raw_session_id(parsed)?,
            format!(
                "{SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX}{agent_id}:{}",
                uuid::Uuid::now_v7()
            ),
            MessageRole::Assistant,
            PartType::Text,
            response.to_string(),
            observation.observed_at_ms,
        )
        .with_part_metadata(None, Some(agent_id.to_owned()), Some(agent_type.clone())),
    )
}

fn usage_capture_for(parsed: &Value) -> Option<UsageCapture> {
    match parsed
        .get("hook_event_name")
        .and_then(Value::as_str)?
        .trim()
    {
        STOP_EVENT | STOP_FAILURE_EVENT | USER_PROMPT_SUBMIT_EVENT => {
            Some(UsageCapture::MainTranscript)
        }
        SUBAGENT_STOP_EVENT => Some(UsageCapture::SubagentTranscript),
        SESSION_END_EVENT => Some(UsageCapture::SessionSweep),
        POST_COMPACT_EVENT => Some(UsageCapture::ModelCalls),
        _ => None,
    }
}

fn turn_event_for(parsed: &Value) -> Option<TurnEvent> {
    match parsed
        .get("hook_event_name")
        .and_then(Value::as_str)?
        .trim()
    {
        USER_PROMPT_SUBMIT_EVENT => Some(TurnEvent::Started),
        STOP_EVENT => Some(TurnEvent::Ended(TurnOutcome::Completed)),
        INTERRUPT_EVENT => Some(TurnEvent::Ended(TurnOutcome::Interrupted)),
        _ => None,
    }
}

async fn capture_claude_model_usage<L: crate::services::observability::traits::Logger>(
    db: &RepositoryAgentTraceDb,
    parsed: &Value,
    usage_capture: UsageCapture,
    hook_session_id: &str,
    observed_at_ms: i64,
    logger: Option<&L>,
) {
    let log_failure = |error: &anyhow::Error| {
        log_fail_open(
            logger,
            USAGE_CAPTURE_FAILED_EVENT,
            error,
            Some(hook_session_id),
        );
    };

    let (transcript_path, kind) = match usage_transcript(parsed, usage_capture, hook_session_id) {
        Ok(transcript) => transcript,
        Err(error) => {
            log_failure(&error);
            return;
        }
    };
    if usage_capture != UsageCapture::ModelCalls {
        if let Err(error) =
            persist_transcript_usage(db, &transcript_path, kind, hook_session_id, observed_at_ms)
                .await
        {
            log_failure(&error);
        }
    }

    if usage_capture == UsageCapture::SubagentTranscript {
        return;
    }
    let Some(subagents_dir) = claude_subagents_dir(&transcript_path, hook_session_id) else {
        log_failure(&anyhow!(
            "Failed to resolve the Claude subagent transcript directory."
        ));
        return;
    };
    if let Err(error) =
        persist_model_calls(db, &subagents_dir, hook_session_id, observed_at_ms).await
    {
        log_failure(&error);
    }

    if usage_capture != UsageCapture::SessionSweep {
        return;
    }
    let subagent_transcripts = match subagent_transcripts_in(&subagents_dir) {
        Ok(subagent_transcripts) => subagent_transcripts,
        Err(error) => {
            log_failure(&error);
            return;
        }
    };
    for subagent_transcript in subagent_transcripts {
        if let Err(error) = persist_transcript_usage(
            db,
            &subagent_transcript,
            ClaudeTranscriptKind::Subagent,
            hook_session_id,
            observed_at_ms,
        )
        .await
        {
            log_failure(&error);
        }
    }
}

async fn persist_transcript_usage(
    db: &RepositoryAgentTraceDb,
    transcript_path: &Path,
    kind: ClaudeTranscriptKind,
    hook_session_id: &str,
    observed_at_ms: i64,
) -> Result<()> {
    let usage = read_claude_transcript_usage(transcript_path, kind)
        .context("Failed to read Claude model usage from transcript.")?;
    let execution_inserts =
        execution::api_message_observations(&usage, hook_session_id, observed_at_ms);
    let usage_inserts = usage
        .snapshots
        .into_iter()
        .filter(|entry| entry.origin == ClaudeUsageRecordOrigin::Native)
        .map(|entry| ClaudeModelUsageInsert {
            session_id: hook_session_id.to_string(),
            agent_id: entry.agent_id,
            observed_at_ms,
            snapshot: entry.snapshot,
        })
        .collect();
    let invocation_time_inserts = usage
        .invocation_times
        .into_iter()
        .map(|entry| ClaudeModelInvocationTimeInsert {
            session_id: hook_session_id.to_string(),
            agent_id: entry.agent_id,
            observed_at_ms,
            message_id: entry.message_id,
            invocation_at_ms: entry.invocation_at_ms,
        })
        .collect();

    let usage_result = db
        .insert_claude_model_usage_snapshots(usage_inserts)
        .await
        .context("Failed to append Claude model usage snapshots.");
    let invocation_time_result = db
        .insert_claude_model_invocation_times(invocation_time_inserts)
        .await
        .context("Failed to append Claude model invocation times.");
    let execution_result = db
        .insert_execution_observations(execution_inserts)
        .await
        .context("Failed to append Claude request observations.");
    usage_result?;
    invocation_time_result?;
    execution_result?;
    Ok(())
}

async fn persist_model_calls(
    db: &RepositoryAgentTraceDb,
    subagents_dir: &Path,
    hook_session_id: &str,
    observed_at_ms: i64,
) -> Result<()> {
    let mut first_error = None;
    let mut observations = Vec::new();
    for record_path in model_call_records_in(subagents_dir)? {
        match read_claude_model_call_records(&record_path) {
            Ok(facts) => observations.extend(execution::model_call_observations(
                facts,
                hook_session_id,
                observed_at_ms,
            )),
            Err(error) => {
                first_error.get_or_insert_with(|| {
                    anyhow::Error::new(error).context("Failed to read Claude model-call records.")
                });
            }
        }
    }
    let insert_result = db
        .insert_execution_observations(observations)
        .await
        .context("Failed to append Claude model-call request observations.");
    insert_result?;
    first_error.map_or(Ok(()), Err)
}

fn usage_transcript(
    parsed: &Value,
    usage_capture: UsageCapture,
    hook_session_id: &str,
) -> Result<(PathBuf, ClaudeTranscriptKind)> {
    let payload = parsed.as_object().ok_or_else(|| {
        anyhow!("Invalid Claude observation payload from STDIN: expected a JSON object.")
    })?;
    let transcript_path =
        || required_non_empty_string(payload, "transcript_path").map(PathBuf::from);

    match usage_capture {
        UsageCapture::MainTranscript | UsageCapture::SessionSweep | UsageCapture::ModelCalls => {
            Ok((transcript_path()?, ClaudeTranscriptKind::Main))
        }
        UsageCapture::SubagentTranscript => {
            let subagent_path = if let Some(path) =
                optional_non_empty_string(payload, "agent_transcript_path")?
            {
                PathBuf::from(path)
            } else {
                let transcript_path = transcript_path()?;
                let agent_id = required_non_empty_string(payload, "agent_id")?;
                claude_subagent_transcript_path(&transcript_path, hook_session_id, &agent_id)
                    .ok_or_else(|| {
                        anyhow!(
                            "Failed to resolve the Claude subagent transcript path for agent '{agent_id}'."
                        )
                    })?
            };
            Ok((subagent_path, ClaudeTranscriptKind::Subagent))
        }
    }
}

fn subagent_transcripts_in(subagents_dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(subagents_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "Failed to list Claude subagent transcripts in '{}'.",
                    subagents_dir.display()
                )
            })
        }
    };

    let mut transcripts = Vec::new();
    for entry in entries {
        let path = entry
            .with_context(|| {
                format!(
                    "Failed to list Claude subagent transcripts in '{}'.",
                    subagents_dir.display()
                )
            })?
            .path();
        let is_agent_transcript =
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.strip_prefix("agent-")
                        .and_then(|rest| rest.strip_suffix(".jsonl"))
                        .is_some_and(|agent_id| !agent_id.is_empty())
                });
        if is_agent_transcript {
            transcripts.push(path);
        }
    }
    transcripts.sort();
    Ok(transcripts)
}

const CLAUDE_MODEL_CALLS_DIR: &str = "model-calls";
const CLAUDE_MODEL_CALL_RECORD_SUFFIX: &str = ".record";

fn model_call_records_in(subagents_dir: &Path) -> Result<Vec<PathBuf>> {
    let model_calls_dir = subagents_dir.join(CLAUDE_MODEL_CALLS_DIR);
    let list_failed = || {
        format!(
            "Failed to list Claude model-call records in '{}'.",
            model_calls_dir.display()
        )
    };
    let entries = match std::fs::read_dir(&model_calls_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).with_context(list_failed),
    };

    let mut records = Vec::new();
    for entry in entries {
        let path = entry.with_context(list_failed)?.path();
        let is_model_call_record = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(CLAUDE_MODEL_CALL_RECORD_SUFFIX))
            .is_some_and(|stem| !stem.is_empty());
        if is_model_call_record && path.is_file() {
            records.push(path);
        }
    }
    records.sort();
    Ok(records)
}

fn prefixed_session_id(parsed: &Value) -> Result<String> {
    let payload = parsed.as_object().ok_or_else(|| {
        anyhow!("Invalid Claude observation payload from STDIN: expected a JSON object.")
    })?;
    Ok(prefixed_diff_trace_session_id(
        CLAUDE_TOOL_NAME,
        required_non_empty_string(payload, "session_id")?.as_str(),
    ))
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
            ..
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
        | AgentObservationPayload::ClaudeStop { .. }
        | AgentObservationPayload::ClaudeUserPromptSubmit { .. }
        | AgentObservationPayload::ClaudeConfigChange { .. }
        | AgentObservationPayload::ClaudeCwdChanged { .. }
        | AgentObservationPayload::ClaudePreSkillShellCommand { .. }
        | AgentObservationPayload::ClaudeTaskCreated { .. }
        | AgentObservationPayload::ClaudeTaskCompleted { .. }
        | AgentObservationPayload::ClaudeNotification { .. }
        | AgentObservationPayload::ClaudeSetup { .. }
        | AgentObservationPayload::ClaudeModelUsage(_)
        | AgentObservationPayload::ClaudeModelInvocationTime { .. }
        | AgentObservationPayload::TurnStarted { .. }
        | AgentObservationPayload::TurnEnded { .. }
        | AgentObservationPayload::RequestStarted { .. }
        | AgentObservationPayload::RequestEnded { .. }
        | AgentObservationPayload::RequestTurnLinked { .. }
        | AgentObservationPayload::InputObserved { .. }
        | AgentObservationPayload::SessionConsumptionObserved { .. }
        | AgentObservationPayload::SessionStarted { .. }
        | AgentObservationPayload::SessionEnded { .. }
        | AgentObservationPayload::ModelChanged { .. }
        | AgentObservationPayload::SubagentStarted { .. }
        | AgentObservationPayload::SubagentEnded { .. }
        | AgentObservationPayload::CompactionStarted { .. }
        | AgentObservationPayload::CompactionEnded { .. }
        | AgentObservationPayload::PermissionRequested { .. }
        | AgentObservationPayload::PermissionDenied { .. }
        | AgentObservationPayload::WorkingDirectoryChanged { .. }
        | AgentObservationPayload::SessionUsageReported { .. } => return None,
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
            local: session_start_local(payload),
        },
        POST_MODEL_SWITCH_EVENT => AgentObservationPayload::ClaudeModelSwitch {
            from_model: required_model_id(payload, "from_model")?,
            to_model: required_model_id(payload, "to_model")?,
            source: required_non_empty_string(payload, "source")?,
            local: model_switch_local(payload),
        },
        SESSION_END_EVENT => AgentObservationPayload::ClaudeSessionEnd {
            reason: required_non_empty_string(payload, "reason")?,
            prompt_id: local_string(payload, "prompt_id"),
        },
        PRE_COMPACT_EVENT => AgentObservationPayload::ClaudePreCompact {
            trigger: required_non_empty_string(payload, "trigger")?,
            custom_instructions: local_string(payload, "custom_instructions"),
            prompt_id: local_string(payload, "prompt_id"),
        },
        POST_COMPACT_EVENT => AgentObservationPayload::ClaudePostCompact {
            trigger: required_non_empty_string(payload, "trigger")?,
            compact_summary: local_string(payload, "compact_summary"),
            prompt_id: local_string(payload, "prompt_id"),
        },
        PERMISSION_REQUEST_EVENT => AgentObservationPayload::ClaudePermissionRequest {
            tool_name: required_non_empty_string(payload, "tool_name")?,
            permission_mode: optional_non_empty_string(payload, "permission_mode")?,
            local: ClaudePermissionRequestLocal {
                tool_input: local_json(payload, "tool_input"),
                permission_suggestions: local_json(payload, "permission_suggestions"),
                mcp_server: local_json(payload, "mcp_server"),
                effort_level: local_effort_level(payload),
                prompt_id: local_string(payload, "prompt_id"),
            },
        },
        PERMISSION_DENIED_EVENT => AgentObservationPayload::ClaudePermissionDenied {
            tool_name: required_non_empty_string(payload, "tool_name")?,
            tool_use_id: required_non_empty_string(payload, "tool_use_id")?,
            reason: required_non_empty_string(payload, "reason")?,
            permission_mode: optional_non_empty_string(payload, "permission_mode")?,
            local: ClaudePermissionDeniedLocal {
                tool_input: local_json(payload, "tool_input"),
                mcp_server: local_json(payload, "mcp_server"),
                effort_level: local_effort_level(payload),
                prompt_id: local_string(payload, "prompt_id"),
            },
        },
        SUBAGENT_START_EVENT => AgentObservationPayload::ClaudeSubagentStart {
            agent_type: optional_non_empty_string(payload, "agent_type")?,
            prompt_id: local_string(payload, "prompt_id"),
        },
        SUBAGENT_STOP_EVENT => AgentObservationPayload::ClaudeSubagentStop {
            agent_type: optional_non_empty_string(payload, "agent_type")?,
            local: ClaudeSubagentStopLocal {
                agent_transcript_path: local_string(payload, "agent_transcript_path"),
                stop_hook_active: local_bool(payload, "stop_hook_active"),
                effort_level: local_effort_level(payload),
                background_tasks: local_json(payload, "background_tasks"),
                session_crons: local_json(payload, "session_crons"),
                prompt_id: local_string(payload, "prompt_id"),
            },
        },
        _ => match parse_extended_lifecycle_payload(&event_name, payload)? {
            Some(observation_payload) => observation_payload,
            None => return Ok(None),
        },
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
        _ if observation_payload.is_extended_lifecycle_event() => local_string(payload, "agent_id"),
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

fn parse_extended_lifecycle_payload(
    event_name: &str,
    payload: &serde_json::Map<String, Value>,
) -> Result<Option<AgentObservationPayload>> {
    Ok(Some(match event_name {
        STOP_EVENT => stop_payload(payload),
        USER_PROMPT_SUBMIT_EVENT => user_prompt_submit_payload(payload),
        CONFIG_CHANGE_EVENT => AgentObservationPayload::ClaudeConfigChange {
            source: required_non_empty_string(payload, "source")?,
            file_path: local_string(payload, "file_path"),
            prompt_id: local_string(payload, "prompt_id"),
        },
        CWD_CHANGED_EVENT => AgentObservationPayload::ClaudeCwdChanged {
            old_cwd: required_non_empty_string(payload, "old_cwd")?,
            new_cwd: required_non_empty_string(payload, "new_cwd")?,
            prompt_id: local_string(payload, "prompt_id"),
        },
        PRE_SKILL_SHELL_COMMAND_EVENT => pre_skill_shell_command_payload(payload)?,
        TASK_CREATED_EVENT => AgentObservationPayload::ClaudeTaskCreated {
            task_id: required_non_empty_string(payload, "task_id")?,
            task_subject: local_string(payload, "task_subject"),
            task_description: local_string(payload, "task_description"),
            teammate_name: local_string(payload, "teammate_name"),
            team_name: local_string(payload, "team_name"),
            prompt_id: local_string(payload, "prompt_id"),
        },
        TASK_COMPLETED_EVENT => AgentObservationPayload::ClaudeTaskCompleted {
            task_id: required_non_empty_string(payload, "task_id")?,
            task_subject: local_string(payload, "task_subject"),
            task_description: local_string(payload, "task_description"),
            teammate_name: local_string(payload, "teammate_name"),
            team_name: local_string(payload, "team_name"),
            prompt_id: local_string(payload, "prompt_id"),
        },
        NOTIFICATION_EVENT => AgentObservationPayload::ClaudeNotification {
            notification_type: required_non_empty_string(payload, "notification_type")?,
            message: local_string(payload, "message"),
            title: local_string(payload, "title"),
            prompt_id: local_string(payload, "prompt_id"),
        },
        SETUP_EVENT => AgentObservationPayload::ClaudeSetup {
            trigger: required_non_empty_string(payload, "trigger")?,
            prompt_id: local_string(payload, "prompt_id"),
        },
        _ => return Ok(None),
    }))
}

fn stop_payload(payload: &serde_json::Map<String, Value>) -> AgentObservationPayload {
    AgentObservationPayload::ClaudeStop {
        stop_hook_active: local_bool(payload, "stop_hook_active"),
        background_tasks: local_json(payload, "background_tasks"),
        session_crons: local_json(payload, "session_crons"),
        permission_mode: local_string(payload, "permission_mode"),
        effort_level: local_effort_level(payload),
        prompt_id: local_string(payload, "prompt_id"),
    }
}

fn user_prompt_submit_payload(payload: &serde_json::Map<String, Value>) -> AgentObservationPayload {
    AgentObservationPayload::ClaudeUserPromptSubmit {
        prompt_id: local_string(payload, "prompt_id"),
        session_title: local_string(payload, "session_title"),
        permission_mode: local_string(payload, "permission_mode"),
    }
}

fn pre_skill_shell_command_payload(
    payload: &serde_json::Map<String, Value>,
) -> Result<AgentObservationPayload> {
    Ok(AgentObservationPayload::ClaudePreSkillShellCommand {
        tool_name: required_non_empty_string(payload, "tool_name")?,
        tool_use_id: required_non_empty_string(payload, "tool_use_id")?,
        tool_input: local_json(payload, "tool_input"),
        command_name: local_string(payload, "command_name"),
        command_source: local_string(payload, "command_source"),
        invoked_by: local_string(payload, "invoked_by"),
        permission_mode: local_string(payload, "permission_mode"),
        effort_level: local_effort_level(payload),
        prompt_id: local_string(payload, "prompt_id"),
    })
}

fn session_start_local(payload: &serde_json::Map<String, Value>) -> ClaudeSessionStartLocal {
    ClaudeSessionStartLocal {
        cwd: local_string(payload, "cwd"),
        session_title: local_string(payload, "session_title"),
        agent_type: local_string(payload, "agent_type"),
        permission_mode: local_string(payload, "permission_mode"),
        prompt_id: local_string(payload, "prompt_id"),
        seconds_since_last_response: local_number(payload, "seconds_since_last_response"),
        context_tokens: local_number(payload, "context_tokens"),
        prompt_cache_likely_expired: local_bool(payload, "prompt_cache_likely_expired"),
        estimated_cache_write_usd: local_number(payload, "estimated_cache_write_usd"),
        sce_version: Some(PACKAGE_VERSION.to_string()),
        claude_path_version: None,
    }
}

fn model_switch_local(payload: &serde_json::Map<String, Value>) -> ClaudeModelSwitchLocal {
    ClaudeModelSwitchLocal {
        requested_model: local_string(payload, "requested_model"),
        context_tokens: local_number(payload, "context_tokens"),
        prompt_cache_warm: local_bool(payload, "prompt_cache_warm"),
        cache_ttl: local_string(payload, "cache_ttl"),
        estimated_cache_write_usd: local_number(payload, "estimated_cache_write_usd"),
        pricing: local_string(payload, "pricing"),
        prompt_id: local_string(payload, "prompt_id"),
    }
}

fn local_string(payload: &serde_json::Map<String, Value>, field_name: &str) -> Option<String> {
    payload
        .get(field_name)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn local_number(payload: &serde_json::Map<String, Value>, field_name: &str) -> Option<Number> {
    match payload.get(field_name)? {
        Value::Number(number) => Some(number.clone()),
        _ => None,
    }
}

fn local_bool(payload: &serde_json::Map<String, Value>, field_name: &str) -> Option<bool> {
    payload.get(field_name).and_then(Value::as_bool)
}

fn local_json(payload: &serde_json::Map<String, Value>, field_name: &str) -> Option<Value> {
    payload
        .get(field_name)
        .filter(|value| !value.is_null())
        .cloned()
}

fn local_effort_level(payload: &serde_json::Map<String, Value>) -> Option<String> {
    local_string(payload.get("effort")?.as_object()?, "level")
}

fn claude_version_command() -> Command {
    let mut command = Command::new("claude");
    command.arg("--version");
    command
}

async fn command_version(mut command: Command, timeout: Duration) -> Option<String> {
    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()?
        .split_whitespace()
        .next()
        .map(str::to_string)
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
pub(crate) async fn capture_claude_observation_at(
    db_path: &Path,
    payload: &Value,
    observed_at_ms: i64,
) -> String {
    let repository_root = db_path.parent().unwrap_or(db_path);
    run_claude_observation_from_payload_with(
        repository_root,
        &payload.to_string(),
        None::<&crate::services::observability::traits::NoopLogger>,
        || Ok(observed_at_ms),
        async |_: &Path, _: &'static str| -> Result<RepositoryAgentTraceDb> {
            RepositoryAgentTraceDb::open_for_hooks_without_migrations_at(db_path).await
        },
        async || None,
    )
    .await
}

#[path = "claude_observation/execution.rs"]
mod execution;

#[cfg(test)]
#[path = "claude_observation/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "claude_observation/execution_tests.rs"]
mod execution_tests;
