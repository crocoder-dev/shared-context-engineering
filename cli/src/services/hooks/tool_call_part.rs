use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::services::agent_trace_db::{MessageRole, PartType, ToolCallId};
use crate::services::agent_trace_export::remote_bounds::{
    capture_text, capture_value, is_remote_id, json_string_bytes, EMPTY_JSON_STRING_BYTES,
    LONG_BOUND_BYTES, TOOL_PART_TEXT_MAX_BYTES,
};
use crate::services::agent_trace_export::JS_MAX_SAFE_INTEGER;

use super::claude_transforms::ConversationEvent;
use super::conversation_trace::{
    conversation_trace_validation_error, non_empty_string, required_i64_millisecond_field,
    required_non_empty_string_field,
};
use super::runtime::{CLAUDE_TOOL_NAME, PI_TOOL_NAME};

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
    Requested {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
    },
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
        "cc:result",
        generated_at_unix_ms,
    )
}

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
        "cc:attempt",
        generated_at_unix_ms,
    )
}

pub(super) fn pi_tool_call_event(item: &Map<String, Value>) -> Result<Option<ConversationEvent>> {
    let (phase, part_type, message_id_namespace) =
        match item.get("part_type").and_then(Value::as_str) {
            Some("tool_call") => (ToolCallPhase::Requested, PartType::ToolCall, "pi:attempt"),
            Some("tool_result") => (ToolCallPhase::Succeeded, PartType::ToolResult, "pi:result"),
            Some("tool_failure") => (ToolCallPhase::Failed, PartType::ToolFailure, "pi:tool"),
            _ => return Ok(None),
        };
    let tool_name =
        required_non_empty_string_field(item, "tool_name", conversation_trace_validation_error)?;
    let generated_at_unix_ms = required_i64_millisecond_field(
        item,
        "generated_at_unix_ms",
        conversation_trace_validation_error,
    )?;
    build_tool_call_event(
        PI_TOOL_NAME,
        item,
        item,
        ToolCallMetadata::default(),
        phase,
        &tool_name,
        part_type,
        message_id_namespace,
        generated_at_unix_ms,
    )
    .map(Some)
}

fn identified_batch_items(
    tool_calls: &[Value],
) -> impl Iterator<Item = (usize, &Map<String, Value>, &str)> {
    tool_calls.iter().enumerate().filter_map(|(index, item)| {
        let item = item.as_object()?;
        non_empty_string(item.get("tool_use_id"))?;
        Some((index, item, non_empty_string(item.get("tool_name"))?))
    })
}

pub(super) fn unidentified_batch_item_count(payload: &Map<String, Value>) -> usize {
    payload
        .get("tool_calls")
        .and_then(Value::as_array)
        .map_or(0, |tool_calls| {
            tool_calls.len() - identified_batch_items(tool_calls).count()
        })
}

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
                CLAUDE_TOOL_NAME,
                payload,
                item,
                metadata,
                ToolCallPhase::Delivered,
                tool_name,
                PartType::ToolResult,
                "cc:batch",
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
        CLAUDE_TOOL_NAME,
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

#[allow(clippy::too_many_arguments)]
fn build_tool_call_event(
    harness: &str,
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
    let tool_call_id = ToolCallId::new(tool_use_id.clone());
    let agent_id = metadata.agent_id.clone();
    let agent_type = metadata.agent_type.clone();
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

    let event = ConversationEvent::for_harness(
        harness,
        &session_id,
        message_id,
        MessageRole::Assistant,
        part_type,
        text,
        generated_at_unix_ms,
    )
    .with_part_metadata(Some(tool_call_id), agent_id, agent_type);
    Ok(if capture_truncated {
        event.with_truncated_capture()
    } else {
        event
    })
}

pub(crate) fn remote_tool_call_part_text(part_type: PartType, stored: &str) -> Option<String> {
    let stored: Value = serde_json::from_str(stored).ok()?;
    let part = ToolCallPart::deserialize(&stored).ok()?;
    if serde_json::to_value(&part).ok()? != stored {
        return None;
    }
    if !part.outcome.is_allowed_for(part_type)
        || !is_remote_id(&part.tool_use_id)
        || !is_remote_id(&part.tool_name)
        || !is_safe_integer(part.input_original_bytes)
        || !is_safe_integer(part.original_bytes)
    {
        return None;
    }

    let mut part = ToolCallPart {
        local: part.local.into_remote(&part.outcome),
        outcome: part.outcome.into_remote(),
        ..part
    };
    let input = capture_value(std::mem::take(&mut part.input), LONG_BOUND_BYTES);
    part.input = input.value;
    part.input_truncated |= input.truncated;
    part.truncated |= part.outcome.bound_content(LONG_BOUND_BYTES);
    bounded_tool_part_text(part)
}

fn bounded_tool_part_text(mut part: ToolCallPart) -> Option<String> {
    loop {
        let text = serde_json::to_string(&part).ok()?;
        let Some(excess) = text
            .len()
            .checked_sub(TOOL_PART_TEXT_MAX_BYTES)
            .filter(|excess| *excess > 0)
        else {
            return Some(text);
        };
        let input_bytes = part.input.to_string().len();
        let outcome_bytes = part.outcome.content_bytes().unwrap_or(0);
        let largest = input_bytes.max(outcome_bytes);
        if largest <= EMPTY_JSON_STRING_BYTES {
            return None;
        }
        let limit = largest.saturating_sub(excess).max(EMPTY_JSON_STRING_BYTES);
        if input_bytes >= outcome_bytes {
            let input = capture_value(std::mem::take(&mut part.input), limit);
            part.input = input.value;
            part.input_truncated |= input.truncated;
        } else {
            part.truncated |= part.outcome.bound_content(limit);
        }
    }
}

impl ToolCallOutcome {
    fn is_allowed_for(&self, part_type: PartType) -> bool {
        matches!(
            (part_type, self),
            (PartType::ToolCall, Self::Requested { .. })
                | (
                    PartType::ToolResult,
                    Self::Success { .. } | Self::Delivered { .. }
                )
                | (PartType::McpTool, Self::Success { .. } | Self::Error { .. })
                | (PartType::ToolFailure, Self::Error { .. })
        )
    }

    fn into_remote(self) -> Self {
        match self {
            Self::Requested { permission_mode } => Self::Requested {
                permission_mode: permission_mode.filter(|mode| is_remote_id(mode)),
            },
            outcome => outcome,
        }
    }

    fn content_bytes(&self) -> Option<usize> {
        match self {
            Self::Success { response } | Self::Delivered { response } => {
                Some(response.to_string().len())
            }
            Self::Error { error, .. } => Some(json_string_bytes(error)),
            Self::Requested { .. } => None,
        }
    }

    fn bound_content(&mut self, limit: usize) -> bool {
        match self {
            Self::Success { response } | Self::Delivered { response } => {
                let captured = capture_value(std::mem::take(response), limit);
                *response = captured.value;
                captured.truncated
            }
            Self::Error { error, .. } => {
                let captured = capture_text(error, limit);
                *error = captured.value;
                captured.truncated
            }
            Self::Requested { .. } => false,
        }
    }
}

impl ToolCallMetadata {
    fn into_remote(self, outcome: &ToolCallOutcome) -> Self {
        let remote_id = |value: Option<String>| value.filter(|value| is_remote_id(value));
        Self {
            agent_id: remote_id(self.agent_id),
            agent_type: remote_id(self.agent_type),
            duration_ms: self
                .duration_ms
                .filter(|duration| is_safe_integer(*duration)),
            effort_level: remote_id(self.effort_level),
            mcp_server: self
                .mcp_server
                .as_ref()
                .and_then(RemoteMcpServer::project)
                .and_then(|server| serde_json::to_value(server).ok()),
            prompt_id: remote_id(self.prompt_id),
            batch_index: self.batch_index.filter(|index| {
                matches!(outcome, ToolCallOutcome::Delivered { .. }) && is_safe_integer(*index)
            }),
        }
    }
}

#[derive(Serialize)]
struct RemoteMcpServer {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

impl RemoteMcpServer {
    fn project(server: &Value) -> Option<Self> {
        let server = server.as_object()?;
        let field = |key| {
            server
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| is_remote_id(value))
                .map(str::to_owned)
        };
        let projected = Self {
            name: field("name"),
            source: field("source"),
        };
        (projected.name.is_some() || projected.source.is_some()).then_some(projected)
    }
}

fn is_safe_integer<T: TryInto<i64>>(value: T) -> bool {
    value
        .try_into()
        .is_ok_and(|value| (0..=JS_MAX_SAFE_INTEGER).contains(&value))
}

fn is_mcp_tool_name(tool_name: &str) -> bool {
    tool_name
        .strip_prefix("mcp__")
        .and_then(|name| name.split_once("__"))
        .is_some_and(|(server, tool)| !server.is_empty() && !tool.is_empty())
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{
        claude_mcp_tool_event, remote_tool_call_part_text, TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES,
    };
    use crate::services::agent_trace_db::PartType;
    use crate::services::agent_trace_export::remote_bounds::LONG_BOUND_BYTES;

    const LONG: usize = LONG_BOUND_BYTES;
    const LIMIT: usize = TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES;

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
    fn local_text_keeps_nested_payloads_that_upload_bounds() {
        let input = json!({"nested": {"blob": "x".repeat(2 * LONG), "n": [1, 2.5, null]}});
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
            "mcp_server": {"name": "dash0", "url": "https://example.invalid"},
            "prompt_id": "p1",
        }));

        assert!(!truncated);
        let metadata = json!({
            "agent_id": "a1",
            "agent_type": "general-purpose",
            "duration_ms": 8,
            "effort_level": "medium",
            "prompt_id": "p1",
        });
        let mut expected_stored = json!({
            "tool_use_id": "toolu_1",
            "tool_name": "mcp__dash0__getSpans",
            "input": input,
            "input_truncated": false,
            "input_original_bytes": input.to_string().len(),
            "status": "success",
            "response": response,
            "truncated": false,
            "original_bytes": response.to_string().len(),
            "mcp_server": {"name": "dash0", "url": "https://example.invalid"},
        });
        merge(&mut expected_stored, &metadata);
        assert_eq!(
            serde_json::from_str::<Value>(&stored).unwrap(),
            expected_stored
        );

        let remote: Value =
            serde_json::from_str(&remote_tool_call_part_text(PartType::McpTool, &stored).unwrap())
                .unwrap();
        let mut expected_remote = json!({
            "tool_use_id": "toolu_1",
            "tool_name": "mcp__dash0__getSpans",
            "input": &input.to_string()[..remote["input"].as_str().unwrap().len()],
            "input_truncated": true,
            "input_original_bytes": input.to_string().len(),
            "status": "success",
            "response": response,
            "truncated": false,
            "original_bytes": response.to_string().len(),
            "mcp_server": {"name": "dash0"},
        });
        merge(&mut expected_remote, &metadata);
        assert_eq!(remote, expected_remote);
        let bounded = remote["input"].to_string().len();
        assert!((LONG - 1..=LONG).contains(&bounded), "{bounded}");
    }

    fn merge(target: &mut Value, fields: &Value) {
        for (key, value) in fields.as_object().unwrap() {
            if value.is_null() {
                target.as_object_mut().unwrap().remove(key);
            } else {
                target[key] = value.clone();
            }
        }
    }

    mod remote_tool_part {
        use serde_json::{json, Value};

        use super::merge;
        use crate::services::agent_trace_db::PartType;
        use crate::services::agent_trace_export::control_plane_contract::check_part;
        use crate::services::agent_trace_export::JS_MAX_SAFE_INTEGER;
        use crate::services::hooks::claude_fixture::{claude_fixture, claude_fixture_names};
        use crate::services::hooks::claude_transforms::ConversationEvent;
        use crate::services::hooks::tool_call_part::{
            claude_mcp_tool_event, claude_tool_attempt_event, claude_tool_batch_events,
            claude_tool_failure_event, claude_tool_result_event, remote_tool_call_part_text,
        };

        const ID: usize = 3_074;
        const LONG: usize = 16_384;
        const TEXT_MAX: usize = 40_960;

        fn fixture_events(name: &str) -> Vec<ConversationEvent> {
            let event = claude_fixture(name);
            let payload = event.as_object().unwrap();
            let tool_name = event["tool_name"].as_str().unwrap_or_default();
            if name.starts_with("PreToolUse-") {
                vec![claude_tool_attempt_event(payload, tool_name, 1).unwrap()]
            } else if name.starts_with("PostToolUseFailure-") {
                vec![claude_tool_failure_event(payload, tool_name, 1).unwrap()]
            } else if name.starts_with("PostToolUse-") {
                vec![claude_tool_result_event(payload, tool_name, 1).unwrap()]
            } else if name.starts_with("PostToolBatch-") {
                claude_tool_batch_events(payload, 1).unwrap()
            } else {
                Vec::new()
            }
        }

        fn assert_conforms(part_type: &str, message_id: &str, text: &str) {
            let violations = check_part(part_type, message_id, text);
            assert!(violations.is_empty(), "{message_id}: {violations:?}");
            let text: Value = serde_json::from_str(text).unwrap();
            assert_eq!(text.get("content_omitted"), None, "{message_id}");
        }

        #[test]
        fn real_fixture_tool_parts_project_unchanged_and_conform() {
            let mut projected = Vec::new();
            for name in claude_fixture_names() {
                for event in fixture_events(&name) {
                    let (_, part) = event.into_inserts();
                    let part_type = part.part_type.to_string();
                    let remote = remote_tool_call_part_text(part.part_type, &part.text)
                        .unwrap_or_else(|| panic!("{name} should project"));
                    assert_eq!(remote, part.text, "{name}");
                    assert_conforms(&part_type, &part.message_id, &remote);
                    projected.push((name.clone(), part_type));
                }
            }
            for part_type in ["tool_call", "tool_result", "tool_failure"] {
                assert!(
                    projected
                        .iter()
                        .any(|(_, projected)| projected == part_type),
                    "{part_type}"
                );
            }
            let subagent = projected
                .iter()
                .find(|(name, _)| name == "PreToolUse-Bash-subagent")
                .map(|_| claude_fixture("PreToolUse-Bash-subagent"))
                .unwrap();
            let event =
                claude_tool_attempt_event(subagent.as_object().unwrap(), "Bash", 1).unwrap();
            let remote: Value = serde_json::from_str(
                &remote_tool_call_part_text(PartType::ToolCall, &event.into_inserts().1.text)
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(remote["agent_id"], subagent["agent_id"]);
            assert_eq!(remote["agent_type"], subagent["agent_type"]);
            assert_eq!(remote["status"], "requested");
        }

        #[test]
        fn mcp_parts_keep_only_the_server_name_and_source() {
            let mut payload = claude_fixture("PostToolUse-Bash");
            payload["tool_name"] = json!("mcp__docs__search");
            for (server, expected) in [
                (
                    json!({"name": "docs", "source": "project", "url": "https://x.invalid", "env": {"TOKEN": "t"}}),
                    Some(json!({"name": "docs", "source": "project"})),
                ),
                (
                    json!({"name": "docs", "source": "s".repeat(ID)}),
                    Some(json!({"name": "docs"})),
                ),
                (json!({"url": "https://x.invalid"}), None),
                (json!("docs"), None),
            ] {
                payload["mcp_server"] = server;
                let succeeded = claude_mcp_tool_event(
                    payload.as_object().unwrap(),
                    true,
                    "mcp__docs__search",
                    1,
                )
                .unwrap();
                let (_, part) = succeeded.into_inserts();
                let remote = remote_tool_call_part_text(PartType::McpTool, &part.text).unwrap();
                assert_conforms("mcp_tool", &part.message_id, &remote);
                let remote: Value = serde_json::from_str(&remote).unwrap();
                assert_eq!(remote.get("mcp_server"), expected.as_ref());
            }
        }

        fn stored(fields: &Value) -> String {
            let mut part = json!({
                "tool_use_id": "toolu_1",
                "tool_name": "Bash",
                "input": {"command": "ls"},
                "input_truncated": false,
                "input_original_bytes": 17,
                "status": "success",
                "response": "ok",
                "truncated": false,
                "original_bytes": 4,
            });
            merge(&mut part, fields);
            part.to_string()
        }

        fn project(part_type: PartType, fields: &Value) -> Option<Value> {
            let text = remote_tool_call_part_text(part_type, &stored(fields))?;
            let remote: Value = serde_json::from_str(&text).unwrap();
            let namespace = match (part_type, remote["status"].as_str()) {
                (_, Some("delivered")) => "cc:batch",
                (PartType::ToolCall, _) => "cc:attempt",
                (PartType::ToolResult, _) => "cc:result",
                (PartType::McpTool, _) => "cc:mcp",
                _ => "cc:tool",
            };
            let tool_use_id = remote["tool_use_id"].as_str().unwrap();
            assert_conforms(
                &part_type.to_string(),
                &format!("{namespace}:{tool_use_id}"),
                &text,
            );
            Some(remote)
        }

        fn text_of_encoded_bytes(encoded: usize, tail: &str) -> String {
            let tail_bytes = Value::from(tail).to_string().len() - 2;
            format!("{}{tail}", "a".repeat(encoded - 2 - tail_bytes))
        }

        #[test]
        fn content_fits_the_long_bound_and_is_cut_one_byte_over_at_a_char_boundary() {
            let at_bound = text_of_encoded_bytes(LONG, "é");
            let over_bound = text_of_encoded_bytes(LONG + 1, "é");
            let remote = project(
                PartType::ToolResult,
                &json!({"input": at_bound, "response": over_bound, "original_bytes": 99}),
            )
            .unwrap();
            assert_eq!(remote["input"], at_bound);
            assert_eq!(remote["input_truncated"], false);
            assert_eq!(remote["response"], &over_bound[..over_bound.len() - 2]);
            assert_eq!(remote["truncated"], true);
            assert_eq!(remote["original_bytes"], 99);

            let escaped = text_of_encoded_bytes(LONG + 1, "\"");
            let remote = project(
                PartType::ToolFailure,
                &json!({"status": "error", "response": null, "error": escaped, "is_interrupt": true}),
            )
            .unwrap();
            assert_eq!(remote["error"], &escaped[..escaped.len() - 1]);
            assert_eq!(remote["truncated"], true);
            assert_eq!(remote["is_interrupt"], true);

            let nested = json!({"blob": "x".repeat(LONG)});
            let remote = project(
                PartType::ToolCall,
                &json!({"status": "requested", "response": null, "input": nested}),
            )
            .unwrap();
            assert!(nested
                .to_string()
                .starts_with(remote["input"].as_str().unwrap()));
            assert_eq!(remote["input_truncated"], true);
        }

        #[test]
        fn required_ids_over_the_id_bound_withhold_the_part() {
            for field in ["tool_use_id", "tool_name"] {
                let at_bound = text_of_encoded_bytes(ID, "€");
                let over_bound = text_of_encoded_bytes(ID + 1, "€");
                assert!(project(PartType::ToolResult, &json!({ field: at_bound })).is_some());
                assert_eq!(
                    project(PartType::ToolResult, &json!({ field: over_bound })),
                    None,
                    "{field}"
                );
                assert_eq!(project(PartType::ToolResult, &json!({ field: "" })), None);
            }
        }

        #[test]
        fn optional_metadata_over_the_id_bound_or_of_the_wrong_kind_is_omitted() {
            let at_bound = text_of_encoded_bytes(ID, "\\");
            let over_bound = text_of_encoded_bytes(ID + 1, "\\");
            for field in ["agent_id", "agent_type", "effort_level", "prompt_id"] {
                let remote = project(PartType::ToolResult, &json!({ field: at_bound })).unwrap();
                assert_eq!(remote[field], at_bound);
                let remote = project(PartType::ToolResult, &json!({ field: over_bound })).unwrap();
                assert_eq!(remote.get(field), None, "{field}");
            }
            let mut fields = json!({"status": "requested", "response": null});
            merge(&mut fields, &json!({"permission_mode": at_bound}));
            assert_eq!(
                project(PartType::ToolCall, &fields).unwrap()["permission_mode"],
                at_bound
            );
            merge(&mut fields, &json!({"permission_mode": over_bound}));
            assert_eq!(
                project(PartType::ToolCall, &fields)
                    .unwrap()
                    .get("permission_mode"),
                None
            );

            let safe = JS_MAX_SAFE_INTEGER;
            let remote = project(PartType::ToolResult, &json!({"duration_ms": safe})).unwrap();
            assert_eq!(remote["duration_ms"], safe);
            let remote = project(PartType::ToolResult, &json!({"duration_ms": safe + 1})).unwrap();
            assert_eq!(remote.get("duration_ms"), None);

            let remote = project(PartType::ToolResult, &json!({"batch_index": 2})).unwrap();
            assert_eq!(remote.get("batch_index"), None);
            let remote = project(
                PartType::ToolResult,
                &json!({"status": "delivered", "batch_index": 2}),
            )
            .unwrap();
            assert_eq!(remote["batch_index"], 2);
        }

        #[test]
        fn text_over_the_part_bound_shrinks_the_largest_content_until_it_fits() {
            let metadata = json!({
                "agent_id": text_of_encoded_bytes(ID, "é"),
                "agent_type": text_of_encoded_bytes(ID, "é"),
                "effort_level": text_of_encoded_bytes(ID, "é"),
                "prompt_id": text_of_encoded_bytes(ID, "é"),
                "mcp_server": {
                    "name": text_of_encoded_bytes(ID, "é"),
                    "source": text_of_encoded_bytes(ID, "é"),
                },
                "duration_ms": 1,
            });
            let mut fields = metadata.clone();
            let input = text_of_encoded_bytes(LONG, "é");
            merge(&mut fields, &json!({"input": input, "response": ""}));
            let base = stored(&fields).len();
            let fits = text_of_encoded_bytes(TEXT_MAX - base + 2, "é");
            assert!(Value::from(fits.as_str()).to_string().len() <= LONG);

            merge(&mut fields, &json!({"response": fits}));
            let exact = stored(&fields);
            assert_eq!(exact.len(), TEXT_MAX);
            assert_eq!(
                project(PartType::McpTool, &fields),
                Some(serde_json::from_str(&exact).unwrap())
            );

            merge(&mut fields, &json!({"response": format!("{fits}a")}));
            let remote = project(PartType::McpTool, &fields).unwrap();
            let flag_bytes = "false".len() - "true".len();
            assert_eq!(remote.to_string().len(), TEXT_MAX + 1 - 2 - flag_bytes);
            assert_eq!(remote["input"], &input[..input.len() - 2]);
            assert_eq!(remote["input_truncated"], true);
            assert_eq!(remote["truncated"], false);
            assert_eq!(remote["agent_id"], metadata["agent_id"]);

            let long = "x".repeat(2 * LONG);
            merge(
                &mut fields,
                &json!({"input": {"blob": long}, "response": long}),
            );
            let remote = project(PartType::McpTool, &fields).unwrap();
            assert!(remote.to_string().len() <= TEXT_MAX);
            assert_eq!(remote["truncated"], true);
            assert_eq!(remote["input_truncated"], true);
            assert_eq!(remote["mcp_server"], metadata["mcp_server"]);
        }

        #[test]
        fn statuses_outside_the_part_type_unknown_fields_and_variants_are_withheld() {
            for (part_type, status) in [
                (PartType::ToolCall, "success"),
                (PartType::ToolResult, "requested"),
                (PartType::ToolResult, "error"),
                (PartType::McpTool, "delivered"),
                (PartType::ToolFailure, "success"),
            ] {
                let fields = match status {
                    "requested" => json!({"status": status, "response": null}),
                    "error" => json!({"status": status, "response": null, "error": "e"}),
                    _ => json!({ "status": status }),
                };
                assert_eq!(project(part_type, &fields), None, "{part_type} {status}");
            }
            for fields in [
                json!({"future_field": "secret"}),
                json!({"status": "denied"}),
                json!({"content_omitted": true}),
                json!({"input_original_bytes": -1}),
            ] {
                assert_eq!(project(PartType::ToolResult, &fields), None, "{fields}");
            }
            for part_type in [PartType::Text, PartType::PromptExpansion] {
                assert_eq!(
                    remote_tool_call_part_text(part_type, &stored(&json!({}))),
                    None
                );
            }
        }
    }
}
