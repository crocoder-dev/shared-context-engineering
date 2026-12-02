use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::services::patch::{ParsedPatch, PatchAttribution};
use crate::services::structured_patch::{build_claude_post_tool_use_patch, PatchBuildResult};

use super::claude_model_resolver::ClaudeModelEvidence;
use super::conversation_trace::{
    conversation_trace_validation_error, non_empty_string, required_non_empty_string_field,
    CONVERSATION_TRACE_MESSAGE_PART_UPDATED, CONVERSATION_TRACE_MESSAGE_UPDATED,
};
use super::diff_trace::extract_direct_claude_model_id;
use super::mcp_tool_part::{McpToolPart, McpToolPartError, MCP_TOOL_NAME_PREFIX};
use super::runtime::{
    current_unix_time_ms, prefixed_conversation_trace_session_id, CLAUDE_TOOL_NAME,
};

pub(crate) fn transform_claude_user_prompt_submit(
    payload: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>> {
    transform_claude_user_prompt_submit_with(
        payload,
        || {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let ts = uuid::Timestamp::from_unix(uuid::NoContext, now.as_secs(), now.subsec_nanos());
            uuid::Uuid::new_v7(ts)
        },
        || current_unix_time_ms().unwrap_or(0),
    )
}

pub(crate) fn transform_claude_user_prompt_submit_with<G, T>(
    payload: &serde_json::Map<String, Value>,
    generate_message_id: G,
    generate_timestamp_ms: T,
) -> Result<Vec<Value>>
where
    G: FnOnce() -> uuid::Uuid,
    T: FnOnce() -> i64,
{
    let event_name = required_non_empty_string_field(
        payload,
        "hook_event_name",
        conversation_trace_validation_error,
    )?;

    if event_name != "UserPromptSubmit" {
        let raw_content = serde_json::to_string(payload).unwrap_or_default();
        bail!(conversation_trace_validation_error(&format!(
            "unsupported Claude hook event '{event_name}': only 'UserPromptSubmit' is supported. Raw event: {raw_content}"
        )));
    }

    let session_id = required_non_empty_string_field(
        payload,
        "session_id",
        conversation_trace_validation_error,
    )?;
    let prompt =
        required_non_empty_string_field(payload, "prompt", conversation_trace_validation_error)?;

    let message_id = generate_message_id().to_string();
    let generated_at_unix_ms = generate_timestamp_ms();

    Ok(vec![
        json!({
            "type": CONVERSATION_TRACE_MESSAGE_UPDATED,
            "session_id": session_id,
            "message_id": message_id,
            "role": "user",
            "generated_at_unix_ms": generated_at_unix_ms,
        }),
        json!({
            "type": CONVERSATION_TRACE_MESSAGE_PART_UPDATED,
            "session_id": session_id,
            "message_id": message_id,
            "part_type": "text",
            "text": prompt,
            "generated_at_unix_ms": generated_at_unix_ms,
        }),
    ])
}

pub(crate) fn transform_claude_stop(
    payload: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>> {
    transform_claude_stop_with(
        payload,
        || {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let ts = uuid::Timestamp::from_unix(uuid::NoContext, now.as_secs(), now.subsec_nanos());
            uuid::Uuid::new_v7(ts)
        },
        || current_unix_time_ms().unwrap_or(0),
    )
}

pub(crate) fn transform_claude_stop_with<G, T>(
    payload: &serde_json::Map<String, Value>,
    generate_message_id: G,
    generate_timestamp_ms: T,
) -> Result<Vec<Value>>
where
    G: FnOnce() -> uuid::Uuid,
    T: FnOnce() -> i64,
{
    let event_name = required_non_empty_string_field(
        payload,
        "hook_event_name",
        conversation_trace_validation_error,
    )?;

    if event_name != "Stop" {
        let raw_content = serde_json::to_string(payload).unwrap_or_default();
        bail!(conversation_trace_validation_error(&format!(
            "unsupported Claude hook event '{event_name}': only 'Stop' is supported. Raw event: {raw_content}"
        )));
    }

    let session_id = required_non_empty_string_field(
        payload,
        "session_id",
        conversation_trace_validation_error,
    )?;
    let last_assistant_message = required_non_empty_string_field(
        payload,
        "last_assistant_message",
        conversation_trace_validation_error,
    )?;

    let message_id = generate_message_id().to_string();
    let generated_at_unix_ms = generate_timestamp_ms();

    Ok(vec![
        json!({
            "type": CONVERSATION_TRACE_MESSAGE_UPDATED,
            "session_id": session_id,
            "message_id": message_id,
            "role": "assistant",
            "generated_at_unix_ms": generated_at_unix_ms,
        }),
        json!({
            "type": CONVERSATION_TRACE_MESSAGE_PART_UPDATED,
            "session_id": session_id,
            "message_id": message_id,
            "part_type": "text",
            "text": last_assistant_message,
            "generated_at_unix_ms": generated_at_unix_ms,
        }),
    ])
}
pub(crate) fn transform_claude_post_tool_use(
    payload: &serde_json::Map<String, Value>,
    enrichment: ClaudePatchEnrichment,
) -> Result<Vec<Value>> {
    transform_claude_post_tool_use_with(
        payload,
        enrichment,
        || {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let ts = uuid::Timestamp::from_unix(uuid::NoContext, now.as_secs(), now.subsec_nanos());
            uuid::Uuid::new_v7(ts)
        },
        || current_unix_time_ms().unwrap_or(0),
    )
}

pub(crate) fn transform_claude_post_tool_use_with<G, T>(
    payload: &serde_json::Map<String, Value>,
    enrichment: ClaudePatchEnrichment,
    generate_message_id: G,
    generate_timestamp_ms: T,
) -> Result<Vec<Value>>
where
    G: FnOnce() -> uuid::Uuid,
    T: FnOnce() -> i64,
{
    let event_name = required_non_empty_string_field(
        payload,
        "hook_event_name",
        conversation_trace_validation_error,
    )?;

    if event_name != "PostToolUse" {
        let raw_content = serde_json::to_string(payload).unwrap_or_default();
        bail!(conversation_trace_validation_error(&format!(
            "unsupported Claude hook event '{event_name}': only 'PostToolUse' is supported. Raw event: {raw_content}"
        )));
    }

    let tool_name = payload
        .get("tool_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if tool_name.starts_with(MCP_TOOL_NAME_PREFIX) {
        return claude_mcp_tool_items(
            payload,
            |tool_use_id| {
                McpToolPart::success(
                    tool_use_id,
                    tool_name.to_owned(),
                    payload.get("tool_input").cloned().unwrap_or(Value::Null),
                    payload.get("tool_response").cloned().unwrap_or(Value::Null),
                )
            },
            generate_message_id,
            generate_timestamp_ms,
        );
    }
    if tool_name != "Write" && tool_name != "Edit" {
        return Ok(vec![]);
    }

    let session_id = required_non_empty_string_field(
        payload,
        "session_id",
        conversation_trace_validation_error,
    )?;

    let message_id = generate_message_id().to_string();
    let generated_at_unix_ms = generate_timestamp_ms();

    match build_claude_post_tool_use_patch(payload) {
        PatchBuildResult::Built(mut parsed_patch) => {
            attribute_claude_patch(
                &mut parsed_patch,
                &prefixed_conversation_trace_session_id(CLAUDE_TOOL_NAME, &session_id),
                enrichment,
            );
            let text = serde_json::to_string(&parsed_patch)?;
            let items = vec![
                json!({
                    "type": CONVERSATION_TRACE_MESSAGE_UPDATED,
                    "session_id": session_id,
                    "message_id": message_id,
                    "role": "assistant",
                    "generated_at_unix_ms": generated_at_unix_ms,
                }),
                json!({
                    "type": CONVERSATION_TRACE_MESSAGE_PART_UPDATED,
                    "session_id": session_id,
                    "message_id": message_id,
                    "part_type": "patch",
                    "text": text,
                    "generated_at_unix_ms": generated_at_unix_ms,
                }),
            ];
            Ok(items)
        }
        PatchBuildResult::Skipped(_) => Ok(vec![]),
    }
}
pub(crate) fn transform_claude_post_tool_use_failure(
    payload: &serde_json::Map<String, Value>,
) -> Result<Vec<Value>> {
    transform_claude_post_tool_use_failure_with(
        payload,
        || {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let ts = uuid::Timestamp::from_unix(uuid::NoContext, now.as_secs(), now.subsec_nanos());
            uuid::Uuid::new_v7(ts)
        },
        || current_unix_time_ms().unwrap_or(0),
    )
}

pub(crate) fn transform_claude_post_tool_use_failure_with<G, T>(
    payload: &serde_json::Map<String, Value>,
    generate_message_id: G,
    generate_timestamp_ms: T,
) -> Result<Vec<Value>>
where
    G: FnOnce() -> uuid::Uuid,
    T: FnOnce() -> i64,
{
    let event_name = required_non_empty_string_field(
        payload,
        "hook_event_name",
        conversation_trace_validation_error,
    )?;

    if event_name != "PostToolUseFailure" {
        let raw_content = serde_json::to_string(payload).unwrap_or_default();
        bail!(conversation_trace_validation_error(&format!(
            "unsupported Claude hook event '{event_name}': only 'PostToolUseFailure' is supported. Raw event: {raw_content}"
        )));
    }

    let tool_name = payload
        .get("tool_name")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if !tool_name.starts_with(MCP_TOOL_NAME_PREFIX) {
        return Ok(vec![]);
    }

    claude_mcp_tool_items(
        payload,
        |tool_use_id| {
            McpToolPart::failure(
                tool_use_id,
                tool_name.to_owned(),
                payload.get("tool_input").cloned().unwrap_or(Value::Null),
                payload
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            )
        },
        generate_message_id,
        generate_timestamp_ms,
    )
}

/// Returns no items when `session_id` or `tool_use_id` is missing, so the hook
/// stays fail-open for events that cannot be matched to a tool call.
fn claude_mcp_tool_items<B, G, T>(
    payload: &serde_json::Map<String, Value>,
    build_part: B,
    generate_message_id: G,
    generate_timestamp_ms: T,
) -> Result<Vec<Value>>
where
    B: FnOnce(String) -> Result<McpToolPart, McpToolPartError>,
    G: FnOnce() -> uuid::Uuid,
    T: FnOnce() -> i64,
{
    let trimmed_field = |key: &str| {
        non_empty_string(payload.get(key))
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let (Some(session_id), Some(tool_use_id)) =
        (trimmed_field("session_id"), trimmed_field("tool_use_id"))
    else {
        return Ok(vec![]);
    };

    let part = build_part(tool_use_id.to_owned())?;
    let text = part.to_part_text()?;

    let message_id = generate_message_id().to_string();
    let generated_at_unix_ms = generate_timestamp_ms();

    Ok(vec![
        json!({
            "type": CONVERSATION_TRACE_MESSAGE_UPDATED,
            "session_id": session_id,
            "message_id": message_id,
            "role": "assistant",
            "generated_at_unix_ms": generated_at_unix_ms,
        }),
        json!({
            "type": CONVERSATION_TRACE_MESSAGE_PART_UPDATED,
            "session_id": session_id,
            "message_id": message_id,
            "part_type": "mcp_tool",
            "text": text,
            "generated_at_unix_ms": generated_at_unix_ms,
        }),
    ])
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

pub(crate) fn claude_patch_evidence(
    payload: &serde_json::Map<String, Value>,
) -> Option<ClaudePatchEvidence> {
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
    use serde_json::{json, Value};

    use super::{
        transform_claude_post_tool_use_failure_with, transform_claude_post_tool_use_with,
        ClaudePatchEnrichment,
    };
    use crate::services::hooks::mcp_tool_part::MCP_TOOL_PAYLOAD_BYTE_BUDGET;

    const MESSAGE_ID: &str = "0190f5a0-0000-7000-8000-000000000001";
    const GENERATED_AT_MS: i64 = 1_700_000_000_000;

    fn transform(payload: &Value) -> Vec<Value> {
        transform_claude_post_tool_use_with(
            payload.as_object().expect("payload object"),
            ClaudePatchEnrichment::default(),
            || uuid::Uuid::parse_str(MESSAGE_ID).expect("uuid"),
            || GENERATED_AT_MS,
        )
        .expect("PostToolUse transform succeeds")
    }

    fn mcp_post_tool_use(tool_response: &Value) -> Value {
        json!({
            "hook_event_name": "PostToolUse",
            "session_id": "sess-1",
            "tool_use_id": "toolu_mcp_1",
            "tool_name": "mcp__dash0__getSpans",
            "tool_input": {"service": "api", "limit": 5},
            "tool_response": tool_response,
        })
    }

    fn part_text(items: &[Value]) -> Value {
        serde_json::from_str(items[1]["text"].as_str().expect("part text"))
            .expect("mcp_tool text is JSON")
    }

    #[test]
    fn mcp_post_tool_use_emits_assistant_message_and_mcp_tool_part() {
        let items = transform(&mcp_post_tool_use(&json!({"spans": [{"id": "s1"}]})));

        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0],
            json!({
                "type": "message",
                "session_id": "sess-1",
                "message_id": MESSAGE_ID,
                "role": "assistant",
                "generated_at_unix_ms": GENERATED_AT_MS,
            })
        );
        assert_eq!(items[1]["type"], "message.part");
        assert_eq!(items[1]["session_id"], "sess-1");
        assert_eq!(items[1]["message_id"], MESSAGE_ID);
        assert_eq!(items[1]["part_type"], "mcp_tool");
        assert_eq!(items[1]["generated_at_unix_ms"], GENERATED_AT_MS);
        assert_eq!(
            part_text(&items),
            json!({
                "tool_use_id": "toolu_mcp_1",
                "tool_name": "mcp__dash0__getSpans",
                "server": "dash0",
                "tool": "getSpans",
                "status": "success",
                "input": {"service": "api", "limit": 5},
                "response": {"spans": [{"id": "s1"}]},
                "truncated": false,
                "original_bytes": 23,
            })
        );
    }

    #[test]
    fn mcp_post_tool_use_truncates_oversized_response() {
        let response = json!({"blob": "é".repeat(MCP_TOOL_PAYLOAD_BYTE_BUDGET)});
        let original_bytes = response.to_string().len();

        let text = part_text(&transform(&mcp_post_tool_use(&response)));

        assert_eq!(text["truncated"], true);
        assert_eq!(text["original_bytes"], original_bytes);
        let stored = text["response"]
            .as_str()
            .expect("truncated response is a string");
        assert!(stored.len() <= MCP_TOOL_PAYLOAD_BYTE_BUDGET);
        assert!(stored.starts_with("{\"blob\":\"é"));
    }

    #[test]
    fn mcp_post_tool_use_without_tool_input_or_response_stores_nulls() {
        let mut payload = mcp_post_tool_use(&Value::Null);
        let object = payload.as_object_mut().unwrap();
        object.remove("tool_input");
        object.remove("tool_response");

        let text = part_text(&transform(&payload));

        assert_eq!(text["input"], Value::Null);
        assert_eq!(text["response"], Value::Null);
    }

    #[test]
    fn mcp_post_tool_use_without_tool_use_id_produces_no_items() {
        for tool_use_id in [None, Some(""), Some("   ")] {
            let mut payload = mcp_post_tool_use(&json!({}));
            let object = payload.as_object_mut().unwrap();
            match tool_use_id {
                Some(value) => object.insert("tool_use_id".into(), value.into()),
                None => object.remove("tool_use_id"),
            };

            assert!(
                transform(&payload).is_empty(),
                "tool_use_id {tool_use_id:?}"
            );
        }
    }

    #[test]
    fn mcp_post_tool_use_without_session_id_produces_no_items() {
        let mut payload = mcp_post_tool_use(&json!({}));
        payload.as_object_mut().unwrap().remove("session_id");

        assert!(transform(&payload).is_empty());
    }

    #[test]
    fn built_in_non_mutating_tools_produce_no_items() {
        for tool_name in ["Read", "Bash", "Grep", "mcp_like_but_not_prefixed"] {
            let mut payload = mcp_post_tool_use(&json!({}));
            payload["tool_name"] = Value::from(tool_name);

            assert!(transform(&payload).is_empty(), "{tool_name}");
        }
    }

    #[test]
    fn write_and_edit_still_produce_patch_parts() {
        for fixture in [
            include_str!(
                "../structured_patch/fixtures/write_create_simple/claude-post-tool-use.json"
            ),
            include_str!("../structured_patch/fixtures/edit_single_hunk/claude-post-tool-use.json"),
        ] {
            let payload: Value = serde_json::from_str(fixture).expect("fixture JSON");

            let items = transform(&payload);

            assert_eq!(items.len(), 2, "{}", payload["tool_name"]);
            assert_eq!(items[0]["role"], "assistant");
            assert_eq!(items[1]["part_type"], "patch");
        }
    }

    fn transform_failure(payload: &Value) -> Vec<Value> {
        transform_claude_post_tool_use_failure_with(
            payload.as_object().expect("payload object"),
            || uuid::Uuid::parse_str(MESSAGE_ID).expect("uuid"),
            || GENERATED_AT_MS,
        )
        .expect("PostToolUseFailure transform succeeds")
    }

    fn mcp_post_tool_use_failure(error: &str) -> Value {
        json!({
            "hook_event_name": "PostToolUseFailure",
            "session_id": "sess-1",
            "tool_use_id": "toolu_mcp_2",
            "tool_name": "mcp__dash0__getSpans",
            "tool_input": {"service": "api", "limit": 5},
            "error": error,
        })
    }

    #[test]
    fn mcp_post_tool_use_failure_emits_assistant_message_and_error_mcp_tool_part() {
        let items = transform_failure(&mcp_post_tool_use_failure("upstream timeout"));

        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0],
            json!({
                "type": "message",
                "session_id": "sess-1",
                "message_id": MESSAGE_ID,
                "role": "assistant",
                "generated_at_unix_ms": GENERATED_AT_MS,
            })
        );
        assert_eq!(items[1]["type"], "message.part");
        assert_eq!(items[1]["session_id"], "sess-1");
        assert_eq!(items[1]["message_id"], MESSAGE_ID);
        assert_eq!(items[1]["part_type"], "mcp_tool");
        assert_eq!(items[1]["generated_at_unix_ms"], GENERATED_AT_MS);
        assert_eq!(
            part_text(&items),
            json!({
                "tool_use_id": "toolu_mcp_2",
                "tool_name": "mcp__dash0__getSpans",
                "server": "dash0",
                "tool": "getSpans",
                "status": "error",
                "input": {"service": "api", "limit": 5},
                "error": "upstream timeout",
                "truncated": false,
                "original_bytes": 16,
            })
        );
    }

    #[test]
    fn mcp_post_tool_use_failure_without_error_stores_empty_error() {
        let mut payload = mcp_post_tool_use_failure("");
        let text = part_text(&transform_failure(&payload));
        assert_eq!(text["error"], "");

        payload.as_object_mut().unwrap().remove("error");
        payload.as_object_mut().unwrap().remove("tool_input");
        let text = part_text(&transform_failure(&payload));
        assert_eq!(text["status"], "error");
        assert_eq!(text["error"], "");
        assert_eq!(text["input"], Value::Null);
    }

    #[test]
    fn mcp_post_tool_use_failure_truncates_oversized_error() {
        let error = "é".repeat(MCP_TOOL_PAYLOAD_BYTE_BUDGET);

        let text = part_text(&transform_failure(&mcp_post_tool_use_failure(&error)));

        assert_eq!(text["truncated"], true);
        assert_eq!(text["original_bytes"], error.len());
        let stored = text["error"].as_str().expect("error is a string");
        assert!(stored.len() <= MCP_TOOL_PAYLOAD_BYTE_BUDGET);
        assert!(stored.starts_with('é'));
    }

    #[test]
    fn mcp_post_tool_use_failure_without_ids_produces_no_items() {
        for key in ["tool_use_id", "session_id"] {
            let mut payload = mcp_post_tool_use_failure("boom");
            payload.as_object_mut().unwrap().remove(key);

            assert!(transform_failure(&payload).is_empty(), "missing {key}");
        }
    }

    #[test]
    fn non_mcp_post_tool_use_failure_produces_no_items() {
        for tool_name in ["Bash", "Write", "Edit", "Read"] {
            let mut payload = mcp_post_tool_use_failure("boom");
            payload["tool_name"] = Value::from(tool_name);

            assert!(transform_failure(&payload).is_empty(), "{tool_name}");
        }
    }
}
