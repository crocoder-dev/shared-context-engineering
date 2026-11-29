//! Bounded token-usage recovery from Claude Code transcripts.
//!
//! The accounting rules (call-key precedence, last-streamed-entry-wins,
//! fallback iteration summing, turn boundaries, replay skipping, slash-command
//! skill detection) are ported from the Dash0 reference implementation,
//! `internal/transcript/transcript.go` in
//! <https://github.com/dash0hq/dash0-agent-plugin> at commit
//! `093fb794a98a04f935eb91d7865aac959cc35eb0` (Apache-2.0).

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::services::hooks::claude_model_resolver::claude_subagent_transcript_path;
use crate::services::hooks::claude_transcript::read_capped_line;

pub const USAGE_WINDOW_MAX_BYTES: u64 = 32 * 1024 * 1024;
pub const UNKNOWN_MODEL: &str = "unknown";
const SYNTHETIC_MODEL: &str = "<synthetic>";

const COMMAND_NAME_OPEN: &str = "<command-name>";
const COMMAND_NAME_CLOSE: &str = "</command-name>";
const SKILL_BASE_DIR_PREFIX: &str = "Base directory for this skill: ";

#[derive(Debug)]
pub enum UsageReadError {
    Unavailable { path: PathBuf, source: io::Error },
    OffsetBeyondEnd { offset: u64, length: u64 },
    InvalidSubagentPath,
    Io(io::Error),
}

impl fmt::Display for UsageReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable { path, source } => write!(
                f,
                "Claude transcript '{}' is unavailable: {source}",
                path.display()
            ),
            Self::OffsetBeyondEnd { offset, length } => write!(
                f,
                "Claude transcript checkpoint {offset} is beyond its length {length}"
            ),
            Self::InvalidSubagentPath => {
                write!(f, "Claude subagent transcript path cannot be derived")
            }
            Self::Io(source) => write!(f, "failed to read Claude transcript: {source}"),
        }
    }
}

impl std::error::Error for UsageReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Unavailable { source, .. } | Self::Io(source) => Some(source),
            Self::OffsetBeyondEnd { .. } | Self::InvalidSubagentPath => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowStop {
    EndOfTranscript,
    PartialTrailingRecord,
    SyntaxError,
    ByteBudget,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TokenMeasurement {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_creation: Option<u64>,
    pub cache_creation_5m: Option<u64>,
    pub cache_creation_1h: Option<u64>,
}

impl TokenMeasurement {
    fn add(&mut self, other: &Self) {
        add_optional(&mut self.input, other.input);
        add_optional(&mut self.output, other.output);
        add_optional(&mut self.cache_read, other.cache_read);
        add_optional(&mut self.cache_creation, other.cache_creation);
        add_optional(&mut self.cache_creation_5m, other.cache_creation_5m);
        add_optional(&mut self.cache_creation_1h, other.cache_creation_1h);
    }
}

fn add_optional(total: &mut Option<u64>, value: Option<u64>) {
    if let Some(value) = value {
        *total = Some(total.unwrap_or(0).saturating_add(value));
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TurnUsage {
    pub models: BTreeMap<String, TokenMeasurement>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UsageWindow {
    pub turns: Vec<TurnUsage>,
    pub counted_keys: Vec<String>,
    pub next_offset: u64,
    pub last_record_timestamp: Option<String>,
    pub last_turn_skill_command: Option<String>,
    pub oversized_records_skipped: u32,
    pub stop: WindowStop,
}

impl UsageWindow {
    pub fn is_truncated(&self) -> bool {
        self.stop != WindowStop::EndOfTranscript
    }

    pub fn totals_by_model(&self) -> BTreeMap<String, TokenMeasurement> {
        let mut totals: BTreeMap<String, TokenMeasurement> = BTreeMap::new();
        for turn in &self.turns {
            for (model, measurement) in &turn.models {
                totals.entry(model.clone()).or_default().add(measurement);
            }
        }
        totals
    }
}

pub fn read_usage_window(
    transcript_path: &Path,
    from_offset: u64,
    counted_keys: &HashSet<String>,
) -> Result<UsageWindow, UsageReadError> {
    let mut file = File::open(transcript_path).map_err(|source| UsageReadError::Unavailable {
        path: transcript_path.to_path_buf(),
        source,
    })?;
    let length = file.seek(SeekFrom::End(0)).map_err(UsageReadError::Io)?;
    if from_offset > length {
        return Err(UsageReadError::OffsetBeyondEnd {
            offset: from_offset,
            length,
        });
    }
    file.seek(SeekFrom::Start(from_offset))
        .map_err(UsageReadError::Io)?;
    scan_window(
        file,
        from_offset,
        length - from_offset,
        USAGE_WINDOW_MAX_BYTES,
        counted_keys,
    )
}

pub fn read_subagent_usage_window(
    main_transcript_path: &Path,
    session_id: &str,
    agent_id: &str,
    from_offset: u64,
    counted_keys: &HashSet<String>,
) -> Result<UsageWindow, UsageReadError> {
    let path = claude_subagent_transcript_path(main_transcript_path, session_id, agent_id)
        .ok_or(UsageReadError::InvalidSubagentPath)?;
    read_usage_window(&path, from_offset, counted_keys)
}

fn scan_window<R: Read>(
    source: R,
    from_offset: u64,
    available_bytes: u64,
    max_bytes: u64,
    supplied_counted_keys: &HashSet<String>,
) -> Result<UsageWindow, UsageReadError> {
    let readable = available_bytes.min(max_bytes);
    let mut reader = BufReader::new(source.take(readable));
    let mut scan = WindowScan::new(supplied_counted_keys);
    let mut record = Vec::new();
    let mut consumed = 0u64;
    let mut stop = WindowStop::EndOfTranscript;

    loop {
        let Some(line) = read_capped_line(&mut reader, &mut record).map_err(UsageReadError::Io)?
        else {
            if readable < available_bytes {
                stop = WindowStop::ByteBudget;
            }
            break;
        };
        if !line.terminated {
            stop = if readable < available_bytes {
                WindowStop::ByteBudget
            } else {
                WindowStop::PartialTrailingRecord
            };
            break;
        }
        if line.oversized {
            scan.oversized_records_skipped += 1;
        } else if !record.iter().all(u8::is_ascii_whitespace) {
            match serde_json::from_slice::<Value>(&record) {
                Err(_) => {
                    stop = WindowStop::SyntaxError;
                    break;
                }
                Ok(value) => {
                    if let Ok(entry) = serde_json::from_value::<Entry>(value) {
                        scan.apply(entry, from_offset + consumed);
                    }
                }
            }
        }
        consumed += line.bytes;
    }

    Ok(scan.finish(from_offset + consumed, stop))
}

#[derive(Deserialize)]
struct Entry {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    #[serde(rename = "promptId")]
    prompt_id: Option<String>,
    #[serde(rename = "isMeta", default)]
    is_meta: bool,
    timestamp: Option<String>,
    message: Option<Message>,
}

#[derive(Deserialize)]
struct Message {
    id: Option<String>,
    role: Option<String>,
    model: Option<String>,
    usage: Option<RawUsage>,
    content: Option<Value>,
}

#[derive(Deserialize)]
struct RawUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation: Option<RawCacheCreation>,
    iterations: Option<Vec<RawIteration>>,
}

#[derive(Deserialize)]
struct RawCacheCreation {
    ephemeral_5m_input_tokens: Option<u64>,
    ephemeral_1h_input_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct RawIteration {
    #[serde(rename = "input_tokens")]
    input: Option<u64>,
    #[serde(rename = "output_tokens")]
    output: Option<u64>,
    #[serde(rename = "cache_creation_input_tokens")]
    cache_creation: Option<u64>,
    #[serde(rename = "cache_read_input_tokens")]
    cache_read: Option<u64>,
}

impl RawUsage {
    fn effective(&self) -> TokenMeasurement {
        let (short_ttl, long_ttl) = self.cache_creation.as_ref().map_or((None, None), |split| {
            (
                split.ephemeral_5m_input_tokens,
                split.ephemeral_1h_input_tokens,
            )
        });
        let mut measurement = match self.iterations.as_deref() {
            Some(iterations) if iterations.len() > 1 => {
                let mut sum = TokenMeasurement::default();
                for iteration in iterations {
                    add_optional(&mut sum.input, iteration.input);
                    add_optional(&mut sum.output, iteration.output);
                    add_optional(&mut sum.cache_read, iteration.cache_read);
                    add_optional(&mut sum.cache_creation, iteration.cache_creation);
                }
                sum
            }
            _ => TokenMeasurement {
                input: self.input_tokens,
                output: self.output_tokens,
                cache_read: self.cache_read_input_tokens,
                cache_creation: self.cache_creation_input_tokens,
                ..TokenMeasurement::default()
            },
        };
        measurement.cache_creation_5m = short_ttl;
        measurement.cache_creation_1h = long_ttl;
        measurement
    }
}

struct CountedCall {
    key: String,
    model: String,
    measurement: TokenMeasurement,
}

#[derive(Default)]
struct TurnScan {
    calls: Vec<CountedCall>,
    command: Option<String>,
    skill_dir: Option<String>,
}

impl TurnScan {
    fn skill_command(&self) -> Option<String> {
        let command = self.command.as_deref()?;
        let skill_dir = self.skill_dir.as_deref()?;
        let last_segment = command.rsplit(':').next().unwrap_or(command);
        (last_segment == skill_dir).then(|| command.to_string())
    }

    fn into_usage(self) -> (TurnUsage, Vec<String>) {
        let mut usage = TurnUsage::default();
        let mut keys = Vec::with_capacity(self.calls.len());
        for call in self.calls {
            usage
                .models
                .entry(call.model)
                .or_default()
                .add(&call.measurement);
            keys.push(call.key);
        }
        (usage, keys)
    }
}

struct WindowScan {
    counted: HashSet<String>,
    seen_prompt_ids: HashSet<String>,
    turn: TurnScan,
    turns: Vec<TurnUsage>,
    counted_keys: Vec<String>,
    last_record_timestamp: Option<String>,
    oversized_records_skipped: u32,
}

impl WindowScan {
    fn new(supplied_counted_keys: &HashSet<String>) -> Self {
        Self {
            counted: supplied_counted_keys.clone(),
            seen_prompt_ids: HashSet::new(),
            turn: TurnScan::default(),
            turns: Vec::new(),
            counted_keys: Vec::new(),
            last_record_timestamp: None,
            oversized_records_skipped: 0,
        }
    }

    fn apply(&mut self, entry: Entry, record_offset: u64) {
        if self.starts_turn(&entry) {
            self.close_turn();
            self.turn.command = entry
                .message
                .as_ref()
                .and_then(|message| message.content.as_ref())
                .and_then(command_name);
            return;
        }

        if entry.kind.as_deref() == Some("user") && entry.is_meta {
            if self.turn.command.is_some() && self.turn.skill_dir.is_none() {
                self.turn.skill_dir = entry
                    .message
                    .as_ref()
                    .and_then(|message| message.content.as_ref())
                    .and_then(skill_directory_name);
            }
            return;
        }

        if entry.kind.as_deref() != Some("assistant") {
            return;
        }
        let Some(message) = entry.message else {
            return;
        };
        let Some(usage) = message.usage.as_ref() else {
            return;
        };

        if message.model.as_deref() == Some(SYNTHETIC_MODEL) {
            return;
        }

        let key = message
            .id
            .clone()
            .filter(|value| !value.is_empty())
            .or_else(|| entry.request_id.clone().filter(|value| !value.is_empty()))
            .unwrap_or_else(|| format!("entry-{record_offset}"));
        if self.counted.contains(&key) {
            return;
        }

        let call = CountedCall {
            key: key.clone(),
            model: message
                .model
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| UNKNOWN_MODEL.to_string()),
            measurement: usage.effective(),
        };
        match self
            .turn
            .calls
            .iter_mut()
            .find(|existing| existing.key == key)
        {
            Some(existing) => *existing = call,
            None => self.turn.calls.push(call),
        }
        if let Some(timestamp) = entry.timestamp {
            self.last_record_timestamp = Some(timestamp);
        }
    }

    fn starts_turn(&mut self, entry: &Entry) -> bool {
        if entry.kind.as_deref() != Some("user") {
            return false;
        }
        let prompt_id = entry.prompt_id.as_deref().filter(|value| !value.is_empty());
        let is_new_prompt = prompt_id.is_some_and(|id| {
            !self.seen_prompt_ids.is_empty() && !self.seen_prompt_ids.contains(id)
        });
        if let Some(id) = prompt_id {
            self.seen_prompt_ids.insert(id.to_string());
        }
        is_real_user_message(entry) || (entry.is_meta && is_new_prompt)
    }

    fn close_turn(&mut self) {
        let finished = std::mem::take(&mut self.turn);
        if finished.calls.is_empty() {
            return;
        }
        let (usage, keys) = finished.into_usage();
        for key in keys {
            self.counted.insert(key.clone());
            self.counted_keys.push(key);
        }
        self.turns.push(usage);
    }

    fn finish(mut self, next_offset: u64, stop: WindowStop) -> UsageWindow {
        let last_turn_skill_command = self.turn.skill_command();
        self.close_turn();
        UsageWindow {
            turns: self.turns,
            counted_keys: self.counted_keys,
            next_offset,
            last_record_timestamp: self.last_record_timestamp,
            last_turn_skill_command,
            oversized_records_skipped: self.oversized_records_skipped,
            stop,
        }
    }
}

fn is_real_user_message(entry: &Entry) -> bool {
    if entry.kind.as_deref() != Some("user") || entry.is_meta {
        return false;
    }
    let Some(message) = entry.message.as_ref() else {
        return false;
    };
    if message.role.as_deref() != Some("user") {
        return false;
    }
    let first_block_is_tool_result = message
        .content
        .as_ref()
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.first())
        .and_then(|block| block.get("type"))
        .and_then(Value::as_str)
        == Some("tool_result");
    !first_block_is_tool_result
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn command_name(content: &Value) -> Option<String> {
    let text = content_text(content);
    let start = text.find(COMMAND_NAME_OPEN)? + COMMAND_NAME_OPEN.len();
    let end = start + text[start..].find(COMMAND_NAME_CLOSE)?;
    let name = text[start..end].trim().strip_prefix('/')?;
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| name.to_string())
}

fn skill_directory_name(content: &Value) -> Option<String> {
    let text = content_text(content);
    let start = text.find(SKILL_BASE_DIR_PREFIX)? + SKILL_BASE_DIR_PREFIX.len();
    let path = text[start..].lines().next()?.trim();
    let name = path.rsplit(['/', '\\']).next()?;
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/services/hooks/claude_telemetry/fixtures")
            .join(name)
    }

    fn read(name: &str) -> UsageWindow {
        read_usage_window(&fixture(name), 0, &HashSet::new()).expect("fixture reads")
    }

    fn measurement(
        input: u64,
        output: u64,
        cache_read: u64,
        cache_creation: u64,
    ) -> TokenMeasurement {
        TokenMeasurement {
            input: Some(input),
            output: Some(output),
            cache_read: Some(cache_read),
            cache_creation: Some(cache_creation),
            ..TokenMeasurement::default()
        }
    }

    fn input_output(input: u64, output: u64) -> TokenMeasurement {
        TokenMeasurement {
            input: Some(input),
            output: Some(output),
            ..TokenMeasurement::default()
        }
    }

    fn with_cache_read(mut measurement: TokenMeasurement, cache_read: u64) -> TokenMeasurement {
        measurement.cache_read = Some(cache_read);
        measurement
    }

    fn only_model(window: &UsageWindow) -> (String, TokenMeasurement) {
        let totals = window.totals_by_model();
        assert_eq!(totals.len(), 1, "{totals:?}");
        totals.into_iter().next().expect("one model")
    }

    fn last_turn_total(window: &UsageWindow) -> TokenMeasurement {
        let mut total = TokenMeasurement::default();
        for measurement in window.turns.last().expect("a turn").models.values() {
            total.add(measurement);
        }
        total
    }

    fn write_tempfile(dir: &tempfile::TempDir, name: &str, contents: &str) -> PathBuf {
        let path = dir.path().join(name);
        fs::write(&path, contents).expect("write transcript");
        path
    }

    #[test]
    fn streamed_duplicates_count_each_call_once_with_the_last_entry() {
        let window = read("streamed_duplicates.jsonl");
        let (model, totals) = only_model(&window);
        assert_eq!(model, "claude-opus-4-5");
        assert_eq!(totals.input, Some(104));
        assert_eq!(totals.output, Some(150 + 133 + 139));
        assert_eq!(totals.cache_creation, Some(15_643 + 5_762));
        assert_eq!(totals.cache_read, Some(15_643));
        assert_eq!(window.counted_keys, vec!["req_001", "msg_a", "msg_b"]);
    }

    #[test]
    fn multiple_calls_sum_with_cache_creation_breakdown() {
        let window = read("multi_call_cache.jsonl");
        let (_, totals) = only_model(&window);
        assert_eq!(totals.input, Some(200));
        assert_eq!(totals.output, Some(100));
        assert_eq!(totals.cache_creation, Some(300));
        assert_eq!(totals.cache_creation_5m, Some(50));
        assert_eq!(totals.cache_creation_1h, Some(250));
    }

    #[test]
    fn absent_measurements_stay_absent() {
        let window = read("partial_usage.jsonl");
        let (_, totals) = only_model(&window);
        assert_eq!(totals.input, Some(100));
        assert_eq!(totals.output, Some(50));
        assert_eq!(totals.cache_read, None);
        assert_eq!(totals.cache_creation, None);
        assert_eq!(totals.cache_creation_5m, None);
        assert_eq!(totals.cache_creation_1h, None);
    }

    #[test]
    fn fallback_iterations_are_summed_once_per_call() {
        let window = read("fallback_iterations.jsonl");
        let (_, totals) = only_model(&window);
        assert_eq!(totals.input, Some(11_214));
        assert_eq!(totals.output, Some(700));
        assert_eq!(totals.cache_creation, Some(150));
        assert_eq!(totals.cache_read, Some(3_000));
        assert_eq!(totals.cache_creation_5m, Some(0));
        assert_eq!(totals.cache_creation_1h, Some(100));
    }

    #[test]
    fn single_and_empty_iterations_match_top_level_fields() {
        let window = read("single_iteration.jsonl");
        let (_, totals) = only_model(&window);
        assert_eq!(totals, measurement(300, 100, 600, 400));
    }

    #[test]
    fn replayed_history_is_not_counted_again() {
        let window = read("replayed_history.jsonl");
        assert_eq!(window.turns.len(), 2);
        assert_eq!(last_turn_total(&window), measurement(1, 20, 200, 100));
        let (_, totals) = only_model(&window);
        assert_eq!(totals, measurement(3, 1_020, 900_200, 5_100));
        assert_eq!(window.counted_keys, vec!["msg_old", "msg_new"]);
    }

    #[test]
    fn late_flushed_tail_is_attributed_to_the_current_turn() {
        let window = read("late_flush.jsonl");
        assert_eq!(last_turn_total(&window), measurement(8, 80, 0, 0));
        assert_eq!(
            window.last_record_timestamp.as_deref(),
            Some("2026-07-17T12:01:05.000Z")
        );
    }

    #[test]
    fn counted_keys_supplied_by_the_caller_are_skipped() {
        let supplied: HashSet<String> = ["msg_a".to_string()].into_iter().collect();
        let window =
            read_usage_window(&fixture("streamed_duplicates.jsonl"), 0, &supplied).expect("reads");
        let (_, totals) = only_model(&window);
        assert_eq!(totals.input, Some(102));
        assert_eq!(totals.output, Some(150 + 139));
        assert!(!window.counted_keys.contains(&"msg_a".to_string()));
    }

    #[test]
    fn a_repeated_call_within_one_turn_is_counted_once() {
        let window = read("repeated_call_in_turn.jsonl");
        assert_eq!(window.turns.len(), 1);
        assert_eq!(last_turn_total(&window), measurement(7, 70, 0, 0));
    }

    #[test]
    fn meta_prompts_with_new_prompt_ids_start_turns_and_models_follow_calls() {
        let window = read("loop_wakeups.jsonl");
        assert_eq!(window.turns.len(), 4);
        assert_eq!(
            window.turns[0].models["model-0"],
            with_cache_read(input_output(2, 30), 3_000)
        );
        assert_eq!(
            window.turns[1].models["model-1"],
            with_cache_read(input_output(2, 12), 300)
        );
        let totals = window.totals_by_model();
        assert_eq!(
            totals.keys().map(String::as_str).collect::<Vec<_>>(),
            ["model-0", "model-1", "model-2", "model-3"]
        );
        assert_eq!(
            last_turn_total(&window),
            with_cache_read(input_output(2, 12), 300)
        );
    }

    #[test]
    fn meta_prompt_with_a_seen_prompt_id_does_not_start_a_turn() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_tempfile(
            &dir,
            "t.jsonl",
            concat!(
                r#"{"type":"user","promptId":"p0","message":{"role":"user","content":"go"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"a","usage":{"input_tokens":1,"output_tokens":1}}}"#,
                "\n",
                r#"{"type":"user","isMeta":true,"promptId":"p0","message":{"role":"user","content":"relay"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"id":"m2","role":"assistant","model":"a","usage":{"input_tokens":2,"output_tokens":2}}}"#,
                "\n",
            ),
        );
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert_eq!(window.turns.len(), 1);
        assert_eq!(last_turn_total(&window).input, Some(3));
    }

    #[test]
    fn tool_result_and_meta_relays_do_not_close_a_turn_and_keep_skill_usage() {
        let window = read("skill_only_turn.jsonl");
        assert_eq!(window.turns.len(), 1);
        assert_eq!(last_turn_total(&window), measurement(2, 87, 20_977, 10_513));
    }

    #[test]
    fn model_change_within_a_session_is_split_per_model() {
        let window = read("model_change.jsonl");
        let totals = window.totals_by_model();
        assert_eq!(totals["claude-haiku-4-5"], measurement(10, 5, 1_000, 100));
        assert_eq!(totals["claude-opus-4-5"], measurement(20, 7, 2_000, 200));
    }

    #[test]
    fn calls_without_a_model_are_grouped_under_unknown() {
        let window = read("unknown_model.jsonl");
        let totals = window.totals_by_model();
        assert_eq!(totals["claude-future-9"], measurement(5, 6, 7, 8));
        assert_eq!(totals[UNKNOWN_MODEL], measurement(1, 2, 3, 4));
    }

    #[test]
    fn synthetic_interrupt_messages_are_not_counted() {
        let path = fixture("real/synthetic_interrupt.jsonl");
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("window");
        let totals = window.totals_by_model();
        assert_eq!(totals.len(), 1);
        assert_eq!(
            totals["claude-haiku-5-5"],
            measurement(2, 347, 14_693, 3_747)
        );
        assert_eq!(window.counted_keys, vec!["msg_1"]);
        assert_eq!(
            window.last_record_timestamp.as_deref(),
            Some("2026-11-29T01:49:12.000Z")
        );
    }

    #[test]
    fn forked_history_ahead_of_the_baseline_is_never_counted() {
        let path = fixture("forked.jsonl");
        let contents = fs::read_to_string(&path).expect("fixture");
        let marker = contents.find("FORK-POINT").expect("marker line");
        let baseline = (contents[marker..].find('\n').expect("newline") + marker + 1) as u64;

        let from_baseline = read_usage_window(&path, baseline, &HashSet::new()).expect("reads");
        assert_eq!(only_model(&from_baseline).1, input_output(5, 50));

        let from_start = read("forked.jsonl");
        assert_eq!(only_model(&from_start).1, input_output(105, 1_050));
    }

    #[test]
    fn a_resumed_window_continues_from_the_returned_offset_without_recounting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = concat!(
            r#"{"type":"user","message":{"role":"user","content":"one"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"a","usage":{"input_tokens":1,"output_tokens":10}},"timestamp":"2026-01-01T00:00:01.000Z"}"#,
            "\n",
        );
        let second = concat!(
            r#"{"type":"assistant","message":{"id":"m2","role":"assistant","model":"a","usage":{"input_tokens":2,"output_tokens":20}},"timestamp":"2026-01-01T00:00:02.000Z"}"#,
            "\n",
        );
        let path = write_tempfile(&dir, "t.jsonl", first);
        let one = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert_eq!(one.next_offset, first.len() as u64);
        assert_eq!(
            one.last_record_timestamp.as_deref(),
            Some("2026-01-01T00:00:01.000Z")
        );

        fs::write(&path, format!("{first}{second}")).expect("append");
        let counted: HashSet<String> = one.counted_keys.iter().cloned().collect();
        let two = read_usage_window(&path, one.next_offset, &counted).expect("reads");
        let (_, totals) = only_model(&two);
        assert_eq!(totals.input, Some(2));
        assert_eq!(two.next_offset, (first.len() + second.len()) as u64);
    }

    #[test]
    fn subagent_transcripts_are_read_from_their_own_offset() {
        let main = fixture("subagent/sess-1.jsonl");
        let window = read_subagent_usage_window(&main, "sess-1", "a1", 0, &HashSet::new())
            .expect("subagent reads");
        let (model, totals) = only_model(&window);
        assert_eq!(model, "claude-haiku-4-5");
        assert_eq!(totals, measurement(40, 90, 500, 60));

        let main_window = read_usage_window(&main, 0, &HashSet::new()).expect("main reads");
        let (_, main_totals) = only_model(&main_window);
        assert_eq!(main_totals, input_output(10, 20));
    }

    #[test]
    fn unsafe_subagent_ids_are_rejected_without_reading() {
        let main = fixture("subagent/sess-1.jsonl");
        for (session, agent) in [("../sess-1", "a1"), ("sess-1", "../../a1"), ("sess-1", "")] {
            assert!(matches!(
                read_subagent_usage_window(&main, session, agent, 0, &HashSet::new()),
                Err(UsageReadError::InvalidSubagentPath)
            ));
        }
    }

    #[test]
    fn a_missing_transcript_is_reported_as_unavailable() {
        let dir = tempfile::tempdir().expect("tempdir");
        let result = read_usage_window(&dir.path().join("nope.jsonl"), 0, &HashSet::new());
        assert!(matches!(result, Err(UsageReadError::Unavailable { .. })));
    }

    #[test]
    fn an_offset_beyond_the_transcript_end_is_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_tempfile(&dir, "t.jsonl", "{}\n");
        let result = read_usage_window(&path, 99, &HashSet::new());
        assert!(matches!(
            result,
            Err(UsageReadError::OffsetBeyondEnd {
                offset: 99,
                length: 3
            })
        ));
    }

    #[test]
    fn an_empty_transcript_yields_an_empty_complete_window() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_tempfile(&dir, "t.jsonl", "");
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert!(window.turns.is_empty());
        assert_eq!(window.next_offset, 0);
        assert_eq!(window.last_record_timestamp, None);
        assert!(!window.is_truncated());
    }

    #[test]
    fn a_partial_trailing_record_is_not_consumed() {
        let path = fixture("torn_final_entry.jsonl");
        let contents = fs::read_to_string(&path).expect("fixture");
        let complete_len = contents.rfind('\n').expect("newline") as u64 + 1;
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert_eq!(window.stop, WindowStop::PartialTrailingRecord);
        assert!(window.is_truncated());
        assert_eq!(window.next_offset, complete_len);
        let (_, totals) = only_model(&window);
        assert_eq!(totals.input, Some(10));
        assert_eq!(totals.output, Some(20));
    }

    #[test]
    fn a_syntax_error_ends_the_read_before_the_broken_record() {
        let path = fixture("torn_mid_file.jsonl");
        let contents = fs::read_to_string(&path).expect("fixture");
        let broken_start = contents
            .find(r#"{"type":"assistant","requestId":"broken""#)
            .expect("broken") as u64;
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert_eq!(window.stop, WindowStop::SyntaxError);
        assert_eq!(window.next_offset, broken_start);
        let (model, totals) = only_model(&window);
        assert_eq!(model, "first-model");
        assert_eq!(totals.input, Some(10));
    }

    #[test]
    fn a_type_mismatch_skips_only_that_entry() {
        let window = read("type_mismatch.jsonl");
        assert_eq!(window.stop, WindowStop::EndOfTranscript);
        let (model, totals) = only_model(&window);
        assert_eq!(model, "later-model");
        assert_eq!(totals.input, Some(7));
    }

    #[test]
    fn negative_token_counts_are_a_type_mismatch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_tempfile(
            &dir,
            "t.jsonl",
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"go"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"a","usage":{"input_tokens":-5,"output_tokens":1}}}"#,
                "\n",
                r#"{"type":"assistant","message":{"id":"m2","role":"assistant","model":"a","usage":{"input_tokens":4,"output_tokens":1}}}"#,
                "\n",
            ),
        );
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert_eq!(window.counted_keys, vec!["m2"]);
    }

    #[test]
    fn an_oversized_record_is_skipped_and_reading_continues() {
        let dir = tempfile::tempdir().expect("tempdir");
        let huge = "x".repeat(
            crate::services::hooks::claude_transcript::CLAUDE_TRANSCRIPT_MAX_RECORD_BYTES + 10,
        );
        let contents = format!(
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"{huge}\"}}}}\n{}\n",
            r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"a","usage":{"input_tokens":3,"output_tokens":1}}}"#
        );
        let path = write_tempfile(&dir, "t.jsonl", &contents);
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert_eq!(window.oversized_records_skipped, 1);
        assert_eq!(window.next_offset, contents.len() as u64);
        assert_eq!(only_model(&window).1.input, Some(3));
    }

    #[test]
    fn the_byte_budget_bounds_a_window_at_a_record_boundary() {
        let line = format!(
            "{}\n",
            r#"{"type":"assistant","message":{"id":"m1","role":"assistant","model":"a","usage":{"input_tokens":1,"output_tokens":1}}}"#
        );
        let source = line.repeat(3);
        let max_bytes = (line.len() * 2 + 5) as u64;
        let window = scan_window(
            source.as_bytes(),
            0,
            source.len() as u64,
            max_bytes,
            &HashSet::new(),
        )
        .expect("scans");
        assert_eq!(window.stop, WindowStop::ByteBudget);
        assert!(window.is_truncated());
        assert_eq!(window.next_offset, (line.len() * 2) as u64);
    }

    #[test]
    fn a_budget_exactly_at_a_record_boundary_reports_the_remainder_as_budget_limited() {
        let line = "{}\n";
        let source = line.repeat(3);
        let window = scan_window(
            source.as_bytes(),
            0,
            source.len() as u64,
            (line.len() * 2) as u64,
            &HashSet::new(),
        )
        .expect("scans");
        assert_eq!(window.stop, WindowStop::ByteBudget);
        assert_eq!(window.next_offset, (line.len() * 2) as u64);
    }

    #[test]
    fn slash_command_skills_are_detected_per_turn() {
        let skill_relay = r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: /home/me/.claude/plugins/cache/mp/writing/0.3.0/skills/unslop\n\n# Unslop\n"}]}}"#;
        let command = r#"{"type":"user","message":{"role":"user","content":"<command-message>writing:unslop</command-message>\n<command-name>/writing:unslop</command-name>\n<command-args>text</command-args>"}}"#;
        let answer = r#"{"type":"assistant","message":{"id":"msg_a","role":"assistant","model":"m","usage":{"input_tokens":1,"output_tokens":1}}}"#;
        let plain = r#"{"type":"user","message":{"role":"user","content":"please unslop this"}}"#;
        let cases: Vec<(&str, Vec<&str>, Option<&str>)> = vec![
            (
                "command and relay",
                vec![command, skill_relay, answer],
                Some("writing:unslop"),
            ),
            (
                "project skill",
                vec![
                    r#"{"type":"user","message":{"role":"user","content":"<command-name>/tidy</command-name>"}}"#,
                    r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: /repo/.claude/skills/tidy\n"}]}}"#,
                    answer,
                ],
                Some("tidy"),
            ),
            (
                "built-in command loads no skill",
                vec![
                    r#"{"type":"user","message":{"role":"user","content":"<command-name>/compact</command-name>"}}"#,
                    answer,
                ],
                None,
            ),
            (
                "skill loaded mid-turn is not a command",
                vec![plain, skill_relay, answer],
                None,
            ),
            (
                "relay naming another skill",
                vec![
                    r#"{"type":"user","message":{"role":"user","content":"<command-name>/writing:unslop</command-name>"}}"#,
                    r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: /home/me/.claude/skills/other\n"}]}}"#,
                    answer,
                ],
                None,
            ),
            (
                "only the current turn counts",
                vec![command, skill_relay, answer, plain, answer],
                None,
            ),
            (
                "an earlier relay does not satisfy a later command",
                vec![plain, skill_relay, answer, command, answer],
                None,
            ),
            (
                "second invocation read from its own turn",
                vec![command, skill_relay, answer, command, skill_relay, answer],
                Some("writing:unslop"),
            ),
            (
                "path containing a space",
                vec![
                    command,
                    r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: /Users/guy moses/.claude/plugins/cache/mp/writing/0.3.0/skills/unslop\n\n# Unslop\n"}]}}"#,
                    answer,
                ],
                Some("writing:unslop"),
            ),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, lines, expected) in cases {
            let path = write_tempfile(&dir, "t.jsonl", &format!("{}\n", lines.join("\n")));
            let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
            assert_eq!(
                window.last_turn_skill_command.as_deref(),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn a_wake_up_turn_after_a_skill_turn_invokes_no_skill() {
        let window = read("skill_then_wakeup.jsonl");
        assert_eq!(window.last_turn_skill_command, None);
    }

    #[test]
    fn a_skill_command_turn_without_usage_still_reports_the_command() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_tempfile(
            &dir,
            "t.jsonl",
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"<command-name>/tidy</command-name>"}}"#,
                "\n",
                r#"{"type":"user","isMeta":true,"message":{"role":"user","content":"Base directory for this skill: /repo/.claude/skills/tidy\n"}}"#,
                "\n",
            ),
        );
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("reads");
        assert!(window.turns.is_empty());
        assert_eq!(window.last_turn_skill_command.as_deref(), Some("tidy"));
    }
}
