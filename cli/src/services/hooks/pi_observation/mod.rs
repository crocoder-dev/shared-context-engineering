use std::path::Path;

use anyhow::Result;
use serde::Deserialize;

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservation, AgentObservationPayload, ConsumptionKey, ExecutionObservationInsert,
    RequestKey, RequestOutcome, RequestUsage, TokenCounters, TurnKey, TurnOutcome,
};
use crate::services::observability::traits::Logger;

use super::{
    current_unix_time_ms, open_agent_trace_db_for_hook_runtime,
    prefixed_conversation_trace_session_id, read_hook_stdin, PI_TOOL_NAME,
};

#[cfg(test)]
mod tests;

const ERROR_EVENT: &str = "sce.hooks.pi_observation.error";
const DB_OPEN_FAILED_EVENT: &str = "sce.hooks.pi_observation.agent_trace_db_open_failed";
const EXECUTION_OBSERVATION_WRITE_FAILED_EVENT: &str =
    "sce.hooks.pi_observation.execution_observation_write_failed";
const LIFECYCLE_OBSERVATION_WRITE_FAILED_EVENT: &str =
    "sce.hooks.pi_observation.lifecycle_observation_write_failed";

const REQUEST_KIND: &str = "assistant_message";
const COMPACTION_KIND: &str = "compaction";

/// One delivery from the Pi extension: native Pi facts of one session, already grouped
/// into executions by the extension.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PiObservationBatch {
    session_id: String,
    facts: Vec<PiFact>,
}

#[derive(Debug, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
enum PiFact {
    ExecutionStarted {
        turn_entry_id: String,
    },
    Input {
        turn_entry_id: String,
        entry_id: String,
        #[serde(default)]
        streaming_behavior: Option<String>,
    },
    TurnEnd {
        #[serde(default)]
        turn_entry_id: Option<String>,
        message_entry_id: String,
        message: PiAssistantMessage,
    },
    AgentSettled {
        turn_entry_id: String,
        aborted: bool,
    },
    SessionCompact {
        #[serde(default)]
        reason: Option<String>,
        compaction_entry: PiCompactionEntry,
    },
    SessionStart {
        #[serde(default)]
        reason: Option<String>,
    },
    SessionShutdown {
        #[serde(default)]
        reason: Option<String>,
    },
    ModelSelect {
        model: PiModel,
        #[serde(default)]
        previous_model: Option<PiModel>,
        #[serde(default)]
        source: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PiAssistantMessage {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    response_id: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    timestamp: Option<i64>,
    #[serde(default)]
    usage: Option<PiUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PiUsage {
    #[serde(default)]
    input: Option<u64>,
    #[serde(default)]
    output: Option<u64>,
    #[serde(default)]
    cache_read: Option<u64>,
    #[serde(default)]
    cache_write: Option<u64>,
    #[serde(default)]
    reasoning: Option<u64>,
    #[serde(default)]
    total_tokens: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct PiCompactionEntry {
    id: String,
    #[serde(default)]
    usage: Option<PiUsage>,
}

#[derive(Debug, Deserialize)]
struct PiModel {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(Debug)]
pub(crate) enum PiObservationError {
    InvalidPayload(serde_json::Error),
    MissingIdentifier { field: &'static str },
    InvalidObservationTime(i64),
}

impl std::fmt::Display for PiObservationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPayload(error) => {
                write!(f, "Invalid Pi observation payload from STDIN: {error}")
            }
            Self::MissingIdentifier { field } => write!(
                f,
                "Invalid Pi observation payload: field '{field}' must be a non-empty string."
            ),
            Self::InvalidObservationTime(value) => write!(
                f,
                "Invalid Pi observation time: expected a non-negative millisecond value, got {value}."
            ),
        }
    }
}

impl std::error::Error for PiObservationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidPayload(error) => Some(error),
            Self::MissingIdentifier { .. } | Self::InvalidObservationTime(_) => None,
        }
    }
}

#[derive(Debug, Default)]
struct MappedBatch {
    execution: Vec<ExecutionObservationInsert>,
    lifecycle: Vec<AgentObservation>,
}

pub(super) async fn run_pi_observation_subcommand<L: Logger>(
    repository_root: &Path,
    logger: Option<&L>,
) -> String {
    let stdin_payload = match read_hook_stdin() {
        Ok(payload) => payload,
        Err(error) => {
            log_error(logger, ERROR_EVENT, &format!("{error:#}"), None);
            return String::new();
        }
    };
    run_pi_observation_from_payload_with(
        repository_root,
        &stdin_payload,
        logger,
        current_unix_time_ms,
        open_agent_trace_db_for_hook_runtime,
    )
    .await
}

async fn run_pi_observation_from_payload_with<L: Logger, F, O>(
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
    let observed_at_ms = match observed_at_ms() {
        Ok(observed_at_ms) if observed_at_ms >= 0 => observed_at_ms,
        Ok(observed_at_ms) => {
            let error = PiObservationError::InvalidObservationTime(observed_at_ms);
            log_error(logger, ERROR_EVENT, &error.to_string(), None);
            return String::new();
        }
        Err(error) => {
            log_error(logger, ERROR_EVENT, &format!("{error:#}"), None);
            return String::new();
        }
    };
    let (session_id, batch) = match parse_batch(stdin_payload, observed_at_ms) {
        Ok(parsed) => parsed,
        Err(error) => {
            log_error(logger, ERROR_EVENT, &error.to_string(), None);
            return String::new();
        }
    };
    if batch.execution.is_empty() && batch.lifecycle.is_empty() {
        return String::new();
    }

    let db = match open_db(
        repository_root,
        "Failed to open Agent Trace DB for Pi observation persistence.",
    )
    .await
    {
        Ok(db) => db,
        Err(error) => {
            log_error(
                logger,
                DB_OPEN_FAILED_EVENT,
                &format!("{error:#}"),
                Some(&session_id),
            );
            return String::new();
        }
    };

    if !batch.execution.is_empty() {
        if let Err(error) = db.insert_execution_observations(batch.execution).await {
            log_error(
                logger,
                EXECUTION_OBSERVATION_WRITE_FAILED_EVENT,
                &format!("{error:#}"),
                Some(&session_id),
            );
        }
    }
    for observation in batch.lifecycle {
        if let Err(error) = db.insert_agent_observation(observation).await {
            log_error(
                logger,
                LIFECYCLE_OBSERVATION_WRITE_FAILED_EVENT,
                &format!("{error:#}"),
                Some(&session_id),
            );
        }
    }
    String::new()
}

/// Parses and maps the whole batch before any write, so a malformed fact anywhere in
/// the batch rejects every fact in it.
fn parse_batch(
    stdin_payload: &str,
    observed_at_ms: i64,
) -> Result<(String, MappedBatch), PiObservationError> {
    let batch = serde_json::from_str::<PiObservationBatch>(stdin_payload)
        .map_err(PiObservationError::InvalidPayload)?;
    let raw_session_id = required(&batch.session_id, "sessionId")?.to_string();
    let session = PiSession {
        session_id: prefixed_conversation_trace_session_id(PI_TOOL_NAME, &raw_session_id),
        raw_session_id,
        observed_at_ms,
    };

    let mut mapped = MappedBatch::default();
    for fact in batch.facts {
        session.map_fact(fact, &mut mapped)?;
    }
    Ok((session.session_id, mapped))
}

struct PiSession {
    raw_session_id: String,
    session_id: String,
    observed_at_ms: i64,
}

impl PiSession {
    fn map_fact(&self, fact: PiFact, mapped: &mut MappedBatch) -> Result<(), PiObservationError> {
        match fact {
            PiFact::ExecutionStarted { turn_entry_id } => {
                let turn = self.turn(&turn_entry_id)?;
                mapped
                    .execution
                    .push(self.execution(AgentObservationPayload::TurnStarted { turn }));
            }
            PiFact::Input {
                turn_entry_id,
                entry_id,
                streaming_behavior,
            } => {
                let payload = AgentObservationPayload::InputObserved {
                    turn: self.turn(&turn_entry_id)?,
                    entry_id: required(&entry_id, "entryId")?.to_string(),
                    delivery: non_blank(streaming_behavior),
                };
                mapped.execution.push(self.execution(payload));
            }
            PiFact::TurnEnd {
                turn_entry_id,
                message_entry_id,
                message,
            } => {
                let (session_id, entry_id) = self.entry_key(&message_entry_id, "messageEntryId")?;
                let request = RequestKey::Pi {
                    session_id,
                    entry_id,
                };
                let turn = turn_entry_id
                    .map(|turn_entry_id| self.turn(&turn_entry_id))
                    .transpose()?;
                mapped
                    .execution
                    .push(self.execution(request_ended(request.clone(), message)));
                if let Some(turn) = turn {
                    mapped.execution.push(
                        self.execution(AgentObservationPayload::RequestTurnLinked {
                            request,
                            turn,
                        }),
                    );
                }
            }
            PiFact::AgentSettled {
                turn_entry_id,
                aborted,
            } => {
                let payload = AgentObservationPayload::TurnEnded {
                    turn: self.turn(&turn_entry_id)?,
                    outcome: if aborted {
                        TurnOutcome::Interrupted
                    } else {
                        TurnOutcome::Completed
                    },
                };
                mapped.execution.push(self.execution(payload));
            }
            PiFact::SessionCompact {
                reason,
                compaction_entry,
            } => self.map_compaction(non_blank(reason), compaction_entry, mapped)?,
            PiFact::SessionStart { reason } => {
                mapped
                    .lifecycle
                    .push(self.lifecycle(AgentObservationPayload::SessionStarted {
                        source: non_blank(reason),
                        model_id: None,
                    }));
            }
            PiFact::SessionShutdown { reason } => {
                mapped
                    .lifecycle
                    .push(self.lifecycle(AgentObservationPayload::SessionEnded {
                        reason: non_blank(reason),
                    }));
            }
            PiFact::ModelSelect {
                model,
                previous_model,
                source,
            } => {
                mapped
                    .lifecycle
                    .push(self.lifecycle(AgentObservationPayload::ModelChanged {
                        from_model:
                            previous_model.and_then(|model| model_id(model.provider, model.id)),
                        to_model: model_id(model.provider, model.id),
                        source: non_blank(source),
                    }));
            }
        }
        Ok(())
    }

    fn map_compaction(
        &self,
        trigger: Option<String>,
        entry: PiCompactionEntry,
        mapped: &mut MappedBatch,
    ) -> Result<(), PiObservationError> {
        let (session_id, entry_id) = self.entry_key(&entry.id, "compactionEntry.id")?;
        if let Some(usage) = entry.usage {
            mapped.execution.push(self.execution(
                AgentObservationPayload::SessionConsumptionObserved {
                    consumption: ConsumptionKey::Pi {
                        session_id,
                        entry_id,
                    },
                    kind: COMPACTION_KIND.to_string(),
                    model_id: None,
                    trigger: trigger.clone(),
                    input_id: None,
                    outcome: None,
                    usage: RequestUsage::Final(token_counters(&usage)),
                },
            ));
        }
        mapped
            .lifecycle
            .push(self.lifecycle(AgentObservationPayload::CompactionEnded {
                trigger,
                turn: None,
            }));
        Ok(())
    }

    fn entry_key(
        &self,
        entry_id: &str,
        field: &'static str,
    ) -> Result<(String, String), PiObservationError> {
        Ok((
            self.raw_session_id.clone(),
            required(entry_id, field)?.to_string(),
        ))
    }

    fn turn(&self, entry_id: &str) -> Result<TurnKey, PiObservationError> {
        let (session_id, entry_id) = self.entry_key(entry_id, "turnEntryId")?;
        Ok(TurnKey::Pi {
            session_id,
            entry_id,
        })
    }

    fn execution(&self, payload: AgentObservationPayload) -> ExecutionObservationInsert {
        ExecutionObservationInsert {
            session_id: self.session_id.clone(),
            agent_id: None,
            observed_at_ms: self.observed_at_ms,
            payload,
        }
    }

    fn lifecycle(&self, payload: AgentObservationPayload) -> AgentObservation {
        AgentObservation {
            session_id: self.session_id.clone(),
            agent_id: None,
            harness: PI_TOOL_NAME,
            observed_at_ms: self.observed_at_ms,
            payload,
        }
    }
}

fn request_ended(request: RequestKey, message: PiAssistantMessage) -> AgentObservationPayload {
    let stop_reason = message.stop_reason.as_deref();
    let completed = matches!(stop_reason, Some("stop" | "length" | "toolUse"));
    let outcome = match stop_reason {
        _ if completed => RequestOutcome::Completed,
        Some("aborted") => RequestOutcome::Cancelled,
        Some("error") => RequestOutcome::Failed,
        _ => RequestOutcome::Unknown,
    };
    let usage = match (message.usage, completed) {
        (None, _) => RequestUsage::Unreported,
        (Some(usage), true) => RequestUsage::Final(token_counters(&usage)),
        (Some(usage), false) => RequestUsage::Provisional(token_counters(&usage)),
    };
    AgentObservationPayload::RequestEnded {
        request,
        kind: REQUEST_KIND.to_string(),
        model_id: model_id(message.provider, message.model),
        outcome,
        response_id: non_blank(message.response_id),
        api_request_id: None,
        provider_request_id: None,
        started_at_ms: message.timestamp,
        error: None,
        usage,
    }
}

fn token_counters(usage: &PiUsage) -> TokenCounters {
    TokenCounters {
        input_tokens: usage.input,
        output_tokens: usage.output,
        cache_read_tokens: usage.cache_read,
        cache_write_tokens: usage.cache_write,
        reasoning_tokens: usage.reasoning,
        total_tokens: usage.total_tokens,
    }
}

fn model_id(provider: Option<String>, model: Option<String>) -> Option<String> {
    Some(format!("{}/{}", non_blank(provider)?, non_blank(model)?))
}

fn required<'a>(value: &'a str, field: &'static str) -> Result<&'a str, PiObservationError> {
    if value.trim().is_empty() {
        Err(PiObservationError::MissingIdentifier { field })
    } else {
        Ok(value)
    }
}

fn non_blank(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

fn log_error<L: Logger>(
    logger: Option<&L>,
    event_id: &str,
    message: &str,
    session_id: Option<&str>,
) {
    if let Some(log) = logger {
        log.error(event_id, message, &[], session_id);
    }
}
