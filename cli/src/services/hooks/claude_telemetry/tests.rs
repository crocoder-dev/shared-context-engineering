use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsPartialSuccess, ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::any_value::Value as ProtoValue;
use opentelemetry_proto::tonic::common::v1::{AnyValue as ProtoAnyValue, KeyValue};
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use prost::Message as _;
use serde_json::{json, Map, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::services::error::CliError;
use crate::services::managed_telemetry::{select_mode, ManagedTelemetryMode};
use crate::services::observability::traits::{Logger, NoopLogger};
use crate::services::telemetry_credential_storage::{TelemetryCredential, TelemetryIdentity};

use super::checkpoint::{
    Binding, CollectionState, Cursor, SessionFiles, LOCK_TIMEOUT, MAX_SUBAGENTS,
};
use super::error::CheckpointError;
use super::export::{
    encoded_size, model_field, request_budget, token_field, Scope, EXPORT_BUDGET, MAX_REQUEST_BYTES,
};
pub(crate) use super::hook::OBSERVED_EVENTS;
use super::hook::{
    observe_hook, Authorization, Collector, LIFECYCLE_EVENT, MAX_DISCOVERY_ENTRIES,
    MAX_RECORDS_PER_EXPORT,
};
use super::transcript::{
    read_source, Budget, Source, COMPACTION_EVENT, TURN_DURATION_EVENT, USAGE_EVENT, USER_EVENT,
};
use super::TelemetryError;

const SESSION: &str = "sess-hook";
const BEARER: &str = "bearer-secret-token";
const REPOSITORY: &str = "repository-a";
const SENTINEL: &str = "SENTINEL-PRIVATE";
const FIXED_TIME: &str = "2026-11-29T00:00:00.000Z";
const DRAIN_EVENTS: [&str; 6] = [
    "UserPromptSubmit",
    "PostCompact",
    "SubagentStop",
    "Stop",
    "StopFailure",
    "SessionEnd",
];
const ENVELOPE: [&str; 4] = [
    "session.id",
    "sce.repository.id",
    "sce.observation.id",
    "claude_code.transcript.offset",
];
const SCRUB_PLACEHOLDERS: [&str; 2] = ["scrubbed", "[scrubbed]"];
const PROHIBITED_FIELDS: [&str; 22] = [
    "prompt",
    "content",
    "text",
    "thinking",
    "input",
    "tool_input",
    "tool_response",
    "command",
    "cwd",
    "transcript_path",
    "file_path",
    "path",
    "title",
    "authorization",
    "token",
    "error_details",
    "last_assistant_message",
    "reason",
    "permission_suggestions",
    "custom_instructions",
    "compact_summary",
    "summary",
];
const PROHIBITED_PRICING_FIELDS: [&str; 2] = ["estimated_cache_write_usd", "pricing"];
const REJECTED_MODELS: [&str; 30] = [
    "provider/model.v1",
    "config/file.json",
    "sk-ant-example-secret",
    "anthropic/sk-ant-example-secret",
    "arn:aws:bedrock:us-east-1:123456789012:inference-profile/us.anthropic.claude",
    "ARN:aws:bedrock",
    "https://example.com/claude-opus-5-5",
    "/home/user/claude-opus-5-5",
    "./claude-opus-5-5",
    "../claude-opus-5-5",
    "claude-opus-5-5/../secret",
    "anthropic/../claude-opus-5-5",
    "C:\\claude-opus-5-5",
    "C:/claude-opus-5-5",
    "us-east-1.anthropic.claude-sonnet-4-5-v1:0",
    "openai/claude-opus-5-5",
    "anthropic/sonnet",
    "claude-",
    "claude-opus-5-5@",
    "claude-opus-5-5@2025/1",
    "claude-opus-5-5:",
    "Claude-Opus-5-5",
    "claude opus",
    "\"claude\"",
    "gpt-4o",
    "first-model",
    "narn:x",
    "..",
    "",
    "sonnet[2m]",
];

pub(crate) fn loopback_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .tls_certs_only(Vec::new())
        .build()
        .unwrap()
}

fn binding(repository: &str, workspace: &str, user: &str) -> Binding {
    Binding {
        repository: repository.to_string(),
        workspace: workspace.to_string(),
        user: user.to_string(),
    }
}

fn default_binding() -> Binding {
    binding(REPOSITORY, "workspace-1", "user-1")
}

fn authorization(binding: Binding) -> Authorization {
    let credential = TelemetryCredential {
        token: BEARER.to_string(),
        accessor: "accessor".to_string(),
        expires_at_unix_seconds: u64::from(u32::MAX),
        identity: TelemetryIdentity {
            user_id: binding.user.clone(),
            workspace_id: binding.workspace.clone(),
        },
    };
    let ManagedTelemetryMode::Managed { bearer, .. } = select_mode(Some(credential), 0) else {
        panic!("credential must be usable");
    };
    Authorization { binding, bearer }
}

pub(crate) fn authorization_for(repository: &str) -> Authorization {
    authorization(binding(repository, "workspace-1", "user-1"))
}

#[derive(Clone, Copy)]
pub(crate) enum Reply {
    Ok,
    Status500,
    PartialReject,
    Stall,
}

type Captured = (String, Vec<u8>);

pub(crate) struct Receiver {
    pub(crate) endpoint: &'static str,
    requests: Arc<Mutex<Vec<Captured>>>,
}

impl Receiver {
    pub(crate) async fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 8192];
                    loop {
                        let Ok(read) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
                            continue;
                        };
                        let head = String::from_utf8_lossy(&buffer[..end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|value| value.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buffer.len() < end + 4 + length {
                            continue;
                        }
                        sink.lock()
                            .unwrap()
                            .push((head, buffer[end + 4..end + 4 + length].to_vec()));
                        let body = match reply {
                            Reply::PartialReject => ExportLogsServiceResponse {
                                partial_success: Some(ExportLogsPartialSuccess {
                                    rejected_log_records: 1,
                                    error_message: "rejected".to_string(),
                                }),
                            }
                            .encode_to_vec(),
                            _ => Vec::new(),
                        };
                        let status = match reply {
                            Reply::Ok | Reply::PartialReject => "200 OK",
                            Reply::Status500 => "500 Internal Server Error",
                            Reply::Stall => {
                                tokio::time::sleep(Duration::from_secs(30)).await;
                                return;
                            }
                        };
                        let head = format!(
                            "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-type: application/x-protobuf\r\ncontent-length: {}\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&body).await;
                        return;
                    }
                });
            }
        });
        Self {
            endpoint: Box::leak(format!("http://{address}/v1/logs").into_boxed_str()),
            requests,
        }
    }

    pub(crate) fn requests(&self) -> Vec<Captured> {
        self.requests.lock().unwrap().clone()
    }

    pub(crate) fn records(&self) -> Vec<LogRecord> {
        self.requests()
            .iter()
            .flat_map(|(_, body)| {
                ExportLogsServiceRequest::decode(body.as_slice())
                    .unwrap()
                    .resource_logs
            })
            .flat_map(|resource| resource.scope_logs)
            .flat_map(|scope| scope.log_records)
            .collect()
    }

    fn events(&self, event: &str) -> Vec<LogRecord> {
        self.records()
            .into_iter()
            .filter(|record| record.event_name == event)
            .collect()
    }
}

fn attribute<'a>(record: &'a LogRecord, key: &str) -> Option<&'a ProtoValue> {
    record
        .attributes
        .iter()
        .find(|attribute| attribute.key == key)
        .and_then(|attribute| attribute.value.as_ref())
        .and_then(|value| value.value.as_ref())
}

fn text(record: &LogRecord, key: &str) -> Option<String> {
    match attribute(record, key) {
        Some(ProtoValue::StringValue(value)) => Some(value.clone()),
        _ => None,
    }
}

fn number(record: &LogRecord, key: &str) -> Option<u64> {
    match attribute(record, key) {
        Some(ProtoValue::IntValue(value)) => u64::try_from(*value).ok(),
        _ => None,
    }
}

fn entries<'a>(record: &'a LogRecord, key: &str) -> Vec<&'a ProtoAnyValue> {
    match attribute(record, key) {
        Some(ProtoValue::ArrayValue(list)) => list.values.iter().collect(),
        _ => Vec::new(),
    }
}

fn entry<'a>(value: &'a ProtoAnyValue, key: &str) -> Option<&'a ProtoValue> {
    let Some(ProtoValue::KvlistValue(map)) = &value.value else {
        return None;
    };
    map.values
        .iter()
        .find(|entry| entry.key == key)
        .and_then(|entry| entry.value.as_ref())
        .and_then(|value| value.value.as_ref())
}

fn entry_text(value: &ProtoAnyValue, key: &str) -> Option<String> {
    match entry(value, key) {
        Some(ProtoValue::StringValue(text)) => Some(text.clone()),
        _ => None,
    }
}

fn entry_number(value: &ProtoAnyValue, key: &str) -> Option<u64> {
    match entry(value, key) {
        Some(ProtoValue::IntValue(number)) => u64::try_from(*number).ok(),
        _ => None,
    }
}

fn ids(records: &[LogRecord]) -> HashSet<String> {
    records
        .iter()
        .map(|record| text(record, "sce.observation.id").unwrap())
        .collect()
}

/// Flattens attributes into JSON keyed by attribute name, naming the fields of
/// list entries `key[index].field`, so typed values can be compared exactly.
fn flatten(prefix: &str, attributes: &[KeyValue], fields: &mut Map<String, Value>) {
    for attribute in attributes {
        let key = format!("{prefix}{}", attribute.key);
        match attribute
            .value
            .as_ref()
            .and_then(|value| value.value.as_ref())
        {
            Some(ProtoValue::StringValue(value)) => {
                fields.insert(key, json!(value));
            }
            Some(ProtoValue::IntValue(value)) => {
                fields.insert(key, json!(value));
            }
            Some(ProtoValue::BoolValue(value)) => {
                fields.insert(key, json!(value));
            }
            Some(ProtoValue::ArrayValue(list)) => {
                for (index, item) in list.values.iter().enumerate() {
                    let Some(ProtoValue::KvlistValue(map)) = &item.value else {
                        panic!("{key}[{index}] is not a key-value list");
                    };
                    flatten(&format!("{key}[{index}]."), &map.values, fields);
                }
            }
            other => panic!("{key} has an unexpected value: {other:?}"),
        }
    }
}

/// Every exported attribute except the identity envelope shared by all records.
fn fields(record: &LogRecord) -> Value {
    let mut fields = Map::new();
    flatten("", &record.attributes, &mut fields);
    for key in ENVELOPE {
        fields.remove(key);
    }
    Value::Object(fields)
}

fn assert_private(receiver: &Receiver, forbidden: &[&str]) {
    for (head, body) in receiver.requests() {
        for needle in forbidden {
            assert!(
                !head.contains(&needle.to_lowercase()),
                "{needle} in headers"
            );
            assert!(
                !body
                    .windows(needle.len())
                    .any(|window| window == needle.as_bytes()),
                "{needle} in a request body"
            );
        }
        let request = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
        for resource in request.resource_logs {
            let mut attributes = resource.resource.unwrap_or_default().attributes;
            for scope in resource.scope_logs {
                for record in scope.log_records {
                    attributes.extend(record.attributes);
                }
            }
            let mut flattened = Map::new();
            flatten("", &attributes, &mut flattened);
            for key in flattened.keys() {
                let leaf = key.rsplit('.').next().unwrap_or(key);
                assert!(
                    !PROHIBITED_FIELDS.contains(&leaf)
                        && !PROHIBITED_PRICING_FIELDS.contains(&leaf),
                    "{key} is prohibited"
                );
            }
        }
    }
}

fn assert_private_checkpoint(session: &Session, forbidden: &[&str]) {
    let raw = fs::read_to_string(session.state_file()).unwrap();
    let state: CollectionState = serde_json::from_str(&raw).unwrap();
    assert_eq!(
        serde_json::to_value(&state).unwrap(),
        serde_json::from_str::<Value>(&raw).unwrap(),
        "the checkpoint holds nothing but collection state"
    );
    assert!(state
        .subagents
        .keys()
        .all(|agent_id| token_field(agent_id).is_some()));
    for needle in forbidden.iter().chain(&[BEARER, "transcripts"]) {
        assert!(!raw.contains(needle), "{needle} in the checkpoint");
    }
}

struct Session {
    _dir: tempfile::TempDir,
    project: PathBuf,
    state_root: PathBuf,
    transcript: PathBuf,
}

impl Session {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        fs::create_dir_all(project.join(".git")).unwrap();
        let transcripts = dir.path().join("transcripts");
        fs::create_dir_all(&transcripts).unwrap();
        Self {
            project,
            state_root: dir.path().join("state"),
            transcript: transcripts.join(format!("{SESSION}.jsonl")),
            _dir: dir,
        }
    }

    async fn started(receiver: &Receiver) -> Self {
        let session = Self::new();
        session
            .hook(&session.collector(receiver), "UserPromptSubmit", &json!({}))
            .await;
        session
    }

    fn subagents_dir(&self) -> PathBuf {
        self.transcript.with_extension("").join("subagents")
    }

    fn subagent_transcript(&self, agent_id: &str) -> PathBuf {
        self.subagents_dir().join(format!("agent-{agent_id}.jsonl"))
    }

    fn state_file(&self) -> PathBuf {
        self.state_root
            .join("sce")
            .join("claude-telemetry")
            .join(format!("{SESSION}.json"))
    }

    fn state(&self) -> Option<CollectionState> {
        serde_json::from_slice(&fs::read(self.state_file()).ok()?).ok()
    }

    fn files(&self) -> SessionFiles {
        SessionFiles::new(&self.state_root, SESSION).unwrap()
    }

    /// A lock-free denial leaves its revocation for the next lock holder, so
    /// this takes the lock to observe it.
    fn revoked(&self) -> bool {
        self.files().lock(LOCK_TIMEOUT).unwrap().load().is_none()
    }

    fn collector_with<A>(&self, endpoint: &'static str, authorize: A) -> Collector<A>
    where
        A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    {
        Collector {
            client: loopback_client(),
            state_root: self.state_root.clone(),
            logs_endpoint: endpoint,
            authorize,
        }
    }

    fn collector(
        &self,
        receiver: &Receiver,
    ) -> Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError>> {
        self.collector_with(receiver.endpoint, async |_: &Path| {
            Ok(authorization_for(REPOSITORY))
        })
    }

    fn denied(
        &self,
        receiver: &Receiver,
    ) -> Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError>> {
        self.collector_with(receiver.endpoint, async |_: &Path| {
            Err(TelemetryError::TelemetryDisabled)
        })
    }

    fn payload(&self, event: &str, extra: &Value) -> String {
        let mut payload = json!({
            "hook_event_name": event,
            "session_id": SESSION,
            "transcript_path": self.transcript,
            "cwd": self.project,
        });
        for (key, value) in extra.as_object().into_iter().flatten() {
            payload[key] = value.clone();
        }
        payload.to_string()
    }

    async fn hook<A>(&self, collector: &Collector<A>, event: &str, extra: &Value)
    where
        A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    {
        self.hook_logged(collector, event, extra, None::<&NoopLogger>)
            .await;
    }

    async fn hook_logged<A, L>(
        &self,
        collector: &Collector<A>,
        event: &str,
        extra: &Value,
        logger: Option<&L>,
    ) where
        A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
        L: Logger,
    {
        observe_hook(
            collector,
            &self.payload(event, extra),
            self.project.to_str(),
            logger,
        )
        .await;
    }
}

/// Runs a hook on its own runtime thread so tests can hold it at an
/// authorization gate or a stalled export while other hooks run.
fn spawn_hook<A>(
    session: &Arc<Session>,
    collector: Collector<A>,
    event: &'static str,
    extra: Value,
) -> JoinHandle<()>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError> + Send + 'static,
{
    let session = Arc::clone(session);
    tokio::task::spawn_blocking(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(session.hook(&collector, event, &extra));
    })
}

fn spawn_denied(session: &Arc<Session>, receiver: &Receiver) -> JoinHandle<()> {
    spawn_hook(session, session.denied(receiver), "PreToolUse", json!({}))
}

/// A collector whose authorization signals `entered` and then waits for `release`.
fn gated(
    session: &Session,
    receiver: &Receiver,
    entered: &Arc<Notify>,
    release: &Arc<Notify>,
) -> Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError> + Send + 'static> {
    let (entered, release) = (Arc::clone(entered), Arc::clone(release));
    session.collector_with(receiver.endpoint, async move |_: &Path| {
        entered.notify_one();
        release.notified().await;
        Ok(authorization_for(REPOSITORY))
    })
}

/// Starts every hook at once, each on its own thread, with an authorization
/// delay that keeps the session lock contended.
async fn concurrently(
    session: &Arc<Session>,
    endpoint: &'static str,
    hooks: Vec<(&'static str, Value)>,
) {
    let barrier = Arc::new(Barrier::new(hooks.len()));
    let tasks: Vec<_> = hooks
        .into_iter()
        .map(|(event, extra)| {
            let (session, barrier) = (Arc::clone(session), Arc::clone(&barrier));
            tokio::task::spawn_blocking(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let collector = session.collector_with(endpoint, async |_: &Path| {
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    Ok(authorization_for(REPOSITORY))
                });
                barrier.wait();
                runtime.block_on(session.hook(&collector, event, &extra));
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
}

fn tool_hooks(event: &'static str, count: usize) -> Vec<(&'static str, Value)> {
    (0..count)
        .map(|index| {
            (
                event,
                json!({"tool_name": "Read", "tool_use_id": format!("toolu_{index}")}),
            )
        })
        .collect()
}

async fn await_request(receiver: &Receiver) {
    while receiver.requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[derive(Default)]
struct RecordingLogger {
    warnings: Mutex<Vec<(String, String)>>,
    revokes: Option<SessionFiles>,
}

impl Logger for RecordingLogger {
    fn info(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn debug(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn warn(&self, event_id: &str, message: &str, _: &[(&str, &str)], _: Option<&str>) {
        if let Some(files) = &self.revokes {
            files.revoke().unwrap();
        }
        self.warnings
            .lock()
            .unwrap()
            .push((event_id.to_string(), message.to_string()));
    }
    fn error(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
}

#[cfg(unix)]
fn fifo(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

#[cfg(unix)]
fn lock_inode(session: &Session) -> u64 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(session.state_file().with_extension("lock"))
        .unwrap()
        .ino()
}

fn append(path: &Path, line: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    writeln!(file, "{line}").unwrap();
}

fn len(path: &Path) -> u64 {
    fs::metadata(path).unwrap().len()
}

fn timestamp(offset: chrono::Duration) -> String {
    (chrono::Utc::now() + offset).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn now_rfc3339() -> String {
    timestamp(chrono::Duration::zero())
}

fn assistant(message_id: &str) -> String {
    assistant_at(message_id, chrono::Duration::zero())
}

fn assistant_at(message_id: &str, offset: chrono::Duration) -> String {
    json!({
        "type": "assistant",
        "uuid": uuid::Uuid::new_v4().to_string(),
        "timestamp": timestamp(offset),
        "requestId": format!("req_{message_id}"),
        "message": {
            "id": message_id,
            "role": "assistant",
            "model": "claude-test-1",
            "content": [{"type": "text", "text": SENTINEL}],
            "usage": {"input_tokens": 1, "output_tokens": 1}
        }
    })
    .to_string()
}

fn with_iterations(message_id: &str, count: usize) -> String {
    let iteration = json!({"type": "message", "input_tokens": 1, "output_tokens": 1,
                           "cache_read_input_tokens": 1, "cache_creation_input_tokens": 1});
    json!({
        "type": "assistant",
        "timestamp": now_rfc3339(),
        "message": {"id": message_id, "model": "claude-test-1",
                    "usage": {"input_tokens": 1, "iterations": vec![iteration; count]}}
    })
    .to_string()
}

fn enriched_assistant(message_id: &str, iterations: usize) -> String {
    let iteration = json!({"type": "message", "input_tokens": 1, "output_tokens": 1,
                           "cache_creation": {"ephemeral_5m_input_tokens": 0,
                                              "ephemeral_1h_input_tokens": 1}});
    json!({"type": "assistant", "uuid": uuid::Uuid::new_v4().to_string(),
           "timestamp": now_rfc3339(), "version": "2.1.309",
           "requestedModel": "claude-opus-5-5", "effort": "high",
           "message": {"id": message_id, "model": "claude-opus-5-5",
                       "usage": {"input_tokens": 1, "output_tokens": 1,
                                 "service_tier": "standard", "speed": "standard",
                                 "inference_geo": "global",
                                 "server_tool_use": {"web_search_requests": 1,
                                                     "web_fetch_requests": 0},
                                 "output_tokens_details": {"thinking_tokens": 1},
                                 "iterations": vec![iteration; iterations]}}})
    .to_string()
}

fn system_record(subtype: &str, extra: &Value) -> String {
    let mut record = json!({"type": "system", "subtype": subtype,
                            "uuid": uuid::Uuid::new_v4().to_string(),
                            "timestamp": now_rfc3339(), "version": "2.1.309"});
    for (key, value) in extra.as_object().into_iter().flatten() {
        record[key] = value.clone();
    }
    record.to_string()
}

fn boundary(trigger: &str) -> String {
    system_record(
        "compact_boundary",
        &json!({"compactMetadata": {"trigger": trigger, "preTokens": 1000, "durationMs": 50}}),
    )
}

fn permission_user() -> String {
    json!({"type": "user", "uuid": uuid::Uuid::new_v4().to_string(),
           "timestamp": now_rfc3339(), "version": "2.1.309",
           "permissionDecision": {"decision": "deny", "source": "user", "reasonType": "user"},
           "toolDenialKind": "user_rejected",
           "message": {"role": "user", "content": "scrubbed"}})
    .to_string()
}

/// One record of every transcript observation kind.
fn enriched_records(index: usize) -> [String; 4] {
    [
        enriched_assistant(&format!("msg_{index}"), 3),
        boundary("auto"),
        system_record(
            "turn_duration",
            &json!({"durationMs": 900, "messageCount": 4}),
        ),
        permission_user(),
    ]
}

fn transcript_observations(receiver: &Receiver) -> Vec<LogRecord> {
    receiver
        .records()
        .into_iter()
        .filter(|record| record.event_name != LIFECYCLE_EVENT)
        .collect()
}

fn lifecycle_for(receiver: &Receiver, event: &str) -> Vec<LogRecord> {
    receiver
        .events(LIFECYCLE_EVENT)
        .into_iter()
        .filter(|record| text(record, "claude_code.hook.event").as_deref() == Some(event))
        .collect()
}

fn message_ids(receiver: &Receiver) -> Vec<String> {
    receiver
        .events(USAGE_EVENT)
        .iter()
        .filter_map(|record| text(record, "claude_code.message.id"))
        .collect()
}

/// Sorted `agent/message` pairs of exported model calls; main-transcript
/// calls have an empty agent.
fn attributed(receiver: &Receiver) -> Vec<String> {
    let mut pairs: Vec<_> = receiver
        .events(USAGE_EVENT)
        .iter()
        .map(|record| {
            format!(
                "{}/{}",
                text(record, "claude_code.agent.id").unwrap_or_default(),
                text(record, "claude_code.message.id").unwrap()
            )
        })
        .collect();
    pairs.sort();
    pairs
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/services/hooks/claude_telemetry/fixtures")
        .join(name)
}

fn read_records(path: &Path, binding: &Binding, cursor: Cursor) -> (Vec<LogRecord>, Cursor) {
    let scope = Scope {
        session_id: SESSION,
        binding,
    };
    let mut budget = Budget {
        read_bytes: u64::MAX,
        records: usize::MAX,
        request_bytes: usize::MAX,
        record_bytes: usize::MAX,
    };
    let mut records = Vec::new();
    let source = Source {
        path,
        agent_id: None,
        cursor,
        not_before_unix_ms: i64::MIN,
    };
    let cursor = read_source(&source, &scope, &mut budget, &mut records).unwrap();
    (records, cursor)
}

fn read_all(path: &Path) -> (Vec<LogRecord>, Cursor) {
    let (records, cursor) = read_records(path, &default_binding(), Cursor::default());
    let usage = records
        .into_iter()
        .filter(|record| record.event_name == USAGE_EVENT)
        .collect();
    (usage, cursor)
}

fn stamped(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    let raw = fs::read_to_string(fixture(name)).unwrap();
    let mut output = String::new();
    for line in raw.split_inclusive('\n') {
        match serde_json::from_str::<Value>(line.trim_end()) {
            Ok(mut value) if line.ends_with('\n') => {
                value["timestamp"] = json!(FIXED_TIME);
                output.push_str(&value.to_string());
                output.push('\n');
            }
            _ => output.push_str(line),
        }
    }
    fs::write(&path, output).unwrap();
    (dir, path)
}

/// Projects one transcript record, stamping it with a fixed timestamp unless
/// it names its own.
fn project_record(record: &Value) -> Vec<LogRecord> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("record.jsonl");
    let mut record = record.clone();
    if record.get("timestamp").is_none() {
        record["timestamp"] = json!(FIXED_TIME);
    }
    append(&path, &record.to_string());
    read_records(&path, &default_binding(), Cursor::default()).0
}

/// Wrongly typed `(text, count, flag)` field values; none may be exported.
fn wrong_values() -> [(Value, Value, Value); 8] {
    [
        (json!(1), json!("5"), json!("true")),
        (json!(1.5), json!(-1), json!(1)),
        (json!(true), json!(1.5), json!(0)),
        (json!(null), json!(true), json!(null)),
        (json!({}), json!(null), json!({})),
        (json!(["high"]), json!({}), json!([true])),
        (json!(""), json!([1]), json!("")),
        (json!("two words"), json!(""), json!("false")),
    ]
}

mod observations {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_drain_events_export_transcript_records_after_the_baseline() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        append(&session.transcript, &assistant("msg_history"));
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;

        let (mut expected, mut pending) = (Vec::new(), Vec::new());
        for event in OBSERVED_EVENTS {
            let message_id = format!("msg_{event}");
            append(&session.transcript, &assistant(&message_id));
            pending.push(message_id);
            session.hook(&collector, event, &json!({})).await;
            if DRAIN_EVENTS.contains(&event) {
                expected.append(&mut pending);
            }
            assert_eq!(message_ids(&receiver), expected, "{event}");
        }
        assert!(
            session.state().is_none(),
            "SessionEnd removes the checkpoint"
        );
        let requests = receiver.requests().len();
        session.hook(&collector, "WorktreeRemove", &json!({})).await;
        assert_eq!(
            receiver.requests().len(),
            requests,
            "unobserved events send nothing"
        );

        assert_eq!(
            receiver.events(LIFECYCLE_EVENT).len(),
            OBSERVED_EVENTS.len() + 1
        );
        for record in receiver.records() {
            assert_eq!(text(&record, "session.id").as_deref(), Some(SESSION));
            assert_eq!(
                text(&record, "sce.repository.id").as_deref(),
                Some(REPOSITORY)
            );
            assert!(uuid::Uuid::try_parse(&text(&record, "sce.observation.id").unwrap()).is_ok());
            assert!(record.time_unix_nano > 0);
        }
        for (head, _) in receiver.requests() {
            assert!(head.starts_with("post /v1/logs "));
            assert!(head.contains(&format!("authorization: bearer {BEARER}")));
            assert!(head.contains("content-type: application/x-protobuf"));
        }
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lifecycle_records_export_exactly_the_valid_metadata_of_their_event() {
        let mut cases = vec![
            (
                "PreToolUse",
                json!({"tool_name": "Bash", "tool_use_id": "toolu_1", "agent_id": "a1",
                       "agent_type": "general-purpose", "tool_input": {"command": SENTINEL}}),
                json!({"claude_code.tool.name": "Bash", "claude_code.tool.use_id": "toolu_1",
                       "claude_code.agent.id": "a1", "claude_code.agent.type": "general-purpose"}),
            ),
            (
                "PreToolUse",
                json!({"tool_name": "Skill", "tool_input": {"skill": "commit", "command": SENTINEL}}),
                json!({"claude_code.tool.name": "Skill", "claude_code.skill.name": "commit"}),
            ),
            (
                "PostToolUse",
                json!({"tool_name": "Bash", "tool_input": {"skill": "commit"},
                       "tool_response": SENTINEL}),
                json!({"claude_code.tool.name": "Bash"}),
            ),
            (
                "PostToolUseFailure",
                json!({"tool_name": "Bash", "error": "rate_limit", "tool_response": SENTINEL,
                       "agent_id": "a b", "agent_type": format!("/tmp/{SENTINEL}")}),
                json!({"claude_code.tool.name": "Bash"}),
            ),
            (
                "SessionStart",
                json!({"source": "startup", "model": "claude-opus-4-6[1m]",
                       "seconds_since_last_response": 0, "context_tokens": 120_000,
                       "prompt_cache_likely_expired": false, "prompt_cache_warm": true,
                       "version": "2.1.309"}),
                json!({"claude_code.session.source": "startup",
                       "claude_code.model": "claude-opus-4-6[1m]",
                       "claude_code.session.seconds_since_last_response": 0,
                       "claude_code.context.tokens": 120_000,
                       "claude_code.prompt_cache.likely_expired": false}),
            ),
            (
                "SessionStart",
                json!({"source": "start up", "model": "claude opus",
                       "seconds_since_last_response": "5", "context_tokens": -1,
                       "prompt_cache_likely_expired": "true"}),
                json!({}),
            ),
            (
                "UserPromptSubmit",
                json!({"prompt": SENTINEL, "permission_mode": "acceptEdits",
                       "prompt_id": "prompt-1", "effort": {"level": "high"}}),
                json!({"claude_code.permission_mode": "acceptEdits",
                       "claude_code.prompt.id": "prompt-1", "claude_code.effort.level": "high"}),
            ),
            (
                "SubagentStart",
                json!({"agent_id": "a1", "agent_type": "Explore",
                       "permission_mode": "accept edits", "prompt_id": "a b", "effort": "high"}),
                json!({"claude_code.agent.id": "a1", "claude_code.agent.type": "Explore"}),
            ),
            (
                "SubagentStop",
                json!({"permission_mode": 1, "effort": {"level": 3},
                       "last_assistant_message": SENTINEL}),
                json!({}),
            ),
            (
                "PermissionDenied",
                json!({"tool_name": "Skill", "tool_use_id": "toolu_1", "agent_id": "a1",
                       "agent_type": "general-purpose", "permission_mode": "auto",
                       "prompt_id": "prompt-1", "effort": {"level": "high"}, "reason": SENTINEL,
                       "tool_input": {"skill": "commit", "command": SENTINEL},
                       "permission_suggestions": [{"type": "addRules", "rules": [SENTINEL]}]}),
                json!({"claude_code.tool.name": "Skill", "claude_code.tool.use_id": "toolu_1",
                       "claude_code.agent.id": "a1", "claude_code.agent.type": "general-purpose",
                       "claude_code.permission_mode": "auto", "claude_code.prompt.id": "prompt-1"}),
            ),
            (
                "PermissionDenied",
                json!({"tool_name": "Bash", "permission_mode": "auto"}),
                json!({"claude_code.tool.name": "Bash", "claude_code.permission_mode": "auto"}),
            ),
            (
                "PostModelSwitch",
                json!({"from_model": "claude-opus-5-5", "to_model": "anthropic/claude-sonnet-5-5",
                       "requested_model": "sonnet", "source": "slash_command",
                       "context_tokens": 0, "prompt_cache_warm": false,
                       "prompt_cache_likely_expired": true, "seconds_since_last_response": 9}),
                json!({"claude_code.model_switch.from_model": "claude-opus-5-5",
                       "claude_code.model_switch.to_model": "anthropic/claude-sonnet-5-5",
                       "claude_code.model_switch.requested_model": "sonnet",
                       "claude_code.model_switch.source": "slash_command",
                       "claude_code.context.tokens": 0, "claude_code.prompt_cache.warm": false}),
            ),
            (
                "PostModelSwitch",
                json!({"from_model": "claude-sonnet-5-5",
                       "to_model": "arn:aws:bedrock:us-east-1:1:inference-profile/x",
                       "requested_model": null, "source": "Fallback Rule",
                       "context_tokens": 1.5, "prompt_cache_warm": 1}),
                json!({"claude_code.model_switch.from_model": "claude-sonnet-5-5"}),
            ),
            (
                "PreCompact",
                json!({"trigger": "manual", "custom_instructions": SENTINEL}),
                json!({"claude_code.compaction.trigger": "manual"}),
            ),
            ("PreCompact", json!({"trigger": "auto compact"}), json!({})),
            (
                "PostCompact",
                json!({"trigger": "auto", "compact_summary": SENTINEL}),
                json!({"claude_code.compaction.trigger": "auto"}),
            ),
            ("PostCompact", json!({"trigger": 1}), json!({})),
            (
                "Stop",
                json!({"source": "startup", "model": "claude-test-1", "reason": "logout",
                       "error": "rate_limit", "from_model": "claude-opus-5-5",
                       "to_model": "claude-opus-5-5", "requested_model": "opus",
                       "trigger": "manual", "seconds_since_last_response": 1,
                       "context_tokens": 1, "prompt_cache_likely_expired": true,
                       "prompt_cache_warm": true, "version": "2.1.309",
                       "last_assistant_message": SENTINEL}),
                json!({}),
            ),
            (
                "StopFailure",
                json!({"error": "rate_limit", "error_details": SENTINEL,
                       "last_assistant_message": SENTINEL}),
                json!({"claude_code.error.type": "rate_limit"}),
            ),
            (
                "StopFailure",
                json!({"error": "rate limit: 429 Too Many Requests"}),
                json!({}),
            ),
            (
                "SessionEnd",
                json!({"reason": "logout"}),
                json!({"claude_code.session.end_reason": "logout"}),
            ),
            ("SessionEnd", json!({"reason": "two words"}), json!({})),
        ];
        for (index, (text, count, flag)) in wrong_values().into_iter().enumerate() {
            let effort = if index.is_multiple_of(2) {
                json!({"level": text})
            } else {
                text.clone()
            };
            cases.extend([
                (
                    "SessionStart",
                    json!({"source": text, "model": text, "seconds_since_last_response": count,
                           "context_tokens": count, "prompt_cache_likely_expired": flag,
                           "permission_mode": text, "prompt_id": text, "effort": effort}),
                    json!({}),
                ),
                (
                    "PostModelSwitch",
                    json!({"from_model": text, "to_model": text, "requested_model": text,
                           "source": text, "context_tokens": count, "prompt_cache_warm": flag}),
                    json!({}),
                ),
                (
                    "PermissionDenied",
                    json!({"permission_mode": text, "prompt_id": text}),
                    json!({}),
                ),
                ("PreCompact", json!({"trigger": text}), json!({})),
                ("PostCompact", json!({"trigger": text}), json!({})),
                ("StopFailure", json!({"error": text}), json!({})),
                ("SessionEnd", json!({"reason": text}), json!({})),
            ]);
        }
        for model in REJECTED_MODELS {
            cases.push(("SessionStart", json!({"model": model}), json!({})));
            cases.push((
                "PostModelSwitch",
                json!({"from_model": model, "to_model": model, "requested_model": model}),
                json!({}),
            ));
        }

        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        for (event, payload, _) in &cases {
            session.hook(&collector, event, payload).await;
        }
        let records = receiver.events(LIFECYCLE_EVENT);
        assert_eq!(
            records.len(),
            cases.len(),
            "a rejected field never drops the record"
        );
        for ((event, payload, expected), record) in cases.iter().zip(&records) {
            let mut expected = expected.clone();
            expected["claude_code.hook.event"] = json!(event);
            assert_eq!(fields(record), expected, "{event} {payload}");
        }
        assert_private(&receiver, &[SENTINEL]);
    }

    #[allow(clippy::too_many_lines)]
    #[test]
    fn transcript_records_export_exactly_the_valid_metadata_of_their_kind() {
        let record_uuid = "0b6f3a52-6c1e-4d47-9a43-3f0e5f6c1a01";
        let parent_uuid = "0b6f3a52-6c1e-4d47-9a43-3f0e5f6c1a02";
        let prompt_uuid = "0b6f3a52-6c1e-4d47-9a43-3f0e5f6c1a03";
        let big = u64::from(u32::MAX) * 1000 + 7;
        let usage = |fields: Value| Some((USAGE_EVENT, fields));
        let user = |fields: Value| Some((USER_EVENT, fields));
        let compaction = |fields: Value| Some((COMPACTION_EVENT, fields));
        let turn = |fields: Value| Some((TURN_DURATION_EVENT, fields));
        let mut cases = vec![
            (
                json!({"type": "assistant", "message": {"usage": {}}}),
                usage(json!({})),
            ),
            (json!({"type": "assistant", "message": {}}), None),
            (json!({"type": "assistant", "message": {"usage": 5}}), None),
            (
                json!({"type": "assistant", "timestamp": null, "message": {"usage": {}}}),
                None,
            ),
            (
                json!({"type": "assistant", "timestamp": "yesterday", "message": {"usage": {}}}),
                None,
            ),
            (json!({"message": {"usage": {}}}), None),
            (json!({"type": "progress"}), None),
            (
                json!({"type": "assistant", "uuid": record_uuid, "parentUuid": parent_uuid,
                       "promptId": prompt_uuid, "requestId": "req_1", "version": "2.1.309",
                       "message": {"id": "msg_1", "model": "claude-opus-5-5",
                                   "stop_reason": "end_turn", "usage": {},
                                   "content": [{"type": "text", "text": SENTINEL},
                                               {"type": "thinking", "thinking": SENTINEL}]}}),
                usage(json!({"claude_code.record.uuid": record_uuid,
                             "claude_code.record.parent_uuid": parent_uuid,
                             "claude_code.prompt.id": prompt_uuid,
                             "claude_code.request.id": "req_1", "claude_code.version": "2.1.309",
                             "claude_code.message.id": "msg_1",
                             "claude_code.model": "claude-opus-5-5",
                             "claude_code.stop_reason": "end_turn"})),
            ),
            (
                json!({"type": "assistant", "uuid": "not-a-uuid", "parentUuid": 5,
                       "promptId": format!("{SENTINEL}-prompt"), "requestId": "req.1",
                       "message": {"id": format!("/etc/{SENTINEL}"),
                                   "model": format!("{SENTINEL} model"),
                                   "stop_reason": "end turn", "usage": {}}}),
                usage(json!({})),
            ),
            (
                json!({"type": "assistant", "requestedModel": "claude-opus-5-5", "effort": "medium",
                       "message": {"model": "claude-haiku-5-5",
                                   "usage": {"iterations": [{"model": "claude-haiku-5-5"}]}}}),
                usage(json!({"claude_code.model": "claude-haiku-5-5",
                             "claude_code.requested_model": "claude-opus-5-5",
                             "claude_code.effort": "medium",
                             "claude_code.usage.iterations[0].model": "claude-haiku-5-5"})),
            ),
            (
                json!({"type": "assistant",
                       "requestedModel": "arn:aws:bedrock:us-east-1:1:application-inference-profile/x",
                       "effort": "very high",
                       "message": {"model": "anthropic/claude-haiku-5-5", "usage": {}}}),
                usage(json!({"claude_code.model": "anthropic/claude-haiku-5-5"})),
            ),
            (
                json!({"type": "assistant", "requestedModel": null, "effort": 3,
                       "message": {"model": "a/b/c", "usage": {"iterations": [{"model": "a/b/c"}]}}}),
                usage(json!({})),
            ),
            (
                json!({"type": "assistant", "message": {"usage": {
                    "input_tokens": big, "output_tokens": 0, "cache_read_input_tokens": 3,
                    "cache_creation_input_tokens": 4,
                    "cache_creation": {"ephemeral_5m_input_tokens": 1, "ephemeral_1h_input_tokens": 3},
                    "service_tier": "standard", "speed": "fast", "inference_geo": "global",
                    "server_tool_use": {"web_search_requests": 2, "web_fetch_requests": 1},
                    "output_tokens_details": {"thinking_tokens": 5},
                    "iterations": [{"type": "message", "model": "claude-opus-5-5",
                                    "input_tokens": 1, "output_tokens": 2,
                                    "cache_read_input_tokens": 3, "cache_creation_input_tokens": 4,
                                    "cache_creation": {"ephemeral_5m_input_tokens": 1,
                                                       "ephemeral_1h_input_tokens": 3}}],
                    "fallback_credit": null, "estimated_cache_write_usd": 1.5}}}),
                usage(json!({
                    "claude_code.usage.input_tokens": big,
                    "claude_code.usage.output_tokens": 0,
                    "claude_code.usage.cache_read_input_tokens": 3,
                    "claude_code.usage.cache_creation_input_tokens": 4,
                    "claude_code.usage.cache_creation.ephemeral_5m_input_tokens": 1,
                    "claude_code.usage.cache_creation.ephemeral_1h_input_tokens": 3,
                    "claude_code.usage.service_tier": "standard",
                    "claude_code.usage.speed": "fast",
                    "claude_code.usage.inference_geo": "global",
                    "claude_code.usage.server_tool_use.web_search_requests": 2,
                    "claude_code.usage.server_tool_use.web_fetch_requests": 1,
                    "claude_code.usage.output_tokens_details.thinking_tokens": 5,
                    "claude_code.usage.iterations[0].type": "message",
                    "claude_code.usage.iterations[0].model": "claude-opus-5-5",
                    "claude_code.usage.iterations[0].input_tokens": 1,
                    "claude_code.usage.iterations[0].output_tokens": 2,
                    "claude_code.usage.iterations[0].cache_read_input_tokens": 3,
                    "claude_code.usage.iterations[0].cache_creation_input_tokens": 4,
                    "claude_code.usage.iterations[0].ephemeral_5m_input_tokens": 1,
                    "claude_code.usage.iterations[0].ephemeral_1h_input_tokens": 3})),
            ),
            (
                json!({"type": "assistant", "message": {"usage": {
                    "input_tokens": "5", "output_tokens": -1, "cache_read_input_tokens": 1.5,
                    "cache_creation_input_tokens": null, "cache_creation": 4,
                    "service_tier": 1, "speed": "fast mode", "inference_geo": null,
                    "server_tool_use": {"web_search_requests": "2", "web_fetch_requests": -1},
                    "output_tokens_details": 5,
                    "iterations": [{"input_tokens": 1, "type": "two words", "model": "gpt-4o",
                                    "cache_creation": {"ephemeral_5m_input_tokens": "3"}},
                                   {"input_tokens": 1, "cache_creation": 4}]}}}),
                usage(json!({"claude_code.usage.iterations[0].input_tokens": 1,
                             "claude_code.usage.iterations[1].input_tokens": 1})),
            ),
            (
                json!({"type": "assistant", "message": {"usage": {"iterations": "many"}}}),
                usage(json!({})),
            ),
            (
                json!({"type": "assistant", "message": {"usage": {}, "content": [
                    {"type": "tool_use", "id": "toolu_2", "name": "Bash",
                     "input": {"command": SENTINEL, "skill": SENTINEL}},
                    {"type": "tool_use", "id": "toolu 3", "name": "Skill",
                     "input": {"skill": "commit", "args": SENTINEL}},
                    {"type": "tool_result", "tool_use_id": "toolu_4"}]}}),
                usage(json!({"claude_code.tool_uses[0].id": "toolu_2",
                             "claude_code.tool_uses[0].name": "Bash",
                             "claude_code.tool_uses[1].skill": "commit",
                             "claude_code.tool_uses[1].name": "Skill"})),
            ),
            (json!({"type": "user"}), user(json!({}))),
            (
                json!({"type": "user", "isMeta": true, "cwd": format!("/home/{SENTINEL}"),
                       "promptId": prompt_uuid,
                       "message": {"role": "user", "content": [
                           {"type": "text", "text": SENTINEL},
                           {"type": "tool_result", "tool_use_id": "toolu_1", "content": SENTINEL,
                            "is_error": true}]}}),
                user(json!({"claude_code.record.meta": true,
                            "claude_code.prompt.id": prompt_uuid,
                            "claude_code.tool_results[0].tool_use_id": "toolu_1",
                            "claude_code.tool_results[0].is_error": true})),
            ),
            (json!({"type": "user", "isMeta": false}), user(json!({}))),
            (
                json!({"type": "user", "toolDenialKind": "user-rejected",
                       "permissionDecision": {"decision": "reject", "source": "user",
                                              "reasonType": "user_reject",
                                              "reasonCode": "rule_7", "ruleSource": "local"}}),
                user(json!({"claude_code.permission.decision": "reject",
                            "claude_code.permission.source": "user",
                            "claude_code.permission.reason_type": "user_reject",
                            "claude_code.tool.denial_kind": "user-rejected"})),
            ),
            (
                json!({"type": "user", "permissionDecision": "accept", "toolDenialKind": 3}),
                user(json!({})),
            ),
            (
                json!({"type": "user", "permissionDecision": {"decision": "acc ept", "source": 1}}),
                user(json!({})),
            ),
            (
                json!({"type": "user", "isCompactSummary": true, "isVisibleInTranscriptOnly": false,
                       "message": {"role": "user", "content": SENTINEL}}),
                user(json!({"claude_code.record.is_compact_summary": true,
                            "claude_code.record.is_visible_in_transcript_only": false})),
            ),
            (
                json!({"type": "user", "isCompactSummary": null, "isVisibleInTranscriptOnly": "true"}),
                user(json!({})),
            ),
            (
                json!({"type": "user", "isCompactSummary": 1, "isVisibleInTranscriptOnly": [true]}),
                user(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "compact_boundary", "content": SENTINEL,
                       "compactMetadata": {"trigger": "manual", "preTokens": 0, "durationMs": 0,
                                           "preservedSegment": {"headUuid": SENTINEL}}}),
                compaction(json!({"claude_code.compaction.trigger": "manual",
                                  "claude_code.compaction.pre_tokens": 0,
                                  "claude_code.compaction.duration_ms": 0})),
            ),
            (
                json!({"type": "system", "subtype": "compact_boundary"}),
                compaction(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "compact_boundary",
                       "compactMetadata": {"trigger": 3, "preTokens": "12", "durationMs": -1}}),
                compaction(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "compact_boundary",
                       "compactMetadata": {"trigger": "auto mode", "preTokens": 1.5,
                                           "durationMs": null}}),
                compaction(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "compact_boundary", "compactMetadata": "auto"}),
                compaction(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "turn_duration", "durationMs": 0,
                       "messageCount": 0}),
                turn(json!({"claude_code.turn.duration_ms": 0,
                            "claude_code.turn.message_count": 0})),
            ),
            (
                json!({"type": "system", "subtype": "turn_duration", "durationMs": 7}),
                turn(json!({"claude_code.turn.duration_ms": 7})),
            ),
            (
                json!({"type": "system", "subtype": "turn_duration", "durationMs": "7",
                       "messageCount": -2}),
                turn(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "turn_duration", "durationMs": 1.5,
                       "messageCount": true}),
                turn(json!({})),
            ),
            (json!({"type": "system", "subtype": "informational"}), None),
            (json!({"type": "system"}), None),
            (
                json!({"type": "assistant", "toolDenialKind": "user", "isMeta": true,
                       "permissionDecision": {"decision": "deny"}, "isCompactSummary": true,
                       "compactMetadata": {"trigger": "auto"}, "durationMs": 5,
                       "message": {"usage": {}, "content": [
                           {"type": "tool_result", "tool_use_id": "toolu_1"}]}}),
                usage(json!({})),
            ),
            (
                json!({"type": "user", "requestedModel": "claude-opus-5-5", "effort": "high",
                       "durationMs": 5, "compactMetadata": {"trigger": "auto"},
                       "message": {"id": "msg_1", "model": "claude-opus-5-5",
                                   "stop_reason": "end_turn", "usage": {"input_tokens": 1},
                                   "content": [{"type": "tool_use", "id": "toolu_1",
                                                "name": "Bash"}]}}),
                user(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "compact_boundary", "durationMs": 5,
                       "messageCount": 1, "permissionDecision": {"decision": "deny"},
                       "requestedModel": "claude-opus-5-5",
                       "message": {"usage": {"input_tokens": 1}}}),
                compaction(json!({})),
            ),
            (
                json!({"type": "system", "subtype": "turn_duration", "isCompactSummary": true,
                       "compactMetadata": {"trigger": "auto", "preTokens": 1}}),
                turn(json!({})),
            ),
        ];
        let longest_version = format!("1{}", "a".repeat(63));
        for (version, expected) in [
            (json!("2.1.309"), Some("2.1.309")),
            (json!("2+build.1-rc.2"), Some("2+build.1-rc.2")),
            (json!(longest_version), Some(longest_version.as_str())),
            (json!(format!("1{}", "a".repeat(64))), None),
            (json!(""), None),
            (json!("v2.1.309"), None),
            (json!(".2"), None),
            (json!("2.1 beta"), None),
            (json!("2.1/3"), None),
            (json!("2_1"), None),
            (json!(2), None),
        ] {
            let fields =
                expected.map_or(json!({}), |version| json!({"claude_code.version": version}));
            cases.push((
                json!({"type": "assistant", "version": version, "message": {"usage": {}}}),
                usage(fields),
            ));
        }
        for model in REJECTED_MODELS {
            cases.push((
                json!({"type": "assistant", "requestedModel": model,
                       "message": {"model": model, "usage": {"iterations": [{"model": model}]}}}),
                usage(json!({})),
            ));
        }
        for (index, (text, count, _)) in wrong_values().into_iter().enumerate() {
            let nested = |object: Value| {
                if index.is_multiple_of(2) {
                    object
                } else {
                    text.clone()
                }
            };
            cases.extend([
                (
                    json!({"type": "assistant", "version": text, "requestedModel": text,
                           "effort": text, "message": {"usage": {
                               "service_tier": text, "speed": text, "inference_geo": text,
                               "server_tool_use": nested(json!({"web_search_requests": count,
                                                                "web_fetch_requests": count})),
                               "output_tokens_details": nested(json!({"thinking_tokens": count})),
                               "iterations": [{"input_tokens": 1, "cache_creation": nested(
                                   json!({"ephemeral_5m_input_tokens": count,
                                          "ephemeral_1h_input_tokens": count}))}]}}}),
                    usage(json!({"claude_code.usage.iterations[0].input_tokens": 1})),
                ),
                (
                    json!({"type": "user", "version": text, "toolDenialKind": text,
                           "permissionDecision": nested(json!({"decision": text, "source": text,
                                                               "reasonType": text}))}),
                    user(json!({})),
                ),
                (
                    json!({"type": "system", "subtype": "compact_boundary", "version": text,
                           "compactMetadata": nested(json!({"trigger": text, "preTokens": count,
                                                            "durationMs": count}))}),
                    compaction(json!({})),
                ),
                (
                    json!({"type": "system", "subtype": "turn_duration", "version": text,
                           "durationMs": count, "messageCount": count}),
                    turn(json!({})),
                ),
            ]);
        }

        for (record, expected) in &cases {
            let observed = project_record(record);
            let observed: Option<(&str, Value)> = match observed.as_slice() {
                [] => None,
                [observation] => Some((observation.event_name.as_str(), fields(observation))),
                _ => panic!("{record} produced several observations"),
            };
            assert_eq!(&observed, expected, "{record}");
        }
    }

    #[test]
    fn verified_record_shapes_export_their_metadata_and_skip_other_system_records() {
        let records = read_records(
            &fixture("verified/compaction.jsonl"),
            &default_binding(),
            Cursor::default(),
        )
        .0;
        let observed: Vec<_> = records
            .iter()
            .map(|record| (record.event_name.as_str(), fields(record)))
            .collect();
        let uuid = |suffix: u8| format!("0b6f3a52-6c1e-4d47-9a43-3f0e5f6c1a0{suffix}");
        assert_eq!(
            observed,
            [
                (
                    USAGE_EVENT,
                    json!({
                        "claude_code.record.uuid": uuid(2),
                        "claude_code.record.parent_uuid": uuid(1),
                        "claude_code.request.id": "req_scrubbed_1",
                        "claude_code.version": "2.1.309",
                        "claude_code.message.id": "msg_scrubbed_1",
                        "claude_code.model": "claude-opus-5-5",
                        "claude_code.stop_reason": "end_turn",
                        "claude_code.requested_model": "claude-opus-5-5",
                        "claude_code.effort": "high",
                        "claude_code.usage.input_tokens": 2,
                        "claude_code.usage.output_tokens": 156,
                        "claude_code.usage.cache_read_input_tokens": 27_643,
                        "claude_code.usage.cache_creation_input_tokens": 12_434,
                        "claude_code.usage.cache_creation.ephemeral_5m_input_tokens": 0,
                        "claude_code.usage.cache_creation.ephemeral_1h_input_tokens": 12_434,
                        "claude_code.usage.service_tier": "standard",
                        "claude_code.usage.speed": "standard",
                        "claude_code.usage.inference_geo": "global",
                        "claude_code.usage.server_tool_use.web_search_requests": 0,
                        "claude_code.usage.server_tool_use.web_fetch_requests": 0,
                        "claude_code.usage.output_tokens_details.thinking_tokens": 23,
                        "claude_code.usage.iterations[0].type": "message",
                        "claude_code.usage.iterations[0].input_tokens": 2,
                        "claude_code.usage.iterations[0].output_tokens": 156,
                        "claude_code.usage.iterations[0].cache_read_input_tokens": 27_643,
                        "claude_code.usage.iterations[0].cache_creation_input_tokens": 12_434,
                        "claude_code.usage.iterations[0].ephemeral_5m_input_tokens": 0,
                        "claude_code.usage.iterations[0].ephemeral_1h_input_tokens": 12_434,
                    }),
                ),
                (
                    COMPACTION_EVENT,
                    json!({
                        "claude_code.record.uuid": uuid(4),
                        "claude_code.version": "2.1.309",
                        "claude_code.compaction.trigger": "auto",
                        "claude_code.compaction.pre_tokens": 284_598,
                        "claude_code.compaction.duration_ms": 46_794,
                    }),
                ),
                (
                    USER_EVENT,
                    json!({
                        "claude_code.record.uuid": uuid(5),
                        "claude_code.record.parent_uuid": uuid(4),
                        "claude_code.version": "2.1.309",
                        "claude_code.record.is_compact_summary": true,
                        "claude_code.record.is_visible_in_transcript_only": true,
                    }),
                ),
                (
                    TURN_DURATION_EVENT,
                    json!({
                        "claude_code.record.uuid": uuid(6),
                        "claude_code.record.parent_uuid": uuid(5),
                        "claude_code.version": "2.1.309",
                        "claude_code.turn.duration_ms": 154_685,
                        "claude_code.turn.message_count": 45,
                    }),
                ),
            ]
        );
        assert!(records
            .iter()
            .all(|record| number(record, "claude_code.transcript.offset").is_some()));
    }

    #[test]
    fn model_field_accepts_only_recognized_claude_model_formats() {
        let longest = format!("claude-{}", "a".repeat(193));
        let too_long = format!("claude-{}", "a".repeat(194));
        for accepted in [
            "claude-opus-4-6[1m]",
            "claude-opus-5-5",
            "claude-sonnet-4-5-20250929",
            "<synthetic>",
            "default",
            "best",
            "sonnet",
            "opus",
            "haiku",
            "fable",
            "opusplan",
            "sonnet[1m]",
            "opus[1m]",
            "fable[1m]",
            "opusplan[1m]",
            "anthropic/claude-sonnet-4-5",
            "anthropic.claude-opus-4-1-20250805-v1:0",
            "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "eu.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "apac.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "jp.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "au.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "us-gov.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "global.anthropic.claude-sonnet-4-5-20250929-v1:0",
            "claude-sonnet-4-5@20250929",
            "claude-opus-4-5@20251101",
            longest.as_str(),
        ] {
            assert_eq!(model_field(accepted).as_deref(), Some(accepted));
        }
        for rejected in REJECTED_MODELS.iter().copied().chain([too_long.as_str()]) {
            assert_eq!(model_field(rejected), None, "{rejected:?}");
        }
    }

    #[test]
    fn fixture_usage_keeps_missing_values_absent_and_every_streamed_record() {
        assert!(
            read_all(&fixture("partial_usage.jsonl")).0.is_empty(),
            "records without a timestamp are never exported"
        );

        let (_dir, path) = stamped("partial_usage.jsonl");
        let partial = read_all(&path).0;
        assert_eq!(partial.len(), 1);
        assert_eq!(
            fields(&partial[0]),
            json!({"claude_code.request.id": "req_001", "claude_code.model": "claude-opus-4-5",
                   "claude_code.usage.input_tokens": 100, "claude_code.usage.output_tokens": 50})
        );

        let (_dir, path) = stamped("fallback_iterations.jsonl");
        let fallback = read_all(&path).0;
        assert_eq!(
            fallback.len(),
            2,
            "every streamed record is its own observation"
        );
        assert_eq!(
            number(
                &fallback[1],
                "claude_code.usage.cache_creation.ephemeral_5m_input_tokens"
            ),
            Some(0)
        );
        assert_eq!(
            number(
                &fallback[1],
                "claude_code.usage.cache_creation.ephemeral_1h_input_tokens"
            ),
            Some(100)
        );
        assert_eq!(
            entries(&fallback[1], "claude_code.usage.iterations").len(),
            2
        );
    }

    #[test]
    fn token_and_cache_attributes_match_the_raw_records_of_every_fixture() {
        let mut paths: Vec<(Option<tempfile::TempDir>, PathBuf)> = [
            "fallback_iterations.jsonl",
            "partial_usage.jsonl",
            "streamed_duplicates.jsonl",
            "torn_final_entry.jsonl",
            "torn_mid_file.jsonl",
            "type_mismatch.jsonl",
        ]
        .into_iter()
        .map(|name| {
            let (dir, path) = stamped(name);
            (Some(dir), path)
        })
        .collect();
        paths.push((None, fixture("verified/compaction.jsonl")));
        for scenario in fs::read_dir(fixture("real")).unwrap().flatten() {
            paths.push((None, scenario.path().join("main.jsonl")));
            for agent in fs::read_dir(scenario.path().join("agents"))
                .into_iter()
                .flatten()
                .flatten()
            {
                paths.push((None, agent.path()));
            }
        }

        let token_keys = [
            "input_tokens",
            "output_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ];
        let split_keys = ["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"];
        let mut compared = 0;
        for (_dir, path) in &paths {
            let raw = fs::read(path).unwrap();
            for record in read_all(path).0 {
                let offset =
                    usize::try_from(number(&record, "claude_code.transcript.offset").unwrap())
                        .unwrap();
                let end = raw[offset..]
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .unwrap();
                let line: Value = serde_json::from_slice(&raw[offset..offset + end]).unwrap();
                let usage = &line["message"]["usage"];
                let location = path.display();
                for key in token_keys {
                    assert_eq!(
                        number(&record, &format!("claude_code.usage.{key}")),
                        usage[key].as_u64(),
                        "{location} {key}"
                    );
                }
                for key in split_keys {
                    assert_eq!(
                        number(&record, &format!("claude_code.usage.cache_creation.{key}")),
                        usage["cache_creation"][key].as_u64(),
                        "{location} {key}"
                    );
                }
                let raw_iterations = usage["iterations"].as_array();
                let iterations = entries(&record, "claude_code.usage.iterations");
                assert_eq!(iterations.len(), raw_iterations.map_or(0, Vec::len));
                for (exported, raw_iteration) in
                    iterations.iter().zip(raw_iterations.into_iter().flatten())
                {
                    for key in token_keys {
                        assert_eq!(
                            entry_number(exported, key),
                            raw_iteration[key].as_u64(),
                            "{location} iteration {key}"
                        );
                    }
                }
                compared += 1;
            }
        }
        assert!(compared > 20, "{compared}");
    }
}

mod transcripts {
    use super::*;

    #[test]
    fn observation_identity_is_stable_and_never_collides_across_records_or_scopes() {
        let (_dir, path) = stamped("streamed_duplicates.jsonl");
        let streamed = read_all(&path).0;
        assert_eq!(streamed.len(), 6, "deduplication belongs to the backend");
        assert_eq!(
            ids(&streamed).len(),
            6,
            "streamed records sharing a request or message id keep distinct identities"
        );
        assert_eq!(
            ids(&read_all(&path).0),
            ids(&streamed),
            "rereading is stable"
        );
        for other in [
            binding("repository-b", "workspace-1", "user-1"),
            binding(REPOSITORY, "workspace-2", "user-1"),
            binding(REPOSITORY, "workspace-1", "user-2"),
        ] {
            let records = read_records(&path, &other, Cursor::default()).0;
            assert!(ids(&records).is_disjoint(&ids(&streamed)), "{other:?}");
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("replaced.jsonl");
        let uuid = uuid::Uuid::new_v4().to_string();
        let record = |tokens: u64| {
            json!({"type": "assistant", "uuid": uuid, "timestamp": FIXED_TIME,
                   "message": {"id": "msg_1", "usage": {"input_tokens": tokens}}})
            .to_string()
        };
        fs::write(&path, format!("{}\n", record(1))).unwrap();
        let first = read_all(&path).0;
        fs::write(&path, format!("{}\n", record(2))).unwrap();
        assert_ne!(
            ids(&first),
            ids(&read_all(&path).0),
            "a different record at the same offset or a revised record has its own identity"
        );
        fs::write(&path, format!("{}\n{}\n", assistant("msg_0"), record(1))).unwrap();
        assert!(
            ids(&read_all(&path).0).is_superset(&ids(&first)),
            "a record with a uuid keeps its identity at another offset"
        );
    }

    #[test]
    fn partial_and_malformed_records_are_handled_without_losing_later_records() {
        let (_dir, path) = stamped("torn_final_entry.jsonl");
        let (torn, cursor) = read_all(&path);
        let complete_bytes: u64 = fs::read_to_string(&path)
            .unwrap()
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| line.len() as u64)
            .sum();
        assert_eq!(torn.len(), 1);
        assert_eq!(
            cursor.offset, complete_bytes,
            "a trailing partial record is not consumed"
        );

        let (_dir, path) = stamped("torn_mid_file.jsonl");
        let models: Vec<_> = read_all(&path)
            .0
            .iter()
            .map(|record| text(record, "claude_code.model"))
            .collect();
        assert_eq!(
            models,
            [
                Some("claude-opus-4-5".to_string()),
                Some("claude-haiku-5-5".to_string())
            ]
        );

        let (_dir, path) = stamped("type_mismatch.jsonl");
        let mismatch = read_all(&path).0;
        assert_eq!(mismatch.len(), 1);
        assert_eq!(
            number(&mismatch[0], "claude_code.usage.input_tokens"),
            Some(7)
        );
    }

    #[test]
    fn replaced_or_truncated_transcripts_restart_without_parsing_fragments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.jsonl");
        append(&path, &assistant("msg_a"));
        append(&path, &assistant("msg_b"));
        let (_, cursor) = read_all(&path);

        fs::write(&path, "").unwrap();
        append(&path, &assistant("msg_longer_replacement_record_c"));
        append(&path, &assistant("msg_longer_replacement_record_d"));
        let (records, next) = read_records(&path, &default_binding(), cursor);
        assert_eq!(
            records
                .iter()
                .filter_map(|record| text(record, "claude_code.message.id"))
                .collect::<Vec<_>>(),
            [
                "msg_longer_replacement_record_c",
                "msg_longer_replacement_record_d"
            ],
            "a rewritten transcript is reread from its start"
        );

        fs::write(&path, "").unwrap();
        append(&path, &assistant("msg_e"));
        let (records, _) = read_records(&path, &default_binding(), next);
        assert_eq!(
            records.len(),
            1,
            "a truncated transcript is reread from its start"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_baseline_never_starts_inside_a_partial_record() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        append(&session.transcript, &assistant("msg_old"));
        let complete = len(&session.transcript);
        let late = assistant_at("msg_partial", chrono::Duration::hours(1));
        let (head, rest) = late.split_at(late.len() / 2);
        fs::OpenOptions::new()
            .append(true)
            .open(&session.transcript)
            .unwrap()
            .write_all(head.as_bytes())
            .unwrap();

        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        assert_eq!(session.state().unwrap().main.offset, complete);

        append(&session.transcript, rest);
        append(&session.transcript, &assistant("msg_next"));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_partial", "msg_next"]);
    }

    #[derive(serde::Deserialize)]
    struct FixtureEvent {
        main_lines: usize,
        agent_lines: BTreeMap<String, usize>,
        payload: Value,
    }

    async fn replay(scenario: &str) -> (Receiver, Value) {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        let root = fixture("real").join(scenario);
        let lines = |path: &Path| -> Vec<String> {
            fs::read_to_string(path)
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect()
        };
        let main = lines(&root.join("main.jsonl"));
        let agents: BTreeMap<String, Vec<String>> = fs::read_dir(root.join("agents"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| {
                let path = entry.path();
                let id = path.file_stem().unwrap().to_string_lossy().to_string();
                (id, lines(&path))
            })
            .collect();
        let mut written: BTreeMap<String, usize> = BTreeMap::new();
        let mut flush = |path: &Path, key: &str, lines: &[String], visible: usize| {
            let done = written.entry(key.to_string()).or_insert(0);
            for line in &lines[*done..visible] {
                let mut value: Value = serde_json::from_str(line).unwrap();
                value["timestamp"] = json!(now_rfc3339());
                append(path, &value.to_string());
            }
            *done = visible.max(*done);
        };

        for line in lines(&root.join("events.jsonl")) {
            let event: FixtureEvent = serde_json::from_str(&line).unwrap();
            flush(&session.transcript, "main", &main, event.main_lines);
            for (agent_id, visible) in &event.agent_lines {
                flush(
                    &session.subagent_transcript(agent_id),
                    agent_id,
                    &agents[agent_id],
                    *visible,
                );
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
            let name = event.payload["hook_event_name"].as_str().unwrap();
            session.hook(&collector, name, &event.payload).await;
        }
        let expected =
            serde_json::from_slice(&fs::read(root.join("expected.json")).unwrap()).unwrap();
        (receiver, expected)
    }

    /// Per-model token totals the way the backend aggregates them: the last
    /// streamed record of each call, summing iterations when there are several.
    fn backend_totals(records: &[LogRecord]) -> BTreeMap<String, BTreeMap<&'static str, u64>> {
        let mut calls: BTreeMap<(String, String), &LogRecord> = BTreeMap::new();
        for record in records {
            let source = text(record, "claude_code.agent.id").unwrap_or_default();
            let key = text(record, "claude_code.message.id")
                .or_else(|| text(record, "claude_code.request.id"))
                .unwrap();
            let newer = calls
                .get(&(source.clone(), key.clone()))
                .is_none_or(|existing| {
                    number(existing, "claude_code.transcript.offset")
                        < number(record, "claude_code.transcript.offset")
                });
            if newer {
                calls.insert((source, key), record);
            }
        }
        let mut totals: BTreeMap<String, BTreeMap<&'static str, u64>> = BTreeMap::new();
        for record in calls.values() {
            let model = text(record, "claude_code.model").unwrap();
            if model == "<synthetic>" {
                continue;
            }
            let iterations = entries(record, "claude_code.usage.iterations");
            let entry = totals.entry(model).or_default();
            for (name, field) in [
                ("input", "input_tokens"),
                ("output", "output_tokens"),
                ("cacheRead", "cache_read_input_tokens"),
                ("cacheCreation", "cache_creation_input_tokens"),
            ] {
                let value = if iterations.len() > 1 {
                    iterations
                        .iter()
                        .map(|item| entry_number(item, field).unwrap_or(0))
                        .sum()
                } else {
                    number(record, &format!("claude_code.usage.{field}")).unwrap_or(0)
                };
                *entry.entry(name).or_default() += value;
            }
        }
        totals
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_sessions_export_every_record_with_correlation_including_late_flushes() {
        for scenario in [
            "simple_prompt",
            "tools_multi_turn",
            "skill_routes",
            "parallel_subagents",
            "mcp_tool",
            "resumed_model_change",
            "interrupted_turn",
            "linked_worktree",
        ] {
            let (receiver, expected) = replay(scenario).await;
            let usage = receiver.events(USAGE_EVENT);
            let user = receiver.events(USER_EVENT);
            let all: Vec<_> = usage.iter().chain(&user).cloned().collect();
            assert_eq!(
                ids(&all).len(),
                all.len(),
                "{scenario}: no record is exported twice"
            );

            let mut native: BTreeMap<String, BTreeMap<&'static str, u64>> = BTreeMap::new();
            for (model, tokens) in expected["native_tokens"].as_object().unwrap() {
                for name in ["input", "output", "cacheRead", "cacheCreation"] {
                    native
                        .entry(model.clone())
                        .or_default()
                        .insert(name, tokens[name].as_u64().unwrap());
                }
            }
            assert_eq!(backend_totals(&usage), native, "{scenario}");
            assert!(
                user.iter()
                    .all(|record| text(record, "claude_code.prompt.id").is_some()),
                "{scenario}: user records carry their prompt id"
            );
            assert!(
                usage
                    .iter()
                    .all(|record| text(record, "claude_code.request.id").is_some()
                        || text(record, "claude_code.model").as_deref() == Some("<synthetic>")),
                "{scenario}: model calls carry their request id"
            );

            match scenario {
                "parallel_subagents" => {
                    let agents: HashSet<_> = usage
                        .iter()
                        .filter_map(|record| text(record, "claude_code.agent.id"))
                        .collect();
                    assert_eq!(agents.len(), 2);
                    let types: HashSet<_> = receiver
                        .events(LIFECYCLE_EVENT)
                        .iter()
                        .filter_map(|record| text(record, "claude_code.agent.type"))
                        .collect();
                    assert_eq!(types, HashSet::from(["general-purpose".to_string()]));
                }
                "skill_routes" => {
                    let skills: Vec<_> = usage
                        .iter()
                        .flat_map(|record| entries(record, "claude_code.tool_uses"))
                        .filter_map(|tool| entry_text(tool, "skill"))
                        .collect();
                    assert_eq!(skills, ["greet"]);
                    let lifecycle_skills: Vec<_> = receiver
                        .events(LIFECYCLE_EVENT)
                        .iter()
                        .filter_map(|record| text(record, "claude_code.skill.name"))
                        .collect();
                    assert_eq!(lifecycle_skills, ["greet", "greet"]);
                    let results: Vec<_> = user
                        .iter()
                        .flat_map(|record| entries(record, "claude_code.tool_results"))
                        .filter_map(|result| entry_text(result, "tool_use_id"))
                        .collect();
                    assert_eq!(results, ["toolu_01B9NqKcq1hFgtD3Pxtt6qDc"]);
                    let prompts: HashSet<_> = user
                        .iter()
                        .filter_map(|record| text(record, "claude_code.prompt.id"))
                        .collect();
                    assert_eq!(prompts.len(), 2, "two turns are distinguishable");
                }
                "interrupted_turn" => {
                    assert!(usage
                        .iter()
                        .any(|record| text(record, "claude_code.model").as_deref()
                            == Some("<synthetic>")));
                }
                _ => {}
            }
        }
    }
}

mod privacy {
    use super::*;

    #[test]
    fn every_fixture_omits_prohibited_fields_or_holds_the_scrub_placeholder() {
        fn check(location: &str, value: &Value) {
            match value {
                Value::Object(map) => {
                    for (key, value) in map {
                        let location = format!("{location}.{key}");
                        assert!(
                            !PROHIBITED_PRICING_FIELDS.contains(&key.as_str()),
                            "{location}"
                        );
                        match (key.as_str(), value) {
                            ("input" | "tool_input", Value::Object(input)) => {
                                assert!(input.keys().all(|key| key == "skill"), "{location}");
                            }
                            (key, Value::String(text)) if PROHIBITED_FIELDS.contains(&key) => {
                                assert!(
                                    SCRUB_PLACEHOLDERS.contains(&text.as_str()),
                                    "{location} holds {text:?}"
                                );
                            }
                            _ => {}
                        }
                        check(&location, value);
                    }
                }
                Value::Array(values) => {
                    for (index, value) in values.iter().enumerate() {
                        check(&format!("{location}[{index}]"), value);
                    }
                }
                _ => {}
            }
        }

        let mut pending = vec![fixture("")];
        let mut files = Vec::new();
        while let Some(dir) = pending.pop() {
            for path in fs::read_dir(dir)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
            {
                if path.is_dir() {
                    pending.push(path);
                } else if path
                    .extension()
                    .is_some_and(|extension| extension == "jsonl" || extension == "json")
                {
                    files.push(path);
                }
            }
        }
        let mut checked = 0;
        for path in &files {
            let raw = fs::read_to_string(path).unwrap();
            let documents: Vec<&str> = if path.extension().is_some_and(|ext| ext == "json") {
                vec![raw.as_str()]
            } else {
                raw.lines().collect()
            };
            for (index, document) in documents.into_iter().enumerate() {
                let location = format!("{}:{}", path.display(), index + 1);
                match serde_json::from_str::<Value>(document) {
                    Ok(value) => {
                        check(&location, &value);
                        checked += 1;
                    }
                    Err(_) => assert!(
                        path.file_name()
                            .unwrap()
                            .to_string_lossy()
                            .starts_with("torn_"),
                        "{location} is not JSON"
                    ),
                }
            }
        }
        assert!(
            files.len() > 20 && checked > 100,
            "{} {checked}",
            files.len()
        );
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sensitive_content_never_leaves_the_client_or_reaches_state() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        let nested =
            json!({"secret": {"value": SENTINEL, "items": [SENTINEL, {"path": SENTINEL}]}});
        let prompt_id = uuid::Uuid::new_v4().to_string();
        for mut record in [
            json!({"type": "user", "cwd": format!("/home/{SENTINEL}"),
                   "promptId": format!("{SENTINEL}-prompt"), "unexpected": nested,
                   "message": {"role": "user", "content": [
                       {"type": "text", "text": SENTINEL},
                       {"type": "tool_result", "tool_use_id": "toolu_1", "content": SENTINEL,
                        "is_error": true}]}}),
            json!({"type": "user", "promptId": prompt_id,
                   "permissionDecision": {"decision": "deny", "source": "user",
                                          "reasonType": "user", "message": SENTINEL},
                   "message": {"role": "user", "content": "scrubbed"}}),
            json!({"type": "assistant", "requestId": "req.1",
                   "requestedModel": "sk-ant-example-secret",
                   "message": {"id": format!("/etc/{SENTINEL}"), "model": format!("{SENTINEL} model"),
                               "stop_reason": "tool_use",
                               "content": [{"type": "thinking", "thinking": SENTINEL},
                                           {"type": "text", "text": SENTINEL},
                                           {"type": "tool_use", "id": "toolu_2", "name": "Bash",
                                            "input": {"command": SENTINEL, "skill": SENTINEL}}],
                               "usage": {"input_tokens": 1, "unexpected": nested,
                                         "iterations": [{"input_tokens": 1, "unexpected": nested,
                                                         "model": "/home/user/claude-opus-5-5"}]}}}),
            json!({"type": "system", "subtype": "compact_boundary", "content": SENTINEL,
                   "compactMetadata": {"trigger": "manual", "preTokens": 10, "unexpected": nested,
                                       "preservedSegment": {"headUuid": SENTINEL}}}),
            json!({"type": "user", "isCompactSummary": true,
                   "message": {"role": "user", "content": SENTINEL}}),
            json!({"type": "system", "subtype": "turn_duration", "durationMs": 1,
                   "content": SENTINEL}),
        ] {
            record["timestamp"] = json!(now_rfc3339());
            append(&session.transcript, &record.to_string());
        }
        for (event, payload) in [
            (
                "UserPromptSubmit",
                json!({"prompt": SENTINEL, "unexpected": nested}),
            ),
            (
                "PostToolUseFailure",
                json!({"tool_name": "Bash", "tool_use_id": "toolu_1",
                       "tool_input": {"command": SENTINEL}, "tool_response": SENTINEL,
                       "error": SENTINEL, "agent_type": format!("/tmp/{SENTINEL}")}),
            ),
            (
                "PermissionDenied",
                json!({"tool_name": "Skill", "reason": SENTINEL,
                       "permission_suggestions": [{"type": "addRules", "rules": [SENTINEL]}],
                       "tool_input": {"command": SENTINEL, "skill": SENTINEL}}),
            ),
            (
                "PreCompact",
                json!({"trigger": "manual", "custom_instructions": SENTINEL}),
            ),
            (
                "PostCompact",
                json!({"trigger": "manual", "compact_summary": SENTINEL}),
            ),
            (
                "StopFailure",
                json!({"error": "rate_limit", "error_details": SENTINEL,
                       "last_assistant_message": SENTINEL}),
            ),
            ("Stop", json!({"last_assistant_message": SENTINEL})),
        ] {
            session.hook(&collector, event, &payload).await;
        }

        assert_eq!(receiver.events(LIFECYCLE_EVENT).len(), 8);
        assert_eq!(receiver.events(USAGE_EVENT).len(), 1);
        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 1);
        assert_eq!(receiver.events(TURN_DURATION_EVENT).len(), 1);
        let user = receiver.events(USER_EVENT);
        assert_eq!(user.len(), 3);
        assert_eq!(
            text(&user[1], "claude_code.prompt.id"),
            Some(prompt_id),
            "legitimate metadata passes the privacy check"
        );
        assert_eq!(
            text(&user[1], "claude_code.permission.decision").as_deref(),
            Some("deny")
        );
        let project = session.project.to_str().unwrap();
        let forbidden = [
            SENTINEL,
            "/home",
            "/etc",
            "/tmp",
            project,
            "sk-ant-example-secret",
        ];
        assert_private(&receiver, &forbidden);
        assert_private_checkpoint(&session, &forbidden);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&session.state_file()), 0o600);
            assert_eq!(mode(session.state_file().parent().unwrap()), 0o700);
        }
    }
}

mod delivery {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_partial_or_stalled_exports_keep_the_checkpoint_and_retransmit_identically() {
        let failing = Receiver::start(Reply::Status500).await;
        let partial = Receiver::start(Reply::PartialReject).await;
        let stalled = Receiver::start(Reply::Stall).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let baseline = session.state().unwrap();
        for line in fs::read_to_string(fixture("verified/compaction.jsonl"))
            .unwrap()
            .lines()
        {
            let mut record: Value = serde_json::from_str(line).unwrap();
            record["timestamp"] = json!(now_rfc3339());
            append(&session.transcript, &record.to_string());
        }
        append(&session.transcript, &permission_user());
        append(&session.subagent_transcript("fresh"), &assistant("fresh_1"));
        let discovered = CollectionState {
            subagents: BTreeMap::from([("fresh".to_string(), Cursor::default())]),
            ..baseline.clone()
        };

        for (target, event) in [(&failing, "Stop"), (&partial, "PostCompact")] {
            session
                .hook(&session.collector(target), event, &json!({}))
                .await;
            assert_eq!(transcript_observations(target).len(), 6);
            assert_eq!(
                session.state().as_ref(),
                Some(&discovered),
                "{event}: neither a failure nor a partial acceptance advances a cursor"
            );
        }
        let started = Instant::now();
        session
            .hook(&session.collector(&stalled), "Stop", &json!({}))
            .await;
        assert!(started.elapsed() < LOCK_TIMEOUT + EXPORT_BUDGET + Duration::from_millis(500));
        assert_eq!(session.state().as_ref(), Some(&discovered));

        let collector = session.collector(&receiver);
        session.hook(&collector, "Stop", &json!({})).await;
        session.hook(&collector, "PostCompact", &json!({})).await;
        let delivered = transcript_observations(&receiver);
        assert_eq!(
            delivered
                .iter()
                .map(|record| record.event_name.as_str())
                .collect::<Vec<_>>(),
            [
                USAGE_EVENT,
                COMPACTION_EVENT,
                USER_EVENT,
                TURN_DURATION_EVENT,
                USER_EVENT,
                USAGE_EVENT
            ],
            "delivered exactly once"
        );
        for attempt in [&failing, &partial, &stalled] {
            assert_eq!(ids(&delivered), ids(&transcript_observations(attempt)));
        }
        let state = session.state().unwrap();
        assert_eq!(state.main.offset, len(&session.transcript));
        assert_eq!(
            state.subagents["fresh"].offset,
            len(&session.subagent_transcript("fresh"))
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requests_stay_within_the_size_and_record_limits_without_losing_records() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        append(
            &session.transcript,
            &with_iterations("msg_oversized", 9_500),
        );
        let mut appended = 0;
        for index in 0..10 {
            append(
                &session.transcript,
                &enriched_assistant(&format!("large_{index}"), 1_500),
            );
            appended += 1;
        }
        for index in 0..MAX_RECORDS_PER_EXPORT / 2 {
            for line in enriched_records(index) {
                append(&session.transcript, &line);
                appended += 1;
            }
        }

        for event in ["PostCompact", "Stop"].repeat(4) {
            session.hook(&collector, event, &json!({})).await;
        }
        for (_, body) in receiver.requests() {
            assert!(body.len() <= MAX_REQUEST_BYTES, "{} bytes", body.len());
            let request = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
            assert!(
                request.resource_logs[0].scope_logs[0].log_records.len() <= MAX_RECORDS_PER_EXPORT
            );
        }
        assert!(
            !message_ids(&receiver).contains(&"msg_oversized".to_string()),
            "a record that can never fit a request is skipped"
        );
        let observations = transcript_observations(&receiver);
        assert_eq!(observations.len(), appended, "no valid record is lost");
        assert_eq!(ids(&observations).len(), appended);
        assert!(
            receiver.requests().len() > 3,
            "large windows span several hooks"
        );
        assert_eq!(
            session.state().unwrap().main.offset,
            len(&session.transcript)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_record_that_cannot_fit_beside_the_lifecycle_never_blocks_later_records() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);

        let iteration = json!({"type": "message", "input_tokens": 1, "output_tokens": 1});
        let oversized = |count: usize, model_len: usize| {
            json!({"type": "assistant", "timestamp": now_rfc3339(),
                   "message": {"id": "msg_oversized", "model": format!("claude-{}", "m".repeat(model_len)),
                               "usage": {"input_tokens": 1, "iterations": vec![iteration.clone(); count]}}})
            .to_string()
        };
        let probe = session.transcript.with_extension("probe");
        let measure = |line: &str| {
            fs::write(&probe, format!("{line}\n")).unwrap();
            read_all(&probe).0.first().map_or(usize::MAX, encoded_size)
        };
        let (mut count, mut above) = (1, request_budget() / 16);
        while above - count > 1 {
            let middle = count.midpoint(above);
            if measure(&oversized(middle, 1)) <= request_budget() - 130 {
                count = middle;
            } else {
                above = middle;
            }
        }
        let line = oversized(count, request_budget() - 60 - measure(&oversized(count, 1)));
        let size = measure(&line);
        assert!(
            size <= request_budget() && size > request_budget() - 100,
            "fits an empty request but not beside a lifecycle record: {size}"
        );

        append(&session.transcript, &line);
        append(&session.transcript, &assistant("msg_after"));
        session.hook(&collector, "Stop", &json!({})).await;

        assert_eq!(message_ids(&receiver), ["msg_after"]);
        assert_eq!(
            session.state().unwrap().main.offset,
            len(&session.transcript)
        );
    }

    #[test]
    fn lock_and_export_budgets_fit_within_the_session_end_hook_timeout_with_margin() {
        let session_end_hook_timeout = Duration::from_millis(1500);
        let margin = Duration::from_millis(250);
        assert!(LOCK_TIMEOUT + EXPORT_BUDGET + margin <= session_end_hook_timeout);
    }
}

mod authorization {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_denial_on_any_event_exports_nothing_and_revokes_the_checkpoint() {
        for event in OBSERVED_EVENTS {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::new();
            session
                .hook(&session.denied(&receiver), event, &json!({}))
                .await;
            assert!(receiver.requests().is_empty(), "{event}");
            assert!(!session.state_root.exists(), "{event} creates no files");

            let collector = session.collector(&receiver);
            session
                .hook(&collector, "UserPromptSubmit", &json!({}))
                .await;
            #[cfg(unix)]
            let inode = lock_inode(&session);
            let agent = session.subagent_transcript("agent");
            append(&session.transcript, &assistant("msg_denied"));
            append(
                &agent,
                &assistant_at("sub_denied", -chrono::Duration::seconds(1)),
            );
            let exported = receiver.requests().len();
            session
                .hook(&session.denied(&receiver), event, &json!({}))
                .await;
            assert_eq!(receiver.requests().len(), exported, "{event}");
            assert!(session.revoked(), "{event} revokes the checkpoint");

            session.hook(&collector, "Stop", &json!({})).await;
            append(&session.transcript, &assistant("msg_restored"));
            append(&agent, &assistant("sub_restored"));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(
                attributed(&receiver),
                ["/msg_restored", "agent/sub_restored"],
                "{event}: records written while unauthorized are never exported"
            );
            #[cfg(unix)]
            assert_eq!(
                lock_inode(&session),
                inode,
                "{event}: the lock file is never unlinked"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_binding_change_never_exports_records_written_before_it() {
        for (event, other, contended) in [
            (
                "PreToolUse",
                binding("repository-b", "workspace-1", "user-1"),
                false,
            ),
            ("Stop", binding(REPOSITORY, "workspace-2", "user-1"), false),
            (
                "SessionStart",
                binding(REPOSITORY, "workspace-1", "user-2"),
                false,
            ),
            (
                "Stop",
                binding("repository-b", "workspace-1", "user-1"),
                true,
            ),
        ] {
            let label = format!("{event} {other:?} contended: {contended}");
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::started(&receiver).await;
            let collector = session.collector(&receiver);
            let checkpoint = session.state();
            let agent = session.subagent_transcript("agent");
            append(&session.transcript, &assistant("msg_before"));
            append(
                &agent,
                &assistant_at("sub_before", -chrono::Duration::seconds(1)),
            );

            let calls = Arc::new(AtomicUsize::new(0));
            let rebound = {
                let (calls, other) = (Arc::clone(&calls), other.clone());
                session.collector_with(receiver.endpoint, async move |_: &Path| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(authorization(other.clone()))
                })
            };
            let files = session.files();
            let held = contended.then(|| files.lock(Duration::from_secs(1)).unwrap());
            session
                .hook(&rebound, event, &json!({"source": "resume"}))
                .await;
            assert_eq!(calls.load(Ordering::SeqCst), 1, "{label}");
            let lifecycle = receiver.events(LIFECYCLE_EVENT);
            assert_eq!(
                text(lifecycle.last().unwrap(), "sce.repository.id"),
                Some(other.repository.clone()),
                "{label}: the lifecycle is exported under its own authorization"
            );
            assert!(message_ids(&receiver).is_empty(), "{label}");
            match held {
                Some(held) => {
                    assert_eq!(
                        session.state(),
                        checkpoint,
                        "{label}: only the lock holder mutates the checkpoint"
                    );
                    assert!(
                        matches!(held.ensure_current(), Err(CheckpointError::Invalidated)),
                        "{label}"
                    );
                }
                None if event == "PreToolUse" => assert!(session.revoked(), "{label}"),
                None => assert_eq!(session.state().unwrap().binding, other, "{label}"),
            }

            session.hook(&collector, "Stop", &json!({})).await;
            append(&session.transcript, &assistant("msg_after"));
            append(&agent, &assistant("sub_after"));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(
                attributed(&receiver),
                ["/msg_after", "agent/sub_after"],
                "{label}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_denial_during_a_drain_authorization_cancels_its_export() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::started(&receiver).await);
        let before = session.state();
        append(&session.transcript, &assistant("msg_1"));

        let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let gated = gated(&session, &receiver, &entered, &release);
        let draining = spawn_hook(&session, gated, "Stop", json!({}));
        entered.notified().await;
        let started = Instant::now();
        spawn_denied(&session, &receiver).await.unwrap();
        assert!(
            started.elapsed() < LOCK_TIMEOUT,
            "a denial never waits for the lock"
        );
        assert!(!draining.is_finished(), "the authorization is in progress");
        assert_eq!(
            session.state(),
            before,
            "a denial cannot interleave with an authorization in progress"
        );
        release.notify_one();
        draining.await.unwrap();
        assert_eq!(
            receiver.requests().len(),
            1,
            "the cancelled drain sends nothing"
        );
        assert!(session.state().is_none());

        let collector = session.collector(&receiver);
        session.hook(&collector, "Stop", &json!({})).await;
        append(&session.transcript, &assistant("msg_2"));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_2"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_denial_during_checkpoint_creation_invalidates_the_new_checkpoint() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::new());
        let (entered, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        let gated = gated(&session, &receiver, &entered, &release);
        let creating = spawn_hook(
            &session,
            gated,
            "SessionStart",
            json!({"source": "startup"}),
        );
        entered.notified().await;
        release.notify_one();
        entered.notified().await;
        let started = Instant::now();
        spawn_denied(&session, &receiver).await.unwrap();
        assert!(
            started.elapsed() < LOCK_TIMEOUT,
            "a denial never waits for the lock"
        );
        release.notify_one();
        creating.await.unwrap();
        append(&session.transcript, &assistant("msg_denied"));
        assert_eq!(
            session.files().lock(LOCK_TIMEOUT).unwrap().load(),
            None,
            "a checkpoint created across a detected denial is never loaded"
        );

        let collector = session.collector(&receiver);
        session.hook(&collector, "Stop", &json!({})).await;
        append(&session.transcript, &assistant("msg_restored"));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_restored"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_denial_during_a_drain_export_invalidates_the_checkpoint_after_it() {
        let stalled = Receiver::start(Reply::Stall).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::started(&receiver).await);
        append(&session.transcript, &assistant("msg_authorized"));

        let exporting = spawn_hook(&session, session.collector(&stalled), "Stop", json!({}));
        await_request(&stalled).await;
        spawn_denied(&session, &stalled).await.unwrap();
        assert!(!exporting.is_finished(), "the export is still in flight");
        append(&session.transcript, &assistant("msg_denied"));
        exporting.await.unwrap();
        assert_eq!(
            session.files().lock(LOCK_TIMEOUT).unwrap().load(),
            None,
            "an export in flight never restores a checkpoint revoked by a denial"
        );

        let collector = session.collector(&receiver);
        session.hook(&collector, "Stop", &json!({})).await;
        append(&session.transcript, &assistant("msg_restored"));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_restored"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_invalidation_after_collection_and_before_export_cancels_the_export() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        let agent = session.subagent_transcript("agent");
        append(&agent, &assistant("sub_1"));
        session.hook(&collector, "Stop", &json!({})).await;
        let checkpoint = session.state().unwrap();
        assert_eq!(checkpoint.subagents.len(), 1);

        for index in 0..=MAX_DISCOVERY_ENTRIES {
            fs::write(
                session
                    .subagents_dir()
                    .join(format!("agent-{index}.meta.json")),
                "{}",
            )
            .unwrap();
        }
        append(&session.transcript, &assistant("msg_invalidated"));
        append(
            &agent,
            &assistant_at("sub_invalidated", -chrono::Duration::seconds(1)),
        );
        let exported = receiver.requests().len();
        let logger = RecordingLogger {
            revokes: Some(session.files()),
            ..RecordingLogger::default()
        };
        session
            .hook_logged(&collector, "Stop", &json!({}), Some(&logger))
            .await;
        assert_eq!(
            logger.warnings.lock().unwrap().len(),
            1,
            "the truncated discovery scan revoked the checkpoint mid-drain"
        );
        assert_eq!(
            receiver.requests().len(),
            exported,
            "nothing collected under an invalidated checkpoint is exported"
        );
        assert!(
            session.state().is_none(),
            "the revoked checkpoint is removed under the held lock"
        );

        session.hook(&collector, "Stop", &json!({})).await;
        assert!(session.state().unwrap().not_before_unix_ms > checkpoint.not_before_unix_ms);
        append(&session.transcript, &assistant("msg_after"));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["sub_1", "msg_after"]);
    }
}

mod contention {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_lifecycle_export_holds_no_lock_and_blocks_no_other_hook() {
        let stalled = Receiver::start(Reply::Stall).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::started(&receiver).await);
        let slow = spawn_hook(
            &session,
            session.collector(&stalled),
            "PreToolUse",
            json!({"tool_use_id": "toolu_slow"}),
        );
        await_request(&stalled).await;
        assert!(
            session.files().lock(Duration::ZERO).is_ok(),
            "a lifecycle export never holds the session lock"
        );

        let started = Instant::now();
        concurrently(&session, receiver.endpoint, tool_hooks("PostToolUse", 8)).await;
        assert!(started.elapsed() < EXPORT_BUDGET);
        assert!(!slow.is_finished(), "the stalled export is still in flight");
        assert_eq!(lifecycle_for(&receiver, "PostToolUse").len(), 8);

        let started = Instant::now();
        spawn_denied(&session, &receiver).await.unwrap();
        assert!(
            started.elapsed() < LOCK_TIMEOUT,
            "a denial never waits for a lifecycle export"
        );
        assert!(session.revoked());
        slow.await.unwrap();
        assert_eq!(
            stalled.requests().len(),
            1,
            "a request already in flight is not cancelled"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_drain_never_prevents_authorized_lifecycle_exports() {
        let stalled = Receiver::start(Reply::Stall).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::started(&receiver).await);
        append(&session.transcript, &assistant("msg_pending"));
        let before = fs::read(session.state_file()).unwrap();
        let draining = spawn_hook(&session, session.collector(&stalled), "Stop", json!({}));
        await_request(&stalled).await;

        let events = [
            "PreToolUse",
            "PostToolUseFailure",
            "PermissionDenied",
            "SubagentStart",
            "PostModelSwitch",
            "Stop",
            "SubagentStop",
            "UserPromptSubmit",
        ];
        let hooks = events
            .iter()
            .map(|event| (*event, json!({"agent_type": "Explore"})))
            .collect();
        concurrently(&session, receiver.endpoint, hooks).await;
        assert!(!draining.is_finished(), "the drain still holds the lock");
        let lifecycle = receiver.events(LIFECYCLE_EVENT);
        assert_eq!(lifecycle.len(), events.len() + 1);
        assert_eq!(ids(&lifecycle).len(), events.len() + 1);
        assert!(
            receiver.events(USAGE_EVENT).is_empty(),
            "contended drains leave transcript records pending"
        );

        draining.await.unwrap();
        assert_eq!(
            fs::read(session.state_file()).unwrap(),
            before,
            "neither the failed drain nor the contended hooks move a cursor"
        );
        session
            .hook(&session.collector(&receiver), "Stop", &json!({}))
            .await;
        assert_eq!(message_ids(&receiver), ["msg_pending"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_lifecycle_hooks_are_each_exported_once_without_touching_the_checkpoint() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::started(&receiver).await);
        let before = fs::read(session.state_file()).unwrap();

        concurrently(&session, receiver.endpoint, tool_hooks("PreToolUse", 16)).await;

        let lifecycle = lifecycle_for(&receiver, "PreToolUse");
        assert_eq!(lifecycle.len(), 16, "no lifecycle observation is lost");
        assert_eq!(ids(&lifecycle).len(), 16, "none is exported twice");
        let tools: HashSet<_> = lifecycle
            .iter()
            .filter_map(|record| text(record, "claude_code.tool.use_id"))
            .collect();
        assert_eq!(tools.len(), 16);
        assert_eq!(receiver.requests().len(), 17);
        assert_eq!(fs::read(session.state_file()).unwrap(), before);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_drains_and_session_starts_export_each_observation_exactly_once() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::started(&receiver).await);
        let baseline = session.state().unwrap();
        let agent = session.subagent_transcript("agent_a");
        let mut appended = 0;
        for index in 0..4 {
            for line in enriched_records(index) {
                append(&session.transcript, &line);
                appended += 1;
            }
            append(&agent, &assistant(&format!("sub_{index}")));
            appended += 1;
        }

        let events = [
            "SessionStart",
            "PreCompact",
            "PostCompact",
            "Stop",
            "SessionStart",
            "UserPromptSubmit",
            "PostCompact",
            "SubagentStop",
            "Stop",
            "SubagentStop",
            "PreToolUse",
            "StopFailure",
        ];
        let hooks = events
            .iter()
            .map(|event| {
                (
                    *event,
                    json!({"source": "resume", "trigger": "auto", "agent_id": "agent_a"}),
                )
            })
            .collect();
        concurrently(&session, receiver.endpoint, hooks).await;
        session
            .hook(
                &session.collector(&receiver),
                "PostCompact",
                &json!({"trigger": "auto"}),
            )
            .await;

        let state = session.state().expect("state stays valid JSON");
        assert_eq!(
            state.not_before_unix_ms, baseline.not_before_unix_ms,
            "a concurrent SessionStart never replaces the baseline"
        );
        assert_eq!(state.main.offset, len(&session.transcript));
        assert_eq!(state.subagents["agent_a"].offset, len(&agent));
        let observations = transcript_observations(&receiver);
        assert_eq!(observations.len(), appended, "no observation is lost");
        assert_eq!(
            ids(&observations).len(),
            appended,
            "no observation is exported twice"
        );
        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 4);
        assert_eq!(receiver.events(TURN_DURATION_EVENT).len(), 4);
        let lifecycle = receiver.events(LIFECYCLE_EVENT);
        assert_eq!(lifecycle.len(), events.len() + 2);
        assert_eq!(ids(&lifecycle).len(), events.len() + 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn contended_hooks_export_their_lifecycle_and_leave_transcript_records_pending() {
        let receiver = Receiver::start(Reply::Ok).await;
        let failing = Receiver::start(Reply::Status500).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        append(&session.transcript, &assistant("msg_1"));
        let before = fs::read(session.state_file()).unwrap();

        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session.hook(&collector, "PreToolUse", &json!({})).await;
        session.hook(&collector, "Stop", &json!({})).await;
        session
            .hook(&session.collector(&failing), "PostToolUse", &json!({}))
            .await;
        drop(held);

        assert_eq!(receiver.events(LIFECYCLE_EVENT).len(), 3);
        assert_eq!(failing.records().len(), 1);
        assert!(receiver.events(USAGE_EVENT).is_empty());
        assert_eq!(fs::read(session.state_file()).unwrap(), before);
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_1"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lifecycle_hooks_never_create_or_rewrite_a_checkpoint() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        let events = [
            "PreToolUse",
            "PostToolUse",
            "PostToolUseFailure",
            "PermissionDenied",
            "PostModelSwitch",
            "PreCompact",
            "SubagentStart",
        ];
        for event in events {
            session
                .hook(&collector, event, &json!({"agent_id": "agent_a"}))
                .await;
        }
        assert_eq!(receiver.events(LIFECYCLE_EVENT).len(), events.len());
        assert!(!session.state_root.exists(), "no files are created");

        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        fs::write(session.state_file(), b"{not json").unwrap();
        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session.hook(&collector, "PreToolUse", &json!({})).await;
        session.hook(&collector, "Stop", &json!({})).await;
        drop(held);
        assert_eq!(receiver.requests().len(), 3);
        assert_eq!(fs::read(session.state_file()).unwrap(), b"{not json");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreadable_or_legacy_checkpoint_is_replaced_by_a_baseline() {
        for legacy in [true, false] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::started(&receiver).await;
            let collector = session.collector(&receiver);
            append(&session.transcript, &assistant("msg_stale"));
            let contents = if legacy {
                let mut state = serde_json::to_value(session.state().unwrap()).unwrap();
                state["generation"] = json!(0);
                state.to_string()
            } else {
                "{not json".to_string()
            };
            fs::write(session.state_file(), contents).unwrap();

            session.hook(&collector, "Stop", &json!({})).await;
            assert!(
                message_ids(&receiver).is_empty(),
                "legacy: {legacy}: no historical replay"
            );
            assert!(session.state().is_some(), "legacy: {legacy}");

            append(&session.transcript, &assistant("msg_after"));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(message_ids(&receiver), ["msg_after"], "legacy: {legacy}");
        }
    }
}

mod session_lifecycle {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_first_session_start_creates_the_only_baseline() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        assert!(!session.transcript.exists());
        assert_eq!(session.state().unwrap().main, Cursor::default());
        let checkpoint = fs::read(session.state_file()).unwrap();

        append(&session.transcript, &assistant("msg_pending"));
        for source in ["resume", "clear", "compact", "startup"] {
            session
                .hook(&collector, "SessionStart", &json!({"source": source}))
                .await;
            assert_eq!(
                fs::read(session.state_file()).unwrap(),
                checkpoint,
                "{source}"
            );
        }
        assert!(receiver.events(USAGE_EVENT).is_empty());
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_pending"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resumed_and_forked_sessions_never_export_historical_records() {
        let hour = chrono::Duration::hours(1);
        for source in ["resume", "fork"] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::new();
            let collector = session.collector(&receiver);
            append(&session.transcript, &assistant_at("msg_prior", hour));
            let prior = len(&session.transcript);
            let old = session.subagent_transcript("old");
            append(&old, &assistant_at("old_1", -hour));
            let stale = session.subagent_transcript("stale");
            append(&stale, &assistant_at("stale_1", -hour));
            fs::File::options()
                .write(true)
                .open(&stale)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_hours(1))
                .unwrap();

            session
                .hook(&collector, "SessionStart", &json!({"source": source}))
                .await;
            assert_eq!(session.state().unwrap().main.offset, prior, "{source}");
            session.hook(&collector, "Stop", &json!({})).await;
            assert!(receiver.events(USAGE_EVENT).is_empty(), "{source}");
            assert_eq!(
                session
                    .state()
                    .unwrap()
                    .subagents
                    .keys()
                    .collect::<Vec<_>>(),
                ["old"],
                "{source}: an unmodified historical transcript takes no capacity"
            );

            append(&session.transcript, &assistant("msg_after"));
            append(&old, &assistant("old_2"));
            append(&stale, &assistant("stale_2"));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(
                attributed(&receiver),
                ["/msg_after", "old/old_2", "stale/stale_2"],
                "{source}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_end_drains_from_the_baseline_and_removes_state_unless_contended() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        append(
            &session.transcript,
            &assistant_at("msg_prior", chrono::Duration::hours(1)),
        );
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        append(&session.transcript, &assistant("msg_1"));

        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session.hook(&collector, "SessionEnd", &json!({})).await;
        drop(held);
        assert_eq!(lifecycle_for(&receiver, "SessionEnd").len(), 1);
        assert!(
            session.state().is_some() && message_ids(&receiver).is_empty(),
            "a contended SessionEnd neither drains nor removes state"
        );

        session.hook(&collector, "SessionEnd", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_1"]);
        assert!(session.state().is_none());
        assert!(session.state_file().with_extension("lock").exists());
        session.hook(&collector, "SessionEnd", &json!({})).await;
        assert!(session.state().is_none());

        session
            .hook(&collector, "SessionStart", &json!({"source": "clear"}))
            .await;
        assert!(session.state().is_some());
        session
            .hook(&collector, "SessionEnd", &json!({"transcript_path": null}))
            .await;
        assert!(
            session.state().is_none(),
            "a SessionEnd without a transcript removes state"
        );
        assert_eq!(lifecycle_for(&receiver, "SessionEnd").len(), 4);
        assert_eq!(message_ids(&receiver), ["msg_1"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compaction_exports_each_boundary_once_and_survives_transcript_truncation() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        let baseline = session.state().unwrap();
        append(&session.transcript, &assistant("msg_1"));
        session
            .hook(&collector, "PreCompact", &json!({"trigger": "manual"}))
            .await;
        assert!(receiver.events(USAGE_EVENT).is_empty());

        append(&session.transcript, &boundary("manual"));
        for _ in 0..2 {
            session
                .hook(&collector, "PostCompact", &json!({"trigger": "manual"}))
                .await;
        }
        assert_eq!(message_ids(&receiver), ["msg_1"]);
        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 1);
        assert_eq!(
            session.state().unwrap().main.offset,
            len(&session.transcript)
        );

        fs::write(&session.transcript, "").unwrap();
        append(
            &session.transcript,
            &assistant_at("msg_stale", -chrono::Duration::hours(1)),
        );
        append(&session.transcript, &boundary("auto"));
        append(&session.transcript, &assistant("msg_2"));
        session
            .hook(&collector, "PostCompact", &json!({"trigger": "auto"}))
            .await;
        assert_eq!(
            message_ids(&receiver),
            ["msg_1", "msg_2"],
            "a truncated transcript restarts at offset zero under the original baseline"
        );
        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 2);
        let state = session.state().unwrap();
        assert_eq!(state.main.offset, len(&session.transcript));
        assert_eq!(state.not_before_unix_ms, baseline.not_before_unix_ms);
    }
}

mod subagent_discovery {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phantom_agents_never_exhaust_capacity_for_real_subagents() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        for index in 0..256 {
            let agent_id = format!("phantom{index}");
            for event in ["SubagentStart", "SubagentStop"] {
                session
                    .hook(&collector, event, &json!({"agent_id": agent_id}))
                    .await;
            }
        }
        let real = session.subagent_transcript("real");
        append(&real, &assistant("sub_1"));
        append(&real, &assistant("sub_2"));
        session
            .hook(&collector, "SubagentStop", &json!({"agent_id": "real"}))
            .await;

        assert_eq!(attributed(&receiver), ["real/sub_1", "real/sub_2"]);
        assert_eq!(
            session
                .state()
                .unwrap()
                .subagents
                .keys()
                .collect::<Vec<_>>(),
            ["real"]
        );
        let stops = lifecycle_for(&receiver, "SubagentStop");
        assert_eq!(
            stops.len(),
            257,
            "agents without transcripts keep lifecycle"
        );
        assert_eq!(
            text(&stops[0], "claude_code.agent.id").as_deref(),
            Some("phantom0")
        );
        assert_eq!(lifecycle_for(&receiver, "SubagentStart").len(), 256);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn transcripts_are_discovered_at_drain_time_without_their_own_hooks() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        for event in ["SubagentStart", "SubagentStop"] {
            session
                .hook(&collector, event, &json!({"agent_id": "late"}))
                .await;
        }
        assert!(receiver.events(USAGE_EVENT).is_empty());
        assert!(session.state().unwrap().subagents.is_empty());

        session
            .hook(&collector, "SubagentStart", &json!({"agent_id": "parent"}))
            .await;
        append(
            &session.subagent_transcript("parent"),
            &assistant("parent_1"),
        );
        session
            .hook(
                &collector,
                "PreToolUse",
                &json!({"agent_id": "parent", "tool_name": "Agent", "tool_use_id": "toolu_n"}),
            )
            .await;
        append(&session.subagent_transcript("child"), &assistant("child_1"));
        session
            .hook(&collector, "SubagentStop", &json!({"agent_id": "parent"}))
            .await;
        assert_eq!(
            attributed(&receiver),
            ["child/child_1", "parent/parent_1"],
            "a nested subagent is discovered without its own lifecycle hooks"
        );

        append(&session.subagent_transcript("late"), &assistant("late_1"));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(
            attributed(&receiver),
            ["child/child_1", "late/late_1", "parent/parent_1"],
            "a transcript created after its SubagentStop is exported by the next drain"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn multiple_transcripts_keep_independent_cursors_across_repeated_drains() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        for agent_id in ["alpha", "beta", "gamma"] {
            append(
                &session.subagent_transcript(agent_id),
                &assistant(&format!("{agent_id}_1")),
            );
        }
        append(&session.subagent_transcript("beta"), &assistant("beta_2"));
        session.hook(&collector, "Stop", &json!({})).await;

        let discovered = session.state().unwrap();
        for agent_id in ["alpha", "beta", "gamma"] {
            assert_eq!(
                discovered.subagents[agent_id].offset,
                len(&session.subagent_transcript(agent_id))
            );
        }
        let first = [
            "alpha/alpha_1",
            "beta/beta_1",
            "beta/beta_2",
            "gamma/gamma_1",
        ];
        assert_eq!(attributed(&receiver), first);

        for event in ["UserPromptSubmit", "Stop", "SubagentStop"] {
            session.hook(&collector, event, &json!({})).await;
        }
        assert_eq!(session.state().unwrap(), discovered, "cursors never reset");
        assert_eq!(attributed(&receiver), first, "nothing is exported twice");

        append(&session.subagent_transcript("alpha"), &assistant("alpha_2"));
        session.hook(&collector, "Stop", &json!({})).await;
        let advanced = session.state().unwrap();
        assert!(advanced.subagents["alpha"].offset > discovered.subagents["alpha"].offset);
        assert_eq!(advanced.subagents["beta"], discovered.subagents["beta"]);
        assert_eq!(advanced.subagents["gamma"], discovered.subagents["gamma"]);
        let usage = receiver.events(USAGE_EVENT);
        assert_eq!(ids(&usage).len(), usage.len());
        assert_eq!(
            text(usage.last().unwrap(), "claude_code.message.id").as_deref(),
            Some("alpha_2")
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discovery_ignores_invalid_entries_and_other_sessions() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        let dir = session.subagents_dir();
        let long = format!("agent-{}.jsonl", "a".repeat(129));
        for name in [
            "notes.txt",
            "agent-meta.meta.json",
            "agent-bad.id.jsonl",
            "agent-.jsonl",
            "agent-bad id.jsonl",
            "agent-ok.jsonl.bak",
            "AGENT-upper.jsonl",
            "valid.jsonl",
            long.as_str(),
        ] {
            append(&dir.join(name), &assistant("invalid"));
        }
        fs::create_dir_all(dir.join("agent-directory.jsonl")).unwrap();
        fifo(&dir.join("agent-pipe.jsonl"));
        let target = session.project.join("outside.jsonl");
        append(&target, &assistant("invalid"));
        std::os::unix::fs::symlink(&target, dir.join("agent-link.jsonl")).unwrap();
        let foreign = session
            .transcript
            .with_file_name("sess-other")
            .join("subagents")
            .join("agent-foreign.jsonl");
        append(&foreign, &assistant("invalid"));
        append(&dir.join("agent-valid.jsonl"), &assistant("valid_1"));

        session.hook(&collector, "Stop", &json!({})).await;

        assert_eq!(attributed(&receiver), ["valid/valid_1"]);
        assert_eq!(
            session
                .state()
                .unwrap()
                .subagents
                .keys()
                .collect::<Vec<_>>(),
            ["valid"]
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn existing_checkpoints_recover_phantom_capacity_and_keep_cursor_progress() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        let kept = session.subagent_transcript("kept");
        append(&kept, &assistant("kept_1"));
        session.hook(&collector, "Stop", &json!({})).await;
        let progress = session.state().unwrap().subagents["kept"];
        assert_ne!(progress, Cursor::default());

        let contents = fs::read(&kept).unwrap();
        fs::remove_file(&kept).unwrap();
        {
            let files = session.files();
            let lock = files.lock(LOCK_TIMEOUT).unwrap();
            let mut state = lock.load().unwrap();
            for index in 0..MAX_SUBAGENTS - 1 {
                state
                    .subagents
                    .insert(format!("phantom{index}"), Cursor::default());
            }
            lock.save(&state).unwrap();
        }
        assert_eq!(session.state().unwrap().subagents.len(), MAX_SUBAGENTS);

        append(&session.subagent_transcript("real"), &assistant("real_1"));
        session.hook(&collector, "Stop", &json!({})).await;
        let recovered = session.state().unwrap();
        assert_eq!(
            recovered.subagents.keys().collect::<Vec<_>>(),
            ["kept", "real"]
        );
        assert_eq!(recovered.subagents["kept"], progress);

        fs::write(&kept, contents).unwrap();
        append(&kept, &assistant("kept_2"));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["kept_1", "real_1", "kept_2"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn excess_transcript_sources_stay_bounded_and_emit_a_sanitized_diagnostic() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        let logger = RecordingLogger::default();
        let excess = 8;
        for index in 0..MAX_SUBAGENTS + excess {
            append(
                &session.subagent_transcript(&format!("agent{index:03}")),
                &assistant(&format!("msg_{index}")),
            );
        }
        session
            .hook_logged(&collector, "Stop", &json!({}), Some(&logger))
            .await;
        let tracked = session.state().unwrap();
        assert_eq!(tracked.subagents.len(), MAX_SUBAGENTS);
        assert_eq!(receiver.events(USAGE_EVENT).len(), MAX_SUBAGENTS);

        session
            .hook_logged(&collector, "Stop", &json!({}), Some(&logger))
            .await;
        assert_eq!(session.state().unwrap(), tracked);
        assert_eq!(receiver.events(USAGE_EVENT).len(), MAX_SUBAGENTS);

        let warnings = logger.warnings.lock().unwrap().clone();
        assert_eq!(warnings.len(), 2);
        for (event_id, message) in &warnings {
            assert_eq!(event_id, "sce.claude_telemetry.subagents_untracked");
            assert!(message.starts_with(&format!("{excess} subagent transcript(s)")));
            assert!(message.ends_with("directory scan truncated: false"));
            assert!(!message.contains("agent0") && !message.contains(SESSION));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_oversized_subagents_directory_bounds_each_scan() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::started(&receiver).await;
        let collector = session.collector(&receiver);
        let logger = RecordingLogger::default();
        let dir = session.subagents_dir();
        fs::create_dir_all(&dir).unwrap();
        for index in 0..MAX_DISCOVERY_ENTRIES + 16 {
            fs::write(dir.join(format!("agent-{index}.meta.json")), "{}").unwrap();
        }

        let started = Instant::now();
        session
            .hook_logged(&collector, "Stop", &json!({}), Some(&logger))
            .await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(session.state().unwrap().subagents.is_empty());
        let warnings = logger.warnings.lock().unwrap().clone();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].1.ends_with("directory scan truncated: true"));
    }
}

#[cfg(unix)]
mod transcript_sources {
    use std::os::unix::fs::OpenOptionsExt as _;

    use super::*;

    const FIFO_DEADLINE: Duration = Duration::from_secs(5);

    #[derive(Clone, Copy, Debug)]
    enum Replacement {
        Symlink,
        Fifo,
        Directory,
    }

    /// Runs `task`, unblocking a reader stuck on `fifo` and failing if it
    /// misses the deadline.
    fn bounded<T: Send>(fifo: &Path, task: impl FnOnce() -> T + Send) -> T {
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                let result = task();
                done.send(()).unwrap();
                result
            });
            if finished.recv_timeout(FIFO_DEADLINE).is_err() {
                drop(
                    fs::OpenOptions::new()
                        .write(true)
                        .custom_flags(libc::O_NONBLOCK)
                        .open(fifo),
                );
                panic!("reading {fifo:?} blocked past the deadline");
            }
            worker.join().unwrap()
        })
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracked_transcript_replaced_by_a_non_regular_file_is_skipped_until_restored() {
        for kind in [
            Replacement::Symlink,
            Replacement::Fifo,
            Replacement::Directory,
        ] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::started(&receiver).await;
            let collector = session.collector(&receiver);
            let swapped = session.subagent_transcript("swapped");
            let steady = session.subagent_transcript("steady");
            append(&session.transcript, &assistant("main_1"));
            append(&swapped, &assistant("swapped_1"));
            append(&steady, &assistant("steady_1"));
            session.hook(&collector, "Stop", &json!({})).await;
            let tracked = session.state().unwrap();
            assert_ne!(tracked.subagents["swapped"], Cursor::default());

            let contents = fs::read(&swapped).unwrap();
            let outside = session.project.join("outside.jsonl");
            fs::write(&outside, &contents).unwrap();
            append(&outside, &assistant("outside_1"));
            fs::remove_file(&swapped).unwrap();
            match kind {
                Replacement::Symlink => std::os::unix::fs::symlink(&outside, &swapped).unwrap(),
                Replacement::Fifo => fifo(&swapped),
                Replacement::Directory => fs::create_dir(&swapped).unwrap(),
            }
            append(&session.transcript, &assistant("main_2"));
            append(&steady, &assistant("steady_2"));

            let started = Instant::now();
            bounded(&swapped, || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(session.hook(&session.collector(&receiver), "Stop", &json!({})));
            });
            assert!(started.elapsed() < FIFO_DEADLINE, "{kind:?}");
            assert_eq!(
                attributed(&receiver),
                [
                    "/main_1",
                    "/main_2",
                    "steady/steady_1",
                    "steady/steady_2",
                    "swapped/swapped_1"
                ],
                "{kind:?}"
            );
            let skipped = session.state().unwrap();
            assert_eq!(
                skipped.subagents["swapped"], tracked.subagents["swapped"],
                "{kind:?}: an invalid source keeps its cursor"
            );
            assert_ne!(skipped.subagents["steady"], tracked.subagents["steady"]);
            assert_ne!(skipped.main, tracked.main);

            if swapped.is_dir() {
                fs::remove_dir(&swapped).unwrap();
            } else {
                fs::remove_file(&swapped).unwrap();
            }
            fs::write(&swapped, &contents).unwrap();
            append(&swapped, &assistant("swapped_2"));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(
                attributed(&receiver),
                [
                    "/main_1",
                    "/main_2",
                    "steady/steady_1",
                    "steady/steady_2",
                    "swapped/swapped_1",
                    "swapped/swapped_2"
                ],
                "{kind:?}: a restored source resumes from its cursor"
            );
        }
    }

    #[test]
    fn read_source_rejects_non_regular_files_without_consuming_budget() {
        let dir = tempfile::tempdir().unwrap();
        let regular = dir.path().join("regular.jsonl");
        append(&regular, &assistant("regular_1"));
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        let pipe = dir.path().join("pipe.jsonl");
        fifo(&pipe);
        let directory = dir.path().join("directory.jsonl");
        fs::create_dir(&directory).unwrap();
        let binding = default_binding();
        let scope = Scope {
            session_id: SESSION,
            binding: &binding,
        };
        let cursor = Cursor {
            offset: 7,
            tail: 11,
        };

        for path in [link.as_path(), &pipe, &directory, Path::new("/dev/null")] {
            let mut budget = Budget {
                read_bytes: 1024,
                records: 8,
                request_bytes: 1024,
                record_bytes: 1024,
            };
            let mut records = Vec::new();
            let source = Source {
                path,
                agent_id: None,
                cursor,
                not_before_unix_ms: i64::MIN,
            };
            let result = bounded(&pipe, || {
                read_source(&source, &scope, &mut budget, &mut records)
            });
            assert!(result.is_err(), "{path:?}");
            assert!(records.is_empty(), "{path:?}");
            assert_eq!((budget.read_bytes, budget.records), (1024, 8), "{path:?}");
        }
        assert_eq!(read_all(&regular).0.len(), 1);
    }
}
