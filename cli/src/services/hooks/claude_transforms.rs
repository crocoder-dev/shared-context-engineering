use std::path::PathBuf;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::services::agent_trace_db::{
    InsertMessageInsert, InsertPartInsert, MessageRole, PartType, ToolCallId,
};
use crate::services::agent_trace_export::remote_bounds::{
    capture_text, is_remote_id, json_string_bytes, EMPTY_JSON_STRING_BYTES, LONG_BOUND_BYTES,
    PROMPT_EXPANSION_TEXT_MAX_BYTES,
};
use crate::services::patch::{ParsedPatch, PatchAttribution};
use crate::services::structured_patch::{build_claude_post_tool_use_patch, PatchBuildResult};

use super::claude_model_resolver::ClaudeModelEvidence;
use super::conversation_trace::{
    conversation_trace_validation_error, non_empty_string, required_non_empty_string_field,
};
use super::diff_trace::extract_direct_claude_model_id;
use super::runtime::{prefixed_conversation_trace_session_id, CLAUDE_TOOL_NAME};
use super::tool_call_part::{
    claude_mcp_tool_event, claude_tool_attempt_event, claude_tool_batch_events,
    claude_tool_failure_event, claude_tool_result_event,
};

/// One conversation event: a message and its single part, sharing the
/// canonical session ID, message ID, and generation timestamp.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ConversationEvent {
    message: InsertMessageInsert,
    part: InsertPartInsert,
    capture_truncated: bool,
}

impl ConversationEvent {
    /// `claude_session_id` is the raw Claude session ID; it is stored under the
    /// canonical `cc_` session prefix.
    pub(super) fn new(
        claude_session_id: &str,
        message_id: String,
        role: MessageRole,
        part_type: PartType,
        text: String,
        generated_at_unix_ms: i64,
    ) -> Self {
        Self::for_harness(
            CLAUDE_TOOL_NAME,
            claude_session_id,
            message_id,
            role,
            part_type,
            text,
            generated_at_unix_ms,
        )
    }

    pub(super) fn for_harness(
        harness: &str,
        native_session_id: &str,
        message_id: String,
        role: MessageRole,
        part_type: PartType,
        text: String,
        generated_at_unix_ms: i64,
    ) -> Self {
        let session_id = prefixed_conversation_trace_session_id(harness, native_session_id);
        Self {
            message: InsertMessageInsert {
                session_id: session_id.clone(),
                message_id: message_id.clone(),
                role,
                generated_at_unix_ms,
            },
            part: InsertPartInsert {
                part_type,
                text,
                session_id,
                message_id,
                generated_at_unix_ms,
                tool_call_id: None,
                agent_id: None,
                agent_type: None,
            },
            capture_truncated: false,
        }
    }

    pub(super) fn with_part_metadata(
        mut self,
        tool_call_id: Option<ToolCallId>,
        agent_id: Option<String>,
        agent_type: Option<String>,
    ) -> Self {
        self.part.tool_call_id = tool_call_id;
        self.part.agent_id = agent_id;
        self.part.agent_type = agent_type;
        self
    }

    pub(super) fn with_truncated_capture(mut self) -> Self {
        self.capture_truncated = true;
        self
    }

    pub(super) fn capture_truncated(&self) -> bool {
        self.capture_truncated
    }

    pub(crate) fn into_inserts(self) -> (InsertMessageInsert, InsertPartInsert) {
        (self.message, self.part)
    }
}

pub(crate) fn transform_claude_event(
    payload: &Map<String, Value>,
    enrichment: ClaudePatchEnrichment,
    generated_at_unix_ms: i64,
) -> Result<Vec<ConversationEvent>> {
    let event_name = required_non_empty_string_field(
        payload,
        "hook_event_name",
        conversation_trace_validation_error,
    )?;
    let tool_name = non_empty_string(payload.get("tool_name"));

    let event = match (event_name.as_str(), tool_name) {
        ("UserPromptSubmit", _) => {
            text_event(payload, "prompt", MessageRole::User, generated_at_unix_ms)
        }
        ("Stop", _) => text_event(
            payload,
            "last_assistant_message",
            MessageRole::Assistant,
            generated_at_unix_ms,
        ),
        ("PostToolUse", Some(tool_name @ ("Write" | "Edit"))) => {
            return write_events(payload, tool_name, enrichment, generated_at_unix_ms);
        }
        ("UserPromptExpansion", _) => prompt_expansion_event(payload, generated_at_unix_ms),
        ("PostToolBatch", _) => {
            return claude_tool_batch_events(payload, generated_at_unix_ms);
        }
        ("PreToolUse", Some(tool_name)) => {
            claude_tool_attempt_event(payload, tool_name, generated_at_unix_ms)
        }
        ("StopFailure", _) => turn_failure_event(payload, generated_at_unix_ms),
        ("PostToolUse" | "PostToolUseFailure", Some(tool_name)) if tool_name.starts_with("mcp__") => {
            let succeeded = event_name == "PostToolUse";
            claude_mcp_tool_event(payload, succeeded, tool_name, generated_at_unix_ms)
        }
        ("PostToolUse", Some(tool_name)) => {
            claude_tool_result_event(payload, tool_name, generated_at_unix_ms)
        }
        ("PostToolUseFailure", Some(tool_name)) => {
            claude_tool_failure_event(payload, tool_name, generated_at_unix_ms)
        }
        ("PreToolUse" | "PostToolUse" | "PostToolUseFailure", None) => {
            bail!(conversation_trace_validation_error(
                "field 'tool_name' must be a non-empty string"
            ))
        }
        _ => bail!(conversation_trace_validation_error(&format!(
            "unsupported Claude hook event '{event_name}': supported events are 'UserPromptSubmit', 'UserPromptExpansion', 'Stop', 'StopFailure', 'PreToolUse', 'PostToolBatch', 'PostToolUse' and 'PostToolUseFailure'"
        ))),
    }?;

    Ok(vec![event])
}

fn write_events(
    payload: &Map<String, Value>,
    tool_name: &str,
    enrichment: ClaudePatchEnrichment,
    generated_at_unix_ms: i64,
) -> Result<Vec<ConversationEvent>> {
    let mut events = Vec::from_iter(patch_event(payload, enrichment, generated_at_unix_ms)?);
    if non_empty_string(payload.get("tool_use_id")).is_some() {
        events.push(claude_tool_result_event(
            payload,
            tool_name,
            generated_at_unix_ms,
        )?);
    }
    Ok(events)
}

#[derive(Serialize)]
struct TurnFailurePart<'a> {
    error: &'a str,
    error_details: Option<&'a str>,
    message: Option<&'a str>,
}

fn turn_failure_event(
    payload: &Map<String, Value>,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    let session_id = required_non_empty_string_field(
        payload,
        "session_id",
        conversation_trace_validation_error,
    )?;
    let error =
        required_non_empty_string_field(payload, "error", conversation_trace_validation_error)?;
    let text = serde_json::to_string(&TurnFailurePart {
        error: &error,
        error_details: payload.get("error_details").and_then(Value::as_str),
        message: payload
            .get("last_assistant_message")
            .and_then(Value::as_str),
    })?;

    Ok(ConversationEvent::new(
        &session_id,
        uuid::Uuid::now_v7().to_string(),
        MessageRole::Assistant,
        PartType::TurnFailure,
        text,
        generated_at_unix_ms,
    ))
}

#[derive(Serialize, Deserialize)]
struct PromptExpansionPart {
    expansion_type: Option<String>,
    command_name: String,
    command_args: Option<String>,
    command_source: Option<String>,
    prompt: Option<String>,
    prompt_id: Option<String>,
}

pub(crate) fn remote_prompt_expansion_part_text(stored: &str) -> Option<String> {
    let stored: Value = serde_json::from_str(stored).ok()?;
    let part = PromptExpansionPart::deserialize(&stored).ok()?;
    if serde_json::to_value(&part).ok()? != stored || !is_remote_id(&part.command_name) {
        return None;
    }

    let remote_id = |value: Option<String>| value.filter(|value| is_remote_id(value));
    let long =
        |value: Option<String>| value.map(|value| capture_text(&value, LONG_BOUND_BYTES).value);
    let mut part = PromptExpansionPart {
        expansion_type: remote_id(part.expansion_type),
        command_name: part.command_name,
        command_args: long(part.command_args),
        command_source: remote_id(part.command_source),
        prompt: long(part.prompt),
        prompt_id: remote_id(part.prompt_id),
    };
    loop {
        let text = part.remote_text()?;
        let Some(excess) = text
            .len()
            .checked_sub(PROMPT_EXPANSION_TEXT_MAX_BYTES)
            .filter(|excess| *excess > 0)
        else {
            return Some(text);
        };
        let content_bytes = |content: &Option<String>| {
            content.as_deref().map_or(0, |content| {
                json_string_bytes(content) - EMPTY_JSON_STRING_BYTES
            })
        };
        let prompt_bytes = content_bytes(&part.prompt);
        let args_bytes = content_bytes(&part.command_args);
        let budget = (prompt_bytes + args_bytes)
            .checked_sub(excess)
            .filter(|_| prompt_bytes + args_bytes > 0)?;
        let (prompt_limit, args_limit) = share_budget(prompt_bytes, args_bytes, budget);
        for (content, limit) in [
            (&mut part.prompt, prompt_limit),
            (&mut part.command_args, args_limit),
        ] {
            if let Some(content) = content {
                *content = capture_text(content, limit + EMPTY_JSON_STRING_BYTES).value;
            }
        }
    }
}

/// Splits `budget` so that a field smaller than half keeps its size and the
/// other takes the rest; otherwise both get half.
fn share_budget(first: usize, second: usize, budget: usize) -> (usize, usize) {
    let half = budget / 2;
    if first <= half {
        (first, budget - first)
    } else if second <= half {
        (budget - second, second)
    } else {
        (half, budget - half)
    }
}

impl PromptExpansionPart {
    /// The contract rejects `null` for these optional strings and an empty
    /// `prompt`, although the stored local shape keeps both.
    fn remote_text(&self) -> Option<String> {
        let Value::Object(mut object) = serde_json::to_value(self).ok()? else {
            return None;
        };
        object.retain(|key, value| !value.is_null() && (key != "prompt" || value != ""));
        serde_json::to_string(&object).ok()
    }
}

fn prompt_expansion_event(
    payload: &Map<String, Value>,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    let required = |field| {
        required_non_empty_string_field(payload, field, conversation_trace_validation_error)
    };
    let optional = |field| {
        payload
            .get(field)
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let session_id = required("session_id")?;
    let text = serde_json::to_string(&PromptExpansionPart {
        expansion_type: optional("expansion_type"),
        command_name: required("command_name")?,
        command_args: optional("command_args"),
        command_source: optional("command_source"),
        prompt: Some(required("prompt")?),
        prompt_id: optional("prompt_id"),
    })?;

    Ok(ConversationEvent::new(
        &session_id,
        format!("cc:expansion:{}", uuid::Uuid::now_v7()),
        MessageRole::User,
        PartType::PromptExpansion,
        text,
        generated_at_unix_ms,
    ))
}

fn text_event(
    payload: &Map<String, Value>,
    text_field: &str,
    role: MessageRole,
    generated_at_unix_ms: i64,
) -> Result<ConversationEvent> {
    let session_id = required_non_empty_string_field(
        payload,
        "session_id",
        conversation_trace_validation_error,
    )?;
    let text =
        required_non_empty_string_field(payload, text_field, conversation_trace_validation_error)?;

    Ok(ConversationEvent::new(
        &session_id,
        uuid::Uuid::now_v7().to_string(),
        role,
        PartType::Text,
        text,
        generated_at_unix_ms,
    ))
}

fn patch_event(
    payload: &Map<String, Value>,
    enrichment: ClaudePatchEnrichment,
    generated_at_unix_ms: i64,
) -> Result<Option<ConversationEvent>> {
    let session_id = required_non_empty_string_field(
        payload,
        "session_id",
        conversation_trace_validation_error,
    )?;
    let PatchBuildResult::Built(mut patch) = build_claude_post_tool_use_patch(payload) else {
        return Ok(None);
    };
    attribute_claude_patch(
        &mut patch,
        &prefixed_conversation_trace_session_id(CLAUDE_TOOL_NAME, &session_id),
        enrichment,
    );
    let tool_use_id = non_empty_string(payload.get("tool_use_id"));
    let message_id = match tool_use_id {
        Some(tool_use_id) => format!("cc:patch:{tool_use_id}"),
        None => uuid::Uuid::now_v7().to_string(),
    };
    let payload_string = |key| non_empty_string(payload.get(key)).map(str::to_owned);

    Ok(Some(
        ConversationEvent::new(
            &session_id,
            message_id,
            MessageRole::Assistant,
            PartType::Patch,
            serde_json::to_string(&patch)?,
            generated_at_unix_ms,
        )
        .with_part_metadata(
            tool_use_id.map(ToolCallId::new),
            payload_string("agent_id"),
            payload_string("agent_type"),
        ),
    ))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ClaudePatchEnrichment {
    pub(crate) model_id: Option<String>,
    pub(crate) attribution: PatchAttribution,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClaudePatchEvidence {
    pub(crate) model: ClaudeModelEvidence,
    pub(crate) agent_type: Option<String>,
}

pub(crate) fn claude_patch_evidence(payload: &Map<String, Value>) -> Option<ClaudePatchEvidence> {
    if non_empty_string(payload.get("hook_event_name")) != Some("PostToolUse") {
        return None;
    }
    if !matches!(
        non_empty_string(payload.get("tool_name")),
        Some("Write" | "Edit")
    ) {
        return None;
    }
    let trimmed_field = |key: &str| {
        non_empty_string(payload.get(key))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let session_id = trimmed_field("session_id")?;

    Some(ClaudePatchEvidence {
        model: ClaudeModelEvidence {
            session_id: prefixed_conversation_trace_session_id(CLAUDE_TOOL_NAME, &session_id),
            agent_id: trimmed_field("agent_id"),
            tool_use_id: trimmed_field("tool_use_id"),
            transcript_path: trimmed_field("transcript_path").map(PathBuf::from),
            direct_model_id: extract_direct_claude_model_id(payload),
        },
        agent_type: trimmed_field("agent_type"),
    })
}

fn attribute_claude_patch(
    patch: &mut ParsedPatch,
    canonical_session_id: &str,
    enrichment: ClaudePatchEnrichment,
) {
    for hunk in patch
        .files
        .iter_mut()
        .flat_map(|file| file.hunks.iter_mut())
    {
        hunk.model_id.clone_from(&enrichment.model_id);
        for line in &mut hunk.lines {
            line.session_id = Some(canonical_session_id.to_string());
        }
    }
    patch.attribution = Some(enrichment.attribution);
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map, Value};

    use crate::services::agent_trace_db::{
        InsertMessageInsert, InsertPartInsert, MessageRole, PartType, ToolCallId,
    };
    use crate::services::hooks::claude_fixture::claude_fixture;

    use super::{transform_claude_event, ClaudePatchEnrichment};

    const NOW: i64 = 1_700_000_000_000;

    fn transform(event: &Value) -> anyhow::Result<Option<super::ConversationEvent>> {
        let mut events = transform_claude_event(
            event.as_object().expect("event object"),
            ClaudePatchEnrichment::default(),
            NOW,
        )?;
        assert!(events.len() <= 1, "{event}");
        Ok(events.pop())
    }

    fn transform_all(event: &Value) -> Vec<(InsertMessageInsert, InsertPartInsert)> {
        transform_claude_event(
            event.as_object().expect("event object"),
            ClaudePatchEnrichment::default(),
            NOW,
        )
        .expect("transform")
        .into_iter()
        .map(super::ConversationEvent::into_inserts)
        .collect()
    }

    fn expected_result_part(event: &Value) -> Value {
        let mut expected = json!({
            "tool_use_id": event["tool_use_id"],
            "tool_name": event["tool_name"],
            "input": event["tool_input"],
            "input_truncated": false,
            "input_original_bytes": event["tool_input"].to_string().len(),
            "status": "success",
            "response": event["tool_response"],
            "truncated": false,
            "original_bytes": event["tool_response"].to_string().len(),
        });
        for key in [
            "agent_id",
            "agent_type",
            "duration_ms",
            "mcp_server",
            "prompt_id",
        ] {
            if let Some(value) = event.get(key) {
                expected[key] = value.clone();
            }
        }
        if let Some(level) = event.pointer("/effort/level") {
            expected["effort_level"] = level.clone();
        }
        expected
    }

    fn assert_tool_result(
        event: &Value,
        (message, part): &(InsertMessageInsert, InsertPartInsert),
    ) {
        let tool_use_id = event["tool_use_id"].as_str().expect("tool_use_id");
        assert_eq!(
            (message.message_id.as_str(), message.role, part.part_type),
            (
                format!("cc:result:{tool_use_id}").as_str(),
                MessageRole::Assistant,
                PartType::ToolResult
            )
        );
        assert_eq!(part.message_id, message.message_id);
        assert_eq!(
            serde_json::from_str::<Value>(&part.text).expect("part JSON"),
            expected_result_part(event)
        );
    }

    #[test]
    fn successful_tools_of_any_name_build_one_complete_tool_result() {
        let mut events: Vec<Value> = [
            "Bash",
            "Bash-subagent",
            "Read",
            "Grep",
            "Glob",
            "Agent",
            "Skill",
            "WebSearch",
        ]
        .iter()
        .map(|name| claude_fixture(&format!("PostToolUse-{name}")))
        .collect();
        let mut unknown = claude_fixture("PostToolUse-Bash");
        unknown["tool_name"] = "FutureTool".into();
        unknown["mcp_server"] = json!({"name": "future"});
        events.push(unknown);

        for event in &events {
            let inserts = transform_all(event);
            assert_eq!(inserts.len(), 1, "{event}");
            assert_tool_result(event, &inserts[0]);
        }
    }

    #[test]
    fn write_and_edit_build_the_patch_followed_by_the_tool_result() {
        for tool_name in ["Write", "Edit"] {
            let event = write_event(|event| {
                event.insert("tool_name".into(), tool_name.into());
                event.insert("tool_use_id".into(), "toolu_w1".into());
            });
            let inserts = transform_all(&event);

            let (result, patch) = inserts.split_last().expect("events");
            assert_tool_result(&event, result);
            assert!(patch.len() <= 1);
            if tool_name == "Write" {
                assert_eq!(patch[0].0.message_id, "cc:patch:toolu_w1");
                assert_eq!(patch[0].1.part_type, PartType::Patch);
            }
        }
    }

    fn write_event(edit: impl FnOnce(&mut Map<String, Value>)) -> Value {
        let mut event: Value = serde_json::from_str(include_str!(
            "../structured_patch/fixtures/write_create_simple/claude-post-tool-use.json"
        ))
        .expect("fixture JSON");
        let object = event.as_object_mut().expect("fixture object");
        object.insert("session_id".into(), "s1".into());
        edit(object);
        event
    }

    #[test]
    fn text_events_build_one_canonical_message_and_text_part() {
        for (event, role, text) in [
            (
                json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": "hi"}),
                MessageRole::User,
                "hi",
            ),
            (
                json!({"hook_event_name": "Stop", "session_id": "s1", "last_assistant_message": "done"}),
                MessageRole::Assistant,
                "done",
            ),
        ] {
            let (message, part) = transform(&event).unwrap().unwrap().into_inserts();

            assert_eq!(message.session_id, "cc_s1");
            assert_eq!(message.role, role);
            assert_eq!(message.generated_at_unix_ms, NOW);
            assert_eq!(
                uuid::Uuid::parse_str(&message.message_id)
                    .unwrap()
                    .get_version_num(),
                7
            );
            assert_eq!(
                (
                    part.session_id,
                    part.message_id,
                    part.part_type,
                    part.text,
                    part.generated_at_unix_ms
                ),
                (
                    message.session_id,
                    message.message_id,
                    PartType::Text,
                    text.to_owned(),
                    NOW
                )
            );
        }
    }

    #[test]
    fn patch_message_id_derives_from_tool_use_id_with_uuid_fallback() {
        let identified = write_event(|event| {
            event.insert("tool_use_id".into(), "toolu_w1".into());
        });
        let (message, part) = transform_all(&identified).swap_remove(0);
        assert_eq!(
            (
                message.session_id.as_str(),
                message.message_id.as_str(),
                message.role
            ),
            ("cc_s1", "cc:patch:toolu_w1", MessageRole::Assistant)
        );
        assert_eq!(part.part_type, PartType::Patch);
        assert_eq!(part.message_id, message.message_id);

        let unidentified = write_event(|event| {
            event.remove("tool_use_id");
        });
        let (message, _) = transform(&unidentified).unwrap().unwrap().into_inserts();
        assert!(uuid::Uuid::parse_str(&message.message_id).is_ok());
    }

    #[test]
    fn every_stage_of_one_tool_call_shares_its_native_tool_call_id() {
        let subagent = json!({"session_id": "s1", "agent_id": "agent-7", "agent_type": "Explore"});
        let stage = |fields: Value| {
            let mut event = subagent.clone();
            event
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            event
        };
        let events = [
            stage(
                json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "toolu_1"}),
            ),
            stage(
                json!({"hook_event_name": "PostToolUseFailure", "tool_name": "Bash", "tool_use_id": "toolu_1", "error": "boom"}),
            ),
            stage(
                json!({"hook_event_name": "PostToolUse", "tool_name": "mcp__dash0__getSpans", "tool_use_id": "toolu_1"}),
            ),
            stage(json!({"hook_event_name": "PostToolBatch", "tool_calls": [
                {"tool_use_id": "toolu_1", "tool_name": "Bash"},
                {"tool_use_id": "toolu_2", "tool_name": "Read"},
            ]})),
        ];
        let write = write_event(|event| {
            event.insert("tool_use_id".into(), "toolu_1".into());
            event.insert("agent_id".into(), "agent-7".into());
            event.insert("agent_type".into(), "Explore".into());
        });

        let mut stored: Vec<_> = events
            .iter()
            .chain([&write])
            .flat_map(transform_all)
            .map(|(message, part)| {
                assert_eq!(part.message_id, message.message_id);
                (
                    message.message_id,
                    part.part_type,
                    part.tool_call_id.map(ToolCallId::into_inner),
                    part.agent_id,
                    part.agent_type,
                )
            })
            .collect();
        stored.sort_by(|left, right| left.0.cmp(&right.0));

        let shared = |message_id: &str, part_type, tool_call_id: &str| {
            (
                message_id.to_owned(),
                part_type,
                Some(tool_call_id.to_owned()),
                Some("agent-7".to_owned()),
                Some("Explore".to_owned()),
            )
        };
        assert_eq!(
            stored,
            [
                shared("cc:attempt:toolu_1", PartType::ToolCall, "toolu_1"),
                shared("cc:batch:toolu_1", PartType::ToolResult, "toolu_1"),
                shared("cc:batch:toolu_2", PartType::ToolResult, "toolu_2"),
                shared("cc:mcp:toolu_1", PartType::McpTool, "toolu_1"),
                shared("cc:patch:toolu_1", PartType::Patch, "toolu_1"),
                shared("cc:result:toolu_1", PartType::ToolResult, "toolu_1"),
                shared("cc:tool:toolu_1", PartType::ToolFailure, "toolu_1"),
            ]
        );
    }

    #[test]
    fn main_agent_parts_and_unidentified_patches_carry_only_native_metadata() {
        let (_, part) = transform(&json!({
            "hook_event_name": "PostToolUse", "session_id": "s1",
            "tool_name": "Bash", "tool_use_id": "toolu_main",
        }))
        .unwrap()
        .unwrap()
        .into_inserts();
        assert_eq!(
            (part.tool_call_id, part.agent_id, part.agent_type),
            (Some(ToolCallId::new("toolu_main")), None, None)
        );

        let unidentified = write_event(|event| {
            event.remove("tool_use_id");
            event.insert("agent_id".into(), "agent-7".into());
        });
        let (message, part) = transform(&unidentified).unwrap().unwrap().into_inserts();
        assert!(uuid::Uuid::parse_str(&message.message_id).is_ok());
        assert_eq!(
            (part.tool_call_id, part.agent_id, part.agent_type),
            (None, Some("agent-7".to_owned()), None)
        );
    }

    #[test]
    fn failures_build_tool_failure_and_turn_failure_parts() {
        let tool_failure = json!({
            "hook_event_name": "PostToolUseFailure", "session_id": "s1", "tool_name": "Bash",
            "tool_use_id": "toolu_b1", "tool_input": {"command": "npm test"},
            "error": "Exit code 1\nboom", "is_interrupt": false,
        });
        let (message, part) = transform(&tool_failure).unwrap().unwrap().into_inserts();
        assert_eq!(
            (message.message_id.as_str(), message.role, part.part_type),
            (
                "cc:tool:toolu_b1",
                MessageRole::Assistant,
                PartType::ToolFailure
            )
        );
        assert_eq!(
            serde_json::from_str::<Value>(&part.text).unwrap(),
            json!({
                "tool_use_id": "toolu_b1", "tool_name": "Bash",
                "input": {"command": "npm test"}, "input_truncated": false, "input_original_bytes": 22,
                "status": "error", "error": "Exit code 1\nboom", "truncated": false, "original_bytes": 19,
            })
        );

        let mut interrupted = tool_failure.clone();
        interrupted["is_interrupt"] = true.into();
        let (_, part) = transform(&interrupted).unwrap().unwrap().into_inserts();
        assert_eq!(
            serde_json::from_str::<Value>(&part.text).unwrap()["is_interrupt"],
            true
        );

        let turn_failure = json!({
            "hook_event_name": "StopFailure", "session_id": "s1", "error": "rate_limit",
            "error_details": "429 Too Many Requests", "last_assistant_message": "API Error: Rate limit reached",
        });
        let (message, part) = transform(&turn_failure).unwrap().unwrap().into_inserts();
        assert_eq!(
            (message.session_id.as_str(), message.role, part.part_type),
            ("cc_s1", MessageRole::Assistant, PartType::TurnFailure)
        );
        assert!(uuid::Uuid::parse_str(&message.message_id).is_ok());
        assert_eq!(
            serde_json::from_str::<Value>(&part.text).unwrap(),
            json!({
                "error": "rate_limit", "error_details": "429 Too Many Requests",
                "message": "API Error: Rate limit reached",
            })
        );
    }

    #[test]
    fn unpatchable_unidentified_writes_are_ignored_and_malformed_events_are_rejected() {
        let ignored =
            json!({"hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "Write"});
        assert_eq!(transform(&ignored).unwrap(), None);

        let rejected = [
            json!({"hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "Bash"}),
            json!({"hook_event_name": "PostToolUse", "session_id": "s1"}),
            json!({"session_id": "s1", "prompt": "hi"}),
            json!({"hook_event_name": "SessionStart", "session_id": "s1"}),
            json!({"hook_event_name": "UserPromptSubmit", "prompt": "hi"}),
            json!({"hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": " "}),
            json!({"hook_event_name": "Stop", "session_id": "s1"}),
            json!({"hook_event_name": "StopFailure", "session_id": "s1"}),
            write_event(|event| {
                event.remove("session_id");
            }),
            json!({"hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "mcp__dash0"}),
            json!({"hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "mcp__dash0__getSpans"}),
            json!({"hook_event_name": "PostToolUseFailure", "session_id": "s1", "tool_use_id": "t"}),
            json!({"hook_event_name": "PostToolUseFailure", "session_id": "s1", "tool_name": "Bash"}),
        ];
        for event in rejected {
            assert!(transform(&event).is_err(), "{event}");
        }
    }
}

#[cfg(test)]
mod remote_prompt_expansion {
    use serde_json::{json, Map, Value};

    use super::{remote_prompt_expansion_part_text, transform_claude_event, ClaudePatchEnrichment};
    use crate::services::agent_trace_export::control_plane_contract::check_part;
    use crate::services::hooks::claude_fixture::claude_fixture;

    const ID: usize = 3_074;
    const LONG: usize = 16_384;
    const TEXT_MAX: usize = 24_576;
    const MESSAGE_ID: &str = "cc:expansion:0198c0de-0000-7000-8000-000000000001";

    fn stored(fields: &Value) -> String {
        let mut part = json!({
            "expansion_type": null, "command_name": "deploy", "command_args": null,
            "command_source": null, "prompt": null, "prompt_id": null,
        });
        for (key, value) in fields.as_object().unwrap() {
            part[key] = value.clone();
        }
        part.to_string()
    }

    fn project(fields: &Value) -> Option<Value> {
        let text = remote_prompt_expansion_part_text(&stored(fields))?;
        assert_conforms(&text);
        Some(serde_json::from_str(&text).unwrap())
    }

    fn assert_conforms(text: &str) {
        let violations = check_part("prompt_expansion", MESSAGE_ID, text);
        assert!(violations.is_empty(), "{violations:?}");
        assert!(text.len() <= TEXT_MAX);
        let text: Value = serde_json::from_str(text).unwrap();
        assert_eq!(text.get("content_omitted"), None);
    }

    fn encoded(text: &str) -> usize {
        Value::from(text).to_string().len()
    }

    /// A string whose JSON encoding takes exactly `bytes` bytes and ends in
    /// `tail` (a multi-byte or escaped character).
    fn sized(bytes: usize, tail: &str) -> String {
        let text = format!("{}{tail}", "a".repeat(bytes - encoded(tail)));
        assert_eq!(encoded(&text), bytes);
        text
    }

    #[test]
    fn real_fixture_expansions_project_their_fields_and_conform() {
        for name in [
            "UserPromptExpansion-skill",
            "UserPromptExpansion-slash_command",
        ] {
            let event = claude_fixture(name);
            let part = transform_claude_event(
                event.as_object().unwrap(),
                ClaudePatchEnrichment::default(),
                1,
            )
            .unwrap()
            .pop()
            .unwrap()
            .into_inserts()
            .1;
            let text = remote_prompt_expansion_part_text(&part.text)
                .unwrap_or_else(|| panic!("{name} should project"));
            assert_conforms(&text);

            let expected: Map<String, Value> = [
                "expansion_type",
                "command_name",
                "command_args",
                "command_source",
                "prompt",
                "prompt_id",
            ]
            .into_iter()
            .filter_map(|key| Some((key.to_owned(), event.get(key)?.clone())))
            .collect();
            assert_eq!(
                serde_json::from_str::<Value>(&text).unwrap(),
                Value::Object(expected),
                "{name}"
            );
        }
    }

    #[test]
    fn null_optional_fields_and_an_empty_prompt_are_omitted() {
        assert_eq!(
            project(&json!({"prompt": ""})).unwrap(),
            json!({"command_name": "deploy"})
        );
        assert_eq!(
            project(&json!({"command_args": "", "prompt": "p"})).unwrap(),
            json!({"command_name": "deploy", "command_args": "", "prompt": "p"})
        );
    }

    #[test]
    fn prompt_and_command_args_are_cut_to_the_long_bound_at_character_boundaries() {
        for tail in ["é", "€", "\"", "\u{01}"] {
            for field in ["prompt", "command_args"] {
                let at_bound = sized(LONG, tail);
                let projected = project(&json!({ field: at_bound })).unwrap();
                assert_eq!(projected[field], at_bound.as_str());

                let over_bound = format!("{at_bound}b");
                let projected = project(&json!({ field: over_bound })).unwrap();
                assert_eq!(projected[field], at_bound.as_str());

                let cut_inside = format!("{}{tail}", "a".repeat(LONG - encoded(tail) + 1));
                let projected = project(&json!({ field: cut_inside })).unwrap();
                let kept = projected[field].as_str().unwrap();
                assert_eq!(kept, "a".repeat(LONG - encoded(tail) + 1));
                assert!(encoded(kept) <= LONG);
            }
        }
    }

    #[test]
    fn whole_text_is_shrunk_to_the_part_bound_from_the_largest_content_field() {
        let base = stored(&json!({"command_args": "", "prompt": "x"}));
        let base_len = remote_prompt_expansion_part_text(&base).unwrap().len();
        let args_len = LONG - 2;
        let prompt_len = TEXT_MAX - base_len + 1 - args_len;
        assert!(prompt_len < args_len);

        let fits = json!({"command_args": "a".repeat(args_len), "prompt": "p".repeat(prompt_len)});
        let projected = remote_prompt_expansion_part_text(&stored(&fits)).unwrap();
        let mut expected = fits.clone();
        expected["command_name"] = "deploy".into();
        assert_eq!(serde_json::from_str::<Value>(&projected).unwrap(), expected);

        let one_over =
            json!({"command_args": "a".repeat(args_len), "prompt": "p".repeat(prompt_len + 1)});
        let projected = project(&one_over).unwrap();
        assert_eq!(projected["prompt"], "p".repeat(prompt_len + 1).as_str());
        assert_eq!(projected["command_args"], "a".repeat(args_len - 1).as_str());

        let both_long = json!({
            "command_args": "€".repeat(LONG), "prompt": "\"".repeat(LONG),
            "expansion_type": "e".repeat(ID - 2), "command_source": "s".repeat(ID - 2),
            "prompt_id": "i".repeat(ID - 2),
        });
        let projected = project(&both_long).unwrap();
        for key in ["expansion_type", "command_source", "prompt_id"] {
            assert_eq!(projected[key], both_long[key], "{key}");
        }
        let kept = ["command_args", "prompt"].map(|key| {
            let kept = projected[key].as_str().unwrap();
            assert!(both_long[key].as_str().unwrap().starts_with(kept), "{key}");
            assert!(!kept.is_empty(), "{key}");
            encoded(kept)
        });
        assert!(kept[0].abs_diff(kept[1]) <= 3, "{kept:?}");
    }

    #[test]
    fn id_bounds_withhold_the_part_or_omit_the_optional_field() {
        let at_bound = "n".repeat(ID - 2);
        let over_bound = "n".repeat(ID - 1);
        assert_eq!(
            project(&json!({"command_name": at_bound})).unwrap()["command_name"],
            at_bound.as_str()
        );
        for command_name in [over_bound.as_str(), ""] {
            assert_eq!(
                remote_prompt_expansion_part_text(&stored(
                    &json!({ "command_name": command_name })
                )),
                None
            );
        }
        for key in ["expansion_type", "command_source", "prompt_id"] {
            assert_eq!(
                project(&json!({ key: at_bound })).unwrap()[key],
                at_bound.as_str()
            );
            for value in [over_bound.as_str(), ""] {
                assert_eq!(
                    project(&json!({ key: value })).unwrap().get(key),
                    None,
                    "{key}"
                );
            }
        }
    }

    #[test]
    fn unprojectable_rows_are_withheld() {
        let mut unknown = serde_json::from_str::<Value>(&stored(&json!({}))).unwrap();
        unknown["future_field"] = "secret".into();
        let mut omitted = serde_json::from_str::<Value>(&stored(&json!({}))).unwrap();
        omitted["content_omitted"] = true.into();
        let mut missing = serde_json::from_str::<Value>(&stored(&json!({}))).unwrap();
        missing.as_object_mut().unwrap().remove("prompt_id");
        let mut wrong_kind = serde_json::from_str::<Value>(&stored(&json!({}))).unwrap();
        wrong_kind["prompt"] = 1.into();

        for text in [
            "not json".to_owned(),
            unknown.to_string(),
            omitted.to_string(),
            missing.to_string(),
            wrong_kind.to_string(),
            json!({"command_name": null}).to_string(),
        ] {
            assert_eq!(remote_prompt_expansion_part_text(&text), None, "{text}");
        }
    }
}
