use std::collections::HashMap;

use serde_json::Value;

use crate::services::agent_trace_db::{
    AgentObservationPayload, ClaudeModelUsageCounters, ClaudeRequestSource,
    ExecutionObservationInsert, RequestKey, RequestOutcome, RequestUsage, TokenCounters, TurnKey,
    TurnOutcome,
};
use crate::services::hooks::claude_transcript::model_call::{
    ClaudeModelCallFact, ClaudeModelCallSource,
};
use crate::services::hooks::claude_transcript::request_attribution::{
    ClaudeTranscriptRequest, ClaudeTurnAttribution,
};
use crate::services::hooks::claude_transcript::{ClaudeTranscriptUsage, ClaudeUsageRecordOrigin};

const API_MESSAGE_KIND: &str = "assistant_message";
const MODEL_CALL_KIND: &str = "model_call";
const COMPACT_SOURCE: &str = "compact";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TurnEvent {
    Started,
    Ended(TurnOutcome),
}

pub(super) fn turn_observation(
    parsed: &Value,
    turn_event: TurnEvent,
    hook_session_id: &str,
    observed_at_ms: i64,
) -> Option<ExecutionObservationInsert> {
    let prompt_id = parsed
        .get("prompt_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|prompt_id| !prompt_id.is_empty())?;
    let turn = TurnKey::Claude {
        prompt_id: prompt_id.to_string(),
    };
    let payload = match turn_event {
        TurnEvent::Started => AgentObservationPayload::TurnStarted { turn },
        TurnEvent::Ended(outcome) => AgentObservationPayload::TurnEnded { turn, outcome },
    };
    Some(ExecutionObservationInsert {
        session_id: hook_session_id.to_string(),
        agent_id: None,
        observed_at_ms,
        payload,
    })
}

pub(super) fn api_message_observations(
    usage: &ClaudeTranscriptUsage,
    hook_session_id: &str,
    observed_at_ms: i64,
) -> Vec<ExecutionObservationInsert> {
    let requests: HashMap<&str, &ClaudeTranscriptRequest> = usage
        .requests
        .iter()
        .map(|request| (request.message_id.as_str(), request))
        .collect();
    let observation = |agent_id: Option<String>, payload| ExecutionObservationInsert {
        session_id: hook_session_id.to_string(),
        agent_id,
        observed_at_ms,
        payload,
    };

    let ended = usage
        .snapshots
        .iter()
        .filter(|entry| entry.origin == ClaudeUsageRecordOrigin::Native)
        .map(|entry| {
            let snapshot = &entry.snapshot;
            let request = requests.get(snapshot.message_id.as_str());
            let completed = snapshot.stop_reason.is_some();
            observation(
                entry.agent_id.clone(),
                AgentObservationPayload::RequestEnded {
                    request: api_message_key(&snapshot.message_id),
                    kind: API_MESSAGE_KIND.to_string(),
                    model_id: snapshot.model_id.clone(),
                    outcome: if completed {
                        RequestOutcome::Completed
                    } else {
                        RequestOutcome::Unknown
                    },
                    response_id: None,
                    api_request_id: request.and_then(|request| request.api_request_id.clone()),
                    provider_request_id: request
                        .and_then(|request| request.provider_request_id.clone()),
                    started_at_ms: request.and_then(|request| request.started_at_ms),
                    error: None,
                    usage: request_usage(&snapshot.counters, completed),
                },
            )
        });

    let linked = usage
        .requests
        .iter()
        .filter(|request| request.origin == ClaudeUsageRecordOrigin::Native)
        .flat_map(|request| {
            let prompt_ids = match &request.attribution {
                ClaudeTurnAttribution::Attributed(prompt_ids) => prompt_ids.iter().collect(),
                ClaudeTurnAttribution::Unattributed(_) => Vec::new(),
            };
            prompt_ids.into_iter().map(|prompt_id| {
                observation(
                    request.agent_id.clone(),
                    AgentObservationPayload::RequestTurnLinked {
                        request: api_message_key(&request.message_id),
                        turn: TurnKey::Claude {
                            prompt_id: prompt_id.clone(),
                        },
                    },
                )
            })
        });

    ended.chain(linked).collect()
}

pub(super) fn model_call_observations(
    facts: Vec<ClaudeModelCallFact>,
    hook_session_id: &str,
    observed_at_ms: i64,
) -> Vec<ExecutionObservationInsert> {
    facts
        .into_iter()
        .filter_map(|fact| {
            let native_id = fact.request_id?;
            let aborted = fact.is_aborted == Some(true);
            let completed = !aborted && fact.stop_reason.is_some();
            let outcome = match (aborted, completed) {
                (true, _) => RequestOutcome::Cancelled,
                (false, true) => RequestOutcome::Completed,
                (false, false) => RequestOutcome::Unknown,
            };
            let kind = match fact.source {
                Some(ClaudeModelCallSource::Compact) => COMPACT_SOURCE.to_string(),
                Some(ClaudeModelCallSource::Other(source)) => source,
                None => MODEL_CALL_KIND.to_string(),
            };
            Some(ExecutionObservationInsert {
                session_id: hook_session_id.to_string(),
                agent_id: None,
                observed_at_ms,
                payload: AgentObservationPayload::RequestEnded {
                    request: RequestKey::Claude {
                        source: ClaudeRequestSource::ModelCall,
                        native_id,
                    },
                    kind,
                    model_id: fact.model_id,
                    outcome,
                    response_id: None,
                    api_request_id: None,
                    provider_request_id: None,
                    started_at_ms: None,
                    error: None,
                    usage: request_usage(&fact.counters, completed),
                },
            })
        })
        .collect()
}

fn api_message_key(message_id: &str) -> RequestKey {
    RequestKey::Claude {
        source: ClaudeRequestSource::ApiMessage,
        native_id: message_id.to_string(),
    }
}

fn request_usage(counters: &ClaudeModelUsageCounters, is_final: bool) -> RequestUsage {
    let counters = TokenCounters {
        input_tokens: counters.input_tokens,
        output_tokens: counters.output_tokens,
        cache_read_tokens: counters.cache_read_input_tokens,
        cache_write_tokens: counters.cache_creation_input_tokens,
        reasoning_tokens: None,
        total_tokens: None,
    };
    if is_final {
        RequestUsage::Final(counters)
    } else {
        RequestUsage::Provisional(counters)
    }
}
