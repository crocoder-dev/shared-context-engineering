use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::services::agent_trace_db::{MessageRole, PartType};

use super::claude_transforms::ConversationEvent;
use super::conversation_trace::{
    conversation_trace_validation_error, non_empty_string, required_non_empty_string_field,
};

/// Per-payload bound on uploaded tool-call text.
pub(crate) const TOOL_CALL_CAPTURE_BUDGET_BYTES: usize = 16 * 1024;
/// Per-payload bound on locally stored tool-call text.
pub(crate) const TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize)]
struct ToolCallPart {
    tool_use_id: String,
    tool_name: String,
    input: Value,
    input_truncated: bool,
    input_original_bytes: usize,
    #[serde(flatten)]
    outcome: ToolCallOutcome,
    truncated: bool,
    original_bytes: usize,
    #[serde(flatten)]
    local: ToolCallMetadata,
}

/// Local-only context of a tool call; never uploaded.
#[derive(Debug, Default, Serialize, Deserialize)]
struct ToolCallMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effort_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mcp_server: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    batch_index: Option<usize>,
}

impl ToolCallMetadata {
    fn from_payload(payload: &Map<String, Value>) -> Self {
        Self {
            agent_id: non_empty_string(payload.get("agent_id")).map(str::to_owned),
            agent_type: non_empty_string(payload.get("agent_type")).map(str::to_owned),
            duration_ms: payload.get("duration_ms").and_then(Value::as_u64),
            effort_level: non_empty_string(
                payload.get("effort").and_then(|effort| effort.get("level")),
            )
            .map(str::to_owned),
            mcp_server: payload
                .get("mcp_server")
                .filter(|server| !server.is_null())
                .cloned(),
            prompt_id: non_empty_string(payload.get("prompt_id")).map(str::to_owned),
            batch_index: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum ToolCallOutcome {
    Success {
        response: Value,
    },
    Error {
        error: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_interrupt: bool,
    },
    /// Local-only: Claude attempted the call. No completion is implied.
    Requested {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
    },
    /// Local-only: the result as the model saw it. Failed and refused calls are
    /// delivered too, so no success is implied.
    Delivered {
        response: Value,
    },
}

#[derive(Clone, Copy)]
enum ToolCallPhase {
    Requested,
    Succeeded,
    Failed,
    Delivered,
}

impl ToolCallPhase {
    fn completion(succeeded: bool) -> Self {
        if succeeded {
            Self::Succeeded
        } else {
            Self::Failed
        }
    }
}

struct Captured<T> {
    value: T,
    truncated: bool,
    original_bytes: usize,
}

/// Builds the `mcp_tool` event for a Claude MCP completion. Success and
/// failure of one tool call share the message ID `cc:mcp:<tool_use_id>`.
pub(super) fn claude_mcp_tool_event(
    payload: &Map<String, Value>,
    succeeded: bool,
    tool_name: &str,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    if !is_mcp_tool_name(tool_name) {
        bail!(conversation_trace_validation_error(&format!(
            "MCP tool_name '{tool_name}' must have the form 'mcp__<server>__<tool>'"
        )));
    }
    tool_call_event(
        payload,
        ToolCallPhase::completion(succeeded),
        tool_name,
        PartType::McpTool,
        "cc:mcp",
        generated_at_unix_ms,
    )
}

/// Builds the `tool_failure` event for a failed non-MCP Claude tool call,
/// with message ID `cc:tool:<tool_use_id>`.
pub(super) fn claude_tool_failure_event(
    payload: &Map<String, Value>,
    tool_name: &str,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    tool_call_event(
        payload,
        ToolCallPhase::Failed,
        tool_name,
        PartType::ToolFailure,
        "cc:tool",
        generated_at_unix_ms,
    )
}

/// Builds the local-only `tool_result` event for a successful non-MCP Claude
/// tool call, with message ID `cc:local:result:<tool_use_id>`.
pub(super) fn claude_tool_result_event(
    payload: &Map<String, Value>,
    tool_name: &str,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    tool_call_event(
        payload,
        ToolCallPhase::Succeeded,
        tool_name,
        PartType::ToolResult,
        "cc:local:result",
        generated_at_unix_ms,
    )
}

/// Builds the local-only `tool_call` event for an attempted Claude tool call of
/// any name, with message ID `cc:local:attempt:<tool_use_id>`.
pub(super) fn claude_tool_attempt_event(
    payload: &Map<String, Value>,
    tool_name: &str,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    tool_call_event(
        payload,
        ToolCallPhase::Requested,
        tool_name,
        PartType::ToolCall,
        "cc:local:attempt",
        generated_at_unix_ms,
    )
}

/// The `PostToolBatch` items that carry the `tool_use_id` and `tool_name` a
/// part needs, with their positions in the batch.
fn identified_batch_items(
    tool_calls: &[Value],
) -> impl Iterator<Item = (usize, &Map<String, Value>, &str)> {
    tool_calls.iter().enumerate().filter_map(|(index, item)| {
        let item = item.as_object()?;
        non_empty_string(item.get("tool_use_id"))?;
        Some((index, item, non_empty_string(item.get("tool_name"))?))
    })
}

/// How many `PostToolBatch` items yield no event for lack of identity.
pub(super) fn unidentified_batch_item_count(payload: &Map<String, Value>) -> usize {
    payload
        .get("tool_calls")
        .and_then(Value::as_array)
        .map_or(0, |tool_calls| {
            tool_calls.len() - identified_batch_items(tool_calls).count()
        })
}

/// Builds one local-only `tool_result` event per identified `PostToolBatch`
/// item, in batch order, with message ID `cc:local:batch:<tool_use_id>`.
pub(super) fn claude_tool_batch_events(
    payload: &Map<String, Value>,
    generated_at_unix_ms: i64,
) -> Result<Vec<ConversationEvent>> {
    let Some(tool_calls) = payload.get("tool_calls").and_then(Value::as_array) else {
        bail!(conversation_trace_validation_error(
            "field 'tool_calls' must be an array"
        ));
    };
    identified_batch_items(tool_calls)
        .map(|(index, item, tool_name)| {
            let metadata = ToolCallMetadata {
                batch_index: Some(index),
                ..ToolCallMetadata::from_payload(payload)
            };
            build_tool_call_event(
                payload,
                item,
                metadata,
                ToolCallPhase::Delivered,
                tool_name,
                PartType::ToolResult,
                "cc:local:batch",
                generated_at_unix_ms,
            )
        })
        .collect()
}

fn tool_call_event(
    payload: &Map<String, Value>,
    phase: ToolCallPhase,
    tool_name: &str,
    part_type: PartType,
    message_id_namespace: &str,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    build_tool_call_event(
        payload,
        payload,
        ToolCallMetadata::from_payload(payload),
        phase,
        tool_name,
        part_type,
        message_id_namespace,
        generated_at_unix_ms,
    )
}

/// `call` holds the tool call's own fields; it is the payload itself except for
/// a `PostToolBatch` item.
#[allow(clippy::too_many_arguments)]
fn build_tool_call_event(
    payload: &Map<String, Value>,
    call: &Map<String, Value>,
    metadata: ToolCallMetadata,
    phase: ToolCallPhase,
    tool_name: &str,
    part_type: PartType,
    message_id_namespace: &str,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    let session_id = required_non_empty_string_field(
        payload,
        "session_id",
        conversation_trace_validation_error,
    )?;
    let tool_use_id =
        required_non_empty_string_field(call, "tool_use_id", conversation_trace_validation_error)?;

    let limit = TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES;
    let input = capture_value(call.get("tool_input").cloned().unwrap_or_default(), limit);
    let (outcome, truncated, original_bytes) = match phase {
        ToolCallPhase::Requested => {
            let outcome = ToolCallOutcome::Requested {
                permission_mode: non_empty_string(payload.get("permission_mode"))
                    .map(str::to_owned),
            };
            (outcome, false, 0)
        }
        ToolCallPhase::Succeeded | ToolCallPhase::Delivered => {
            let response = capture_value(
                call.get("tool_response").cloned().unwrap_or_default(),
                limit,
            );
            let outcome = if matches!(phase, ToolCallPhase::Delivered) {
                ToolCallOutcome::Delivered {
                    response: response.value,
                }
            } else {
                ToolCallOutcome::Success {
                    response: response.value,
                }
            };
            (outcome, response.truncated, response.original_bytes)
        }
        ToolCallPhase::Failed => {
            let error = call
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let error = capture_text(error, limit);
            let outcome = ToolCallOutcome::Error {
                error: error.value,
                is_interrupt: call.get("is_interrupt").and_then(Value::as_bool) == Some(true),
            };
            (outcome, error.truncated, error.original_bytes)
        }
    };

    let capture_truncated = input.truncated || truncated;
    let message_id = format!("{message_id_namespace}:{tool_use_id}");
    let text = serde_json::to_string(&ToolCallPart {
        tool_use_id,
        tool_name: tool_name.to_owned(),
        input: input.value,
        input_truncated: input.truncated,
        input_original_bytes: input.original_bytes,
        outcome,
        truncated,
        original_bytes,
        local: metadata,
    })
    .with_context(|| format!("Failed to serialize {part_type} part."))?;

    let event = ConversationEvent::new(
        &session_id,
        message_id,
        MessageRole::Assistant,
        part_type,
        text,
        generated_at_unix_ms,
    );
    Ok(if capture_truncated {
        event.with_truncated_capture()
    } else {
        event
    })
}

/// Re-serializes stored `mcp_tool` or `tool_failure` text for upload, with each
/// payload bounded to [`TOOL_CALL_CAPTURE_BUDGET_BYTES`] and local-only fields
/// dropped. Returns `None` when
/// the text is not exactly a [`ToolCallPart`].
pub(crate) fn remote_tool_call_part_text(stored: &str) -> Option<String> {
    let stored: Value = serde_json::from_str(stored).ok()?;
    let mut part = ToolCallPart::deserialize(&stored).ok()?;
    if serde_json::to_value(&part).ok()? != stored {
        return None;
    }

    let budget = TOOL_CALL_CAPTURE_BUDGET_BYTES;
    part.local = ToolCallMetadata::default();
    let input = capture_value(part.input, budget);
    part.input = input.value;
    part.input_truncated |= input.truncated;
    match &mut part.outcome {
        ToolCallOutcome::Success { response } => {
            let captured = capture_value(std::mem::take(response), budget);
            *response = captured.value;
            part.truncated |= captured.truncated;
        }
        ToolCallOutcome::Error { error, .. } => {
            let captured = capture_text(error, budget);
            *error = captured.value;
            part.truncated |= captured.truncated;
        }
        ToolCallOutcome::Requested { .. } | ToolCallOutcome::Delivered { .. } => return None,
    }
    serde_json::to_string(&part).ok()
}

fn is_mcp_tool_name(tool_name: &str) -> bool {
    tool_name
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"))
        .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty())
}

fn capture_value(value: Value, limit: usize) -> Captured<Value> {
    if let Value::String(text) = value {
        let captured = capture_text(&text, limit);
        return Captured {
            value: Value::String(captured.value),
            truncated: captured.truncated,
            original_bytes: captured.original_bytes,
        };
    }
    let serialized = value.to_string();
    let original_bytes = serialized.len();
    if original_bytes <= limit {
        return Captured {
            value,
            truncated: false,
            original_bytes,
        };
    }
    Captured {
        value: Value::String(json_string_prefix(&serialized, limit).to_owned()),
        truncated: true,
        original_bytes,
    }
}

fn capture_text(text: &str, limit: usize) -> Captured<String> {
    let prefix = json_string_prefix(text, limit);
    Captured {
        value: prefix.to_owned(),
        truncated: prefix.len() < text.len(),
        original_bytes: 2 + text.chars().map(json_escaped_len).sum::<usize>(),
    }
}

fn json_string_prefix(text: &str, limit: usize) -> &str {
    let mut encoded = 2;
    for (index, character) in text.char_indices() {
        encoded += json_escaped_len(character);
        if encoded > limit {
            return &text[..index];
        }
    }
    text
}

fn json_escaped_len(character: char) -> usize {
    match character {
        '"' | '\\' | '\u{08}' | '\u{0C}' | '\n' | '\r' | '\t' => 2,
        '\u{00}'..='\u{1F}' => 6,
        _ => character.len_utf8(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{
        capture_text, capture_value, claude_mcp_tool_event, remote_tool_call_part_text,
        TOOL_CALL_CAPTURE_BUDGET_BYTES, TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES,
    };

    const BUDGET: usize = TOOL_CALL_CAPTURE_BUDGET_BYTES;
    const LIMIT: usize = TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES;

    #[test]
    fn capture_keeps_payloads_within_budget_and_cuts_larger_ones_at_char_boundaries() {
        let at_budget = Value::String("a".repeat(BUDGET - 2));
        let captured = capture_value(at_budget.clone(), BUDGET);
        assert_eq!(
            (captured.value, captured.truncated, captured.original_bytes),
            (at_budget, false, BUDGET)
        );

        for text in [
            format!("{}é", "a".repeat(BUDGET - 3)),
            "€".repeat(BUDGET),
            "\"".repeat(BUDGET),
            "\u{01}".repeat(BUDGET),
        ] {
            let captured = capture_text(&text, BUDGET);
            assert!(captured.truncated);
            assert_eq!(
                captured.original_bytes,
                Value::from(text.as_str()).to_string().len()
            );
            assert!(text.starts_with(&captured.value));
            assert!(Value::from(captured.value).to_string().len() <= BUDGET);
        }

        let object = json!({"blob": "\"€\n".repeat(BUDGET)});
        let captured = capture_value(object.clone(), BUDGET);
        assert!(captured.truncated);
        assert_eq!(captured.original_bytes, object.to_string().len());
        assert!(object
            .to_string()
            .starts_with(captured.value.as_str().unwrap()));
        assert!(captured.value.to_string().len() <= BUDGET);
    }

    fn mcp_part(payload: &Value) -> (String, bool) {
        let event = claude_mcp_tool_event(
            payload.as_object().unwrap(),
            true,
            "mcp__dash0__getSpans",
            1,
        )
        .unwrap();
        let truncated = event.capture_truncated();
        (event.into_inserts().1.text, truncated)
    }

    #[test]
    fn local_capture_keeps_payloads_up_to_the_limit_and_replaces_larger_ones() {
        let at_limit = "a".repeat(LIMIT - 2);
        let over_limit = "b".repeat(LIMIT - 1);
        for (input, response, replaced) in [
            (&at_limit, &at_limit, [false, false]),
            (&over_limit, &at_limit, [true, false]),
            (&at_limit, &over_limit, [false, true]),
        ] {
            let (text, truncated) = mcp_part(&json!({
                "session_id": "s",
                "tool_use_id": "toolu_1",
                "tool_input": input,
                "tool_response": response,
            }));
            let text: Value = serde_json::from_str(&text).unwrap();

            assert_eq!(truncated, replaced.contains(&true));
            assert_eq!(text["input_truncated"], replaced[0]);
            assert_eq!(text["truncated"], replaced[1]);
            assert_eq!(text["input_original_bytes"], input.len() + 2);
            assert_eq!(text["original_bytes"], response.len() + 2);
            for (stored, source) in [(&text["input"], input), (&text["response"], response)] {
                assert_eq!(stored.as_str().unwrap().len(), source.len().min(LIMIT - 2));
            }
        }
    }

    #[test]
    fn local_text_keeps_nested_payloads_and_metadata_that_upload_drops_or_bounds() {
        let input = json!({"nested": {"blob": "x".repeat(2 * BUDGET), "n": [1, 2.5, null]}});
        let response = json!([{"type": "text", "text": "done"}]);
        let (stored, truncated) = mcp_part(&json!({
            "session_id": "s",
            "tool_use_id": "toolu_1",
            "tool_input": input,
            "tool_response": response,
            "agent_id": "a1",
            "agent_type": "general-purpose",
            "duration_ms": 8,
            "effort": {"level": "medium"},
            "mcp_server": {"name": "dash0"},
            "prompt_id": "p1",
        }));

        assert!(!truncated);
        assert_eq!(
            serde_json::from_str::<Value>(&stored).unwrap(),
            json!({
                "tool_use_id": "toolu_1",
                "tool_name": "mcp__dash0__getSpans",
                "input": input,
                "input_truncated": false,
                "input_original_bytes": input.to_string().len(),
                "status": "success",
                "response": response,
                "truncated": false,
                "original_bytes": response.to_string().len(),
                "agent_id": "a1",
                "agent_type": "general-purpose",
                "duration_ms": 8,
                "effort_level": "medium",
                "mcp_server": {"name": "dash0"},
                "prompt_id": "p1",
            })
        );

        let remote: Value =
            serde_json::from_str(&remote_tool_call_part_text(&stored).unwrap()).unwrap();
        assert_eq!(
            remote,
            json!({
                "tool_use_id": "toolu_1",
                "tool_name": "mcp__dash0__getSpans",
                "input": &input.to_string()[..remote["input"].as_str().unwrap().len()],
                "input_truncated": true,
                "input_original_bytes": input.to_string().len(),
                "status": "success",
                "response": response,
                "truncated": false,
                "original_bytes": response.to_string().len(),
            })
        );
        let bounded = remote["input"].to_string().len();
        assert!((BUDGET - 1..=BUDGET).contains(&bounded), "{bounded}");
    }
}
