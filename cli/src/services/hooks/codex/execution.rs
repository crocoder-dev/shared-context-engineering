use anyhow::{anyhow, Result};
use serde_json::{Map, Value};

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservationPayload, ExecutionObservationInsert, RequestKey, RequestOutcome, RequestUsage,
    TokenCounters, TurnKey, TurnOutcome,
};
use crate::services::observability::traits::Logger;

use super::super::{prefixed_conversation_trace_session_id, CODEX_TOOL_NAME};
use super::CodexHookEvent;

pub(super) const OBSERVATION_WRITE_FAILED_EVENT: &str = "sce.hooks.codex.observation_write_failed";

pub(super) fn turn_started(
    event: &CodexHookEvent,
    observed_at_ms: i64,
) -> Result<ExecutionObservationInsert> {
    let scope = ObservationScope::from_event(event)?;
    let turn = scope.turn_key(event)?;
    Ok(scope.observation(
        observed_at_ms,
        AgentObservationPayload::TurnStarted { turn },
    ))
}

pub(super) fn turn_ended(
    event: &CodexHookEvent,
    outcome: TurnOutcome,
    observed_at_ms: i64,
) -> Result<ExecutionObservationInsert> {
    let scope = ObservationScope::from_event(event)?;
    let turn = scope.turn_key(event)?;
    Ok(scope.observation(
        observed_at_ms,
        AgentObservationPayload::TurnEnded { turn, outcome },
    ))
}

pub(super) fn request_started(
    event: &CodexHookEvent,
    observed_at_ms: i64,
) -> Result<Vec<ExecutionObservationInsert>> {
    let scope = ObservationScope::from_event(event)?;
    let request = NativeRequest::from_event(event)?;
    let started = AgentObservationPayload::RequestStarted {
        request: request.key.clone(),
        kind: request.kind,
        model_id: event.model.clone(),
    };
    Ok(scope.request_observations(observed_at_ms, started, request.key, request.turn))
}

pub(super) fn request_ended(
    event: &CodexHookEvent,
    observed_at_ms: i64,
) -> Result<Vec<ExecutionObservationInsert>> {
    let scope = ObservationScope::from_event(event)?;
    let request = NativeRequest::from_event(event)?;
    let ended = AgentObservationPayload::RequestEnded {
        request: request.key.clone(),
        kind: request.kind,
        model_id: event.model.clone(),
        outcome: request_outcome(event.status.as_deref()),
        response_id: event.response_id.clone(),
        api_request_id: None,
        provider_request_id: None,
        started_at_ms: None,
        error: event.error.clone(),
        usage: request_usage(event.token_usage.as_ref()),
    };
    Ok(scope.request_observations(observed_at_ms, ended, request.key, request.turn))
}

pub(super) async fn record<L: Logger>(
    db: &RepositoryAgentTraceDb,
    observations: Vec<ExecutionObservationInsert>,
    logger: Option<&L>,
) {
    let session_id = observations
        .first()
        .map(|observation| observation.session_id.clone());
    if let Err(error) = db.insert_execution_observations(observations).await {
        if let Some(log) = logger {
            log.error(
                OBSERVATION_WRITE_FAILED_EVENT,
                &format!("{error:#}"),
                &[],
                session_id.as_deref(),
            );
        }
    }
}

struct ObservationScope<'a> {
    session_id: &'a str,
    agent_id: Option<&'a str>,
}

impl<'a> ObservationScope<'a> {
    fn from_event(event: &'a CodexHookEvent) -> Result<Self> {
        Ok(Self {
            session_id: required_identifier(event, event.session_id.as_deref(), "session_id")?,
            agent_id: event
                .agent_id
                .as_deref()
                .filter(|agent_id| !agent_id.trim().is_empty()),
        })
    }

    fn turn_key(&self, event: &CodexHookEvent) -> Result<TurnKey> {
        Ok(TurnKey::Codex {
            thread_id: self.agent_id.unwrap_or(self.session_id).to_string(),
            turn_id: required_identifier(event, event.turn_id.as_deref(), "turn_id")?.to_string(),
        })
    }

    fn request_observations(
        &self,
        observed_at_ms: i64,
        payload: AgentObservationPayload,
        request: RequestKey,
        turn: Option<TurnKey>,
    ) -> Vec<ExecutionObservationInsert> {
        let mut observations = vec![self.observation(observed_at_ms, payload)];
        if let Some(turn) = turn {
            observations.push(self.observation(
                observed_at_ms,
                AgentObservationPayload::RequestTurnLinked { request, turn },
            ));
        }
        observations
    }

    fn observation(
        &self,
        observed_at_ms: i64,
        payload: AgentObservationPayload,
    ) -> ExecutionObservationInsert {
        ExecutionObservationInsert {
            session_id: prefixed_conversation_trace_session_id(CODEX_TOOL_NAME, self.session_id),
            agent_id: self.agent_id.map(str::to_string),
            observed_at_ms,
            payload,
        }
    }
}

struct NativeRequest {
    key: RequestKey,
    kind: String,
    turn: Option<TurnKey>,
}

impl NativeRequest {
    fn from_event(event: &CodexHookEvent) -> Result<Self> {
        let thread_id = required_identifier(event, event.thread_id.as_deref(), "thread_id")?;
        let request_id = required_identifier(event, event.request_id.as_deref(), "request_id")?;
        let attempt_number = event.attempt_number.ok_or_else(|| {
            anyhow!(
                "Invalid Codex {} payload: field 'attempt_number' must be a non-negative integer.",
                event.hook_event_name
            )
        })?;
        let kind = required_identifier(event, event.kind.as_deref(), "kind")?;
        let turn = event
            .turn_id
            .as_deref()
            .filter(|turn_id| !turn_id.trim().is_empty())
            .map(|turn_id| TurnKey::Codex {
                thread_id: thread_id.to_string(),
                turn_id: turn_id.to_string(),
            });

        Ok(Self {
            key: RequestKey::Codex {
                thread_id: thread_id.to_string(),
                request_id: request_id.to_string(),
                attempt_number,
            },
            kind: kind.to_string(),
            turn,
        })
    }
}

fn request_outcome(status: Option<&str>) -> RequestOutcome {
    match status {
        Some("completed") => RequestOutcome::Completed,
        Some("failed") => RequestOutcome::Failed,
        Some("cancelled") => RequestOutcome::Cancelled,
        _ => RequestOutcome::Unknown,
    }
}

fn request_usage(token_usage: Option<&Value>) -> RequestUsage {
    let Some(usage) = token_usage.and_then(Value::as_object) else {
        return RequestUsage::Unreported;
    };
    RequestUsage::Final(TokenCounters {
        input_tokens: counter(usage, "input_tokens"),
        output_tokens: counter(usage, "output_tokens"),
        cache_read_tokens: counter(usage, "cached_input_tokens"),
        cache_write_tokens: counter(usage, "cache_write_input_tokens"),
        reasoning_tokens: counter(usage, "reasoning_output_tokens"),
        total_tokens: counter(usage, "total_tokens"),
    })
}

fn counter(usage: &Map<String, Value>, field: &str) -> Option<u64> {
    usage.get(field).and_then(Value::as_u64)
}

fn required_identifier<'a>(
    event: &CodexHookEvent,
    value: Option<&'a str>,
    field_name: &str,
) -> Result<&'a str> {
    match value {
        Some(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(anyhow!(
            "Invalid Codex {} payload: field '{field_name}' must be a non-empty string.",
            event.hook_event_name
        )),
    }
}

#[cfg(test)]
#[path = "execution_replay_tests.rs"]
mod replay_tests;
