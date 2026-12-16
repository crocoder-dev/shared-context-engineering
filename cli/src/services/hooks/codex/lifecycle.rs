use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservation, AgentObservationPayload, InsertMessageInsert, InsertPartInsert, MessageRole,
    PartType, TurnKey,
};
use crate::services::observability::traits::Logger;

use super::super::{prefixed_conversation_trace_session_id, CODEX_TOOL_NAME};
use super::execution::OBSERVATION_WRITE_FAILED_EVENT;
use super::{CodexHookEvent, NullableField};

pub(super) const SUBAGENT_RESPONSE_WRITE_FAILED_EVENT: &str =
    "sce.hooks.codex.subagent_response_write_failed";

pub(super) struct SubagentResponse {
    message: InsertMessageInsert,
    part: InsertPartInsert,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LifecycleHook {
    SessionStart,
    SessionEnd,
    SubagentStart,
    SubagentStop,
    PreCompact,
    PostCompact,
    PermissionRequest,
}

impl LifecycleHook {
    const fn event_name(self) -> &'static str {
        match self {
            Self::SessionStart => "SessionStart",
            Self::SessionEnd => "SessionEnd",
            Self::SubagentStart => "SubagentStart",
            Self::SubagentStop => "SubagentStop",
            Self::PreCompact => "PreCompact",
            Self::PostCompact => "PostCompact",
            Self::PermissionRequest => "PermissionRequest",
        }
    }

    pub(super) const fn open_db_context(self) -> &'static str {
        match self {
            Self::SessionStart => {
                "Failed to open Agent Trace DB for Codex SessionStart persistence."
            }
            Self::SessionEnd => "Failed to open Agent Trace DB for Codex SessionEnd persistence.",
            Self::SubagentStart => {
                "Failed to open Agent Trace DB for Codex SubagentStart persistence."
            }
            Self::SubagentStop => {
                "Failed to open Agent Trace DB for Codex SubagentStop persistence."
            }
            Self::PreCompact => "Failed to open Agent Trace DB for Codex PreCompact persistence.",
            Self::PostCompact => "Failed to open Agent Trace DB for Codex PostCompact persistence.",
            Self::PermissionRequest => {
                "Failed to open Agent Trace DB for Codex PermissionRequest persistence."
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct MissingIdentifier {
    hook: LifecycleHook,
    field: &'static str,
}

impl std::fmt::Display for MissingIdentifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Invalid Codex {} payload: field '{}' must be a non-empty string.",
            self.hook.event_name(),
            self.field
        )
    }
}

impl std::error::Error for MissingIdentifier {}

/// Builds the shared lifecycle observation for one Codex hook from native fields only.
///
/// Fails before any write when the hook lacks the identity it needs: every hook needs
/// `session_id`, subagent hooks need `agent_id`, and `PermissionRequest` needs `tool_name`.
pub(super) fn observation(
    event: &CodexHookEvent,
    hook: LifecycleHook,
    observed_at_ms: i64,
) -> Result<AgentObservation, MissingIdentifier> {
    let required = |value, field| required_identifier(hook, value, field);
    let session_id = required(event.session_id.as_deref(), "session_id")?;
    let agent_id = non_blank(event.agent_id.as_deref());

    let payload = match hook {
        LifecycleHook::SessionStart => AgentObservationPayload::SessionStarted {
            source: event.source.clone(),
            model_id: event.model.clone(),
        },
        LifecycleHook::SessionEnd => AgentObservationPayload::SessionEnded {
            reason: event.reason.clone(),
        },
        LifecycleHook::SubagentStart => AgentObservationPayload::SubagentStarted {
            agent_type: event.agent_type.clone(),
            turn: turn_key(event, required(agent_id, "agent_id")?),
        },
        LifecycleHook::SubagentStop => AgentObservationPayload::SubagentEnded {
            agent_type: event.agent_type.clone(),
            turn: turn_key(event, required(agent_id, "agent_id")?),
        },
        LifecycleHook::PreCompact => AgentObservationPayload::CompactionStarted {
            trigger: event.trigger.clone(),
            turn: turn_key(event, agent_id.unwrap_or(session_id)),
        },
        LifecycleHook::PostCompact => AgentObservationPayload::CompactionEnded {
            trigger: event.trigger.clone(),
            turn: turn_key(event, agent_id.unwrap_or(session_id)),
        },
        LifecycleHook::PermissionRequest => AgentObservationPayload::PermissionRequested {
            tool_name: required(event.tool_name.as_deref(), "tool_name")?.to_string(),
            tool_call_id: None,
            permission_mode: event.permission_mode.clone(),
        },
    };

    Ok(AgentObservation {
        session_id: prefixed_conversation_trace_session_id(CODEX_TOOL_NAME, session_id),
        agent_id: agent_id.map(str::to_string),
        harness: CODEX_TOOL_NAME,
        observed_at_ms,
        payload,
    })
}

pub(super) async fn record<L: Logger>(
    db: &RepositoryAgentTraceDb,
    observation: AgentObservation,
    logger: Option<&L>,
) {
    let session_id = observation.session_id.clone();
    if let Err(error) = db.insert_agent_observation(observation).await {
        if let Some(log) = logger {
            log.error(
                OBSERVATION_WRITE_FAILED_EVENT,
                &format!("{error:#}"),
                &[],
                Some(&session_id),
            );
        }
    }
}

pub(super) fn subagent_response(
    event: &CodexHookEvent,
    hook: LifecycleHook,
    generated_at_unix_ms: i64,
) -> Option<SubagentResponse> {
    if hook != LifecycleHook::SubagentStop {
        return None;
    }
    let session_id = non_blank(event.session_id.as_deref())?;
    let agent_id = non_blank(event.agent_id.as_deref())?;
    let turn_id = non_blank(event.turn_id.as_deref())?;
    let NullableField::Value(text) = &event.last_assistant_message else {
        return None;
    };
    non_blank(Some(text))?;

    let session_id = prefixed_conversation_trace_session_id(CODEX_TOOL_NAME, session_id);
    let message_id = format!("cx:subagent:{agent_id}:{turn_id}");
    Some(SubagentResponse {
        message: InsertMessageInsert {
            session_id: session_id.clone(),
            message_id: message_id.clone(),
            role: MessageRole::Assistant,
            generated_at_unix_ms,
        },
        part: InsertPartInsert {
            part_type: PartType::Text,
            text: text.clone(),
            session_id,
            message_id,
            generated_at_unix_ms,
            tool_call_id: None,
            agent_id: Some(agent_id.to_string()),
            agent_type: non_blank(event.agent_type.as_deref()).map(str::to_string),
        },
    })
}

pub(super) async fn record_subagent_response<L: Logger>(
    db: &mut RepositoryAgentTraceDb,
    response: SubagentResponse,
    logger: Option<&L>,
) {
    let session_id = response.message.session_id.clone();
    if let Err(error) = db
        .insert_conversation_event(response.message, response.part)
        .await
    {
        if let Some(log) = logger {
            log.error(
                SUBAGENT_RESPONSE_WRITE_FAILED_EVENT,
                &format!("{error:#}"),
                &[],
                Some(&session_id),
            );
        }
    }
}

fn turn_key(event: &CodexHookEvent, thread_id: &str) -> Option<TurnKey> {
    non_blank(event.turn_id.as_deref()).map(|turn_id| TurnKey::Codex {
        thread_id: thread_id.to_string(),
        turn_id: turn_id.to_string(),
    })
}

fn required_identifier<'a>(
    hook: LifecycleHook,
    value: Option<&'a str>,
    field: &'static str,
) -> Result<&'a str, MissingIdentifier> {
    non_blank(value).ok_or(MissingIdentifier { hook, field })
}

fn non_blank(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.trim().is_empty())
}
