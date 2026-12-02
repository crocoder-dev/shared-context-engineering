use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) const MCP_TOOL_NAME_PREFIX: &str = "mcp__";
const MCP_TOOL_NAME_SEPARATOR: &str = "__";

pub(crate) const MCP_TOOL_PAYLOAD_BYTE_BUDGET: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum McpToolStatus {
    Success,
    Error,
}

/// Text contract of an `mcp_tool` conversation part.
///
/// `response` is present only for `success` and `error` only for `error`.
/// When `truncated` is true, the payload field holds the serialized original cut
/// to [`MCP_TOOL_PAYLOAD_BYTE_BUDGET`] bytes, and `original_bytes` is the
/// serialized size before the cut.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpToolPart {
    pub tool_use_id: String,
    pub tool_name: String,
    pub server: String,
    pub tool: String,
    pub status: McpToolStatus,
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub truncated: bool,
    pub original_bytes: u64,
}

#[derive(Debug)]
pub(crate) enum McpToolPartError {
    InvalidJson(serde_json::Error),
    EmptyToolUseId,
    NotAnMcpToolName {
        tool_name: String,
    },
    ServerToolMismatch {
        tool_name: String,
        server: String,
        tool: String,
    },
    MissingResponse,
    MissingError,
    UnexpectedResponse,
    UnexpectedError,
    TruncatedPayloadNotString,
}

impl std::fmt::Display for McpToolPartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidJson(error) => {
                write!(f, "mcp_tool part text is not a valid mcp_tool JSON object: {error}")
            }
            Self::EmptyToolUseId => write!(f, "mcp_tool part 'tool_use_id' must be non-empty"),
            Self::NotAnMcpToolName { tool_name } => write!(
                f,
                "mcp_tool part 'tool_name' '{tool_name}' must start with '{MCP_TOOL_NAME_PREFIX}'"
            ),
            Self::ServerToolMismatch {
                tool_name,
                server,
                tool,
            } => write!(
                f,
                "mcp_tool part 'server' '{server}' and 'tool' '{tool}' do not match 'tool_name' '{tool_name}'"
            ),
            Self::MissingResponse => {
                write!(f, "mcp_tool part with status 'success' must carry 'response'")
            }
            Self::MissingError => write!(f, "mcp_tool part with status 'error' must carry 'error'"),
            Self::UnexpectedResponse => {
                write!(f, "mcp_tool part with status 'error' must not carry 'response'")
            }
            Self::UnexpectedError => {
                write!(f, "mcp_tool part with status 'success' must not carry 'error'")
            }
            Self::TruncatedPayloadNotString => write!(
                f,
                "mcp_tool part with 'truncated' true must carry its 'response' as a string"
            ),
        }
    }
}

impl std::error::Error for McpToolPartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidJson(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BoundedPayload<T> {
    pub value: T,
    pub truncated: bool,
    pub original_bytes: u64,
}

impl McpToolPart {
    pub(crate) fn success(
        tool_use_id: String,
        tool_name: String,
        input: Value,
        response: Value,
    ) -> Result<Self, McpToolPartError> {
        let bounded = bound_mcp_tool_response(response);
        Self::new(
            tool_use_id,
            tool_name,
            McpToolStatus::Success,
            input,
            (Some(bounded.value), None),
            bounded.truncated,
            bounded.original_bytes,
        )
    }

    pub(crate) fn failure(
        tool_use_id: String,
        tool_name: String,
        input: Value,
        error: String,
    ) -> Result<Self, McpToolPartError> {
        let bounded = bound_mcp_tool_error(error);
        Self::new(
            tool_use_id,
            tool_name,
            McpToolStatus::Error,
            input,
            (None, Some(bounded.value)),
            bounded.truncated,
            bounded.original_bytes,
        )
    }

    fn new(
        tool_use_id: String,
        tool_name: String,
        status: McpToolStatus,
        input: Value,
        (response, error): (Option<Value>, Option<String>),
        truncated: bool,
        original_bytes: u64,
    ) -> Result<Self, McpToolPartError> {
        let (server, tool) =
            split_mcp_tool_name(&tool_name).ok_or_else(|| McpToolPartError::NotAnMcpToolName {
                tool_name: tool_name.clone(),
            })?;
        let part = Self {
            server: server.to_owned(),
            tool: tool.to_owned(),
            tool_use_id,
            tool_name,
            status,
            input,
            response,
            error,
            truncated,
            original_bytes,
        };
        part.validate()?;
        Ok(part)
    }

    pub(crate) fn parse(text: &str) -> Result<Self, McpToolPartError> {
        let part: Self = serde_json::from_str(text).map_err(McpToolPartError::InvalidJson)?;
        part.validate()?;
        Ok(part)
    }

    pub(crate) fn to_part_text(&self) -> Result<String, McpToolPartError> {
        serde_json::to_string(self).map_err(McpToolPartError::InvalidJson)
    }

    fn validate(&self) -> Result<(), McpToolPartError> {
        if self.tool_use_id.trim().is_empty() {
            return Err(McpToolPartError::EmptyToolUseId);
        }

        let (server, tool) = split_mcp_tool_name(&self.tool_name).ok_or_else(|| {
            McpToolPartError::NotAnMcpToolName {
                tool_name: self.tool_name.clone(),
            }
        })?;
        if server != self.server || tool != self.tool {
            return Err(McpToolPartError::ServerToolMismatch {
                tool_name: self.tool_name.clone(),
                server: self.server.clone(),
                tool: self.tool.clone(),
            });
        }

        match self.status {
            McpToolStatus::Success => {
                if self.error.is_some() {
                    return Err(McpToolPartError::UnexpectedError);
                }
                let response = self
                    .response
                    .as_ref()
                    .ok_or(McpToolPartError::MissingResponse)?;
                if self.truncated && !response.is_string() {
                    return Err(McpToolPartError::TruncatedPayloadNotString);
                }
            }
            McpToolStatus::Error => {
                if self.response.is_some() {
                    return Err(McpToolPartError::UnexpectedResponse);
                }
                if self.error.is_none() {
                    return Err(McpToolPartError::MissingError);
                }
            }
        }

        Ok(())
    }
}

/// Splits `mcp__<server>__<tool>` at the first `__` after the prefix.
///
/// A name without a further `__` keeps the whole remainder as the server and
/// an empty tool. Returns `None` for names without the `mcp__` prefix.
pub(crate) fn split_mcp_tool_name(tool_name: &str) -> Option<(&str, &str)> {
    let remainder = tool_name.strip_prefix(MCP_TOOL_NAME_PREFIX)?;
    Some(
        remainder
            .split_once(MCP_TOOL_NAME_SEPARATOR)
            .unwrap_or((remainder, "")),
    )
}

pub(crate) fn bound_mcp_tool_response(response: Value) -> BoundedPayload<Value> {
    let serialized = response.to_string();
    let original_bytes = byte_count(&serialized);
    if serialized.len() <= MCP_TOOL_PAYLOAD_BYTE_BUDGET {
        return BoundedPayload {
            value: response,
            truncated: false,
            original_bytes,
        };
    }

    BoundedPayload {
        value: Value::String(prefix_within_byte_budget(&serialized).to_owned()),
        truncated: true,
        original_bytes,
    }
}

pub(crate) fn bound_mcp_tool_error(error: String) -> BoundedPayload<String> {
    let original_bytes = byte_count(&error);
    if error.len() <= MCP_TOOL_PAYLOAD_BYTE_BUDGET {
        return BoundedPayload {
            value: error,
            truncated: false,
            original_bytes,
        };
    }

    BoundedPayload {
        value: prefix_within_byte_budget(&error).to_owned(),
        truncated: true,
        original_bytes,
    }
}

fn prefix_within_byte_budget(text: &str) -> &str {
    let mut end = MCP_TOOL_PAYLOAD_BYTE_BUDGET.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn byte_count(text: &str) -> u64 {
    u64::try_from(text.len()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::{
        bound_mcp_tool_error, bound_mcp_tool_response, split_mcp_tool_name, McpToolPart,
        McpToolPartError, McpToolStatus, MCP_TOOL_PAYLOAD_BYTE_BUDGET,
    };

    fn json_string_of_serialized_len(len: usize) -> Value {
        Value::String("a".repeat(len - 2))
    }

    #[test]
    fn split_mcp_tool_name_splits_server_and_tool() {
        assert_eq!(
            split_mcp_tool_name("mcp__dash0__getSpans"),
            Some(("dash0", "getSpans"))
        );
    }

    #[test]
    fn split_mcp_tool_name_splits_at_first_separator_only() {
        assert_eq!(
            split_mcp_tool_name("mcp__claude_ai_Claude_Docs__batch__v2"),
            Some(("claude_ai_Claude_Docs", "batch__v2"))
        );
    }

    #[test]
    fn split_mcp_tool_name_without_tool_keeps_remainder_as_server() {
        assert_eq!(split_mcp_tool_name("mcp__dash0"), Some(("dash0", "")));
    }

    #[test]
    fn split_mcp_tool_name_rejects_non_mcp_names() {
        assert_eq!(split_mcp_tool_name("Write"), None);
        assert_eq!(split_mcp_tool_name("mcp_dash0__getSpans"), None);
    }

    #[test]
    fn bound_response_under_budget_keeps_original_value() {
        let response = json!({"spans": [1, 2, 3]});
        let bounded = bound_mcp_tool_response(response.clone());
        assert_eq!(bounded.value, response);
        assert!(!bounded.truncated);
        assert_eq!(bounded.original_bytes, 17);
    }

    #[test]
    fn bound_response_exactly_at_budget_keeps_original_value() {
        let response = json_string_of_serialized_len(MCP_TOOL_PAYLOAD_BYTE_BUDGET);
        let bounded = bound_mcp_tool_response(response.clone());
        assert_eq!(bounded.value, response);
        assert!(!bounded.truncated);
        assert_eq!(bounded.original_bytes, 16_384);
    }

    #[test]
    fn bound_response_over_budget_stores_cut_serialized_string() {
        let response = json_string_of_serialized_len(MCP_TOOL_PAYLOAD_BYTE_BUDGET + 1);
        let serialized = response.to_string();
        let bounded = bound_mcp_tool_response(response);
        assert!(bounded.truncated);
        assert_eq!(bounded.original_bytes, 16_385);
        let Value::String(stored) = bounded.value else {
            panic!("truncated response must be stored as a string");
        };
        assert_eq!(stored.len(), MCP_TOOL_PAYLOAD_BYTE_BUDGET);
        assert_eq!(stored, serialized[..MCP_TOOL_PAYLOAD_BYTE_BUDGET]);
    }

    #[test]
    fn bound_error_cuts_multibyte_text_at_char_boundary() {
        let error = format!("{}é", "a".repeat(MCP_TOOL_PAYLOAD_BYTE_BUDGET - 1));
        assert_eq!(error.len(), MCP_TOOL_PAYLOAD_BYTE_BUDGET + 1);

        let bounded = bound_mcp_tool_error(error);

        assert!(bounded.truncated);
        assert_eq!(bounded.original_bytes, 16_385);
        assert_eq!(bounded.value.len(), MCP_TOOL_PAYLOAD_BYTE_BUDGET - 1);
        assert!(bounded.value.chars().all(|character| character == 'a'));
    }

    #[test]
    fn bound_response_cuts_multibyte_serialization_at_char_boundary() {
        let response = Value::String(format!("{}€", "a".repeat(MCP_TOOL_PAYLOAD_BYTE_BUDGET - 2)));
        let bounded = bound_mcp_tool_response(response);

        assert!(bounded.truncated);
        let Value::String(stored) = bounded.value else {
            panic!("truncated response must be stored as a string");
        };
        assert_eq!(stored.len(), MCP_TOOL_PAYLOAD_BYTE_BUDGET - 1);
        assert!(!stored.contains('€'));
    }

    #[test]
    fn bound_error_within_budget_is_unchanged() {
        let bounded = bound_mcp_tool_error(String::from("upstream timeout"));
        assert_eq!(bounded.value, "upstream timeout");
        assert!(!bounded.truncated);
        assert_eq!(bounded.original_bytes, 16);
    }

    #[test]
    fn success_part_round_trips_through_parse() {
        let part = McpToolPart::success(
            String::from("toolu_1"),
            String::from("mcp__dash0__getSpans"),
            json!({"service": "api"}),
            json!({"spans": []}),
        )
        .expect("valid success part");

        assert_eq!(part.server, "dash0");
        assert_eq!(part.tool, "getSpans");
        assert_eq!(part.status, McpToolStatus::Success);

        let text = part.to_part_text().expect("serializes");
        let value: Value = serde_json::from_str(&text).expect("JSON");
        assert!(value.get("error").is_none());
        assert_eq!(value["status"], "success");
        assert_eq!(McpToolPart::parse(&text).expect("parses"), part);
    }

    #[test]
    fn failure_part_carries_error_and_no_response() {
        let part = McpToolPart::failure(
            String::from("toolu_2"),
            String::from("mcp__dash0__getSpans"),
            Value::Null,
            String::new(),
        )
        .expect("valid failure part");

        let value: Value =
            serde_json::from_str(&part.to_part_text().expect("serializes")).expect("JSON");
        assert_eq!(value["status"], "error");
        assert_eq!(value["error"], "");
        assert!(value.get("response").is_none());
    }

    #[test]
    fn constructors_reject_non_mcp_tool_names() {
        let error = McpToolPart::success(
            String::from("toolu_3"),
            String::from("Read"),
            Value::Null,
            Value::Null,
        )
        .expect_err("non-MCP name");
        assert!(matches!(error, McpToolPartError::NotAnMcpToolName { .. }));
    }

    fn valid_text() -> Value {
        json!({
            "tool_use_id": "toolu_1",
            "tool_name": "mcp__dash0__getSpans",
            "server": "dash0",
            "tool": "getSpans",
            "status": "success",
            "input": {"service": "api"},
            "response": {"spans": []},
            "truncated": false,
            "original_bytes": 12
        })
    }

    fn parse_with(edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> McpToolPartError {
        let mut value = valid_text();
        edit(value.as_object_mut().expect("object"));
        McpToolPart::parse(&value.to_string()).expect_err("malformed mcp_tool text")
    }

    #[test]
    fn parse_accepts_valid_text() {
        assert!(McpToolPart::parse(&valid_text().to_string()).is_ok());
    }

    #[test]
    fn parse_rejects_malformed_text() {
        assert!(matches!(
            McpToolPart::parse("not json"),
            Err(McpToolPartError::InvalidJson(_))
        ));
        assert!(matches!(
            parse_with(|object| {
                object.remove("tool_use_id");
            }),
            McpToolPartError::InvalidJson(_)
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("extra".into(), Value::Bool(true));
            }),
            McpToolPartError::InvalidJson(_)
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("status".into(), "pending".into());
            }),
            McpToolPartError::InvalidJson(_)
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("tool_use_id".into(), " ".into());
            }),
            McpToolPartError::EmptyToolUseId
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("tool_name".into(), "Bash".into());
            }),
            McpToolPartError::NotAnMcpToolName { .. }
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("server".into(), "other".into());
            }),
            McpToolPartError::ServerToolMismatch { .. }
        ));
        assert!(matches!(
            parse_with(|object| {
                object.remove("response");
            }),
            McpToolPartError::MissingResponse
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("error".into(), "boom".into());
            }),
            McpToolPartError::UnexpectedError
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("status".into(), "error".into());
            }),
            McpToolPartError::UnexpectedResponse
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("status".into(), "error".into());
                object.remove("response");
            }),
            McpToolPartError::MissingError
        ));
        assert!(matches!(
            parse_with(|object| {
                object.insert("truncated".into(), Value::Bool(true));
            }),
            McpToolPartError::TruncatedPayloadNotString
        ));
    }
}
