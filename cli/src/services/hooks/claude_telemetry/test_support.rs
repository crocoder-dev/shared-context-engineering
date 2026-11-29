#![allow(
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use opentelemetry_proto::tonic::common::v1::{any_value, KeyValue};
use opentelemetry_proto::tonic::metrics::v1::{metric, number_data_point};
use opentelemetry_proto::tonic::trace::v1::Span;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::observe::{
    observe, parse_record_time_ns, Context, HookEvent, Observation, ObserveError, ToolEnd,
    ToolStart,
};
use super::pricing::BillingMode;
use super::state::StateStore;

pub const SESSION: &str = "sess-1";
pub const REPOSITORY: &str = "https://example.test/org/repo";
pub const FINGERPRINT: &str = "fingerprint-a";

pub fn rfc3339(second: u64) -> String {
    let base = chrono::DateTime::parse_from_rfc3339("2026-11-29T10:00:00Z").expect("base");
    let offset = chrono::Duration::seconds(i64::try_from(second).expect("small"));
    (base + offset).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub fn ns(second: u64) -> u64 {
    parse_record_time_ns(&rfc3339(second)).expect("valid timestamp")
}

pub struct Harness {
    pub dir: tempfile::TempDir,
    pub store: StateStore,
    pub transcript: PathBuf,
    pub fingerprint: String,
}

impl Harness {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let transcript = dir
            .path()
            .join("projects/p")
            .join(format!("{SESSION}.jsonl"));
        fs::create_dir_all(transcript.parent().expect("parent")).expect("transcript dir");
        fs::write(&transcript, "").expect("transcript");
        let store = StateStore::new(&dir.path().join("state"));
        Self {
            dir,
            store,
            transcript,
            fingerprint: FINGERPRINT.to_string(),
        }
    }

    pub fn state_dir(&self) -> PathBuf {
        self.store.session_dir(SESSION).expect("safe id")
    }

    pub fn subagent_transcript(&self, agent_id: &str) -> PathBuf {
        self.transcript
            .parent()
            .expect("parent")
            .join(SESSION)
            .join("subagents")
            .join(format!("agent-{agent_id}.jsonl"))
    }

    pub fn append_main(&self, text: &str) {
        append(&self.transcript, text);
    }

    pub fn append_subagent(&self, agent_id: &str, text: &str) {
        append(&self.subagent_transcript(agent_id), text);
    }

    pub fn try_observe(&self, event: &HookEvent, second: u64) -> Result<Observation, ObserveError> {
        self.try_observe_as(SESSION, event, second)
    }

    pub fn try_observe_as(
        &self,
        session_id: &str,
        event: &HookEvent,
        second: u64,
    ) -> Result<Observation, ObserveError> {
        observe(
            &self.store,
            &Context {
                session_id,
                transcript_path: &self.transcript,
                repository_id: REPOSITORY,
                fingerprint: &self.fingerprint,
                billing_mode: BillingMode::Api,
                now_ns: ns(second),
            },
            event,
        )
    }

    pub fn observe(&self, event: &HookEvent, second: u64) -> Observation {
        self.try_observe(event, second).expect("observe succeeds")
    }
}

pub fn append(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("open transcript");
    file.write_all(text.as_bytes()).expect("append");
}

pub fn user_line(second: u64, prompt_id: &str, text: &str) -> String {
    format!(
        "{}\n",
        json!({
            "type": "user",
            "timestamp": rfc3339(second),
            "promptId": prompt_id,
            "message": {"role": "user", "content": [{"type": "text", "text": text}]},
        })
    )
}

pub struct Call<'a> {
    pub second: u64,
    pub request_id: &'a str,
    pub model: &'a str,
    pub usage: serde_json::Value,
    pub text: &'a str,
}

pub fn full_usage(
    input: u64,
    output: u64,
    cache_read: u64,
    cache_creation: u64,
) -> serde_json::Value {
    json!({
        "input_tokens": input,
        "output_tokens": output,
        "cache_read_input_tokens": cache_read,
        "cache_creation_input_tokens": cache_creation,
    })
}

pub fn assistant_line(call: &Call<'_>) -> String {
    format!(
        "{}\n",
        json!({
            "type": "assistant",
            "timestamp": rfc3339(call.second),
            "requestId": call.request_id,
            "message": {
                "role": "assistant",
                "model": call.model,
                "content": [{"type": "text", "text": call.text}],
                "usage": call.usage,
            },
        })
    )
}

pub fn simple_call(
    second: u64,
    request_id: &str,
    model: &str,
    tokens: (u64, u64, u64, u64),
) -> String {
    assistant_line(&Call {
        second,
        request_id,
        model,
        usage: full_usage(tokens.0, tokens.1, tokens.2, tokens.3),
        text: "ok",
    })
}

pub fn tool_start(id: &str, name: &str, agent: Option<&str>) -> HookEvent {
    HookEvent::ToolStart(ToolStart {
        tool_use_id: id.to_string(),
        tool_name: name.to_string(),
        agent_id: agent.map(str::to_string),
        skill_name: None,
    })
}

pub fn tool_end(id: &str, name: &str, agent: Option<&str>, failed: bool) -> HookEvent {
    HookEvent::ToolEnd(ToolEnd {
        tool_use_id: id.to_string(),
        tool_name: name.to_string(),
        agent_id: agent.map(str::to_string),
        failed,
    })
}

pub fn string_attr(attributes: &[KeyValue], name: &str) -> Option<String> {
    attributes
        .iter()
        .find(|attribute| attribute.key == name)
        .and_then(|attribute| attribute.value.as_ref())
        .and_then(|value| match value.value.as_ref()? {
            any_value::Value::StringValue(text) => Some(text.clone()),
            _ => None,
        })
}

pub fn int_attr(attributes: &[KeyValue], name: &str) -> Option<i64> {
    attributes
        .iter()
        .find(|attribute| attribute.key == name)
        .and_then(|attribute| attribute.value.as_ref())
        .and_then(|value| match value.value.as_ref()? {
            any_value::Value::IntValue(number) => Some(*number),
            _ => None,
        })
}

pub fn spans(request: &ExportTraceServiceRequest) -> Vec<Span> {
    request
        .resource_spans
        .iter()
        .flat_map(|resource| &resource.scope_spans)
        .flat_map(|scope| scope.spans.clone())
        .collect()
}

pub fn spans_named(request: &ExportTraceServiceRequest, prefix: &str) -> Vec<Span> {
    spans(request)
        .into_iter()
        .filter(|span| span.name.starts_with(prefix))
        .collect()
}

#[derive(Clone, Debug)]
pub struct Point {
    pub metric: String,
    pub unit: String,
    pub attributes: Vec<KeyValue>,
    pub start_ns: u64,
    pub time_ns: u64,
    pub value: f64,
    pub temporality: i32,
    pub monotonic: bool,
}

pub fn points(request: &ExportMetricsServiceRequest) -> Vec<Point> {
    let mut out = Vec::new();
    for resource in &request.resource_metrics {
        for scope in &resource.scope_metrics {
            for metric in &scope.metrics {
                let Some(metric::Data::Sum(sum)) = &metric.data else {
                    panic!("non-sum metric {}", metric.name);
                };
                for point in &sum.data_points {
                    let value = match point.value.as_ref().expect("value") {
                        number_data_point::Value::AsInt(value) => *value as f64,
                        number_data_point::Value::AsDouble(value) => *value,
                    };
                    out.push(Point {
                        metric: metric.name.clone(),
                        unit: metric.unit.clone(),
                        attributes: point.attributes.clone(),
                        start_ns: point.start_time_unix_nano,
                        time_ns: point.time_unix_nano,
                        value,
                        temporality: sum.aggregation_temporality,
                        monotonic: sum.is_monotonic,
                    });
                }
            }
        }
    }
    out
}

pub fn points_named(request: &ExportMetricsServiceRequest, name: &str) -> Vec<Point> {
    points(request)
        .into_iter()
        .filter(|point| point.metric == name)
        .collect()
}

pub fn token_totals(request: &ExportMetricsServiceRequest) -> BTreeMap<(String, String), f64> {
    points_named(request, "claude_code.token.usage")
        .into_iter()
        .map(|point| {
            (
                (
                    string_attr(&point.attributes, "model").expect("model"),
                    string_attr(&point.attributes, "type").expect("type"),
                ),
                point.value,
            )
        })
        .collect()
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PointIdentity {
    pub metric: String,
    pub point_id: String,
    pub record_hash: String,
}

fn sha_hex(parts: &[String]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hasher
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn canonical_attributes(attributes: &[KeyValue]) -> String {
    let mut sorted: Vec<String> = attributes.iter().map(|kv| format!("{kv:?}")).collect();
    sorted.sort();
    sorted.join("|")
}

/// Models the warehouse transformer's identity formula as described by the
/// plan: `series_id` hashes resource, scope, metric, and point attributes;
/// `point_id` hashes `series_id` with both timestamps; `record_hash` also
/// covers the value and the point itself.
pub fn point_identities(request: &ExportMetricsServiceRequest) -> Vec<PointIdentity> {
    let mut out = Vec::new();
    for resource in &request.resource_metrics {
        let resource_attributes =
            canonical_attributes(&resource.resource.as_ref().expect("resource").attributes);
        for scope in &resource.scope_metrics {
            let scope_message = scope.scope.as_ref().expect("scope");
            for metric in &scope.metrics {
                let Some(metric::Data::Sum(sum)) = &metric.data else {
                    continue;
                };
                for point in &sum.data_points {
                    let point_attributes = canonical_attributes(&point.attributes);
                    let series_id = sha_hex(&[
                        resource_attributes.clone(),
                        scope_message.name.clone(),
                        scope_message.version.clone(),
                        metric.name.clone(),
                        metric.unit.clone(),
                        "sum".to_string(),
                        sum.aggregation_temporality.to_string(),
                        point_attributes,
                    ]);
                    let point_id = sha_hex(&[
                        series_id,
                        point.start_time_unix_nano.to_string(),
                        point.time_unix_nano.to_string(),
                    ]);
                    let record_hash = sha_hex(&[point_id.clone(), format!("{point:?}")]);
                    out.push(PointIdentity {
                        metric: metric.name.clone(),
                        point_id,
                        record_hash,
                    });
                }
            }
        }
    }
    out
}

pub fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("dest");
    for entry in fs::read_dir(from).expect("read dir").flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}
