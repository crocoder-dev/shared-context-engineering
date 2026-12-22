use serde::Deserialize;
use serde_json::Value;

use crate::services::agent_trace_db::{
    AgentObservationPayload, ExecutionObservationInsert, OpenCodeRequestSource, RequestKey,
    RequestOutcome, RequestUsage, TokenCounters, TurnKey, TurnOutcome,
};

use super::runtime::{prefixed_conversation_trace_session_id, OPENCODE_TOOL_NAME};

const STEP_REQUEST_KIND: &str = "step";
const COMPACTION_REQUEST_KIND: &str = "compaction";
const ABORTED_STEP_ERROR_TYPE: &str = "aborted";
const ERROR_STEP_FINISH: &str = "error";

#[derive(Debug)]
pub(crate) enum OpenCodeExecutionItemError {
    UnsupportedProducer(String),
    Malformed(serde_json::Error),
    EmptyField(&'static str),
    NegativeGeneratedAt(i64),
}

impl std::fmt::Display for OpenCodeExecutionItemError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnsupportedProducer(tool_name) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: execution items are accepted only from 'opencode', not '{tool_name}'."
            ),
            Self::Malformed(error) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: malformed execution item: {error}."
            ),
            Self::EmptyField(field) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: execution item field '{field}' must be a non-empty string."
            ),
            Self::NegativeGeneratedAt(value) => write!(
                f,
                "Invalid conversation-trace payload from STDIN: execution item field 'generated_at_unix_ms' must be non-negative, got {value}."
            ),
        }
    }
}

impl std::error::Error for OpenCodeExecutionItemError {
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
struct ExecutionItem {
    session_id: String,
    generated_at_unix_ms: i64,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(flatten)]
    observation: NativeObservation,
}

#[derive(Deserialize)]
#[serde(tag = "observation", rename_all = "snake_case")]
enum NativeObservation {
    TurnStarted {
        first_user_message_id: String,
    },
    TurnEnded {
        first_user_message_id: String,
        outcome: TurnOutcome,
    },
    StepStarted {
        assistant_message_id: String,
        #[serde(default)]
        model: Option<NativeModel>,
    },
    StepEnded {
        assistant_message_id: String,
        #[serde(default)]
        model: Option<NativeModel>,
        #[serde(default)]
        started: Option<i64>,
        #[serde(default)]
        finish: Option<String>,
        #[serde(default)]
        tokens: Option<NativeTokens>,
    },
    StepFailed {
        assistant_message_id: String,
        #[serde(default)]
        model: Option<NativeModel>,
        #[serde(default)]
        started: Option<i64>,
        #[serde(default)]
        error: Option<NativeStepError>,
        #[serde(default)]
        tokens: Option<NativeTokens>,
    },
    RequestTurnLinked {
        assistant_message_id: String,
        turn: NativeTurn,
    },
    CompactionRequestStarted {
        input_id: String,
    },
    CompactionRequestEnded {
        input_id: String,
        #[serde(default)]
        model: Option<NativeModel>,
        #[serde(default)]
        tokens: Option<NativeTokens>,
    },
    CompactionRequestTurnLinked {
        input_id: String,
        turn: NativeTurn,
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

#[derive(Deserialize)]
struct NativeStepError {
    #[serde(rename = "type", default)]
    error_type: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct NativeTokens {
    #[serde(default)]
    input: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
    #[serde(default)]
    reasoning: Option<u64>,
    #[serde(default)]
    cache: Option<NativeCacheTokens>,
}

#[derive(Deserialize)]
struct NativeCacheTokens {
    #[serde(default)]
    read: Option<u64>,
    #[serde(default)]
    write: Option<u64>,
}

#[derive(Deserialize)]
struct NativeTurn {
    session_id: String,
    first_user_message_id: String,
}

pub(crate) fn parse_opencode_execution_item(
    item: &serde_json::Map<String, Value>,
    tool_name: &str,
) -> Result<ExecutionObservationInsert, OpenCodeExecutionItemError> {
    if tool_name != OPENCODE_TOOL_NAME {
        return Err(OpenCodeExecutionItemError::UnsupportedProducer(
            tool_name.to_string(),
        ));
    }
    let item = ExecutionItem::deserialize(Value::Object(item.clone()))
        .map_err(OpenCodeExecutionItemError::Malformed)?;
    require_non_empty("session_id", &item.session_id)?;
    if let Some(agent_id) = &item.agent_id {
        require_non_empty("agent_id", agent_id)?;
    }
    if item.generated_at_unix_ms < 0 {
        return Err(OpenCodeExecutionItemError::NegativeGeneratedAt(
            item.generated_at_unix_ms,
        ));
    }
    let payload = observation_payload(&item.session_id, item.observation)?;

    Ok(ExecutionObservationInsert {
        session_id: prefixed_conversation_trace_session_id(OPENCODE_TOOL_NAME, &item.session_id),
        agent_id: item.agent_id,
        observed_at_ms: item.generated_at_unix_ms,
        payload,
    })
}

fn observation_payload(
    session_id: &str,
    observation: NativeObservation,
) -> Result<AgentObservationPayload, OpenCodeExecutionItemError> {
    Ok(match observation {
        NativeObservation::TurnStarted {
            first_user_message_id,
        } => AgentObservationPayload::TurnStarted {
            turn: turn_key(session_id, first_user_message_id)?,
        },
        NativeObservation::TurnEnded {
            first_user_message_id,
            outcome,
        } => AgentObservationPayload::TurnEnded {
            turn: turn_key(session_id, first_user_message_id)?,
            outcome,
        },
        NativeObservation::StepStarted {
            assistant_message_id,
            model,
        } => AgentObservationPayload::RequestStarted {
            request: step_request_key(session_id, assistant_message_id)?,
            kind: STEP_REQUEST_KIND.to_string(),
            model_id: model.as_ref().and_then(NativeModel::model_id),
        },
        NativeObservation::StepEnded {
            assistant_message_id,
            model,
            started,
            finish,
            tokens,
        } => step_request_ended(
            step_request_key(session_id, assistant_message_id)?,
            model.as_ref(),
            started,
            if finish.as_deref() == Some(ERROR_STEP_FINISH) {
                RequestOutcome::Failed
            } else {
                RequestOutcome::Completed
            },
            None,
            tokens,
        ),
        NativeObservation::StepFailed {
            assistant_message_id,
            model,
            started,
            error,
            tokens,
        } => {
            let aborted = error.as_ref().and_then(|error| error.error_type.as_deref())
                == Some(ABORTED_STEP_ERROR_TYPE);
            step_request_ended(
                step_request_key(session_id, assistant_message_id)?,
                model.as_ref(),
                started,
                if aborted {
                    RequestOutcome::Cancelled
                } else {
                    RequestOutcome::Failed
                },
                error.and_then(|error| error.message),
                tokens,
            )
        }
        NativeObservation::RequestTurnLinked {
            assistant_message_id,
            turn,
        } => {
            require_non_empty("turn.session_id", &turn.session_id)?;
            AgentObservationPayload::RequestTurnLinked {
                request: step_request_key(session_id, assistant_message_id)?,
                turn: turn_key(&turn.session_id, turn.first_user_message_id)?,
            }
        }
        NativeObservation::CompactionRequestStarted { input_id } => {
            AgentObservationPayload::RequestStarted {
                request: compaction_request_key(session_id, input_id)?,
                kind: COMPACTION_REQUEST_KIND.to_string(),
                model_id: None,
            }
        }
        NativeObservation::CompactionRequestEnded {
            input_id,
            model,
            tokens,
        } => compaction_request_ended(
            compaction_request_key(session_id, input_id)?,
            model.as_ref(),
            tokens,
        ),
        NativeObservation::CompactionRequestTurnLinked { input_id, turn } => {
            require_non_empty("turn.session_id", &turn.session_id)?;
            AgentObservationPayload::RequestTurnLinked {
                request: compaction_request_key(session_id, input_id)?,
                turn: turn_key(&turn.session_id, turn.first_user_message_id)?,
            }
        }
    })
}

fn step_request_ended(
    request: RequestKey,
    model: Option<&NativeModel>,
    started: Option<i64>,
    outcome: RequestOutcome,
    error: Option<String>,
    tokens: Option<NativeTokens>,
) -> AgentObservationPayload {
    AgentObservationPayload::RequestEnded {
        request,
        kind: STEP_REQUEST_KIND.to_string(),
        model_id: model.and_then(NativeModel::model_id),
        outcome,
        response_id: None,
        api_request_id: None,
        provider_request_id: None,
        started_at_ms: started,
        error,
        usage: request_usage(tokens),
    }
}

fn compaction_request_ended(
    request: RequestKey,
    model: Option<&NativeModel>,
    tokens: Option<NativeTokens>,
) -> AgentObservationPayload {
    AgentObservationPayload::RequestEnded {
        request,
        kind: COMPACTION_REQUEST_KIND.to_string(),
        model_id: model.and_then(NativeModel::model_id),
        outcome: RequestOutcome::Completed,
        response_id: None,
        api_request_id: None,
        provider_request_id: None,
        started_at_ms: None,
        error: None,
        usage: request_usage(tokens),
    }
}

fn request_usage(tokens: Option<NativeTokens>) -> RequestUsage {
    tokens.map_or(RequestUsage::Unreported, |tokens| {
        RequestUsage::Final(tokens.into_counters())
    })
}

impl NativeTokens {
    pub(super) fn into_counters(self) -> TokenCounters {
        let (cache_read_tokens, cache_write_tokens) = self
            .cache
            .map_or((None, None), |cache| (cache.read, cache.write));
        TokenCounters {
            input_tokens: self.input,
            output_tokens: self.output,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens: self.reasoning,
            total_tokens: None,
        }
    }
}

fn turn_key(
    session_id: &str,
    first_user_message_id: String,
) -> Result<TurnKey, OpenCodeExecutionItemError> {
    require_non_empty("first_user_message_id", &first_user_message_id)?;
    Ok(TurnKey::OpenCode {
        session_id: session_id.to_string(),
        first_user_message_id,
    })
}

fn step_request_key(
    session_id: &str,
    assistant_message_id: String,
) -> Result<RequestKey, OpenCodeExecutionItemError> {
    require_non_empty("assistant_message_id", &assistant_message_id)?;
    Ok(RequestKey::OpenCode {
        session_id: session_id.to_string(),
        source: OpenCodeRequestSource::AssistantMessage,
        native_id: assistant_message_id,
    })
}

fn compaction_request_key(
    session_id: &str,
    input_id: String,
) -> Result<RequestKey, OpenCodeExecutionItemError> {
    require_non_empty("input_id", &input_id)?;
    Ok(RequestKey::OpenCode {
        session_id: session_id.to_string(),
        source: OpenCodeRequestSource::CompactionInput,
        native_id: input_id,
    })
}

fn require_non_empty(field: &'static str, value: &str) -> Result<(), OpenCodeExecutionItemError> {
    if value.trim().is_empty() {
        return Err(OpenCodeExecutionItemError::EmptyField(field));
    }
    Ok(())
}
