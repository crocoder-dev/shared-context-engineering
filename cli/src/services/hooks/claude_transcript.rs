use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::DateTime;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer as _};
use serde_json::Value;

use super::diff_trace::normalize_claude_model_id;
use crate::services::agent_trace_db::{ClaudeModelUsageCounters, ClaudeModelUsageSnapshot};

#[path = "claude_transcript/request_attribution.rs"]
pub mod request_attribution;

use request_attribution::{
    record_request, resolve_requests, ClaudeTranscriptRequest, TranscriptChainIndex,
};

pub const CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES: u64 = 4 * 1024 * 1024;
pub const CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub enum ClaudeTranscriptReadError {
    Open { path: PathBuf, source: io::Error },
    Seek(io::Error),
    Read(io::Error),
}

impl fmt::Display for ClaudeTranscriptReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open { path, source } => write!(
                f,
                "failed to open Claude transcript '{}': {source}",
                path.display()
            ),
            Self::Seek(source) => write!(f, "failed to seek Claude transcript: {source}"),
            Self::Read(source) => write!(f, "failed to read Claude transcript: {source}"),
        }
    }
}

impl std::error::Error for ClaudeTranscriptReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Open { source, .. } | Self::Seek(source) | Self::Read(source) => Some(source),
        }
    }
}

pub fn find_claude_transcript_tool_use_model(
    transcript_path: &Path,
    tool_use_id: &str,
) -> Result<Option<String>, ClaudeTranscriptReadError> {
    let file = File::open(transcript_path).map_err(|source| ClaudeTranscriptReadError::Open {
        path: transcript_path.to_path_buf(),
        source,
    })?;
    find_tool_use_model_in(file, tool_use_id)
}

pub(crate) fn find_tool_use_model_in<R: Read + Seek>(
    mut source: R,
    tool_use_id: &str,
) -> Result<Option<String>, ClaudeTranscriptReadError> {
    let length = source
        .seek(SeekFrom::End(0))
        .map_err(ClaudeTranscriptReadError::Seek)?;
    let window_start = length.saturating_sub(CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES);
    let read_start = window_start.saturating_sub(1);
    source
        .seek(SeekFrom::Start(read_start))
        .map_err(ClaudeTranscriptReadError::Seek)?;
    let mut reader = BufReader::new(source.take(length - read_start));

    let mut record = Vec::new();
    if window_start > 0 {
        read_capped_record(&mut reader, &mut record).map_err(ClaudeTranscriptReadError::Read)?;
    }

    while let Some(outcome) =
        read_capped_record(&mut reader, &mut record).map_err(ClaudeTranscriptReadError::Read)?
    {
        if outcome == RecordRead::Oversized {
            continue;
        }
        let Ok(parsed) = serde_json::from_slice::<Value>(&record) else {
            continue;
        };
        if let Some(message) = matching_assistant_message(&parsed, tool_use_id) {
            return Ok(message
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(str::to_string));
        }
    }

    Ok(None)
}

const CLAUDE_SYNTHETIC_MODEL: &str = "<synthetic>";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaudeTranscriptKind {
    Main,
    Subagent,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ClaudeUsageRecordOrigin {
    Native,
    ForkCopy { origin_session_id: String },
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ClaudeTranscriptUsageSnapshot {
    pub agent_id: Option<String>,
    pub origin: ClaudeUsageRecordOrigin,
    pub snapshot: ClaudeModelUsageSnapshot,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeTranscriptInvocationTime {
    pub agent_id: Option<String>,
    pub message_id: String,
    pub invocation_at_ms: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClaudeTranscriptUsage {
    pub snapshots: Vec<ClaudeTranscriptUsageSnapshot>,
    pub invocation_times: Vec<ClaudeTranscriptInvocationTime>,
    pub requests: HashMap<String, ClaudeTranscriptRequest>,
}

#[derive(Deserialize)]
struct UsageTranscriptRecord {
    #[serde(rename = "type")]
    record_type: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    id: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    uuid: Option<String>,
    #[serde(rename = "parentUuid", default, deserialize_with = "lenient_string")]
    parent_uuid: Option<String>,
    #[serde(rename = "isSidechain", default, deserialize_with = "lenient_bool")]
    is_sidechain: Option<bool>,
    #[serde(rename = "promptId", default, deserialize_with = "lenient_string")]
    prompt_id: Option<String>,
    #[serde(rename = "turnPromptId", default, deserialize_with = "lenient_string")]
    turn_prompt_id: Option<String>,
    #[serde(rename = "requestRef", default, deserialize_with = "lenient_string")]
    request_ref: Option<String>,
    #[serde(rename = "agentId")]
    agent_id: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(rename = "sessionId")]
    session_id: Option<String>,
    #[serde(rename = "requestSessionId")]
    request_session_id: Option<String>,
    timestamp: Option<Value>,
    message: Option<UsageTranscriptMessage>,
}

fn lenient_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(value) => Some(value),
        _ => None,
    })
}

fn lenient_bool<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<bool>, D::Error> {
    Ok(Value::deserialize(deserializer)?.as_bool())
}

#[derive(Deserialize)]
struct UsageTranscriptMessage {
    id: Option<String>,
    model: Option<String>,
    stop_reason: Option<String>,
    usage: Option<serde_json::Map<String, Value>>,
}

pub fn read_claude_transcript_usage(
    transcript_path: &Path,
    kind: ClaudeTranscriptKind,
) -> Result<ClaudeTranscriptUsage, ClaudeTranscriptReadError> {
    let file = File::open(transcript_path).map_err(|source| ClaudeTranscriptReadError::Open {
        path: transcript_path.to_path_buf(),
        source,
    })?;
    read_usage_from(file, kind)
}

pub(crate) fn read_usage_from<R: Read>(
    source: R,
    kind: ClaudeTranscriptKind,
) -> Result<ClaudeTranscriptUsage, ClaudeTranscriptReadError> {
    let mut reader = BufReader::new(source);
    let mut record = Vec::new();
    let mut seen = HashSet::new();
    let mut usage = ClaudeTranscriptUsage::default();
    let mut invocation_time_index = HashMap::new();
    let mut chain_index = TranscriptChainIndex::default();
    let mut pending_requests = HashMap::new();
    let mut in_fork_context = kind == ClaudeTranscriptKind::Subagent;

    while let Some(outcome) =
        read_capped_record(&mut reader, &mut record).map_err(ClaudeTranscriptReadError::Read)?
    {
        match outcome {
            RecordRead::Complete => {}
            RecordRead::Oversized if in_fork_context && capped_record_is_user(&record) => {
                in_fork_context = false;
                continue;
            }
            RecordRead::Oversized | RecordRead::Unterminated => continue,
        }
        let Ok(parsed) = serde_json::from_slice::<UsageTranscriptRecord>(&record) else {
            continue;
        };
        chain_index.observe(&parsed);
        if in_fork_context && parsed.record_type.as_deref() == Some("user") {
            in_fork_context = false;
        }
        if in_fork_context {
            continue;
        }
        let invocation_at_ms = parsed.timestamp.as_ref().and_then(record_timestamp_ms);
        let parent_uuid = non_empty(parsed.parent_uuid.clone());
        let request_ref = non_empty(parsed.request_ref.clone());
        let Some(snapshot) = usage_snapshot(parsed, kind) else {
            continue;
        };
        record_request(&mut pending_requests, &snapshot, parent_uuid, request_ref);
        let native_invocation_at_ms =
            invocation_at_ms.filter(|_| snapshot.origin == ClaudeUsageRecordOrigin::Native);
        if let Some(invocation_at_ms) = native_invocation_at_ms {
            retain_earliest_invocation_time(
                &mut usage.invocation_times,
                &mut invocation_time_index,
                &snapshot,
                invocation_at_ms,
            );
        }
        if seen.insert(snapshot.clone()) {
            usage.snapshots.push(snapshot);
        }
    }

    usage.requests = resolve_requests(pending_requests, &chain_index);
    Ok(usage)
}

fn retain_earliest_invocation_time(
    invocation_times: &mut Vec<ClaudeTranscriptInvocationTime>,
    index: &mut HashMap<String, usize>,
    snapshot: &ClaudeTranscriptUsageSnapshot,
    invocation_at_ms: i64,
) {
    let message_id = &snapshot.snapshot.message_id;
    if let Some(&position) = index.get(message_id) {
        let known = &mut invocation_times[position];
        if invocation_at_ms < known.invocation_at_ms {
            known.invocation_at_ms = invocation_at_ms;
            known.agent_id.clone_from(&snapshot.agent_id);
        }
        return;
    }
    index.insert(message_id.clone(), invocation_times.len());
    invocation_times.push(ClaudeTranscriptInvocationTime {
        agent_id: snapshot.agent_id.clone(),
        message_id: message_id.clone(),
        invocation_at_ms,
    });
}

fn record_timestamp_ms(timestamp: &Value) -> Option<i64> {
    let timestamp = DateTime::parse_from_rfc3339(timestamp.as_str()?.trim()).ok()?;
    Some(timestamp.timestamp_millis()).filter(|ms| *ms >= 0)
}

fn capped_record_is_user(prefix: &[u8]) -> bool {
    struct TopLevelType<'a>(&'a mut Option<String>);

    impl<'de> Visitor<'de> for TopLevelType<'_> {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a transcript record object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if key == "type" {
                    *self.0 = map.next_value()?;
                    return Ok(());
                }
                map.next_value::<IgnoredAny>()?;
            }
            Ok(())
        }
    }

    let mut record_type = None;
    let _ = serde_json::Deserializer::from_slice(prefix)
        .deserialize_map(TopLevelType(&mut record_type));
    record_type.as_deref() == Some("user")
}

fn usage_snapshot(
    record: UsageTranscriptRecord,
    kind: ClaudeTranscriptKind,
) -> Option<ClaudeTranscriptUsageSnapshot> {
    if record.record_type.as_deref() != Some("assistant") {
        return None;
    }
    let message = record.message?;
    let message_id = non_empty(message.id)?;
    let usage = message.usage?;
    let model = non_empty(message.model);
    if model.as_deref() == Some(CLAUDE_SYNTHETIC_MODEL) {
        return None;
    }

    let iterations = usage_iterations(&usage);
    let agent_id = match kind {
        ClaudeTranscriptKind::Main => None,
        ClaudeTranscriptKind::Subagent => non_empty(record.agent_id),
    };
    let origin = record_origin(record.session_id, record.request_session_id);

    Some(ClaudeTranscriptUsageSnapshot {
        agent_id,
        origin,
        snapshot: ClaudeModelUsageSnapshot {
            message_id,
            request_id: non_empty(record.request_id),
            model_id: model.as_deref().and_then(normalize_claude_model_id),
            stop_reason: non_empty(message.stop_reason),
            counters: usage_counters(&usage),
            iterations,
        },
    })
}

fn record_origin(
    session_id: Option<String>,
    request_session_id: Option<String>,
) -> ClaudeUsageRecordOrigin {
    match (non_empty(session_id), non_empty(request_session_id)) {
        (Some(session_id), Some(origin_session_id)) if session_id != origin_session_id => {
            ClaudeUsageRecordOrigin::ForkCopy { origin_session_id }
        }
        _ => ClaudeUsageRecordOrigin::Native,
    }
}

fn usage_counters(usage: &serde_json::Map<String, Value>) -> ClaudeModelUsageCounters {
    let counter = |key: &str| usage.get(key).and_then(Value::as_u64);
    let cache_creation = usage.get("cache_creation").and_then(Value::as_object);
    let cache_creation_counter = |key: &str| {
        cache_creation
            .and_then(|cache_creation| cache_creation.get(key))
            .and_then(Value::as_u64)
    };
    ClaudeModelUsageCounters {
        input_tokens: counter("input_tokens"),
        output_tokens: counter("output_tokens"),
        cache_read_input_tokens: counter("cache_read_input_tokens"),
        cache_creation_input_tokens: counter("cache_creation_input_tokens"),
        cache_creation_5m_input_tokens: cache_creation_counter("ephemeral_5m_input_tokens"),
        cache_creation_1h_input_tokens: cache_creation_counter("ephemeral_1h_input_tokens"),
    }
}

fn usage_iterations(
    usage: &serde_json::Map<String, Value>,
) -> Option<Vec<ClaudeModelUsageCounters>> {
    usage
        .get("iterations")
        .and_then(Value::as_array)
        .map(|iterations| {
            iterations
                .iter()
                .map(|iteration| {
                    iteration
                        .as_object()
                        .map(usage_counters)
                        .unwrap_or_default()
                })
                .collect()
        })
}

pub mod model_call {
    use std::collections::HashMap;
    use std::fs::File;
    use std::io::{BufReader, Read};
    use std::path::Path;

    use serde::Deserialize;
    use serde_json::Value;

    use super::{
        non_empty, normalize_claude_model_id, read_capped_record, usage_counters, usage_iterations,
        ClaudeModelUsageCounters, ClaudeTranscriptReadError, RecordRead,
    };

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum ClaudeModelCallSource {
        Compact,
        Other(String),
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct ClaudeModelCallFact {
        pub source: Option<ClaudeModelCallSource>,
        pub request_id: Option<String>,
        pub is_aborted: Option<bool>,
        pub stop_reason: Option<String>,
        pub model_id: Option<String>,
        pub counters: ClaudeModelUsageCounters,
        pub iterations: Option<Vec<ClaudeModelUsageCounters>>,
    }

    enum ModelCallNode {
        Sent(Option<String>),
        Came,
        Other { parent_uuid: Option<String> },
    }

    #[derive(Deserialize)]
    struct ModelCallTranscriptRecord {
        #[serde(rename = "type")]
        record_type: Option<String>,
        uuid: Option<String>,
        #[serde(rename = "parentUuid")]
        parent_uuid: Option<String>,
        attachment: Option<Value>,
    }

    #[derive(Deserialize)]
    struct ModelCallAttachment {
        source: Option<String>,
        sent: Option<ModelCallSent>,
        came: Option<ModelCallCame>,
    }

    #[derive(Deserialize)]
    struct ModelCallSent {
        model: Option<String>,
    }

    #[derive(Deserialize)]
    struct ModelCallCame {
        #[serde(rename = "requestId")]
        request_id: Option<String>,
        #[serde(rename = "isAborted")]
        is_aborted: Option<bool>,
        stop_reason: Option<String>,
        usage: Option<serde_json::Map<String, Value>>,
    }

    pub fn read_claude_model_call_records(
        record_path: &Path,
    ) -> Result<Vec<ClaudeModelCallFact>, ClaudeTranscriptReadError> {
        let file = File::open(record_path).map_err(|source| ClaudeTranscriptReadError::Open {
            path: record_path.to_path_buf(),
            source,
        })?;
        read_model_call_records_from(file)
    }

    pub(crate) fn read_model_call_records_from<R: Read>(
        source: R,
    ) -> Result<Vec<ClaudeModelCallFact>, ClaudeTranscriptReadError> {
        let mut reader = BufReader::new(source);
        let mut record = Vec::new();
        let mut nodes: HashMap<String, ModelCallNode> = HashMap::new();
        let mut answered: Vec<(Option<String>, ClaudeModelCallFact)> = Vec::new();

        while let Some(outcome) =
            read_capped_record(&mut reader, &mut record).map_err(ClaudeTranscriptReadError::Read)?
        {
            if outcome != RecordRead::Complete {
                continue;
            }
            let Ok(parsed) = serde_json::from_slice::<ModelCallTranscriptRecord>(&record) else {
                continue;
            };
            let uuid = non_empty(parsed.uuid);
            let parent_uuid = non_empty(parsed.parent_uuid);
            let attachment =
                model_call_attachment(parsed.record_type.as_deref(), parsed.attachment);
            let (sent, came, source) = match attachment {
                Some(attachment) => (attachment.sent, attachment.came, attachment.source),
                None => (None, None, None),
            };
            if let Some(uuid) = uuid {
                let node = match (sent, came.is_some()) {
                    (Some(sent), _) => ModelCallNode::Sent(
                        non_empty(sent.model)
                            .as_deref()
                            .and_then(normalize_claude_model_id),
                    ),
                    (None, true) => ModelCallNode::Came,
                    (None, false) => ModelCallNode::Other {
                        parent_uuid: parent_uuid.clone(),
                    },
                };
                nodes.insert(uuid, node);
            }
            let Some(came) = came else {
                continue;
            };
            let usage = came.usage.unwrap_or_default();
            answered.push((
                parent_uuid,
                ClaudeModelCallFact {
                    source: non_empty(source).map(|source| match source.as_str() {
                        "compact" => ClaudeModelCallSource::Compact,
                        _ => ClaudeModelCallSource::Other(source),
                    }),
                    request_id: non_empty(came.request_id),
                    is_aborted: came.is_aborted,
                    stop_reason: non_empty(came.stop_reason),
                    model_id: None,
                    counters: usage_counters(&usage),
                    iterations: usage_iterations(&usage),
                },
            ));
        }

        Ok(answered
            .into_iter()
            .map(|(parent_uuid, mut fact)| {
                fact.model_id = linked_sent_model(parent_uuid.as_deref(), &nodes);
                fact
            })
            .collect())
    }

    fn model_call_attachment(
        record_type: Option<&str>,
        attachment: Option<Value>,
    ) -> Option<ModelCallAttachment> {
        if record_type != Some("attachment") {
            return None;
        }
        let attachment = attachment?;
        if attachment.get("type").and_then(Value::as_str) != Some("model_call") {
            return None;
        }
        serde_json::from_value(attachment).ok()
    }

    fn linked_sent_model<'a>(
        mut cursor: Option<&'a str>,
        nodes: &'a HashMap<String, ModelCallNode>,
    ) -> Option<String> {
        for _ in 0..nodes.len() {
            match nodes.get(cursor?)? {
                ModelCallNode::Sent(model) => return model.clone(),
                ModelCallNode::Came => return None,
                ModelCallNode::Other { parent_uuid } => {
                    cursor = parent_uuid.as_deref();
                }
            }
        }

        None
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub const CLAUDE_SUBAGENT_META_MAX_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ClaudeSubagentMeta {
    pub agent_type: Option<String>,
    pub parent_tool_use_id: Option<String>,
}

#[derive(Debug)]
pub enum ClaudeSubagentMetaReadError {
    Open { path: PathBuf, source: io::Error },
    Read(io::Error),
    Oversized,
    Malformed(serde_json::Error),
}

impl fmt::Display for ClaudeSubagentMetaReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open { path, source } => write!(
                f,
                "failed to open Claude subagent meta file '{}': {source}",
                path.display()
            ),
            Self::Read(source) => write!(f, "failed to read Claude subagent meta file: {source}"),
            Self::Oversized => write!(
                f,
                "Claude subagent meta file exceeds {CLAUDE_SUBAGENT_META_MAX_BYTES} bytes"
            ),
            Self::Malformed(source) => {
                write!(
                    f,
                    "Claude subagent meta file is not a JSON object: {source}"
                )
            }
        }
    }
}

impl std::error::Error for ClaudeSubagentMetaReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Open { source, .. } | Self::Read(source) => Some(source),
            Self::Malformed(source) => Some(source),
            Self::Oversized => None,
        }
    }
}

pub fn read_claude_subagent_meta(
    meta_path: &Path,
) -> Result<ClaudeSubagentMeta, ClaudeSubagentMetaReadError> {
    let file = File::open(meta_path).map_err(|source| ClaudeSubagentMetaReadError::Open {
        path: meta_path.to_path_buf(),
        source,
    })?;
    read_subagent_meta_from(file)
}

pub(crate) fn read_subagent_meta_from<R: Read>(
    source: R,
) -> Result<ClaudeSubagentMeta, ClaudeSubagentMetaReadError> {
    let mut contents = Vec::new();
    source
        .take(CLAUDE_SUBAGENT_META_MAX_BYTES + 1)
        .read_to_end(&mut contents)
        .map_err(ClaudeSubagentMetaReadError::Read)?;
    if contents.len() as u64 > CLAUDE_SUBAGENT_META_MAX_BYTES {
        return Err(ClaudeSubagentMetaReadError::Oversized);
    }

    let meta = serde_json::from_slice::<serde_json::Map<String, Value>>(&contents)
        .map_err(ClaudeSubagentMetaReadError::Malformed)?;
    let string_field = |key: &str| {
        meta.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    Ok(ClaudeSubagentMeta {
        agent_type: string_field("agentType"),
        parent_tool_use_id: string_field("toolUseId"),
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecordRead {
    Complete,
    Unterminated,
    Oversized,
}

fn read_capped_record<R: BufRead>(
    reader: &mut R,
    record: &mut Vec<u8>,
) -> io::Result<Option<RecordRead>> {
    record.clear();
    let mut oversized = false;
    let mut consumed_any = false;
    let mut terminated = false;

    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            break;
        }
        consumed_any = true;

        let newline = available.iter().position(|byte| *byte == b'\n');
        let chunk = &available[..newline.unwrap_or(available.len())];
        if !oversized {
            let room = CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES - record.len();
            oversized = chunk.len() > room;
            record.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }

        let consumed = newline.map_or(available.len(), |index| index + 1);
        reader.consume(consumed);
        if newline.is_some() {
            terminated = true;
            break;
        }
    }

    if !consumed_any {
        return Ok(None);
    }
    Ok(Some(if oversized {
        RecordRead::Oversized
    } else if terminated {
        RecordRead::Complete
    } else {
        RecordRead::Unterminated
    }))
}

fn matching_assistant_message<'a>(
    record: &'a Value,
    tool_use_id: &str,
) -> Option<&'a serde_json::Map<String, Value>> {
    let record = record.as_object()?;

    let message = if let Some(message) = record.get("message").and_then(Value::as_object) {
        let is_assistant = record
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|value| value == "assistant")
            || message
                .get("role")
                .and_then(Value::as_str)
                .is_some_and(|value| value == "assistant");
        if !is_assistant {
            return None;
        }
        message
    } else {
        if record.get("role").and_then(Value::as_str) != Some("assistant") {
            return None;
        }
        record
    };

    let content = message.get("content").and_then(Value::as_array)?;
    let has_matching_tool_use = content.iter().any(|block| {
        block.as_object().is_some_and(|block| {
            block
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|value| value == "tool_use")
                && block
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|value| value == tool_use_id)
        })
    });
    has_matching_tool_use.then_some(message)
}

#[cfg(test)]
#[path = "claude_transcript/tests.rs"]
mod tests;

#[cfg(test)]
#[path = "claude_transcript/request_attribution_tests.rs"]
pub(crate) mod request_attribution_tests;
