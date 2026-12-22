use serde::Deserialize;
use serde_json::Value;

use crate::services::agent_trace_db::{AgentObservation, AgentObservationPayload};

use super::opencode_execution::NativeTokens;
use super::runtime::{prefixed_conversation_trace_session_id, OPENCODE_TOOL_NAME};

#[derive(Debug)]
pub(crate) enum OpenCodeLifecycleItemError {
    UnsupportedProducer(String),
    Malformed(serde_json::Error),
    EmptyField(&'static str),
    NegativeGeneratedAt(i64),
}

impl std::fmt::Display for OpenCodeLifecycleItemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedProducer(tool_name) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: lifecycle items are accepted only from 'opencode', not '{tool_name}'."
            ),
            Self::Malformed(error) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: malformed lifecycle item: {error}."
            ),
            Self::EmptyField(field) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: lifecycle item field '{field}' must be a non-empty string."
            ),
            Self::NegativeGeneratedAt(value) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: lifecycle item field 'generated_at_unix_ms' must be non-negative, got {value}."
            ),
        }
    }
}

impl std::error::Error for OpenCodeLifecycleItemError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Malformed(error) => Some(error),
            Self::UnsupportedProducer(_) | Self::EmptyField(_) | Self::NegativeGeneratedAt(_) => {
                None
            }
        }
    }
}

#[derive(Deserialize)]
struct LifecycleItem {
    session_id: String,
    generated_at_unix_ms: i64,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(flatten)]
    observation: NativeLifecycle,
}

#[derive(Deserialize)]
#[serde(tag = "observation", rename_all = "snake_case")]
enum NativeLifecycle {
    SubagentStarted {
        #[serde(default)]
        agent_type: Option<String>,
    },
    CompactionStarted {
        #[serde(default)]
        reason: Option<String>,
    },
    CompactionEnded {
        #[serde(default)]
        reason: Option<String>,
    },
    ModelChanged {
        #[serde(default)]
        model: Option<NativeModel>,
        #[serde(default)]
        previous: Option<NativeModel>,
    },
    PermissionRequested {
        action: String,
        #[serde(default)]
        tool_call_id: Option<String>,
    },
    PermissionDenied {
        action: String,
        #[serde(default)]
        tool_call_id: Option<String>,
    },
    SessionUsageReported {
        tokens: NativeTokens,
    },
}

#[derive(Deserialize)]
struct NativeModel {
    id: String,
    #[serde(rename = "providerID")]
    provider_id: String,
}

impl NativeModel {
    fn model_id(&self) -> Option<String> {
        (!self.id.is_empty() && !self.provider_id.is_empty())
            .then(|| format!("{}/{}", self.provider_id, self.id))
    }
}

/// Builds one shared lifecycle observation from the native fields of one `OpenCode` event.
///
/// A `subagent_started` item keeps its `agent_id` as delivered, so that the
/// shared insert rejects a blank child id with `SubagentIdentityError`.
pub(crate) fn parse_opencode_lifecycle_item(
    item: &serde_json::Map<String, Value>,
    tool_name: &str,
) -> Result<AgentObservation, OpenCodeLifecycleItemError> {
    if tool_name != OPENCODE_TOOL_NAME {
        return Err(OpenCodeLifecycleItemError::UnsupportedProducer(
            tool_name.to_string(),
        ));
    }
    let item = LifecycleItem::deserialize(Value::Object(item.clone()))
        .map_err(OpenCodeLifecycleItemError::Malformed)?;
    if item.session_id.trim().is_empty() {
        return Err(OpenCodeLifecycleItemError::EmptyField("session_id"));
    }
    if item.generated_at_unix_ms < 0 {
        return Err(OpenCodeLifecycleItemError::NegativeGeneratedAt(
            item.generated_at_unix_ms,
        ));
    }
    let is_subagent = matches!(item.observation, NativeLifecycle::SubagentStarted { .. });
    if !is_subagent
        && item
            .agent_id
            .as_deref()
            .is_some_and(|agent_id| agent_id.trim().is_empty())
    {
        return Err(OpenCodeLifecycleItemError::EmptyField("agent_id"));
    }

    Ok(AgentObservation {
        session_id: prefixed_conversation_trace_session_id(OPENCODE_TOOL_NAME, &item.session_id),
        agent_id: item.agent_id,
        harness: OPENCODE_TOOL_NAME,
        observed_at_ms: item.generated_at_unix_ms,
        payload: lifecycle_payload(item.observation)?,
    })
}

fn lifecycle_payload(
    observation: NativeLifecycle,
) -> Result<AgentObservationPayload, OpenCodeLifecycleItemError> {
    Ok(match observation {
        NativeLifecycle::SubagentStarted { agent_type } => {
            AgentObservationPayload::SubagentStarted {
                agent_type: non_blank(agent_type),
                turn: None,
            }
        }
        NativeLifecycle::CompactionStarted { reason } => {
            AgentObservationPayload::CompactionStarted {
                trigger: non_blank(reason),
                turn: None,
            }
        }
        NativeLifecycle::CompactionEnded { reason } => AgentObservationPayload::CompactionEnded {
            trigger: non_blank(reason),
            turn: None,
        },
        NativeLifecycle::ModelChanged { model, previous } => {
            AgentObservationPayload::ModelChanged {
                from_model: previous.as_ref().and_then(NativeModel::model_id),
                to_model: model.as_ref().and_then(NativeModel::model_id),
                source: None,
            }
        }
        NativeLifecycle::PermissionRequested {
            action,
            tool_call_id,
        } => AgentObservationPayload::PermissionRequested {
            tool_name: required("action", action)?,
            tool_call_id: non_blank(tool_call_id),
            permission_mode: None,
        },
        NativeLifecycle::PermissionDenied {
            action,
            tool_call_id,
        } => AgentObservationPayload::PermissionDenied {
            tool_name: required("action", action)?,
            tool_call_id: non_blank(tool_call_id),
            reason: None,
            permission_mode: None,
        },
        NativeLifecycle::SessionUsageReported { tokens } => {
            AgentObservationPayload::SessionUsageReported {
                tokens: tokens.into_counters(),
            }
        }
    })
}

fn required(field: &'static str, value: String) -> Result<String, OpenCodeLifecycleItemError> {
    if value.trim().is_empty() {
        return Err(OpenCodeLifecycleItemError::EmptyField(field));
    }
    Ok(value)
}

fn non_blank(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}
