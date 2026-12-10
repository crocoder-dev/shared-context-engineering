use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::services::agent_trace_db::{MessageRole, PartType};

use super::claude_transforms::ConversationEvent;
use super::conversation_trace::{
    conversation_trace_validation_error, required_non_empty_string_field,
};

pub(crate) const TOOL_CALL_CAPTURE_BUDGET_BYTES: usize = 16 * 1024;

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
        succeeded,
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
        false,
        tool_name,
        PartType::ToolFailure,
        "cc:tool",
        generated_at_unix_ms,
    )
}

fn tool_call_event(
    payload: &Map<String, Value>,
    succeeded: bool,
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
    let tool_use_id = required_non_empty_string_field(
        payload,
        "tool_use_id",
        conversation_trace_validation_error,
    )?;

    let input = capture_value(payload.get("tool_input").cloned().unwrap_or_default());
    let (outcome, truncated, original_bytes) = if succeeded {
        let response = capture_value(payload.get("tool_response").cloned().unwrap_or_default());
        let outcome = ToolCallOutcome::Success {
            response: response.value,
        };
        (outcome, response.truncated, response.original_bytes)
    } else {
        let error = payload
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let error = capture_text(error);
        let outcome = ToolCallOutcome::Error {
            error: error.value,
            is_interrupt: payload.get("is_interrupt").and_then(Value::as_bool) == Some(true),
        };
        (outcome, error.truncated, error.original_bytes)
    };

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
    })
    .with_context(|| format!("Failed to serialize {part_type} part."))?;

    Ok(ConversationEvent::new(
        &session_id,
        message_id,
        MessageRole::Assistant,
        part_type,
        text,
        generated_at_unix_ms,
    ))
}

/// Re-serializes stored `mcp_tool` or `tool_failure` text for upload, with each
/// payload bounded to [`TOOL_CALL_CAPTURE_BUDGET_BYTES`]. Returns `None` when
/// the text is not exactly a [`ToolCallPart`].
pub(crate) fn remote_tool_call_part_text(stored: &str) -> Option<String> {
    let stored: Value = serde_json::from_str(stored).ok()?;
    let mut part = ToolCallPart::deserialize(&stored).ok()?;
    if serde_json::to_value(&part).ok()? != stored {
        return None;
    }

    let input = capture_value(part.input);
    part.input = input.value;
    part.input_truncated |= input.truncated;
    match &mut part.outcome {
        ToolCallOutcome::Success { response } => {
            let captured = capture_value(std::mem::take(response));
            *response = captured.value;
            part.truncated |= captured.truncated;
        }
        ToolCallOutcome::Error { error, .. } => {
            let captured = capture_text(error);
            *error = captured.value;
            part.truncated |= captured.truncated;
        }
    }
    serde_json::to_string(&part).ok()
}

fn is_mcp_tool_name(tool_name: &str) -> bool {
    tool_name
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"))
        .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty())
}

fn capture_value(value: Value) -> Captured<Value> {
    if let Value::String(text) = value {
        let captured = capture_text(&text);
        return Captured {
            value: Value::String(captured.value),
            truncated: captured.truncated,
            original_bytes: captured.original_bytes,
        };
    }
    let serialized = value.to_string();
    let original_bytes = serialized.len();
    if original_bytes <= TOOL_CALL_CAPTURE_BUDGET_BYTES {
        return Captured {
            value,
            truncated: false,
            original_bytes,
        };
    }
    Captured {
        value: Value::String(json_string_prefix(&serialized).to_owned()),
        truncated: true,
        original_bytes,
    }
}

fn capture_text(text: &str) -> Captured<String> {
    let prefix = json_string_prefix(text);
    Captured {
        value: prefix.to_owned(),
        truncated: prefix.len() < text.len(),
        original_bytes: 2 + text.chars().map(json_escaped_len).sum::<usize>(),
    }
}

fn json_string_prefix(text: &str) -> &str {
    let mut encoded = 2;
    for (index, character) in text.char_indices() {
        encoded += json_escaped_len(character);
        if encoded > TOOL_CALL_CAPTURE_BUDGET_BYTES {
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
        capture_text, capture_value, claude_mcp_tool_event, TOOL_CALL_CAPTURE_BUDGET_BYTES,
    };

    const BUDGET: usize = TOOL_CALL_CAPTURE_BUDGET_BYTES;

    #[test]
    fn capture_keeps_payloads_within_budget_and_cuts_larger_ones_at_char_boundaries() {
        let at_budget = Value::String("a".repeat(BUDGET - 2));
        let captured = capture_value(at_budget.clone());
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
            let captured = capture_text(&text);
            assert!(captured.truncated);
            assert_eq!(
                captured.original_bytes,
                Value::from(text.as_str()).to_string().len()
            );
            assert!(text.starts_with(&captured.value));
            assert!(Value::from(captured.value).to_string().len() <= BUDGET);
        }

        let object = json!({"blob": "\"€\n".repeat(BUDGET)});
        let captured = capture_value(object.clone());
        assert!(captured.truncated);
        assert_eq!(captured.original_bytes, object.to_string().len());
        assert!(object
            .to_string()
            .starts_with(captured.value.as_str().unwrap()));
        assert!(captured.value.to_string().len() <= BUDGET);
    }

    #[test]
    fn oversized_input_and_response_keep_part_text_bounded() {
        let payload = json!({
            "session_id": "s",
            "tool_use_id": "toolu_1",
            "tool_input": {"query": "\"".repeat(4 * BUDGET)},
            "tool_response": "\u{01}".repeat(4 * BUDGET),
        });

        let (_, part) = claude_mcp_tool_event(
            payload.as_object().unwrap(),
            true,
            "mcp__dash0__getSpans",
            1,
        )
        .unwrap()
        .into_inserts();

        let text: Value = serde_json::from_str(&part.text).unwrap();
        assert_eq!(text["input_truncated"], true);
        assert_eq!(text["truncated"], true);
        assert!(part.text.len() <= 2 * BUDGET + 512, "{}", part.text.len());
    }
}
