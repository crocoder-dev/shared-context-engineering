//! Extracts model usage observations from appended Claude transcript records.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use chrono::DateTime;
use opentelemetry::logs::AnyValue;
use opentelemetry::Key;
use serde_json::Value;

use crate::services::hooks::claude_transcript::read_capped_line;

use super::export::{identifier, int, Observation};

pub(super) const USAGE_EVENT: &str = "claude_code.model_usage";
pub(super) const MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;
const MAIN_SOURCE: &str = "main";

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
const ITERATION_TEXT_FIELDS: [&str; 2] = ["type", "model"];

pub(super) struct Source<'a> {
    pub(super) path: &'a Path,
    pub(super) session_id: &'a str,
    pub(super) agent_id: Option<&'a str>,
    pub(super) offset: u64,
    pub(super) not_before_unix_ms: i64,
}

pub(super) struct Window {
    pub(super) observations: Vec<Observation>,
    pub(super) next_offset: u64,
}

/// Reads newline-terminated records after `source.offset`, at most
/// [`MAX_SOURCE_BYTES`] and `max_records` observations. `next_offset` never
/// passes a trailing partial record or a record left out by the budget.
pub(super) fn read_usage(source: &Source<'_>, max_records: usize) -> io::Result<Window> {
    let mut file = match File::open(source.path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Window {
                observations: Vec::new(),
                next_offset: source.offset,
            })
        }
        Err(error) => return Err(error),
    };
    let length = file.seek(SeekFrom::End(0))?;
    let start = if source.offset > length {
        0
    } else {
        source.offset
    };
    file.seek(SeekFrom::Start(start))?;
    let mut reader = BufReader::new(file.take((length - start).min(MAX_SOURCE_BYTES)));
    let mut record = Vec::new();
    let mut observations = Vec::new();
    let mut offset = start;

    while observations.len() < max_records {
        let Some(line) = read_capped_line(&mut reader, &mut record)? else {
            break;
        };
        if !line.terminated {
            break;
        }
        if !line.oversized {
            if let Some(observation) = serde_json::from_slice::<Value>(&record)
                .ok()
                .and_then(|value| usage_observation(&value, source, offset))
            {
                observations.push(observation);
            }
        }
        offset += line.bytes;
    }

    Ok(Window {
        observations,
        next_offset: offset,
    })
}

fn usage_observation(record: &Value, source: &Source<'_>, offset: u64) -> Option<Observation> {
    if record.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let message = record.get("message")?;
    let usage = message.get("usage")?.as_object()?;
    let time = record
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())?;
    if time.timestamp_millis() < source.not_before_unix_ms {
        return None;
    }

    let source_name = source.agent_id.unwrap_or(MAIN_SOURCE);
    let mut attributes: Vec<(Key, AnyValue)> = vec![
        (
            Key::from_static_str("sce.observation.id"),
            AnyValue::from(format!("{}:{source_name}:{offset}", source.session_id)),
        ),
        (
            Key::from_static_str("claude_code.transcript.offset"),
            int(offset),
        ),
    ];

    for (key, value) in [
        ("claude_code.agent.id", source.agent_id),
        ("claude_code.record.uuid", field(record, "uuid")),
        ("claude_code.prompt.id", field(record, "promptId")),
        ("claude_code.request.id", field(record, "requestId")),
        ("claude_code.message.id", field(message, "id")),
        ("claude_code.model", field(message, "model")),
    ] {
        if let Some(value) = value.and_then(identifier) {
            attributes.push((Key::from_static_str(key), value));
        }
    }

    for (field, key) in TOKEN_FIELDS {
        if let Some(value) = usage.get(field).and_then(Value::as_u64) {
            attributes.push((Key::from_static_str(key), int(value)));
        }
    }
    if let Some(split) = usage.get("cache_creation") {
        for (field, key) in CACHE_CREATION_FIELDS {
            if let Some(value) = split.get(field).and_then(Value::as_u64) {
                attributes.push((Key::from_static_str(key), int(value)));
            }
        }
    }
    if let Some(iterations) = usage.get("iterations").and_then(Value::as_array) {
        attributes.push((
            Key::from_static_str("claude_code.usage.iterations"),
            AnyValue::ListAny(Box::new(iterations.iter().map(iteration).collect())),
        ));
    }

    Some(Observation {
        event_name: USAGE_EVENT,
        time: Some(time.into()),
        attributes,
    })
}

fn iteration(entry: &Value) -> AnyValue {
    let mut fields = std::collections::HashMap::new();
    for (field, _) in TOKEN_FIELDS {
        if let Some(value) = entry.get(field).and_then(Value::as_u64) {
            fields.insert(Key::from_static_str(field), int(value));
        }
    }
    for field in ITERATION_TEXT_FIELDS {
        if let Some(value) = entry
            .get(field)
            .and_then(Value::as_str)
            .and_then(identifier)
        {
            fields.insert(Key::from_static_str(field), value);
        }
    }
    AnyValue::Map(Box::new(fields))
}

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name).and_then(Value::as_str)
}
