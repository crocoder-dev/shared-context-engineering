use std::fs::{File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use chrono::DateTime;
use opentelemetry_proto::tonic::common::v1::KeyValue;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::services::hooks::claude_transcript::{
    read_capped_line, CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES,
};

use super::checkpoint::Cursor;
use super::export::{
    boolean, encoded_size, int, int_value, key_value, list, model_field, name_field, text,
    token_field, uuid_field, version_field, FieldRule, Scope,
};

pub(super) const USAGE_EVENT: &str = "claude_code.model_usage";
pub(super) const USER_EVENT: &str = "claude_code.user_record";
pub(super) const COMPACTION_EVENT: &str = "claude_code.compaction";
pub(super) const TURN_DURATION_EVENT: &str = "claude_code.turn_duration";
pub(super) const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
const MAIN_SOURCE: &str = "main";
const SKILL_TOOL: &str = "Skill";
const TAIL_BYTES: u64 = 64;
const SCAN_CHUNK_BYTES: u64 = 64 * 1024;

const TOKEN_FIELDS: [(&str, &str); 4] = [
    ("input_tokens", "claude_code.usage.input_tokens"),
    ("output_tokens", "claude_code.usage.output_tokens"),
    (
        "cache_read_input_tokens",
        "claude_code.usage.cache_read_input_tokens",
    ),
    (
        "cache_creation_input_tokens",
        "claude_code.usage.cache_creation_input_tokens",
    ),
];
const CACHE_CREATION_FIELDS: [(&str, &str); 2] = [
    (
        "ephemeral_5m_input_tokens",
        "claude_code.usage.cache_creation.ephemeral_5m_input_tokens",
    ),
    (
        "ephemeral_1h_input_tokens",
        "claude_code.usage.cache_creation.ephemeral_1h_input_tokens",
    ),
];

const USAGE_TEXT_FIELDS: [(&str, &str); 3] = [
    ("service_tier", "claude_code.usage.service_tier"),
    ("speed", "claude_code.usage.speed"),
    ("inference_geo", "claude_code.usage.inference_geo"),
];
const USAGE_DETAIL_FIELDS: [(&str, &str, &str); 3] = [
    (
        "server_tool_use",
        "web_search_requests",
        "claude_code.usage.server_tool_use.web_search_requests",
    ),
    (
        "server_tool_use",
        "web_fetch_requests",
        "claude_code.usage.server_tool_use.web_fetch_requests",
    ),
    (
        "output_tokens_details",
        "thinking_tokens",
        "claude_code.usage.output_tokens_details.thinking_tokens",
    ),
];
const COMPACTION_COUNTS: [(&str, &str); 2] = [
    ("preTokens", "claude_code.compaction.pre_tokens"),
    ("durationMs", "claude_code.compaction.duration_ms"),
];
const TURN_DURATION_COUNTS: [(&str, &str); 2] = [
    ("durationMs", "claude_code.turn.duration_ms"),
    ("messageCount", "claude_code.turn.message_count"),
];

const PERMISSION_DECISION_FIELDS: [(&str, &str); 3] = [
    ("claude_code.permission.decision", "decision"),
    ("claude_code.permission.source", "source"),
    ("claude_code.permission.reason_type", "reasonType"),
];
const USER_RECORD_FLAGS: [(&str, &str); 2] = [
    ("claude_code.record.is_compact_summary", "isCompactSummary"),
    (
        "claude_code.record.is_visible_in_transcript_only",
        "isVisibleInTranscriptOnly",
    ),
];

pub(super) struct Source<'a> {
    pub(super) path: &'a Path,
    pub(super) agent_id: Option<&'a str>,
    pub(super) cursor: Cursor,
    pub(super) not_before_unix_ms: i64,
}

pub(super) struct Budget {
    pub(super) read_bytes: u64,
    pub(super) records: usize,
    pub(super) request_bytes: usize,
    pub(super) record_bytes: usize,
}

impl Budget {
    pub(super) fn exhausted(&self) -> bool {
        self.read_bytes == 0 || self.records == 0
    }
}

pub(super) fn read_source(
    source: &Source<'_>,
    scope: &Scope<'_>,
    budget: &mut Budget,
    records: &mut Vec<LogRecord>,
) -> io::Result<Cursor> {
    let mut file = match open_regular(source.path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(source.cursor),
        Err(error) => return Err(error),
    };
    let length = file.metadata()?.len();
    let cursor = source.cursor;
    let start = if cursor.offset <= length && tail(&mut file, cursor.offset)? == cursor.tail {
        cursor.offset
    } else {
        0
    };
    if start == length {
        return Ok(if start == cursor.offset {
            cursor
        } else {
            Cursor::default()
        });
    }

    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file.take((length - start).min(budget.read_bytes)));
    let mut line = Vec::new();
    let mut offset = start;
    let mut consumed = 0;
    while budget.records > 0 {
        let Some(read) = read_capped_line(&mut reader, &mut line)? else {
            break;
        };
        consumed += read.bytes;
        if !read.terminated {
            if read.oversized {
                offset += read.bytes;
            }
            break;
        }
        if let Some(record) = (!read.oversized)
            .then(|| serde_json::from_slice::<Value>(&line).ok())
            .flatten()
            .and_then(|value| observation(&value, source, scope, offset))
        {
            let size = encoded_size(&record);
            if size <= budget.record_bytes {
                if size > budget.request_bytes {
                    budget.records = 0;
                    break;
                }
                budget.request_bytes -= size;
                budget.records -= 1;
                records.push(record);
            }
        }
        offset += read.bytes;
    }
    budget.read_bytes = budget.read_bytes.saturating_sub(consumed);

    let mut file = reader.into_inner().into_inner();
    Ok(Cursor {
        offset,
        tail: tail(&mut file, offset)?,
    })
}

pub(super) fn end_cursor(path: &Path) -> Cursor {
    let scan = || -> io::Result<Cursor> {
        let mut file = open_regular(path)?;
        let length = file.metadata()?.len();
        let floor = length.saturating_sub(CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES as u64 + 1);
        let mut end = length;
        let mut offset = if floor == 0 { 0 } else { length };
        let mut chunk = Vec::new();
        while end > floor {
            let start = end.saturating_sub(SCAN_CHUNK_BYTES).max(floor);
            file.seek(SeekFrom::Start(start))?;
            chunk.clear();
            (&mut file).take(end - start).read_to_end(&mut chunk)?;
            if let Some(index) = chunk.iter().rposition(|byte| *byte == b'\n') {
                offset = start + index as u64 + 1;
                break;
            }
            end = start;
        }
        Ok(Cursor {
            offset,
            tail: tail(&mut file, offset)?,
        })
    };
    scan().unwrap_or_default()
}

fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if file.metadata()?.is_file() {
        Ok(file)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "transcript is not a regular file",
        ))
    }
}

pub(super) fn fingerprint(bytes: &[u8]) -> u64 {
    let mut prefix = [0_u8; 8];
    prefix.copy_from_slice(&Sha256::digest(bytes)[..8]);
    u64::from_be_bytes(prefix)
}

fn tail(file: &mut File, offset: u64) -> io::Result<u64> {
    let length = offset.min(TAIL_BYTES);
    if length == 0 {
        return Ok(0);
    }
    file.seek(SeekFrom::Start(offset - length))?;
    let mut bytes = Vec::new();
    file.take(length).read_to_end(&mut bytes)?;
    Ok(fingerprint(&bytes))
}

fn observation(
    record: &Value,
    source: &Source<'_>,
    scope: &Scope<'_>,
    offset: u64,
) -> Option<LogRecord> {
    let time = record
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())?;
    if time.timestamp_millis() < source.not_before_unix_ms {
        return None;
    }
    let mut attributes = Vec::new();
    for (key, name, parse) in [
        ("claude_code.record.uuid", "uuid", uuid_field as FieldRule),
        ("claude_code.record.parent_uuid", "parentUuid", uuid_field),
        ("claude_code.prompt.id", "promptId", uuid_field),
        ("claude_code.request.id", "requestId", token_field),
        ("claude_code.version", "version", version_field),
    ] {
        if let Some(value) = string(record, name).and_then(parse) {
            attributes.push(text(key, value));
        }
    }
    let event = match string(record, "type")? {
        "assistant" => {
            usage_attributes(record, &mut attributes)?;
            USAGE_EVENT
        }
        "user" => {
            user_attributes(record, &mut attributes);
            USER_EVENT
        }
        "system" => system_event(record, &mut attributes)?,
        _ => return None,
    };

    let source_name = source.agent_id.unwrap_or(MAIN_SOURCE);
    let anchor = string(record, "uuid")
        .and_then(uuid_field)
        .unwrap_or_else(|| format!("offset:{offset}"));
    let id = scope.observation_id(event, source_name, &anchor, &attributes);
    attributes.push(int("claude_code.transcript.offset", offset));
    if let Some(agent_id) = source.agent_id {
        attributes.push(text("claude_code.agent.id", agent_id.to_string()));
    }
    Some(scope.record(event, SystemTime::from(time), id, attributes))
}

fn usage_attributes(record: &Value, attributes: &mut Vec<KeyValue>) -> Option<()> {
    let message = record.get("message")?;
    let usage = message.get("usage")?.as_object()?;
    for (key, name, parse) in [
        ("claude_code.message.id", "id", token_field as FieldRule),
        ("claude_code.model", "model", model_field),
        ("claude_code.stop_reason", "stop_reason", token_field),
    ] {
        if let Some(value) = string(message, name).and_then(parse) {
            attributes.push(text(key, value));
        }
    }
    for (key, name, parse) in [
        (
            "claude_code.requested_model",
            "requestedModel",
            model_field as FieldRule,
        ),
        ("claude_code.effort", "effort", token_field),
    ] {
        if let Some(value) = string(record, name).and_then(parse) {
            attributes.push(text(key, value));
        }
    }
    for (field, key) in TOKEN_FIELDS {
        if let Some(value) = usage.get(field).and_then(Value::as_u64) {
            attributes.push(int(key, value));
        }
    }
    if let Some(split) = usage.get("cache_creation") {
        for (field, key) in CACHE_CREATION_FIELDS {
            if let Some(value) = split.get(field).and_then(Value::as_u64) {
                attributes.push(int(key, value));
            }
        }
    }
    for (field, key) in USAGE_TEXT_FIELDS {
        if let Some(value) = usage
            .get(field)
            .and_then(Value::as_str)
            .and_then(token_field)
        {
            attributes.push(text(key, value));
        }
    }
    for (parent, field, key) in USAGE_DETAIL_FIELDS {
        if let Some(value) = usage
            .get(parent)
            .and_then(|details| details.get(field))
            .and_then(Value::as_u64)
        {
            attributes.push(int(key, value));
        }
    }
    if let Some(iterations) = usage.get("iterations").and_then(Value::as_array) {
        attributes.push(list(
            "claude_code.usage.iterations",
            iterations.iter().map(iteration).collect(),
        ));
    }
    let tool_uses: Vec<_> = content_blocks(message, "tool_use").map(tool_use).collect();
    if !tool_uses.is_empty() {
        attributes.push(list("claude_code.tool_uses", tool_uses));
    }
    Some(())
}

fn user_attributes(record: &Value, attributes: &mut Vec<KeyValue>) {
    if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
        attributes.push(boolean("claude_code.record.meta", true));
    }
    for (key, name) in USER_RECORD_FLAGS {
        if let Some(value) = record.get(name).and_then(Value::as_bool) {
            attributes.push(boolean(key, value));
        }
    }
    if let Some(decision) = record.get("permissionDecision") {
        for (key, name) in PERMISSION_DECISION_FIELDS {
            if let Some(value) = string(decision, name).and_then(token_field) {
                attributes.push(text(key, value));
            }
        }
    }
    if let Some(kind) = string(record, "toolDenialKind").and_then(token_field) {
        attributes.push(text("claude_code.tool.denial_kind", kind));
    }
    let Some(message) = record.get("message") else {
        return;
    };
    let results: Vec<_> = content_blocks(message, "tool_result")
        .map(|block| {
            let mut fields = Vec::new();
            if let Some(id) = string(block, "tool_use_id").and_then(token_field) {
                fields.push(text("tool_use_id", id));
            }
            if let Some(is_error) = block.get("is_error").and_then(Value::as_bool) {
                fields.push(boolean("is_error", is_error));
            }
            fields
        })
        .collect();
    if !results.is_empty() {
        attributes.push(list("claude_code.tool_results", results));
    }
}

fn system_event(record: &Value, attributes: &mut Vec<KeyValue>) -> Option<&'static str> {
    match string(record, "subtype")? {
        "compact_boundary" => {
            let metadata = record.get("compactMetadata");
            if let Some(trigger) = metadata
                .and_then(|metadata| string(metadata, "trigger"))
                .and_then(token_field)
            {
                attributes.push(text("claude_code.compaction.trigger", trigger));
            }
            counts(metadata, &COMPACTION_COUNTS, attributes);
            Some(COMPACTION_EVENT)
        }
        "turn_duration" => {
            counts(Some(record), &TURN_DURATION_COUNTS, attributes);
            Some(TURN_DURATION_EVENT)
        }
        _ => None,
    }
}

fn counts(source: Option<&Value>, fields: &[(&str, &str)], attributes: &mut Vec<KeyValue>) {
    for (field, key) in fields {
        if let Some(value) = source
            .and_then(|source| source.get(field))
            .and_then(Value::as_u64)
        {
            attributes.push(int(key, value));
        }
    }
}

fn iteration(entry: &Value) -> Vec<KeyValue> {
    let mut fields = Vec::new();
    for (field, _) in TOKEN_FIELDS {
        if let Some(value) = entry.get(field).and_then(Value::as_u64) {
            fields.push(key_value(field, int_value(value)));
        }
    }
    if let Some(split) = entry.get("cache_creation") {
        for (field, _) in CACHE_CREATION_FIELDS {
            if let Some(value) = split.get(field).and_then(Value::as_u64) {
                fields.push(key_value(field, int_value(value)));
            }
        }
    }
    if let Some(value) = string(entry, "type").and_then(token_field) {
        fields.push(text("type", value));
    }
    if let Some(value) = string(entry, "model").and_then(model_field) {
        fields.push(text("model", value));
    }
    fields
}

fn tool_use(block: &Value) -> Vec<KeyValue> {
    let mut fields = Vec::new();
    if let Some(id) = string(block, "id").and_then(token_field) {
        fields.push(text("id", id));
    }
    let name = string(block, "name").and_then(name_field);
    if name.as_deref() == Some(SKILL_TOOL) {
        if let Some(skill) = block
            .get("input")
            .and_then(|input| string(input, "skill"))
            .and_then(name_field)
        {
            fields.push(text("skill", skill));
        }
    }
    if let Some(name) = name {
        fields.push(text("name", name));
    }
    fields
}

fn content_blocks<'a>(message: &'a Value, kind: &'a str) -> impl Iterator<Item = &'a Value> {
    message
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(move |block| string(block, "type") == Some(kind))
}

fn string<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}
