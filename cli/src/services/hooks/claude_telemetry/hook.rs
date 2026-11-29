//! Fail-open hook entry point for reconstructed Claude telemetry.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::services::observability::traits::Logger;

use super::error::TelemetryError;
use super::gate::{CredentialSource, TelemetryRuntime};
use super::observe::{observe, Context, HookEvent, ToolEnd, ToolStart};
use super::pricing::detect_billing_mode;
use super::sender::OtlpSender;
use super::state::StateStore;

const SKILL_TOOL_NAME: &str = "Skill";
const TELEMETRY_DEBUG_EVENT_ID: &str = "sce.claude_telemetry.skipped";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HookInput {
    pub session_id: String,
    pub transcript_path: Option<PathBuf>,
    pub event: Option<HookEvent>,
}

impl HookInput {
    pub fn parse(payload: &str) -> Result<Self, TelemetryError> {
        let value: Value = serde_json::from_str(payload)
            .map_err(|_| TelemetryError::InvalidPayload("not valid JSON"))?;
        let object = value
            .as_object()
            .ok_or(TelemetryError::InvalidPayload("not a JSON object"))?;
        let name = string_field(object, "hook_event_name")
            .ok_or(TelemetryError::InvalidPayload("missing hook_event_name"))?;
        let session_id = string_field(object, "session_id")
            .ok_or(TelemetryError::InvalidPayload("missing session_id"))?;
        Ok(Self {
            session_id,
            transcript_path: string_field(object, "transcript_path").map(PathBuf::from),
            event: map_event(&name, object),
        })
    }
}

fn string_field(object: &Map<String, Value>, field: &str) -> Option<String> {
    object
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
}

fn map_event(name: &str, object: &Map<String, Value>) -> Option<HookEvent> {
    match name {
        "UserPromptSubmit" => Some(HookEvent::UserPromptSubmit),
        "PreToolUse" => {
            let tool_name = string_field(object, "tool_name")?;
            let skill_name = (tool_name == SKILL_TOOL_NAME)
                .then(|| {
                    object
                        .get("tool_input")
                        .and_then(Value::as_object)
                        .and_then(|input| string_field(input, "skill"))
                })
                .flatten();
            Some(HookEvent::ToolStart(ToolStart {
                tool_use_id: string_field(object, "tool_use_id")?,
                tool_name,
                agent_id: string_field(object, "agent_id"),
                skill_name,
            }))
        }
        "PostToolUse" | "PostToolUseFailure" => Some(HookEvent::ToolEnd(ToolEnd {
            tool_use_id: string_field(object, "tool_use_id")?,
            tool_name: string_field(object, "tool_name")?,
            agent_id: string_field(object, "agent_id"),
            failed: name == "PostToolUseFailure",
        })),
        "SubagentStart" => Some(HookEvent::SubagentStart {
            agent_id: string_field(object, "agent_id")?,
            agent_type: string_field(object, "agent_type").unwrap_or_default(),
        }),
        "SubagentStop" => Some(HookEvent::SubagentStop {
            agent_id: string_field(object, "agent_id")?,
        }),
        "Stop" => Some(HookEvent::Stop),
        "StopFailure" => Some(HookEvent::StopFailure),
        "SessionEnd" => Some(HookEvent::SessionEnd),
        _ => None,
    }
}

pub async fn observe_hook<C: CredentialSource, L: Logger>(
    runtime: &TelemetryRuntime<C>,
    payload: &str,
    project_dir: Option<&str>,
    logger: Option<&L>,
) {
    if let Err(error) = observe_hook_inner(runtime, payload, project_dir).await {
        if let Some(logger) = logger {
            logger.debug(TELEMETRY_DEBUG_EVENT_ID, &error.to_string(), &[], None);
        }
    }
}

async fn observe_hook_inner<C: CredentialSource>(
    runtime: &TelemetryRuntime<C>,
    payload: &str,
    project_dir: Option<&str>,
) -> Result<(), TelemetryError> {
    let input = HookInput::parse(payload)?;
    let Some(event) = input.event.as_ref() else {
        return Ok(());
    };
    let store = StateStore::new(&runtime.state_root);

    let authorization = match runtime.authorize(project_dir).await {
        Ok(authorization) => authorization,
        Err(error) => {
            discard_session_state(&store, &input.session_id);
            return Err(error);
        }
    };
    let transcript_path = input
        .transcript_path
        .as_deref()
        .ok_or(TelemetryError::MissingTranscriptPath)?;
    let context = Context {
        session_id: &input.session_id,
        transcript_path,
        repository_id: &authorization.repository_id,
        fingerprint: &authorization.fingerprint,
        billing_mode: detect_billing_mode(|key| std::env::var(key).ok()),
        now_ns: now_ns(),
    };
    let observation = observe(&store, &context, event)?;
    if observation.is_empty() {
        return Ok(());
    }
    let bearer = runtime.recheck(&authorization).await?;
    let sender = OtlpSender::new(runtime.client.clone(), runtime.endpoints.clone(), &bearer)?;
    sender
        .send(observation.traces.as_ref(), observation.metrics.as_ref())
        .await?;
    Ok(())
}

fn discard_session_state(store: &StateStore, session_id: &str) {
    if let Ok(Some(handle)) = store.open_session(session_id, false) {
        handle.delete();
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
        .unwrap_or(0)
}
