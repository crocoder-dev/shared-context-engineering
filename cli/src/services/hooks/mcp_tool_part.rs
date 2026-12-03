use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::services::agent_trace_db::{
    InsertMessageInsert, InsertPartInsert, MessageRole, PartType,
};

use super::conversation_trace::{
    conversation_trace_validation_error, required_non_empty_string_field,
};
use super::runtime::{prefixed_conversation_trace_session_id, CLAUDE_TOOL_NAME};

pub(crate) const MCP_TOOL_CAPTURE_BUDGET_BYTES: usize = 16 * 1024;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct McpToolPart {
    tool_use_id: String,
    tool_name: String,
    input: Value,
    input_truncated: bool,
    input_original_bytes: usize,
    #[serde(flatten)]
    outcome: McpToolOutcome,
    truncated: bool,
    original_bytes: usize,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum McpToolOutcome {
    Success {
        #[serde(deserialize_with = "required_value")]
        response: Value,
    },
    Error {
        error: String,
    },
}

fn required_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Value, D::Error> {
    Value::deserialize(deserializer)
}

struct Captured<T> {
    value: T,
    truncated: bool,
    original_bytes: usize,
}

pub(crate) fn claude_mcp_tool_event(
    payload: &serde_json::Map<String, Value>,
    generated_at_unix_ms: i64,
) -> Result<Option<(InsertMessageInsert, InsertPartInsert)>> {
    let tool_name = payload
        .get("tool_name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let event_name = payload.get("hook_event_name").and_then(Value::as_str);
    let is_completion = matches!(event_name, Some("PostToolUse" | "PostToolUseFailure"));
    if !is_completion || !tool_name.starts_with("mcp__") {
        return Ok(None);
    }
    if !is_mcp_tool_name(tool_name) {
        bail!(conversation_trace_validation_error(&format!(
            "MCP tool_name '{tool_name}' must have the form 'mcp__<server>__<tool>'"
        )));
    }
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
    let (outcome, truncated, original_bytes) = if event_name == Some("PostToolUse") {
        let response = capture_value(payload.get("tool_response").cloned().unwrap_or_default());
        let outcome = McpToolOutcome::Success {
            response: response.value,
        };
        (outcome, response.truncated, response.original_bytes)
    } else {
        let error = payload
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let error = capture_text(error);
        let outcome = McpToolOutcome::Error { error: error.value };
        (outcome, error.truncated, error.original_bytes)
    };

    let session_id = prefixed_conversation_trace_session_id(CLAUDE_TOOL_NAME, &session_id);
    let message_id = format!("cc:mcp:{tool_use_id}");
    let text = serde_json::to_string(&McpToolPart {
        tool_use_id,
        tool_name: tool_name.to_owned(),
        input: input.value,
        input_truncated: input.truncated,
        input_original_bytes: input.original_bytes,
        outcome,
        truncated,
        original_bytes,
    })
    .context("Failed to serialize mcp_tool part.")?;

    Ok(Some((
        InsertMessageInsert {
            session_id: session_id.clone(),
            message_id: message_id.clone(),
            role: MessageRole::Assistant,
            generated_at_unix_ms,
        },
        InsertPartInsert {
            part_type: PartType::McpTool,
            text,
            session_id,
            message_id,
            generated_at_unix_ms,
        },
    )))
}

pub(crate) fn validate_mcp_tool_part_text(text: &str) -> Result<()> {
    let invalid = |detail: String| {
        anyhow!(conversation_trace_validation_error(&format!(
            "field 'text' for mcp_tool part does not match the mcp_tool contract: {detail}"
        )))
    };
    let part: McpToolPart =
        serde_json::from_str(text).map_err(|error| invalid(error.to_string()))?;
    if part.tool_use_id.trim().is_empty() {
        return Err(invalid("'tool_use_id' must be non-empty".to_owned()));
    }
    if !is_mcp_tool_name(&part.tool_name) {
        return Err(invalid(
            "'tool_name' must have the form 'mcp__<server>__<tool>'".to_owned(),
        ));
    }
    Ok(())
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
    if original_bytes <= MCP_TOOL_CAPTURE_BUDGET_BYTES {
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
        if encoded > MCP_TOOL_CAPTURE_BUDGET_BYTES {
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
        capture_text, capture_value, claude_mcp_tool_event, validate_mcp_tool_part_text,
        MCP_TOOL_CAPTURE_BUDGET_BYTES,
    };

    const BUDGET: usize = MCP_TOOL_CAPTURE_BUDGET_BYTES;

    type Edit = fn(&mut serde_json::Map<String, Value>);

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
            "hook_event_name": "PostToolUse",
            "session_id": "s",
            "tool_use_id": "toolu_1",
            "tool_name": "mcp__dash0__getSpans",
            "tool_input": {"query": "\"".repeat(4 * BUDGET)},
            "tool_response": "\u{01}".repeat(4 * BUDGET),
        });

        let (_, part) = claude_mcp_tool_event(payload.as_object().unwrap(), 1)
            .unwrap()
            .unwrap();

        let text: Value = serde_json::from_str(&part.text).unwrap();
        assert_eq!(text["input_truncated"], true);
        assert_eq!(text["truncated"], true);
        assert!(part.text.len() <= 2 * BUDGET + 512, "{}", part.text.len());
        validate_mcp_tool_part_text(&part.text).unwrap();
    }

    #[test]
    fn part_text_validation_accepts_the_contract_and_rejects_contradictions() {
        let valid = json!({
            "tool_use_id": "toolu_1",
            "tool_name": "mcp__dash0__getSpans",
            "input": {},
            "input_truncated": false,
            "input_original_bytes": 2,
            "status": "success",
            "response": null,
            "truncated": false,
            "original_bytes": 4
        });
        validate_mcp_tool_part_text(&valid.to_string()).unwrap();

        let cases: [(&str, Edit); 7] = [
            ("success with error", |part| {
                part.insert("error".into(), "boom".into());
            }),
            ("success without response", |part| {
                part.remove("response");
            }),
            ("error with response", |part| {
                part.insert("status".into(), "error".into());
                part.insert("error".into(), "boom".into());
            }),
            ("error without error", |part| {
                part.insert("status".into(), "error".into());
                part.remove("response");
            }),
            ("unknown field", |part| {
                part.insert("server".into(), "dash0".into());
            }),
            ("malformed tool name", |part| {
                part.insert("tool_name".into(), "mcp__dash0".into());
            }),
            ("empty tool_use_id", |part| {
                part.insert("tool_use_id".into(), " ".into());
            }),
        ];
        for (case, edit) in cases {
            let mut part = valid.clone();
            edit(part.as_object_mut().unwrap());
            assert!(
                validate_mcp_tool_part_text(&part.to_string()).is_err(),
                "{case} must be rejected"
            );
        }
    }
}
