use std::collections::HashSet;
use std::fmt;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer as _};
use serde_json::Value;

use super::diff_trace::normalize_claude_model_id;
use crate::services::agent_trace_db::{ClaudeModelUsageCounters, ClaudeModelUsageSnapshot};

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
#[allow(
    dead_code,
    reason = "hook wiring lands in T03 of context/plans/claude-model-usage-observations.md"
)]
pub enum ClaudeTranscriptKind {
    Main,
    Subagent,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ClaudeTranscriptUsageSnapshot {
    pub agent_id: Option<String>,
    pub snapshot: ClaudeModelUsageSnapshot,
}

#[derive(Deserialize)]
struct UsageTranscriptRecord {
    #[serde(rename = "type")]
    record_type: Option<String>,
    #[serde(rename = "agentId")]
    agent_id: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<UsageTranscriptMessage>,
}

#[derive(Deserialize)]
struct UsageTranscriptMessage {
    id: Option<String>,
    model: Option<String>,
    stop_reason: Option<String>,
    usage: Option<serde_json::Map<String, Value>>,
}

#[allow(
    dead_code,
    reason = "hook wiring lands in T03 of context/plans/claude-model-usage-observations.md"
)]
pub fn read_claude_transcript_usage_snapshots(
    transcript_path: &Path,
    kind: ClaudeTranscriptKind,
) -> Result<Vec<ClaudeTranscriptUsageSnapshot>, ClaudeTranscriptReadError> {
    let file = File::open(transcript_path).map_err(|source| ClaudeTranscriptReadError::Open {
        path: transcript_path.to_path_buf(),
        source,
    })?;
    read_usage_snapshots_from(file, kind)
}

pub(crate) fn read_usage_snapshots_from<R: Read>(
    source: R,
    kind: ClaudeTranscriptKind,
) -> Result<Vec<ClaudeTranscriptUsageSnapshot>, ClaudeTranscriptReadError> {
    let mut reader = BufReader::new(source);
    let mut record = Vec::new();
    let mut seen = HashSet::new();
    let mut snapshots = Vec::new();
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
        if in_fork_context && parsed.record_type.as_deref() == Some("user") {
            in_fork_context = false;
        }
        if in_fork_context {
            continue;
        }
        let Some(snapshot) = usage_snapshot(parsed, kind) else {
            continue;
        };
        if seen.insert(snapshot.clone()) {
            snapshots.push(snapshot);
        }
    }

    Ok(snapshots)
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

    let iterations = usage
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
        });
    let agent_id = match kind {
        ClaudeTranscriptKind::Main => None,
        ClaudeTranscriptKind::Subagent => non_empty(record.agent_id),
    };

    Some(ClaudeTranscriptUsageSnapshot {
        agent_id,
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
mod tests {
    use std::io::{self, Cursor, Read, Seek, SeekFrom};

    use serde_json::{json, Value};

    use super::{
        find_claude_transcript_tool_use_model, find_tool_use_model_in, read_claude_subagent_meta,
        read_claude_transcript_usage_snapshots, read_subagent_meta_from, read_usage_snapshots_from,
        ClaudeSubagentMeta, ClaudeSubagentMetaReadError, ClaudeTranscriptKind,
        ClaudeTranscriptReadError, ClaudeTranscriptUsageSnapshot, CLAUDE_SUBAGENT_META_MAX_BYTES,
        CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES, CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES,
    };
    use crate::services::agent_trace_db::{
        AgentObservationPayload, ClaudeModelUsageCounters, ClaudeModelUsageSnapshot,
    };

    const MIB: usize = 1024 * 1024;

    fn tool_use_record(tool_use_id: &str, model: &str) -> String {
        serde_json::json!({
            "type": "assistant",
            "message": {
                "role": "assistant",
                "model": model,
                "content": [{"type": "tool_use", "id": tool_use_id, "name": "Write"}]
            }
        })
        .to_string()
    }

    fn tool_use_record_of_length(tool_use_id: &str, model: &str, length: usize) -> String {
        let empty = serde_json::json!({
            "type": "assistant",
            "pad": "",
            "message": {
                "role": "assistant",
                "model": model,
                "content": [{"type": "tool_use", "id": tool_use_id, "name": "Write"}]
            }
        })
        .to_string();
        let record = empty.replacen(
            "\"pad\":\"\"",
            &format!("\"pad\":\"{}\"", "x".repeat(length - empty.len())),
            1,
        );
        assert_eq!(record.len(), length);
        record
    }

    fn filler(length: usize) -> String {
        let mut out = String::new();
        while out.len() < length {
            let remaining = length - out.len();
            let record = if remaining > 1100 {
                format!("{{\"type\":\"user\",\"pad\":\"{}\"}}\n", "y".repeat(1000))
            } else {
                let overhead = "{\"type\":\"user\",\"pad\":\"\"}\n".len();
                if remaining > overhead {
                    format!(
                        "{{\"type\":\"user\",\"pad\":\"{}\"}}\n",
                        "y".repeat(remaining - overhead)
                    )
                } else {
                    format!("{}\n", " ".repeat(remaining - 1))
                }
            };
            out.push_str(&record);
        }
        assert_eq!(out.len(), length);
        out
    }

    fn lookup(bytes: Vec<u8>, tool_use_id: &str) -> Option<String> {
        find_tool_use_model_in(Cursor::new(bytes), tool_use_id).expect("in-memory read succeeds")
    }

    struct CountingReader<R> {
        inner: R,
        bytes_read: u64,
    }

    impl<R: Read> Read for CountingReader<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let read = self.inner.read(buf)?;
            self.bytes_read += read as u64;
            Ok(read)
        }
    }

    impl<R: Seek> Seek for CountingReader<R> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("disk gone"))
        }
    }

    impl Seek for FailingReader {
        fn seek(&mut self, _pos: SeekFrom) -> io::Result<u64> {
            Ok(64)
        }
    }

    #[test]
    fn claude_transcript_bounds_record_starting_exactly_at_window_start_is_found() {
        let record = tool_use_record("toolu_edge", "claude-opus-5-5");
        let window = usize::try_from(CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES).unwrap();
        let tail = filler(window - record.len() - 1);
        let transcript = format!("{}{record}\n{tail}", filler(MIB));

        assert_eq!(transcript.len() - transcript.find(&record).unwrap(), window);
        assert_eq!(
            lookup(transcript.into_bytes(), "toolu_edge").as_deref(),
            Some("claude-opus-5-5")
        );
    }

    #[test]
    fn claude_transcript_bounds_record_starting_one_byte_before_window_is_skipped() {
        let record = tool_use_record("toolu_edge", "claude-opus-5-5");
        let window = usize::try_from(CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES).unwrap();
        let tail = filler(window - record.len());
        let transcript = format!("{}{record}\n{tail}", filler(MIB));

        assert_eq!(
            transcript.len() - transcript.find(&record).unwrap(),
            window + 1
        );
        assert_eq!(lookup(transcript.into_bytes(), "toolu_edge"), None);
    }

    #[test]
    fn claude_transcript_bounds_record_at_cap_is_found_and_one_byte_over_is_skipped() {
        let at_cap = tool_use_record_of_length(
            "toolu_cap",
            "claude-opus-5-5",
            CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES,
        );
        let over_cap = tool_use_record_of_length(
            "toolu_over",
            "claude-opus-5-5",
            CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 1,
        );
        let transcript = format!("{at_cap}\n{over_cap}\n");

        assert_eq!(
            lookup(transcript.clone().into_bytes(), "toolu_cap").as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(lookup(transcript.into_bytes(), "toolu_over"), None);
    }

    #[test]
    fn claude_transcript_bounds_skips_oversized_and_malformed_records_and_continues() {
        let oversized = tool_use_record_of_length(
            "toolu_target",
            "claude-haiku-5-5",
            CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 10,
        );
        let mut transcript = Vec::new();
        transcript.extend_from_slice(oversized.as_bytes());
        transcript.push(b'\n');
        transcript
            .extend_from_slice(b"{\"type\":\"assistant\",\"message\":{\"model\":\"\xff\xfe\"}}\n");
        transcript.extend_from_slice(b"{not json\n");
        transcript.extend_from_slice(tool_use_record("toolu_target", "claude-opus-5-5").as_bytes());
        transcript.push(b'\n');

        assert_eq!(
            lookup(transcript, "toolu_target").as_deref(),
            Some("claude-opus-5-5")
        );
    }

    #[test]
    fn claude_transcript_bounds_missing_id_in_32_mib_transcript_reads_at_most_5_mib() {
        let transcript = filler(32 * MIB).into_bytes();
        let mut reader = CountingReader {
            inner: Cursor::new(transcript),
            bytes_read: 0,
        };

        let model = find_tool_use_model_in(&mut reader, "toolu_missing").expect("read succeeds");

        assert_eq!(model, None);
        assert!(
            reader.bytes_read <= 5 * MIB as u64,
            "read {} bytes",
            reader.bytes_read
        );
    }

    #[test]
    fn claude_transcript_bounds_open_failure_is_a_typed_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("missing.jsonl");

        let error = find_claude_transcript_tool_use_model(&missing, "toolu_a")
            .expect_err("missing transcript must fail to open");

        assert!(
            matches!(&error, ClaudeTranscriptReadError::Open { path, .. } if path == &missing),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn claude_transcript_bounds_read_failure_is_a_typed_error() {
        let error = find_tool_use_model_in(FailingReader, "toolu_a")
            .expect_err("failing reader must surface an error");

        assert!(
            matches!(error, ClaudeTranscriptReadError::Read(_)),
            "unexpected error: {error:?}"
        );
    }

    fn meta_of_length(agent_type: &str, tool_use_id: &str, length: usize) -> Vec<u8> {
        let empty =
            serde_json::json!({"agentType": agent_type, "toolUseId": tool_use_id, "pad": ""})
                .to_string();
        let pad = "x".repeat(length - empty.len());
        serde_json::json!({"agentType": agent_type, "toolUseId": tool_use_id, "pad": pad})
            .to_string()
            .into_bytes()
    }

    #[test]
    fn claude_subagent_meta_reads_agent_type_and_parent_tool_use_id() {
        let meta = read_subagent_meta_from(Cursor::new(
            br#"{"agentType":"general-purpose","toolUseId":"toolu_parent","description":"x"}"#,
        ))
        .unwrap();

        assert_eq!(
            meta,
            ClaudeSubagentMeta {
                agent_type: Some(String::from("general-purpose")),
                parent_tool_use_id: Some(String::from("toolu_parent")),
            }
        );
    }

    #[test]
    fn claude_subagent_meta_missing_or_non_string_fields_are_none() {
        let meta =
            read_subagent_meta_from(Cursor::new(br#"{"agentType":7,"toolUseId":"  "}"#)).unwrap();

        assert_eq!(meta, ClaudeSubagentMeta::default());
    }

    #[test]
    fn claude_subagent_meta_at_cap_is_read_and_one_byte_over_is_rejected() {
        let cap = usize::try_from(CLAUDE_SUBAGENT_META_MAX_BYTES).unwrap();

        let at_cap =
            read_subagent_meta_from(Cursor::new(meta_of_length("Explore", "toolu_p", cap)))
                .expect("meta at the cap is read");
        assert_eq!(at_cap.parent_tool_use_id.as_deref(), Some("toolu_p"));

        let over_cap =
            read_subagent_meta_from(Cursor::new(meta_of_length("Explore", "toolu_p", cap + 1)))
                .expect_err("meta over the cap is rejected");
        assert!(matches!(over_cap, ClaudeSubagentMetaReadError::Oversized));
    }

    #[test]
    fn claude_subagent_meta_malformed_and_missing_files_are_typed_errors() {
        let malformed = read_subagent_meta_from(Cursor::new(b"[\"not an object\"]"))
            .expect_err("non-object meta is rejected");
        assert!(matches!(
            malformed,
            ClaudeSubagentMetaReadError::Malformed(_)
        ));

        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("agent-a.meta.json");
        let error = read_claude_subagent_meta(&missing).expect_err("missing meta fails to open");
        assert!(
            matches!(&error, ClaudeSubagentMetaReadError::Open { path, .. } if path == &missing),
            "unexpected error: {error:?}"
        );
    }

    fn usage_record(
        message_id: &str,
        request_id: Option<&str>,
        stop_reason: Option<&str>,
        usage: &Value,
    ) -> Value {
        let mut record = json!({
            "type": "assistant",
            "uuid": format!("uuid-{message_id}"),
            "sessionId": "session-a",
            "timestamp": "2026-12-04T10:00:00.000Z",
            "message": {
                "id": message_id,
                "role": "assistant",
                "model": "claude-opus-5-5",
                "stop_reason": stop_reason,
                "content": [{"type": "text", "text": "hello"}],
                "usage": usage,
            }
        });
        if let Some(request_id) = request_id {
            record["requestId"] = json!(request_id);
        }
        record
    }

    fn full_usage(output_tokens: u64) -> Value {
        json!({
            "input_tokens": 12,
            "output_tokens": output_tokens,
            "cache_read_input_tokens": 3400,
            "cache_creation_input_tokens": 560,
            "cache_creation": {
                "ephemeral_5m_input_tokens": 60,
                "ephemeral_1h_input_tokens": 500,
            },
        })
    }

    fn user_record() -> Value {
        json!({"type": "user", "message": {"role": "user", "content": "go on"}})
    }

    fn jsonl(records: &[Value]) -> Vec<u8> {
        let mut out = String::new();
        for record in records {
            out.push_str(&record.to_string());
            out.push('\n');
        }
        out.into_bytes()
    }

    fn usage_snapshots(
        bytes: Vec<u8>,
        kind: ClaudeTranscriptKind,
    ) -> Vec<ClaudeTranscriptUsageSnapshot> {
        read_usage_snapshots_from(Cursor::new(bytes), kind).expect("in-memory read succeeds")
    }

    fn main_snapshots(bytes: Vec<u8>) -> Vec<ClaudeModelUsageSnapshot> {
        usage_snapshots(bytes, ClaudeTranscriptKind::Main)
            .into_iter()
            .map(|entry| {
                assert_eq!(entry.agent_id, None);
                entry.snapshot
            })
            .collect()
    }

    fn opus_snapshot(
        message_id: &str,
        request_id: Option<&str>,
        stop_reason: Option<&str>,
        output_tokens: u64,
    ) -> ClaudeModelUsageSnapshot {
        ClaudeModelUsageSnapshot {
            message_id: message_id.to_string(),
            request_id: request_id.map(str::to_string),
            model_id: Some(String::from("claude/claude-opus-5-5")),
            stop_reason: stop_reason.map(str::to_string),
            counters: ClaudeModelUsageCounters {
                input_tokens: Some(12),
                output_tokens: Some(output_tokens),
                cache_read_input_tokens: Some(3400),
                cache_creation_input_tokens: Some(560),
                cache_creation_5m_input_tokens: Some(60),
                cache_creation_1h_input_tokens: Some(500),
            },
            iterations: None,
        }
    }

    #[test]
    fn claude_model_usage_streamed_records_of_one_invocation_collapse_to_one_snapshot() {
        let mut second_block =
            usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250));
        second_block["uuid"] = json!("uuid-second-block");
        second_block["timestamp"] = json!("2026-12-04T10:00:01.000Z");
        second_block["message"]["content"] = json!([{"type": "tool_use", "id": "toolu_1"}]);
        let transcript = jsonl(&[
            usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250)),
            second_block,
            user_record(),
        ]);

        assert_eq!(
            main_snapshots(transcript),
            vec![opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250)]
        );
    }

    #[test]
    fn claude_model_usage_progressive_records_yield_in_progress_and_final_snapshots() {
        let transcript = jsonl(&[
            usage_record("msg_a", Some("req_a"), None, &full_usage(3)),
            usage_record("msg_a", Some("req_a"), Some("end_turn"), &full_usage(250)),
        ]);

        assert_eq!(
            main_snapshots(transcript),
            vec![
                opus_snapshot("msg_a", Some("req_a"), None, 3),
                opus_snapshot("msg_a", Some("req_a"), Some("end_turn"), 250),
            ]
        );
    }

    #[test]
    fn claude_model_usage_interrupted_invocation_keeps_its_in_progress_snapshot() {
        let transcript = jsonl(&[
            usage_record("msg_a", Some("req_a"), None, &full_usage(3)),
            usage_record("msg_a", Some("req_a"), None, &full_usage(3)),
            user_record(),
        ]);

        assert_eq!(
            main_snapshots(transcript),
            vec![opus_snapshot("msg_a", Some("req_a"), None, 3)]
        );
    }

    #[test]
    fn claude_model_usage_absent_request_id_and_cache_creation_stay_absent() {
        let usage = json!({
            "input_tokens": 0,
            "output_tokens": 7,
            "cache_read_input_tokens": 0,
        });
        let transcript = jsonl(&[usage_record("msg_a", None, Some("end_turn"), &usage)]);

        let snapshots = main_snapshots(transcript);

        let expected = ClaudeModelUsageSnapshot {
            message_id: String::from("msg_a"),
            request_id: None,
            model_id: Some(String::from("claude/claude-opus-5-5")),
            stop_reason: Some(String::from("end_turn")),
            counters: ClaudeModelUsageCounters {
                input_tokens: Some(0),
                output_tokens: Some(7),
                cache_read_input_tokens: Some(0),
                ..ClaudeModelUsageCounters::default()
            },
            iterations: None,
        };
        assert_eq!(snapshots, vec![expected]);
        let payload = serde_json::to_string(&AgentObservationPayload::ClaudeModelUsage(
            snapshots[0].clone(),
        ))
        .unwrap();
        assert_eq!(
            payload,
            r#"{"type":"claude_model_usage","message_id":"msg_a","model_id":"claude/claude-opus-5-5","stop_reason":"end_turn","input_tokens":0,"output_tokens":7,"cache_read_input_tokens":0}"#
        );
    }

    #[test]
    fn claude_model_usage_multiple_iterations_are_kept_unsummed_beside_top_level_counters() {
        let usage = json!({
            "input_tokens": 40,
            "output_tokens": 90,
            "cache_read_input_tokens": 1000,
            "cache_creation_input_tokens": 20,
            "iterations": [
                {
                    "type": "message",
                    "input_tokens": 35,
                    "output_tokens": 11,
                    "cache_read_input_tokens": 900,
                    "cache_creation_input_tokens": 0,
                    "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 0},
                },
                {
                    "type": "message",
                    "input_tokens": 40,
                    "output_tokens": 90,
                    "cache_read_input_tokens": 1000,
                    "cache_creation_input_tokens": 20,
                },
            ],
        });
        let transcript = jsonl(&[usage_record(
            "msg_a",
            Some("req_a"),
            Some("end_turn"),
            &usage,
        )]);

        let snapshots = main_snapshots(transcript);

        assert_eq!(snapshots.len(), 1);
        assert_eq!(
            snapshots[0].counters,
            ClaudeModelUsageCounters {
                input_tokens: Some(40),
                output_tokens: Some(90),
                cache_read_input_tokens: Some(1000),
                cache_creation_input_tokens: Some(20),
                ..ClaudeModelUsageCounters::default()
            }
        );
        assert_eq!(
            snapshots[0].iterations,
            Some(vec![
                ClaudeModelUsageCounters {
                    input_tokens: Some(35),
                    output_tokens: Some(11),
                    cache_read_input_tokens: Some(900),
                    cache_creation_input_tokens: Some(0),
                    cache_creation_5m_input_tokens: Some(0),
                    cache_creation_1h_input_tokens: Some(0),
                },
                ClaudeModelUsageCounters {
                    input_tokens: Some(40),
                    output_tokens: Some(90),
                    cache_read_input_tokens: Some(1000),
                    cache_creation_input_tokens: Some(20),
                    ..ClaudeModelUsageCounters::default()
                },
            ])
        );
        assert_eq!(
            snapshots[0].model_id.as_deref(),
            Some("claude/claude-opus-5-5")
        );
    }

    #[test]
    fn claude_model_usage_skips_records_that_are_not_model_invocations() {
        let mut without_id = usage_record("msg_x", Some("req_x"), Some("end_turn"), &full_usage(1));
        without_id["message"].as_object_mut().unwrap().remove("id");
        let mut blank_id = usage_record("  ", Some("req_x"), Some("end_turn"), &full_usage(1));
        blank_id["message"]["id"] = json!("  ");
        let mut synthetic = usage_record(
            "0b7c4f8e-6a8f-4f0e-9a0e-3d0f6f9e8a11",
            None,
            Some("stop_sequence"),
            &json!({"input_tokens": 0, "output_tokens": 0}),
        );
        synthetic["message"]["model"] = json!("<synthetic>");
        let mut without_usage = usage_record("msg_y", Some("req_y"), Some("end_turn"), &json!({}));
        without_usage["message"]
            .as_object_mut()
            .unwrap()
            .remove("usage");
        let mut user_with_usage =
            usage_record("msg_z", Some("req_z"), Some("end_turn"), &full_usage(5));
        user_with_usage["type"] = json!("user");

        let mut transcript = jsonl(&[
            without_id,
            blank_id,
            synthetic,
            without_usage,
            user_with_usage,
        ]);
        transcript.extend_from_slice(b"{not json\n");
        transcript
            .extend_from_slice(b"{\"type\":\"assistant\",\"message\":{\"id\":\"\xff\xfe\"}}\n");
        transcript.extend_from_slice(&jsonl(&[usage_record(
            "msg_kept",
            Some("req_kept"),
            Some("end_turn"),
            &full_usage(42),
        )]));

        assert_eq!(
            main_snapshots(transcript),
            vec![opus_snapshot(
                "msg_kept",
                Some("req_kept"),
                Some("end_turn"),
                42
            )]
        );
    }

    fn usage_record_of_length(message_id: &str, length: usize) -> String {
        let mut record = usage_record(
            message_id,
            Some("req_pad"),
            Some("end_turn"),
            &full_usage(9),
        );
        record["pad"] = json!("");
        let empty = record.to_string();
        record["pad"] = json!("x".repeat(length - empty.len()));
        let record = record.to_string();
        assert_eq!(record.len(), length);
        record
    }

    #[test]
    fn claude_model_usage_record_at_cap_is_read_and_one_byte_over_is_skipped() {
        let transcript = format!(
            "{}\n{}\n",
            usage_record_of_length("msg_at_cap", CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES),
            usage_record_of_length("msg_over_cap", CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 1),
        );

        let ids: Vec<String> = main_snapshots(transcript.into_bytes())
            .into_iter()
            .map(|snapshot| snapshot.message_id)
            .collect();

        assert_eq!(ids, vec![String::from("msg_at_cap")]);
    }

    #[test]
    fn claude_model_usage_unterminated_last_line_is_skipped_until_flushed() {
        let complete = usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250));
        let partial = usage_record("msg_b", Some("req_b"), Some("end_turn"), &full_usage(70));
        let mut transcript = jsonl(&[complete]);
        transcript.extend_from_slice(partial.to_string().as_bytes());

        assert_eq!(
            main_snapshots(transcript.clone()),
            vec![opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250)]
        );

        transcript.push(b'\n');
        assert_eq!(
            main_snapshots(transcript),
            vec![
                opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250),
                opus_snapshot("msg_b", Some("req_b"), Some("end_turn"), 70),
            ]
        );
    }

    #[test]
    fn claude_transcript_bounds_unterminated_last_line_still_resolves_tool_use_model() {
        let transcript = tool_use_record("toolu_last", "claude-opus-5-5");

        assert_eq!(
            lookup(transcript.into_bytes(), "toolu_last").as_deref(),
            Some("claude-opus-5-5")
        );
    }

    #[test]
    fn claude_model_usage_record_beyond_old_tail_window_is_read() {
        let mut transcript = jsonl(&[usage_record(
            "msg_early",
            Some("req_early"),
            Some("end_turn"),
            &full_usage(11),
        )]);
        let window = usize::try_from(CLAUDE_TRANSCRIPT_TAIL_WINDOW_BYTES).unwrap();
        transcript.extend_from_slice(filler(window + MIB).as_bytes());

        assert_eq!(
            main_snapshots(transcript),
            vec![opus_snapshot(
                "msg_early",
                Some("req_early"),
                Some("end_turn"),
                11
            )]
        );
    }

    fn with_agent(mut record: Value, agent_id: &str) -> Value {
        record["agentId"] = json!(agent_id);
        record["isSidechain"] = json!(true);
        record
    }

    #[test]
    fn claude_model_usage_forked_subagent_skips_copied_parent_invocation() {
        let fork_ref = json!({
            "type": "fork-context-ref",
            "agentId": "a730b7f5",
            "parentSessionId": "session-a",
            "parentLastUuid": "uuid-parent-last",
        });
        let mut copied_parent = with_agent(
            usage_record(
                "msg_parent",
                Some("req_parent"),
                Some("tool_use"),
                &full_usage(2608),
            ),
            "a730b7f5",
        );
        copied_parent["parentUuid"] = Value::Null;
        let transcript = jsonl(&[
            fork_ref,
            copied_parent,
            with_agent(user_record(), "a730b7f5"),
            with_agent(
                usage_record(
                    "msg_child",
                    Some("req_child"),
                    Some("tool_use"),
                    &full_usage(185),
                ),
                "a730b7f5",
            ),
            with_agent(
                usage_record(
                    "msg_child",
                    Some("req_child"),
                    Some("tool_use"),
                    &full_usage(185),
                ),
                "a730b7f5",
            ),
            with_agent(user_record(), "a730b7f5"),
        ]);

        assert_eq!(
            usage_snapshots(transcript, ClaudeTranscriptKind::Subagent),
            vec![ClaudeTranscriptUsageSnapshot {
                agent_id: Some(String::from("a730b7f5")),
                snapshot: opus_snapshot("msg_child", Some("req_child"), Some("tool_use"), 185),
            }]
        );
    }

    #[test]
    fn claude_model_usage_subagent_starting_with_user_record_keeps_every_invocation() {
        let transcript = jsonl(&[
            with_agent(user_record(), "agent-b"),
            with_agent(
                usage_record("msg_one", Some("req_one"), Some("tool_use"), &full_usage(5)),
                "agent-b",
            ),
            with_agent(user_record(), "agent-b"),
            with_agent(
                usage_record("msg_two", Some("req_two"), Some("end_turn"), &full_usage(6)),
                "agent-b",
            ),
        ]);

        let snapshots = usage_snapshots(transcript, ClaudeTranscriptKind::Subagent);

        assert_eq!(
            snapshots,
            vec![
                ClaudeTranscriptUsageSnapshot {
                    agent_id: Some(String::from("agent-b")),
                    snapshot: opus_snapshot("msg_one", Some("req_one"), Some("tool_use"), 5),
                },
                ClaudeTranscriptUsageSnapshot {
                    agent_id: Some(String::from("agent-b")),
                    snapshot: opus_snapshot("msg_two", Some("req_two"), Some("end_turn"), 6),
                },
            ]
        );
    }

    fn oversized_user_record(agent_id: &str) -> String {
        let pad = "u".repeat(CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES);
        let record = format!(
            r#"{{"parentUuid":null,"isSidechain":true,"agentId":"{agent_id}","type":"user","message":{{"role":"user","content":"{pad}"}}}}"#
        );
        assert!(record.len() > CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES);
        record
    }

    fn subagent_transcript(lines: &[String]) -> Vec<u8> {
        let mut out = String::new();
        for line in lines {
            out.push_str(line);
            out.push('\n');
        }
        out.into_bytes()
    }

    fn fork_context_ref(agent_id: &str) -> String {
        json!({
            "type": "fork-context-ref",
            "agentId": agent_id,
            "parentSessionId": "session-a",
            "parentLastUuid": "uuid-parent-last",
        })
        .to_string()
    }

    #[test]
    fn claude_model_usage_subagent_with_oversized_first_user_record_keeps_its_invocations() {
        let transcript = subagent_transcript(&[
            oversized_user_record("agent-b"),
            with_agent(
                usage_record("msg_one", Some("req_one"), Some("tool_use"), &full_usage(5)),
                "agent-b",
            )
            .to_string(),
            with_agent(user_record(), "agent-b").to_string(),
            with_agent(
                usage_record("msg_two", Some("req_two"), Some("end_turn"), &full_usage(6)),
                "agent-b",
            )
            .to_string(),
        ]);

        let ids: Vec<(Option<String>, String)> =
            usage_snapshots(transcript, ClaudeTranscriptKind::Subagent)
                .into_iter()
                .map(|entry| (entry.agent_id, entry.snapshot.message_id))
                .collect();

        assert_eq!(
            ids,
            vec![
                (Some(String::from("agent-b")), String::from("msg_one")),
                (Some(String::from("agent-b")), String::from("msg_two")),
            ]
        );
    }

    #[test]
    fn claude_model_usage_forked_subagent_with_oversized_first_user_record_skips_parent_only() {
        let transcript = subagent_transcript(&[
            fork_context_ref("a730b7f5"),
            with_agent(
                usage_record(
                    "msg_parent",
                    Some("req_parent"),
                    Some("tool_use"),
                    &full_usage(2608),
                ),
                "a730b7f5",
            )
            .to_string(),
            oversized_user_record("a730b7f5"),
            with_agent(
                usage_record(
                    "msg_child",
                    Some("req_child"),
                    Some("tool_use"),
                    &full_usage(185),
                ),
                "a730b7f5",
            )
            .to_string(),
        ]);

        assert_eq!(
            usage_snapshots(transcript, ClaudeTranscriptKind::Subagent),
            vec![ClaudeTranscriptUsageSnapshot {
                agent_id: Some(String::from("a730b7f5")),
                snapshot: opus_snapshot("msg_child", Some("req_child"), Some("tool_use"), 185),
            }]
        );
    }

    #[test]
    fn claude_model_usage_oversized_copied_parent_record_does_not_end_fork_context() {
        let pad = "p".repeat(CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES);
        let oversized_parent_block = format!(
            r#"{{"agentId":"a730b7f5","message":{{"id":"msg_parent","role":"assistant","content":[{{"type":"tool_use","input":{{"type":"user","pad":"{pad}"}}}}]}},"type":"assistant"}}"#
        );
        let transcript = subagent_transcript(&[
            fork_context_ref("a730b7f5"),
            oversized_parent_block,
            with_agent(
                usage_record(
                    "msg_parent",
                    Some("req_parent"),
                    Some("tool_use"),
                    &full_usage(2608),
                ),
                "a730b7f5",
            )
            .to_string(),
            with_agent(user_record(), "a730b7f5").to_string(),
            with_agent(
                usage_record(
                    "msg_child",
                    Some("req_child"),
                    Some("end_turn"),
                    &full_usage(185),
                ),
                "a730b7f5",
            )
            .to_string(),
        ]);

        let ids: Vec<String> = usage_snapshots(transcript, ClaudeTranscriptKind::Subagent)
            .into_iter()
            .map(|entry| entry.snapshot.message_id)
            .collect();

        assert_eq!(ids, vec![String::from("msg_child")]);
    }

    #[test]
    fn claude_model_usage_main_transcript_keeps_leading_invocation_without_agent_id() {
        let transcript = jsonl(&[
            with_agent(
                usage_record(
                    "msg_lead",
                    Some("req_lead"),
                    Some("end_turn"),
                    &full_usage(8),
                ),
                "stray-agent",
            ),
            user_record(),
        ]);

        assert_eq!(
            main_snapshots(transcript),
            vec![opus_snapshot(
                "msg_lead",
                Some("req_lead"),
                Some("end_turn"),
                8
            )]
        );
    }

    #[test]
    fn claude_model_usage_copied_session_yields_the_original_snapshots() {
        let original_records = [
            user_record(),
            usage_record("msg_a", Some("req_a"), None, &full_usage(3)),
            usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250)),
            user_record(),
            usage_record("msg_b", Some("req_b"), Some("end_turn"), &full_usage(40)),
        ];
        let copied_records: Vec<Value> = original_records
            .iter()
            .cloned()
            .map(|mut record| {
                record["sessionId"] = json!("session-copy");
                record
            })
            .chain([
                user_record(),
                usage_record("msg_c", Some("req_c"), Some("end_turn"), &full_usage(17)),
            ])
            .collect();

        let original = main_snapshots(jsonl(&original_records));
        let copied = main_snapshots(jsonl(&copied_records));

        assert_eq!(original.len(), 3);
        assert_eq!(copied[..3], original[..]);
        assert_eq!(
            copied[3..],
            [opus_snapshot("msg_c", Some("req_c"), Some("end_turn"), 17)]
        );
    }

    #[test]
    fn claude_model_usage_compaction_replay_does_not_duplicate_snapshots() {
        let compact_summary = json!({
            "type": "user",
            "isCompactSummary": true,
            "message": {"role": "user", "content": "This session is being continued..."},
        });
        let mut replayed = usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250));
        replayed["uuid"] = json!("uuid-replayed");
        replayed["timestamp"] = json!("2026-12-04T11:00:00.000Z");
        let transcript = jsonl(&[
            usage_record("msg_a", Some("req_a"), Some("tool_use"), &full_usage(250)),
            user_record(),
            json!({"type": "system", "subtype": "compact_boundary"}),
            compact_summary,
            replayed,
            usage_record("msg_b", Some("req_b"), Some("end_turn"), &full_usage(30)),
        ]);

        assert_eq!(
            main_snapshots(transcript),
            vec![
                opus_snapshot("msg_a", Some("req_a"), Some("tool_use"), 250),
                opus_snapshot("msg_b", Some("req_b"), Some("end_turn"), 30),
            ]
        );
    }

    #[test]
    fn claude_model_usage_missing_transcript_is_a_typed_open_error() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("missing.jsonl");

        let error = read_claude_transcript_usage_snapshots(&missing, ClaudeTranscriptKind::Main)
            .expect_err("missing transcript must fail to open");

        assert!(
            matches!(&error, ClaudeTranscriptReadError::Open { path, .. } if path == &missing),
            "unexpected error: {error:?}"
        );
    }

    #[test]
    fn claude_model_usage_read_failure_is_a_typed_error() {
        let error = read_usage_snapshots_from(FailingReader, ClaudeTranscriptKind::Main)
            .expect_err("failing reader must surface an error");

        assert!(
            matches!(error, ClaudeTranscriptReadError::Read(_)),
            "unexpected error: {error:?}"
        );
    }
}
