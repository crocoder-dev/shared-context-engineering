use serde::Deserialize;
use serde_json::{Map, Value};

use crate::services::agent_trace_db::{
    AgentObservationPayload, ConsumptionKey, ExecutionObservationInsert, OpenCodeRequestSource,
    RequestKey, RequestOutcome, RequestUsage, TokenCounters, TurnKey, TurnOutcome,
    UsageSnapshotKey, UsageSnapshotSource,
};

use super::{prefixed_conversation_trace_session_id, OPENCODE_TOOL_NAME};

#[cfg(test)]
mod tests;

const REQUEST_KIND: &str = "assistant_message";
const COMPACTION_KIND: &str = "compaction";
const ABORTED_ERROR_TYPE: &str = "aborted";

/// One execution fact of one `OpenCode` session. The plugin decides which turn a fact
/// belongs to; `tokens`, `model`, and `error` keep their native `OpenCode` shape.
#[derive(Debug, Deserialize)]
struct OpenCodeExecutionItem {
    session_id: String,
    #[serde(flatten)]
    fact: OpenCodeFact,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum OpenCodeFact {
    TurnStarted {
        turn: OpenCodeTurn,
    },
    Input {
        turn: OpenCodeTurn,
        entry_id: String,
        #[serde(default)]
        delivery: Option<String>,
    },
    TurnEnded {
        turn: OpenCodeTurn,
        outcome: TurnOutcome,
    },
    StepStarted {
        assistant_message_id: String,
        #[serde(default)]
        model: Option<OpenCodeModel>,
    },
    StepLinked {
        assistant_message_id: String,
        turn: OpenCodeTurn,
    },
    StepEnded(OpenCodeStepEnd),
    StepFailed {
        #[serde(flatten)]
        step: OpenCodeStepEnd,
        error: OpenCodeError,
    },
    Compaction {
        event_id: String,
        #[serde(default)]
        input_id: Option<String>,
        #[serde(default)]
        reason: Option<String>,
        #[serde(default)]
        model: Option<OpenCodeModel>,
        #[serde(default)]
        tokens: Option<OpenCodeTokens>,
        #[serde(default)]
        error: Option<OpenCodeError>,
    },
    UsageSnapshot {
        event_id: String,
        tokens: OpenCodeTokens,
    },
}

/// A child session's fact can name a turn of its root session, so the turn carries its
/// own session ID.
#[derive(Debug, Deserialize)]
struct OpenCodeTurn {
    session_id: String,
    first_user_message_id: String,
}

#[derive(Debug, Deserialize)]
struct OpenCodeStepEnd {
    assistant_message_id: String,
    #[serde(default)]
    model: Option<OpenCodeModel>,
    #[serde(default)]
    started_at_ms: Option<i64>,
    #[serde(default)]
    tokens: Option<OpenCodeTokens>,
}

#[derive(Debug, Deserialize)]
struct OpenCodeModel {
    #[serde(default, rename = "providerID")]
    provider_id: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenCodeError {
    #[serde(rename = "type")]
    error_type: String,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenCodeTokens {
    #[serde(default)]
    input: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
    #[serde(default)]
    reasoning: Option<u64>,
    #[serde(default)]
    cache: Option<OpenCodeCacheTokens>,
}

#[derive(Debug, Deserialize)]
struct OpenCodeCacheTokens {
    #[serde(default)]
    read: Option<u64>,
    #[serde(default)]
    write: Option<u64>,
}

#[derive(Debug)]
pub(crate) enum OpenCodeObservationError {
    InvalidFact(serde_json::Error),
    MissingIdentifier { field: &'static str },
    TurnSessionMismatch,
}

impl std::fmt::Display for OpenCodeObservationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidFact(error) => write!(f, "Invalid OpenCode execution fact: {error}"),
            Self::MissingIdentifier { field } => write!(
                f,
                "Invalid OpenCode execution fact: field '{field}' must be a non-empty string."
            ),
            Self::TurnSessionMismatch => f.write_str(
                "Invalid OpenCode execution fact: field 'turn.session_id' must equal 'session_id'.",
            ),
        }
    }
}

impl std::error::Error for OpenCodeObservationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidFact(error) => Some(error),
            Self::MissingIdentifier { .. } | Self::TurnSessionMismatch => None,
        }
    }
}

/// Maps one execution item to its observation. A valid fact that states nothing to store,
/// such as a compaction without `tokens`, maps to `None`.
pub(super) fn parse_opencode_execution_item(
    item: &Map<String, Value>,
    observed_at_ms: i64,
) -> Result<Option<ExecutionObservationInsert>, OpenCodeObservationError> {
    let OpenCodeExecutionItem { session_id, fact } =
        OpenCodeExecutionItem::deserialize(item).map_err(OpenCodeObservationError::InvalidFact)?;
    let session_id = required(session_id, "session_id")?;
    let row_session_id = prefixed_conversation_trace_session_id(OPENCODE_TOOL_NAME, &session_id);

    Ok(
        observation_payload(session_id, fact)?.map(|payload| ExecutionObservationInsert {
            session_id: row_session_id,
            agent_id: None,
            observed_at_ms,
            payload,
        }),
    )
}

fn observation_payload(
    session_id: String,
    fact: OpenCodeFact,
) -> Result<Option<AgentObservationPayload>, OpenCodeObservationError> {
    let payload = match fact {
        OpenCodeFact::TurnStarted { turn } => AgentObservationPayload::TurnStarted {
            turn: own_turn_key(&session_id, turn)?,
        },
        OpenCodeFact::Input {
            turn,
            entry_id,
            delivery,
        } => AgentObservationPayload::InputObserved {
            turn: turn_key(turn)?,
            entry_id: required(entry_id, "entry_id")?,
            delivery: non_blank(delivery),
        },
        OpenCodeFact::TurnEnded { turn, outcome } => AgentObservationPayload::TurnEnded {
            turn: own_turn_key(&session_id, turn)?,
            outcome,
        },
        OpenCodeFact::StepStarted {
            assistant_message_id,
            model,
        } => AgentObservationPayload::RequestStarted {
            request: request_key(session_id, assistant_message_id)?,
            kind: REQUEST_KIND.to_string(),
            model_id: model_id(model),
        },
        OpenCodeFact::StepLinked {
            assistant_message_id,
            turn,
        } => AgentObservationPayload::RequestTurnLinked {
            request: request_key(session_id, assistant_message_id)?,
            turn: turn_key(turn)?,
        },
        OpenCodeFact::StepEnded(step) => {
            request_ended(session_id, step, RequestOutcome::Completed, None)?
        }
        OpenCodeFact::StepFailed { step, error } => {
            let outcome = failure_outcome(&error);
            request_ended(session_id, step, outcome, Some(error_text(error)))?
        }
        OpenCodeFact::Compaction {
            event_id,
            input_id,
            reason,
            model,
            tokens,
            error,
        } => {
            let event_id = required(event_id, "event_id")?;
            let input_id = input_id
                .map(|input_id| required(input_id, "input_id"))
                .transpose()?;
            let Some(tokens) = tokens else {
                return Ok(None);
            };
            AgentObservationPayload::SessionConsumptionObserved {
                consumption: ConsumptionKey::OpenCode {
                    session_id,
                    event_id,
                },
                kind: COMPACTION_KIND.to_string(),
                model_id: model_id(model),
                trigger: non_blank(reason),
                input_id,
                outcome: Some(
                    error
                        .as_ref()
                        .map_or(RequestOutcome::Completed, failure_outcome),
                ),
                usage: RequestUsage::Final(token_counters(tokens)),
            }
        }
        OpenCodeFact::UsageSnapshot { event_id, tokens } => {
            AgentObservationPayload::SessionUsageReported {
                snapshot: UsageSnapshotKey::OpenCode {
                    session_id,
                    event_id: required(event_id, "event_id")?,
                },
                source: UsageSnapshotSource::SessionUsageUpdated,
                tokens: token_counters(tokens),
            }
        }
    };
    Ok(Some(payload))
}

fn request_ended(
    session_id: String,
    step: OpenCodeStepEnd,
    outcome: RequestOutcome,
    error: Option<String>,
) -> Result<AgentObservationPayload, OpenCodeObservationError> {
    Ok(AgentObservationPayload::RequestEnded {
        request: request_key(session_id, step.assistant_message_id)?,
        kind: REQUEST_KIND.to_string(),
        model_id: model_id(step.model),
        outcome,
        response_id: None,
        api_request_id: None,
        provider_request_id: None,
        started_at_ms: step.started_at_ms,
        error,
        usage: step.tokens.map_or(RequestUsage::Unreported, |tokens| {
            RequestUsage::Final(token_counters(tokens))
        }),
    })
}

fn request_key(
    session_id: String,
    assistant_message_id: String,
) -> Result<RequestKey, OpenCodeObservationError> {
    Ok(RequestKey::OpenCode {
        session_id,
        source: OpenCodeRequestSource::AssistantMessage,
        native_id: required(assistant_message_id, "assistant_message_id")?,
    })
}

/// The observation ID covers only the payload, so a turn boundary stored under another
/// session would block the correct row.
fn own_turn_key(session_id: &str, turn: OpenCodeTurn) -> Result<TurnKey, OpenCodeObservationError> {
    if turn.session_id != session_id {
        return Err(OpenCodeObservationError::TurnSessionMismatch);
    }
    turn_key(turn)
}

fn turn_key(turn: OpenCodeTurn) -> Result<TurnKey, OpenCodeObservationError> {
    Ok(TurnKey::OpenCode {
        session_id: required(turn.session_id, "turn.session_id")?,
        first_user_message_id: required(turn.first_user_message_id, "turn.first_user_message_id")?,
    })
}

fn token_counters(tokens: OpenCodeTokens) -> TokenCounters {
    let (cache_read_tokens, cache_write_tokens) = tokens
        .cache
        .map_or((None, None), |cache| (cache.read, cache.write));
    TokenCounters {
        input_tokens: tokens.input,
        output_tokens: tokens.output,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens: tokens.reasoning,
        total_tokens: None,
    }
}

fn model_id(model: Option<OpenCodeModel>) -> Option<String> {
    let model = model?;
    Some(format!(
        "{}/{}",
        non_blank(model.provider_id)?,
        non_blank(model.id)?
    ))
}

fn failure_outcome(error: &OpenCodeError) -> RequestOutcome {
    if error.error_type == ABORTED_ERROR_TYPE {
        RequestOutcome::Cancelled
    } else {
        RequestOutcome::Failed
    }
}

fn error_text(error: OpenCodeError) -> String {
    match non_blank(error.message) {
        Some(message) => format!("{}: {message}", error.error_type),
        None => error.error_type,
    }
}

fn required(value: String, field: &'static str) -> Result<String, OpenCodeObservationError> {
    if value.trim().is_empty() {
        Err(OpenCodeObservationError::MissingIdentifier { field })
    } else {
        Ok(value)
    }
}

fn non_blank(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}
