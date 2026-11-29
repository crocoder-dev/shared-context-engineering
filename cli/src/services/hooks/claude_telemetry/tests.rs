use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opentelemetry::logs::AnyValue;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::any_value::Value as ProtoValue;
use opentelemetry_proto::tonic::common::v1::AnyValue as ProtoAnyValue;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use prost::Message as _;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::services::managed_telemetry::{select_mode, ManagedTelemetryMode};
use crate::services::observability::traits::NoopLogger;
use crate::services::telemetry_credential_storage::{TelemetryCredential, TelemetryIdentity};

use super::checkpoint::{Binding, CollectionState, SessionFiles};
use super::hook::{observe_hook, Authorization, Collector, LIFECYCLE_EVENT};
use super::transcript::{read_usage, Source, USAGE_EVENT};
use super::TelemetryError;

const SESSION: &str = "sess-hook";
const BEARER: &str = "bearer-secret-token";
const REPOSITORY: &str = "repository-a";
const SENTINEL: &str = "SENTINEL-PRIVATE";

pub(crate) fn loopback_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .tls_certs_only(Vec::new())
        .build()
        .unwrap()
}

pub(crate) fn authorization_for(repository: &str) -> Authorization {
    let credential = TelemetryCredential {
        token: BEARER.to_string(),
        accessor: "accessor".to_string(),
        expires_at_unix_seconds: u64::from(u32::MAX),
        identity: TelemetryIdentity {
            user_id: "user-1".to_string(),
            workspace_id: "workspace-1".to_string(),
        },
    };
    let ManagedTelemetryMode::Managed { bearer, .. } = select_mode(Some(credential), 0) else {
        panic!("credential must be usable");
    };
    Authorization {
        binding: Binding {
            repository: repository.to_string(),
            workspace: "workspace-1".to_string(),
            user: "user-1".to_string(),
        },
        bearer,
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Reply {
    Ok,
    Status500,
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
                        let response = match reply {
                            Reply::Ok => "HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n",
                            Reply::Status500 => {
                                "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n"
                            }
                            Reply::Stall => {
                                tokio::time::sleep(Duration::from_secs(30)).await;
                                return;
                            }
                        };
                        let _ = stream.write_all(response.as_bytes()).await;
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

    fn subagent_transcript(&self, agent_id: &str) -> PathBuf {
        self.transcript
            .with_extension("")
            .join("subagents")
            .join(format!("agent-{agent_id}.jsonl"))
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

    fn collector(
        &self,
        receiver: &Receiver,
    ) -> Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError>> {
        Collector {
            client: loopback_client(),
            state_root: self.state_root.clone(),
            logs_endpoint: receiver.endpoint,
            authorize: async |_: &Path| Ok(authorization_for(REPOSITORY)),
        }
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
        observe_hook(
            collector,
            &self.payload(event, extra),
            self.project.to_str(),
            None::<&NoopLogger>,
        )
        .await;
    }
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

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn assistant(message_id: &str, input: u64, output: u64) -> String {
    json!({
        "type": "assistant",
        "uuid": format!("uuid-{message_id}-{output}"),
        "timestamp": now_rfc3339(),
        "requestId": format!("req-{message_id}"),
        "message": {
            "id": message_id,
            "role": "assistant",
            "model": "claude-test-1",
            "content": [{"type": "text", "text": SENTINEL}],
            "usage": {"input_tokens": input, "output_tokens": output}
        }
    })
    .to_string()
}

fn usage_records(receiver: &Receiver) -> Vec<LogRecord> {
    receiver
        .records()
        .into_iter()
        .filter(|record| record.event_name == USAGE_EVENT)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorized_hooks_export_lifecycle_and_new_usage_with_identity() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    append(&session.transcript, &assistant("msg_before", 1, 1));

    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    append(&session.transcript, &assistant("msg_after", 3, 4));
    session
        .hook(
            &collector,
            "PreToolUse",
            &json!({"tool_name": "Bash", "tool_use_id": "toolu_1", "tool_input": {"command": SENTINEL}}),
        )
        .await;

    let records = receiver.records();
    let lifecycle: Vec<_> = records
        .iter()
        .filter(|record| record.event_name == LIFECYCLE_EVENT)
        .collect();
    assert_eq!(lifecycle.len(), 2);
    assert_eq!(
        text(lifecycle[1], "claude_code.hook.event").as_deref(),
        Some("PreToolUse")
    );
    assert_eq!(
        text(lifecycle[1], "claude_code.tool.name").as_deref(),
        Some("Bash")
    );
    assert_eq!(
        text(lifecycle[1], "claude_code.tool.use_id").as_deref(),
        Some("toolu_1")
    );

    let usage = usage_records(&receiver);
    assert_eq!(
        usage.len(),
        1,
        "history before the baseline is never exported"
    );
    assert_eq!(
        text(&usage[0], "claude_code.message.id").as_deref(),
        Some("msg_after")
    );
    assert_eq!(
        number(&usage[0], "claude_code.usage.output_tokens"),
        Some(4)
    );
    for record in &records {
        assert_eq!(text(record, "session.id").as_deref(), Some(SESSION));
        assert_eq!(
            text(record, "sce.repository.id").as_deref(),
            Some(REPOSITORY)
        );
        assert!(text(record, "sce.observation.id").is_some());
    }
    for (head, _) in receiver.requests() {
        assert!(head.starts_with("post /v1/logs "));
        assert!(head.contains(&format!("authorization: bearer {BEARER}")));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthorized_hooks_export_nothing_and_forget_collection_state() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    session
        .hook(
            &session.collector(&receiver),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    assert!(session.state().is_some());
    let exported = receiver.requests().len();

    let denied = Collector {
        client: loopback_client(),
        state_root: session.state_root.clone(),
        logs_endpoint: receiver.endpoint,
        authorize: async |_: &Path| Err(TelemetryError::TelemetryDisabled),
    };
    append(&session.transcript, &assistant("msg_denied", 1, 1));
    session.hook(&denied, "Stop", &json!({})).await;

    assert_eq!(receiver.requests().len(), exported);
    assert!(session.state().is_none());

    session
        .hook(
            &session.collector(&receiver),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    assert!(
        usage_records(&receiver).is_empty(),
        "usage written while unauthorized is never exported"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_different_repository_or_identity_starts_a_new_baseline() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    session
        .hook(
            &session.collector(&receiver),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    append(&session.transcript, &assistant("msg_a", 1, 1));

    let other = Collector {
        client: loopback_client(),
        state_root: session.state_root.clone(),
        logs_endpoint: receiver.endpoint,
        authorize: async |_: &Path| Ok(authorization_for("repository-b")),
    };
    session.hook(&other, "Stop", &json!({})).await;

    assert!(usage_records(&receiver).is_empty());
    assert_eq!(
        session.state().unwrap().binding.repository,
        "repository-b".to_string()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sensitive_content_never_leaves_the_client_or_reaches_state() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({"prompt": SENTINEL}))
        .await;
    append(
        &session.transcript,
        &json!({"type": "user", "timestamp": now_rfc3339(), "cwd": format!("/home/{SENTINEL}"),
                "message": {"role": "user", "content": SENTINEL}})
        .to_string(),
    );
    append(&session.transcript, &assistant("msg_1", 1, 2));
    append(
        &session.transcript,
        &json!({"type": "assistant", "timestamp": now_rfc3339(),
                "message": {"id": format!("/etc/{SENTINEL}"), "model": format!("{SENTINEL} model"),
                            "usage": {"input_tokens": 1}}})
        .to_string(),
    );
    session
        .hook(
            &collector,
            "PostToolUseFailure",
            &json!({"tool_name": "Bash", "tool_use_id": "toolu_1",
                    "tool_input": {"command": SENTINEL}, "tool_response": SENTINEL,
                    "error": SENTINEL, "agent_type": format!("/tmp/{SENTINEL}")}),
        )
        .await;

    assert_eq!(usage_records(&receiver).len(), 2);
    for (head, body) in receiver.requests() {
        for needle in [
            SENTINEL.as_bytes(),
            b"/home",
            b"/etc",
            b"/tmp",
            session.project.to_str().unwrap().as_bytes(),
        ] {
            assert!(!body.windows(needle.len()).any(|window| window == needle));
        }
        assert!(!head.contains(&SENTINEL.to_lowercase()));
    }
    let state = fs::read_to_string(session.state_file()).unwrap();
    assert!(!state.contains(SENTINEL));
    assert!(!state.contains(BEARER));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&session.state_file()), 0o600);
        assert_eq!(mode(session.state_file().parent().unwrap()), 0o700);
    }
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/services/hooks/claude_telemetry/fixtures")
        .join(name)
}

fn read_all(path: &Path) -> super::transcript::Window {
    read_usage(
        &Source {
            path,
            session_id: SESSION,
            agent_id: None,
            offset: 0,
            not_before_unix_ms: i64::MIN,
        },
        usize::MAX,
    )
    .unwrap()
}

/// Copies a fixture, giving every complete record a timestamp, and keeps a
/// trailing partial record unchanged.
fn stamped(name: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    let raw = fs::read_to_string(fixture(name)).unwrap();
    let mut output = String::new();
    for line in raw.split_inclusive('\n') {
        match serde_json::from_str::<Value>(line.trim_end()) {
            Ok(mut value) if line.ends_with('\n') => {
                value["timestamp"] = json!("2026-11-29T00:00:00.000Z");
                output.push_str(&value.to_string());
                output.push('\n');
            }
            _ => output.push_str(line),
        }
    }
    fs::write(&path, output).unwrap();
    (dir, path)
}

#[test]
fn token_fields_keep_missing_values_absent_and_preserve_iterations() {
    assert!(
        read_all(&fixture("partial_usage.jsonl"))
            .observations
            .is_empty(),
        "records without a timestamp are never exported"
    );

    let (_dir, path) = stamped("partial_usage.jsonl");
    let partial = read_all(&path).observations;
    assert_eq!(partial.len(), 1);
    assert_eq!(
        partial[0].attribute("claude_code.usage.input_tokens"),
        Some(&AnyValue::Int(100))
    );
    assert_eq!(
        partial[0].attribute("claude_code.usage.cache_read_input_tokens"),
        None
    );
    assert_eq!(
        partial[0].attribute("claude_code.usage.cache_creation_input_tokens"),
        None
    );
    assert_eq!(partial[0].attribute("claude_code.message.id"), None);
    assert_eq!(
        partial[0].attribute("claude_code.request.id"),
        Some(&AnyValue::from("req_001".to_string()))
    );

    let (_dir, path) = stamped("fallback_iterations.jsonl");
    let fallback = read_all(&path).observations;
    assert_eq!(
        fallback.len(),
        2,
        "every streamed record is its own observation"
    );
    assert_eq!(
        fallback[1].attribute("claude_code.usage.cache_creation.ephemeral_5m_input_tokens"),
        Some(&AnyValue::Int(0))
    );
    assert_eq!(
        fallback[1].attribute("claude_code.usage.cache_creation.ephemeral_1h_input_tokens"),
        Some(&AnyValue::Int(100))
    );
    let Some(AnyValue::ListAny(iterations)) = fallback[1].attribute("claude_code.usage.iterations")
    else {
        panic!("iterations must be exported");
    };
    assert_eq!(iterations.len(), 2);

    let (_dir, path) = stamped("streamed_duplicates.jsonl");
    let streamed = read_all(&path).observations;
    let ids: std::collections::HashSet<_> = streamed
        .iter()
        .map(|observation| format!("{:?}", observation.attribute("sce.observation.id")))
        .collect();
    assert_eq!(streamed.len(), 6, "deduplication belongs to the backend");
    assert_eq!(
        ids.len(),
        6,
        "each source record has its own stable identity"
    );
}

#[test]
fn partial_and_malformed_records_are_handled_without_losing_later_records() {
    let (_dir, path) = stamped("torn_final_entry.jsonl");
    let torn = read_all(&path);
    let complete_bytes: u64 = fs::read_to_string(&path)
        .unwrap()
        .split_inclusive('\n')
        .filter(|line| line.ends_with('\n'))
        .map(|line| line.len() as u64)
        .sum();
    assert_eq!(torn.observations.len(), 1);
    assert_eq!(
        torn.next_offset, complete_bytes,
        "a trailing partial record is not consumed"
    );

    let (_dir, path) = stamped("torn_mid_file.jsonl");
    let models: Vec<_> = read_all(&path)
        .observations
        .iter()
        .map(|observation| observation.attribute("claude_code.model").cloned())
        .collect();
    assert_eq!(
        models,
        [
            Some(AnyValue::from("first-model".to_string())),
            Some(AnyValue::from("later-model".to_string()))
        ]
    );

    let (_dir, path) = stamped("type_mismatch.jsonl");
    let mismatch = read_all(&path).observations;
    assert_eq!(mismatch.len(), 1);
    assert_eq!(
        mismatch[0].attribute("claude_code.usage.input_tokens"),
        Some(&AnyValue::Int(7))
    );
}

#[derive(serde::Deserialize)]
struct FixtureEvent {
    main_lines: usize,
    agent_lines: BTreeMap<String, usize>,
    payload: Value,
}

/// Replays a recorded session: before each hook, the transcripts hold
/// exactly the records Claude had flushed when that hook ran.
async fn replay(scenario: &str) -> (Receiver, Value) {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    let root = fixture("real").join(scenario);
    let main: Vec<String> = fs::read_to_string(root.join("main.jsonl"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let agents: BTreeMap<String, Vec<String>> = fs::read_dir(root.join("agents"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| {
            let id = entry
                .path()
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .to_string();
            let lines = fs::read_to_string(entry.path())
                .unwrap()
                .lines()
                .map(str::to_string)
                .collect();
            (id, lines)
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

    for line in fs::read_to_string(root.join("events.jsonl"))
        .unwrap()
        .lines()
    {
        let event: FixtureEvent = serde_json::from_str(line).unwrap();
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
        let name = event.payload["hook_event_name"]
            .as_str()
            .unwrap()
            .to_string();
        session.hook(&collector, &name, &event.payload).await;
    }
    let expected = serde_json::from_slice(&fs::read(root.join("expected.json")).unwrap()).unwrap();
    (receiver, expected)
}

/// A reference reduction the backend could apply: the last streamed record
/// per message wins, and multi-iteration usage sums its iterations.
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
        let iterations = match attribute(record, "claude_code.usage.iterations") {
            Some(ProtoValue::ArrayValue(list)) if list.values.len() > 1 => Some(&list.values),
            _ => None,
        };
        let entry = totals.entry(model).or_default();
        for (name, field) in [
            ("input", "input_tokens"),
            ("output", "output_tokens"),
            ("cacheRead", "cache_read_input_tokens"),
            ("cacheCreation", "cache_creation_input_tokens"),
        ] {
            let value = iterations.map_or_else(
                || number(record, &format!("claude_code.usage.{field}")).unwrap_or(0),
                |iterations| iterations.iter().map(|item| map_number(item, field)).sum(),
            );
            *entry.entry(name).or_default() += value;
        }
    }
    totals
}

fn map_number(value: &ProtoAnyValue, key: &str) -> u64 {
    let Some(ProtoValue::KvlistValue(map)) = &value.value else {
        return 0;
    };
    map.values
        .iter()
        .find(|entry| entry.key == key)
        .and_then(|entry| entry.value.as_ref())
        .and_then(|value| match value.value {
            Some(ProtoValue::IntValue(number)) => u64::try_from(number).ok(),
            _ => None,
        })
        .unwrap_or(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_sessions_export_every_usage_record_including_late_flushes_and_subagents() {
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
        let usage = usage_records(&receiver);
        let ids: std::collections::HashSet<_> = usage
            .iter()
            .map(|record| text(record, "sce.observation.id").unwrap())
            .collect();
        assert_eq!(
            ids.len(),
            usage.len(),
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

        if scenario == "parallel_subagents" {
            let agents: std::collections::HashSet<_> = usage
                .iter()
                .filter_map(|record| text(record, "claude_code.agent.id"))
                .collect();
            assert_eq!(agents.len(), 2);
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_exports_keep_the_checkpoint_and_retransmit_with_stable_identities() {
    let failing = Receiver::start(Reply::Status500).await;
    let stalled = Receiver::start(Reply::Stall).await;
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    session
        .hook(
            &session.collector(&receiver),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    let baseline = session.state().unwrap();
    append(&session.transcript, &assistant("msg_1", 1, 1));

    session
        .hook(&session.collector(&failing), "Stop", &json!({}))
        .await;
    assert_eq!(usage_records(&failing).len(), 1);
    assert_eq!(session.state().unwrap(), baseline);

    let started = std::time::Instant::now();
    session
        .hook(&session.collector(&stalled), "Stop", &json!({}))
        .await;
    assert!(started.elapsed() < Duration::from_secs(6));
    assert_eq!(session.state().unwrap(), baseline);

    session
        .hook(&session.collector(&receiver), "Stop", &json!({}))
        .await;
    let delivered = usage_records(&receiver);
    assert_eq!(delivered.len(), 1);
    assert_eq!(
        text(&delivered[0], "sce.observation.id"),
        text(&usage_records(&failing)[0], "sce.observation.id")
    );
    assert!(session.state().unwrap().main_offset > baseline.main_offset);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_hooks_keep_state_valid_and_lose_no_records() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Arc::new(Session::new());
    session
        .hook(
            &session.collector(&receiver),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    for index in 0..8 {
        append(
            &session.transcript,
            &assistant(&format!("msg_{index}"), 1, 1),
        );
        append(
            &session.subagent_transcript("agent_a"),
            &assistant(&format!("sub_{index}"), 1, 1),
        );
    }

    let mut tasks = Vec::new();
    for index in 0..8 {
        let session = Arc::clone(&session);
        let endpoint = receiver.endpoint;
        tasks.push(tokio::spawn(async move {
            let collector = Collector {
                client: loopback_client(),
                state_root: session.state_root.clone(),
                logs_endpoint: endpoint,
                authorize: async |_: &Path| Ok(authorization_for(REPOSITORY)),
            };
            session
                .hook(
                    &collector,
                    "PreToolUse",
                    &json!({"tool_name": "Read", "tool_use_id": format!("toolu_{index}"), "agent_id": "agent_a"}),
                )
                .await;
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    session
        .hook(&session.collector(&receiver), "Stop", &json!({}))
        .await;

    let state = session.state().expect("state stays valid JSON");
    assert_eq!(
        state.main_offset,
        fs::metadata(&session.transcript).unwrap().len()
    );
    let ids: std::collections::HashSet<_> = usage_records(&receiver)
        .iter()
        .map(|record| text(record, "sce.observation.id").unwrap())
        .collect();
    assert_eq!(ids.len(), 16);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_lock_still_exports_the_lifecycle_observation() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    append(&session.transcript, &assistant("msg_1", 1, 1));
    let before = session.state().unwrap();

    let files = SessionFiles::new(&session.state_root, SESSION).unwrap();
    let held = files.lock(Duration::from_secs(1)).unwrap();
    session.hook(&collector, "Stop", &json!({})).await;
    drop(held);

    assert_eq!(receiver.records().len(), 2);
    assert!(usage_records(&receiver).is_empty());
    assert_eq!(session.state().unwrap(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_end_removes_state_and_unobserved_events_send_nothing() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "PermissionDenied", &json!({}))
        .await;
    assert!(receiver.requests().is_empty());

    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    session.hook(&collector, "SessionEnd", &json!({})).await;
    assert!(session.state().is_none());
    session.hook(&collector, "SessionEnd", &json!({})).await;
    assert!(session.state().is_none());
    assert!(!session.state_file().with_extension("lock").exists());
    assert_eq!(receiver.records().len(), 3);
}
