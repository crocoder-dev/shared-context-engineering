use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsPartialSuccess, ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::any_value::Value as ProtoValue;
use opentelemetry_proto::tonic::common::v1::AnyValue as ProtoAnyValue;
use opentelemetry_proto::tonic::logs::v1::LogRecord;
use prost::Message as _;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::services::error::CliError;
use crate::services::managed_telemetry::{select_mode, ManagedTelemetryMode};
use crate::services::observability::traits::{Logger, NoopLogger};
use crate::services::telemetry_credential_storage::{TelemetryCredential, TelemetryIdentity};

use super::checkpoint::{
    Binding, CollectionState, Cursor, SessionFiles, LOCK_TIMEOUT, MAX_SUBAGENTS,
};
use super::export::{encoded_size, request_budget, Scope, EXPORT_BUDGET, MAX_REQUEST_BYTES};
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
        binding: binding(repository, "workspace-1", "user-1"),
        bearer,
    }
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

fn flag(record: &LogRecord, key: &str) -> Option<bool> {
    match attribute(record, key) {
        Some(ProtoValue::BoolValue(value)) => Some(*value),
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

fn entry_number(value: &ProtoAnyValue, key: &str) -> u64 {
    match entry(value, key) {
        Some(ProtoValue::IntValue(number)) => u64::try_from(*number).unwrap_or(0),
        _ => 0,
    }
}

fn ids(records: &[LogRecord]) -> HashSet<String> {
    records
        .iter()
        .map(|record| text(record, "sce.observation.id").unwrap())
        .collect()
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

    fn files(&self) -> SessionFiles {
        SessionFiles::new(&self.state_root, SESSION).unwrap()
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

    fn denied(
        &self,
        receiver: &Receiver,
    ) -> Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError>> {
        Collector {
            client: loopback_client(),
            state_root: self.state_root.clone(),
            logs_endpoint: receiver.endpoint,
            authorize: async |_: &Path| Err(TelemetryError::TelemetryDisabled),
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
        "uuid": uuid::Uuid::new_v4().to_string(),
        "timestamp": now_rfc3339(),
        "requestId": format!("req_{message_id}"),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorized_hooks_export_lifecycle_and_drain_only_at_drain_events() {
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
    assert!(
        receiver.events(USAGE_EVENT).is_empty(),
        "tool hooks never read transcripts"
    );
    session.hook(&collector, "Stop", &json!({})).await;

    let lifecycle = receiver.events(LIFECYCLE_EVENT);
    assert_eq!(lifecycle.len(), 3);
    assert_eq!(
        text(&lifecycle[1], "claude_code.hook.event").as_deref(),
        Some("PreToolUse")
    );
    assert_eq!(
        text(&lifecycle[1], "claude_code.tool.name").as_deref(),
        Some("Bash")
    );
    assert_eq!(
        text(&lifecycle[1], "claude_code.tool.use_id").as_deref(),
        Some("toolu_1")
    );

    let usage = receiver.events(USAGE_EVENT);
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
    for record in receiver.records() {
        assert_eq!(text(&record, "session.id").as_deref(), Some(SESSION));
        assert_eq!(
            text(&record, "sce.repository.id").as_deref(),
            Some(REPOSITORY)
        );
        assert!(uuid::Uuid::try_parse(&text(&record, "sce.observation.id").unwrap()).is_ok());
    }
    for (head, _) in receiver.requests() {
        assert!(head.starts_with("post /v1/logs "));
        assert!(head.contains(&format!("authorization: bearer {BEARER}")));
        assert!(head.contains("content-type: application/x-protobuf"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unauthorized_hooks_export_nothing_and_invalidate_under_the_kept_lock() {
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
    let lock = session.state_file().with_extension("lock");
    #[cfg(unix)]
    let inode = || {
        use std::os::unix::fs::MetadataExt;
        fs::metadata(&lock).unwrap().ino()
    };
    #[cfg(unix)]
    let lock_inode = inode();
    let exported = receiver.requests().len();

    append(&session.transcript, &assistant("msg_denied", 1, 1));
    session
        .hook(&session.denied(&receiver), "Stop", &json!({}))
        .await;
    assert_eq!(receiver.requests().len(), exported);
    assert!(!session.state_file().exists());

    session
        .hook(
            &session.collector(&receiver),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    assert!(
        receiver.events(USAGE_EVENT).is_empty(),
        "usage written while unauthorized is never exported"
    );
    assert!(session.state().is_some());
    session
        .hook(&session.collector(&receiver), "SessionEnd", &json!({}))
        .await;
    assert!(session.state().is_none());
    assert!(lock.exists());
    #[cfg(unix)]
    assert_eq!(inode(), lock_inode, "the lock file is never unlinked");
}

fn spawn_denied(session: &Arc<Session>, receiver: &Receiver) -> tokio::task::JoinHandle<()> {
    let session = Arc::clone(session);
    let endpoint = receiver.endpoint;
    tokio::spawn(async move {
        let collector = Collector {
            client: loopback_client(),
            state_root: session.state_root.clone(),
            logs_endpoint: endpoint,
            authorize: async |_: &Path| Err(TelemetryError::TelemetryDisabled),
        };
        session.hook(&collector, "PreToolUse", &json!({})).await;
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_denial_racing_the_first_checkpoint_waits_for_it_and_invalidates_it() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Arc::new(Session::new());
    let files = session.files();
    let creating = files.lock(Duration::from_secs(1)).unwrap();
    let state = CollectionState {
        binding: binding(REPOSITORY, "workspace-1", "user-1"),
        generation: creating.generation,
        not_before_unix_ms: 0,
        main: Cursor::default(),
        subagents: BTreeMap::new(),
    };

    let started = Instant::now();
    spawn_denied(&session, &receiver).await.unwrap();
    assert!(
        started.elapsed() >= LOCK_TIMEOUT,
        "a denial never skips a checkpoint that is being created"
    );
    creating.save(&state).unwrap();
    assert!(
        session.state().is_none(),
        "a denial detected at a held lock prevents the checkpoint from being saved"
    );
    assert_eq!(creating.load(), None);
    drop(creating);

    let unseen = SessionFiles::new(&session.state_root, "sess-unseen").unwrap();
    unseen.invalidate().unwrap();
    assert!(!session
        .state_root
        .join("sce/claude-telemetry/sess-unseen.lock")
        .exists());
    assert!(receiver.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorization_is_serialized_with_denials_under_the_session_lock() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Arc::new(Session::new());
    session
        .hook(
            &session.collector(&receiver),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    let before = session.state().unwrap();
    append(&session.transcript, &assistant("msg_1", 1, 1));

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let authorized = {
        let session = Arc::clone(&session);
        let endpoint = receiver.endpoint;
        let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
        tokio::spawn(async move {
            let collector = Collector {
                client: loopback_client(),
                state_root: session.state_root.clone(),
                logs_endpoint: endpoint,
                authorize: async move |_: &Path| {
                    entered.notify_one();
                    release.notified().await;
                    Ok(authorization_for(REPOSITORY))
                },
            };
            session.hook(&collector, "Stop", &json!({})).await;
        })
    };
    entered.notified().await;
    spawn_denied(&session, &receiver).await.unwrap();
    assert!(
        !authorized.is_finished(),
        "the authorization is still in progress"
    );
    assert_eq!(
        session.state(),
        Some(before),
        "a denial cannot interleave with an authorization in progress"
    );
    release.notify_one();
    authorized.await.unwrap();
    spawn_denied(&session, &receiver).await.unwrap();
    assert!(session.state().is_none());

    append(&session.transcript, &assistant("msg_2", 1, 1));
    let collector = session.collector(&receiver);
    session.hook(&collector, "Stop", &json!({})).await;
    append(&session.transcript, &assistant("msg_3", 1, 1));
    session.hook(&collector, "Stop", &json!({})).await;
    let messages: Vec<_> = receiver
        .events(USAGE_EVENT)
        .iter()
        .filter_map(|record| text(record, "claude_code.message.id"))
        .collect();
    assert_eq!(
        messages,
        ["msg_3"],
        "a denial detected while an authorization is in progress invalidates its checkpoint"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_denial_during_an_in_flight_lifecycle_export_invalidates_the_checkpoint() {
    let stalled = Receiver::start(Reply::Stall).await;
    let session = Arc::new(Session::new());
    session
        .hook(
            &session.collector(&Receiver::start(Reply::Ok).await),
            "UserPromptSubmit",
            &json!({}),
        )
        .await;
    let generation = session.state().unwrap().generation;

    let exporting = {
        let session = Arc::clone(&session);
        let endpoint = stalled.endpoint;
        tokio::spawn(async move {
            let collector = Collector {
                client: loopback_client(),
                state_root: session.state_root.clone(),
                logs_endpoint: endpoint,
                authorize: async |_: &Path| Ok(authorization_for(REPOSITORY)),
            };
            session.hook(&collector, "PreToolUse", &json!({})).await;
        })
    };
    while stalled.requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let started = Instant::now();
    spawn_denied(&session, &stalled).await.unwrap();
    assert!(
        started.elapsed() < LOCK_TIMEOUT,
        "a lifecycle export never holds the session lock"
    );
    assert!(
        !exporting.is_finished(),
        "the lifecycle export is still in flight"
    );
    assert!(session.state().is_none());
    assert!(session.files().generation().unwrap() > generation);
    exporting.await.unwrap();
    assert_eq!(
        stalled.requests().len(),
        1,
        "a request already in flight is not cancelled"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_contended_denial_during_checkpoint_creation_invalidates_the_new_checkpoint() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Arc::new(Session::new());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let creating = {
        let session = Arc::clone(&session);
        let endpoint = receiver.endpoint;
        let (entered, release) = (Arc::clone(&entered), Arc::clone(&release));
        tokio::spawn(async move {
            let collector = Collector {
                client: loopback_client(),
                state_root: session.state_root.clone(),
                logs_endpoint: endpoint,
                authorize: async move |_: &Path| {
                    entered.notify_one();
                    release.notified().await;
                    Ok(authorization_for(REPOSITORY))
                },
            };
            session
                .hook(&collector, "SessionStart", &json!({"source": "startup"}))
                .await;
        })
    };
    entered.notified().await;
    release.notify_one();
    entered.notified().await;
    spawn_denied(&session, &receiver).await.unwrap();
    release.notify_one();
    creating.await.unwrap();
    append(&session.transcript, &assistant("msg_denied", 1, 1));
    assert!(
        session.state().is_none(),
        "a checkpoint created across a detected denial is never kept"
    );

    let collector = session.collector(&receiver);
    session.hook(&collector, "Stop", &json!({})).await;
    append(&session.transcript, &assistant("msg_restored", 1, 1));
    session.hook(&collector, "Stop", &json!({})).await;
    assert_eq!(message_ids(&receiver), ["msg_restored"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_contended_denial_during_export_invalidates_the_checkpoint_after_it() {
    let stalled = Receiver::start(Reply::Stall).await;
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Arc::new(Session::new());
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    append(&session.transcript, &assistant("msg_authorized", 1, 1));

    let exporting = {
        let session = Arc::clone(&session);
        let endpoint = stalled.endpoint;
        tokio::spawn(async move {
            let collector = Collector {
                client: loopback_client(),
                state_root: session.state_root.clone(),
                logs_endpoint: endpoint,
                authorize: async |_: &Path| Ok(authorization_for(REPOSITORY)),
            };
            session.hook(&collector, "Stop", &json!({})).await;
        })
    };
    while stalled.requests().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    spawn_denied(&session, &stalled).await.unwrap();
    assert!(!exporting.is_finished(), "the export is still in flight");
    append(&session.transcript, &assistant("msg_denied", 1, 1));
    exporting.await.unwrap();
    assert!(
        session.state().is_none(),
        "an export in flight never restores a checkpoint invalidated by a denial"
    );

    session.hook(&collector, "Stop", &json!({})).await;
    append(&session.transcript, &assistant("msg_restored", 1, 1));
    session.hook(&collector, "Stop", &json!({})).await;
    assert_eq!(message_ids(&receiver), ["msg_restored"]);
}

#[cfg(unix)]
fn fifo(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

struct InvalidatingLogger {
    files: SessionFiles,
    invalidations: Mutex<usize>,
}

impl Logger for InvalidatingLogger {
    fn info(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn debug(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn warn(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {
        self.files.invalidate().unwrap();
        *self.invalidations.lock().unwrap() += 1;
    }
    fn error(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
    fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalidation_after_checkpoint_load_and_before_export_skips_the_export() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Arc::new(Session::new());
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    for agent_id in ["agent-a", "agent-b"] {
        append(
            &session.subagent_transcript(agent_id),
            &assistant(&format!("msg_{agent_id}"), 1, 1),
        );
    }
    session.hook(&collector, "Stop", &json!({})).await;
    let checkpoint = session.state().unwrap();
    assert_eq!(checkpoint.subagents.len(), 2);
    let dir = session.subagent_transcript("any").with_file_name("");
    for index in 0..=MAX_DISCOVERY_ENTRIES {
        fs::write(dir.join(format!("agent-{index}.meta.json")), "{}").unwrap();
    }
    append(&session.transcript, &assistant("msg_invalidated", 1, 1));
    for agent_id in ["agent-a", "agent-b"] {
        append(
            &session.subagent_transcript(agent_id),
            &assistant(&format!("msg_{agent_id}_invalidated"), 1, 1),
        );
    }
    let exported_before = receiver.requests().len();

    let logger = InvalidatingLogger {
        files: session.files(),
        invalidations: Mutex::new(0),
    };
    observe_hook(
        &collector,
        &session.payload("Stop", &json!({})),
        session.project.to_str(),
        Some(&logger),
    )
    .await;
    assert_eq!(*logger.invalidations.lock().unwrap(), 1);
    for agent_id in ["agent-a", "agent-b"] {
        fs::remove_file(session.subagent_transcript(agent_id)).unwrap();
    }
    assert_eq!(
        receiver.requests().len(),
        exported_before,
        "nothing collected after an authorized checkpoint load is exported once it is invalidated"
    );
    assert!(
        session.state().is_none(),
        "the invalidated checkpoint is removed under the held lock"
    );
    let files = session.files();
    let lock = files.lock(LOCK_TIMEOUT).unwrap();
    assert_eq!(lock.load(), None);
    lock.save(&checkpoint).unwrap();
    assert!(
        session.state().is_none(),
        "the invalidated checkpoint can never be restored"
    );
    drop(lock);

    session.hook(&collector, "Stop", &json!({})).await;
    let baseline = session.state().unwrap();
    assert!(baseline.subagents.is_empty());
    assert_ne!(baseline.generation, checkpoint.generation);
    append(&session.transcript, &assistant("msg_after", 1, 1));
    session.hook(&collector, "Stop", &json!({})).await;
    assert_eq!(
        message_ids(&receiver),
        ["msg_agent-a", "msg_agent-b", "msg_after"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lifecycle_hook_with_a_different_binding_invalidates_the_checkpoint() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    append(&session.transcript, &assistant("msg_a", 1, 1));

    let other = Collector {
        client: loopback_client(),
        state_root: session.state_root.clone(),
        logs_endpoint: receiver.endpoint,
        authorize: async |_: &Path| Ok(authorization_for("repository-b")),
    };
    session
        .hook(&other, "PreToolUse", &json!({"tool_name": "Read"}))
        .await;
    assert!(session.state().is_none());

    session.hook(&collector, "Stop", &json!({})).await;
    assert!(
        receiver.events(USAGE_EVENT).is_empty(),
        "records before the rebinding are never exported"
    );
    assert_eq!(receiver.events(LIFECYCLE_EVENT).len(), 3);
    assert!(session.state().is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_end_waits_for_the_lock_before_removing_state() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;

    let files = session.files();
    let held = files.lock(Duration::from_secs(1)).unwrap();
    session.hook(&collector, "SessionEnd", &json!({})).await;
    assert!(
        session.state().is_some(),
        "state is never removed while another hook holds the lock"
    );
    drop(held);
    session.hook(&collector, "SessionEnd", &json!({})).await;
    assert!(session.state().is_none());
    assert!(session.state_file().with_extension("lock").exists());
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

    assert!(receiver.events(USAGE_EVENT).is_empty());
    assert_eq!(session.state().unwrap().binding.repository, "repository-b");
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

fn read_with(path: &Path, binding: &Binding, cursor: Cursor) -> (Vec<LogRecord>, Cursor) {
    let (records, cursor) = read_records(path, binding, cursor);
    let usage = records
        .into_iter()
        .filter(|record| record.event_name == USAGE_EVENT)
        .collect();
    (usage, cursor)
}

fn read_all(path: &Path) -> (Vec<LogRecord>, Cursor) {
    read_with(
        path,
        &binding(REPOSITORY, "workspace-1", "user-1"),
        Cursor::default(),
    )
}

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
        read_all(&fixture("partial_usage.jsonl")).0.is_empty(),
        "records without a timestamp are never exported"
    );

    let (_dir, path) = stamped("partial_usage.jsonl");
    let partial = read_all(&path).0;
    assert_eq!(partial.len(), 1);
    assert_eq!(
        number(&partial[0], "claude_code.usage.input_tokens"),
        Some(100)
    );
    assert_eq!(
        number(&partial[0], "claude_code.usage.cache_read_input_tokens"),
        None
    );
    assert_eq!(
        number(&partial[0], "claude_code.usage.cache_creation_input_tokens"),
        None
    );
    assert_eq!(text(&partial[0], "claude_code.message.id"), None);
    assert_eq!(
        text(&partial[0], "claude_code.request.id").as_deref(),
        Some("req_001")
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

    let big = u64::from(u32::MAX) * 1000 + 7;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big.jsonl");
    append(
        &path,
        &json!({"type": "assistant", "timestamp": now_rfc3339(),
                "message": {"usage": {"input_tokens": big}}})
        .to_string(),
    );
    assert_eq!(
        number(&read_all(&path).0[0], "claude_code.usage.input_tokens"),
        Some(big),
        "integer token values keep their precision"
    );
}

#[test]
fn observation_identity_is_stable_and_never_collides_across_records_or_boundaries() {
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

    let other_scopes = [
        binding("repository-b", "workspace-1", "user-1"),
        binding(REPOSITORY, "workspace-2", "user-1"),
        binding(REPOSITORY, "workspace-1", "user-2"),
    ];
    for other in &other_scopes {
        assert!(ids(&read_with(&path, other, Cursor::default()).0).is_disjoint(&ids(&streamed)));
    }

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replaced.jsonl");
    let uuid = uuid::Uuid::new_v4().to_string();
    let record = |tokens: u64| {
        json!({"type": "assistant", "uuid": uuid, "timestamp": "2026-11-29T00:00:00.000Z",
               "message": {"id": "msg_1", "usage": {"input_tokens": tokens}}})
        .to_string()
    };
    fs::write(&path, format!("{}\n", record(1))).unwrap();
    let first = read_all(&path).0;
    fs::write(&path, format!("{}\n", record(2))).unwrap();
    let revised = read_all(&path).0;
    assert_ne!(
        ids(&first),
        ids(&revised),
        "a different record at the same offset or a revised record has its own identity"
    );
    fs::write(
        &path,
        format!("{}\n{}\n", assistant("msg_0", 1, 1), record(1)),
    )
    .unwrap();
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
    append(&path, &assistant("msg_a", 1, 1));
    append(&path, &assistant("msg_b", 1, 1));
    let scope_binding = binding(REPOSITORY, "workspace-1", "user-1");
    let (_, cursor) = read_all(&path);

    fs::write(&path, "").unwrap();
    append(&path, &assistant("msg_longer_replacement_record_c", 1, 1));
    append(&path, &assistant("msg_longer_replacement_record_d", 1, 1));
    let (records, next) = read_with(&path, &scope_binding, cursor);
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
    append(&path, &assistant("msg_e", 1, 1));
    let (records, _) = read_with(&path, &scope_binding, next);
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
    append(&session.transcript, &assistant("msg_old", 1, 1));
    let complete = fs::metadata(&session.transcript).unwrap().len();
    let mut late = serde_json::from_str::<Value>(&assistant("msg_partial", 2, 2)).unwrap();
    late["timestamp"] = json!((chrono::Utc::now() + chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    let late = late.to_string();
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
    append(&session.transcript, &assistant("msg_next", 3, 3));
    session.hook(&collector, "Stop", &json!({})).await;
    let messages: Vec<_> = receiver
        .events(USAGE_EVENT)
        .iter()
        .filter_map(|record| text(record, "claude_code.message.id"))
        .collect();
    assert_eq!(messages, ["msg_partial", "msg_next"]);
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
                    .map(|item| entry_number(item, field))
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_or_partially_accepted_exports_keep_the_checkpoint_with_stable_identities() {
    let failing = Receiver::start(Reply::Status500).await;
    let partial = Receiver::start(Reply::PartialReject).await;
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
    assert_eq!(failing.events(USAGE_EVENT).len(), 1);
    assert_eq!(session.state().unwrap(), baseline);

    session
        .hook(&session.collector(&partial), "Stop", &json!({}))
        .await;
    assert_eq!(partial.events(USAGE_EVENT).len(), 1);
    assert_eq!(
        session.state().unwrap(),
        baseline,
        "partial acceptance is not acceptance"
    );

    let started = Instant::now();
    session
        .hook(&session.collector(&stalled), "Stop", &json!({}))
        .await;
    assert!(started.elapsed() < LOCK_TIMEOUT + EXPORT_BUDGET + Duration::from_millis(500));
    assert_eq!(session.state().unwrap(), baseline);

    session
        .hook(&session.collector(&receiver), "Stop", &json!({}))
        .await;
    let delivered = receiver.events(USAGE_EVENT);
    assert_eq!(delivered.len(), 1);
    assert_eq!(ids(&delivered), ids(&failing.events(USAGE_EVENT)));
    assert_eq!(ids(&delivered), ids(&partial.events(USAGE_EVENT)));
    assert!(session.state().unwrap().main.offset > baseline.main.offset);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn requests_stay_within_the_size_and_record_limits_without_skipping_records() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    append(
        &session.transcript,
        &with_iterations("msg_oversized", 9_500),
    );
    for index in 0..10 {
        append(
            &session.transcript,
            &with_iterations(&format!("msg_{index}"), 1_500),
        );
    }
    for index in 0..MAX_RECORDS_PER_EXPORT {
        append(
            &session.transcript,
            &assistant(&format!("small_{index}"), 1, 1),
        );
    }

    for _ in 0..6 {
        session.hook(&collector, "Stop", &json!({})).await;
    }
    for (_, body) in receiver.requests() {
        assert!(body.len() <= MAX_REQUEST_BYTES, "{} bytes", body.len());
        let request = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
        assert!(request.resource_logs[0].scope_logs[0].log_records.len() <= MAX_RECORDS_PER_EXPORT);
    }
    let usage = receiver.events(USAGE_EVENT);
    let messages: Vec<_> = usage
        .iter()
        .filter_map(|record| text(record, "claude_code.message.id"))
        .collect();
    assert!(
        !messages.contains(&"msg_oversized".to_string()),
        "a record that can never fit a request is skipped"
    );
    assert_eq!(
        usage.len(),
        10 + MAX_RECORDS_PER_EXPORT,
        "no valid record is lost"
    );
    assert_eq!(ids(&usage).len(), usage.len());
    assert!(
        receiver.requests().len() > 3,
        "large windows span several hooks"
    );
    assert_eq!(
        session.state().unwrap().main.offset,
        fs::metadata(&session.transcript).unwrap().len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_record_that_cannot_fit_beside_the_lifecycle_never_blocks_later_records() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;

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
    append(&session.transcript, &assistant("msg_after", 1, 1));
    session.hook(&collector, "Stop", &json!({})).await;

    let messages: Vec<_> = receiver
        .events(USAGE_EVENT)
        .iter()
        .filter_map(|record| text(record, "claude_code.message.id"))
        .collect();
    assert_eq!(messages, ["msg_after"]);
    assert_eq!(
        session.state().unwrap().main.offset,
        fs::metadata(&session.transcript).unwrap().len()
    );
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
            let event = if index % 2 == 0 { "PreToolUse" } else { "SubagentStop" };
            session
                .hook(
                    &collector,
                    event,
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
        state.main.offset,
        fs::metadata(&session.transcript).unwrap().len()
    );
    assert_eq!(ids(&receiver.events(USAGE_EVENT)).len(), 16);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_lock_keeps_lifecycle_observations_and_leaves_transcript_records_pending() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    append(&session.transcript, &assistant("msg_1", 1, 1));
    let before = fs::read(session.state_file()).unwrap();

    let files = session.files();
    let held = files.lock(Duration::from_secs(1)).unwrap();
    session.hook(&collector, "PreToolUse", &json!({})).await;
    session.hook(&collector, "Stop", &json!({})).await;
    drop(held);

    assert_eq!(receiver.events(LIFECYCLE_EVENT).len(), 3);
    assert!(receiver.events(USAGE_EVENT).is_empty());
    assert_eq!(fs::read(session.state_file()).unwrap(), before);
    session.hook(&collector, "Stop", &json!({})).await;
    assert_eq!(message_ids(&receiver), ["msg_1"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_end_removes_state_and_unobserved_events_send_nothing() {
    let receiver = Receiver::start(Reply::Ok).await;
    let session = Session::new();
    let collector = session.collector(&receiver);
    session.hook(&collector, "WorktreeRemove", &json!({})).await;
    assert!(receiver.requests().is_empty());

    session
        .hook(&collector, "UserPromptSubmit", &json!({}))
        .await;
    session.hook(&collector, "SessionEnd", &json!({})).await;
    assert!(session.state().is_none());
    session.hook(&collector, "SessionEnd", &json!({})).await;
    assert!(session.state().is_none());
    assert_eq!(receiver.records().len(), 3);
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

mod session_lifecycle {
    use super::*;

    fn future_assistant(message_id: &str) -> String {
        let mut record = serde_json::from_str::<Value>(&assistant(message_id, 1, 1)).unwrap();
        record["timestamp"] = json!((chrono::Utc::now() + chrono::Duration::hours(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        record.to_string()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fresh_session_with_a_missing_transcript_exports_only_later_records() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(
                &collector,
                "SessionStart",
                &json!({"source": "startup", "model": "claude-opus-4-6[1m]"}),
            )
            .await;
        assert!(!session.transcript.exists());
        assert_eq!(session.state().unwrap().main, Cursor::default());
        assert!(receiver.events(USAGE_EVENT).is_empty());

        append(&session.transcript, &assistant("msg_1", 1, 1));
        session.hook(&collector, "Stop", &json!({})).await;

        assert_eq!(message_ids(&receiver), ["msg_1"]);
        let start = lifecycle_for(&receiver, "SessionStart");
        assert_eq!(start.len(), 1);
        assert_eq!(
            text(&start[0], "claude_code.session.source").as_deref(),
            Some("startup")
        );
        assert_eq!(
            text(&start[0], "claude_code.model").as_deref(),
            Some("claude-opus-4-6[1m]")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resumed_and_forked_transcripts_start_after_their_existing_records() {
        for source in ["resume", "fork"] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::new();
            let collector = session.collector(&receiver);
            append(&session.transcript, &future_assistant("msg_prior"));
            let prior = fs::metadata(&session.transcript).unwrap().len();

            session
                .hook(&collector, "SessionStart", &json!({"source": source}))
                .await;
            assert_eq!(session.state().unwrap().main.offset, prior, "{source}");
            assert!(receiver.events(USAGE_EVENT).is_empty(), "{source}");

            append(&session.transcript, &assistant("msg_after", 1, 1));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(message_ids(&receiver), ["msg_after"], "{source}");
            assert_eq!(
                text(
                    &lifecycle_for(&receiver, "SessionStart")[0],
                    "claude_code.session.source"
                )
                .as_deref(),
                Some(source)
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_repeated_session_start_keeps_the_checkpoint_and_its_pending_records() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        let checkpoint = fs::read(session.state_file()).unwrap();
        append(&session.transcript, &assistant("msg_pending", 1, 1));

        for source in ["resume", "clear", "compact"] {
            session
                .hook(&collector, "SessionStart", &json!({"source": source}))
                .await;
            assert_eq!(fs::read(session.state_file()).unwrap(), checkpoint);
        }
        assert!(receiver.events(USAGE_EVENT).is_empty());

        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_pending"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unauthorized_session_start_creates_no_files() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        session
            .hook(
                &session.denied(&receiver),
                "SessionStart",
                &json!({"source": "startup"}),
            )
            .await;
        assert!(!session.state_root.exists());
        assert!(receiver.requests().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_end_without_a_prompt_drains_from_the_baseline_and_removes_state() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        append(&session.transcript, &future_assistant("msg_prior"));
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        append(&session.transcript, &assistant("msg_1", 1, 1));

        session
            .hook(&collector, "SessionEnd", &json!({"reason": "logout"}))
            .await;

        assert_eq!(message_ids(&receiver), ["msg_1"]);
        assert!(!session.state_file().exists());
        assert_eq!(
            text(
                &lifecycle_for(&receiver, "SessionEnd")[0],
                "claude_code.session.end_reason"
            )
            .as_deref(),
            Some("logout")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_end_without_a_transcript_path_removes_state() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        assert!(session.state_file().exists());

        session
            .hook(
                &collector,
                "SessionEnd",
                &json!({"transcript_path": null, "reason": "clear"}),
            )
            .await;

        assert!(!session.state_file().exists());
        let end = lifecycle_for(&receiver, "SessionEnd");
        assert_eq!(end.len(), 1);
        assert_eq!(
            text(&end[0], "claude_code.session.end_reason").as_deref(),
            Some("clear")
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn event_fields_are_exported_only_on_their_own_event_and_when_valid() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(
                &collector,
                "SessionStart",
                &json!({"source": "start up", "model": "claude opus"}),
            )
            .await;
        session
            .hook(
                &collector,
                "PostToolUseFailure",
                &json!({"tool_name": "Bash", "error": "rate_limit"}),
            )
            .await;
        session
            .hook(
                &collector,
                "Stop",
                &json!({"source": "startup", "reason": "logout", "model": "claude-test-1"}),
            )
            .await;
        session
            .hook(&collector, "StopFailure", &json!({"error": "rate_limit"}))
            .await;
        session
            .hook(
                &collector,
                "StopFailure",
                &json!({"error": "rate limit: 429 Too Many Requests"}),
            )
            .await;

        let keys = [
            "claude_code.session.source",
            "claude_code.model",
            "claude_code.session.end_reason",
            "claude_code.error.type",
        ];
        for event in ["SessionStart", "PostToolUseFailure", "Stop"] {
            for key in keys {
                assert_eq!(text(&lifecycle_for(&receiver, event)[0], key), None);
            }
        }
        let failures = lifecycle_for(&receiver, "StopFailure");
        assert_eq!(
            text(&failures[0], "claude_code.error.type").as_deref(),
            Some("rate_limit")
        );
        assert_eq!(text(&failures[1], "claude_code.error.type"), None);
    }
}

mod claude_version {
    use super::*;

    fn versioned(version: &Value) -> String {
        let mut record = serde_json::from_str::<Value>(&assistant("msg_v", 1, 1)).unwrap();
        if !version.is_null() {
            record["version"] = version.clone();
        }
        record.to_string()
    }

    #[test]
    fn transcript_observations_carry_only_a_valid_record_version() {
        let longest = format!("1{}", "a".repeat(63));
        let too_long = format!("1{}", "a".repeat(64));
        let cases = [
            (json!("2.1.309"), Some("2.1.309")),
            (json!("2+build.1-rc.2"), Some("2+build.1-rc.2")),
            (json!(longest), Some(longest.as_str())),
            (json!(too_long), None),
            (json!(""), None),
            (json!("v2.1.309"), None),
            (json!(".2"), None),
            (json!("2.1 beta"), None),
            (json!("2.1/3"), None),
            (json!("2_1"), None),
            (json!(2), None),
            (Value::Null, None),
        ];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("versions.jsonl");
        for (version, _) in &cases {
            append(&path, &versioned(version));
        }

        let (usage, _) = read_all(&path);
        assert_eq!(usage.len(), cases.len());
        for ((version, expected), record) in cases.iter().zip(&usage) {
            assert_eq!(
                text(record, "claude_code.version").as_deref(),
                *expected,
                "{version}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lifecycle_records_never_carry_a_version() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(
                &collector,
                "SessionStart",
                &json!({"source": "startup", "version": "2.1.309"}),
            )
            .await;
        append(&session.transcript, &versioned(&json!("2.1.309")));
        session
            .hook(&collector, "Stop", &json!({"version": "2.1.309"}))
            .await;

        for record in receiver.events(LIFECYCLE_EVENT) {
            assert_eq!(text(&record, "claude_code.version"), None);
        }
        assert_eq!(
            text(&receiver.events(USAGE_EVENT)[0], "claude_code.version").as_deref(),
            Some("2.1.309")
        );
    }
}

mod privacy {
    use opentelemetry_proto::tonic::common::v1::KeyValue;

    use super::super::export;
    use super::*;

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
    const TOOL_INPUT_FIELDS: [&str; 2] = ["input", "tool_input"];
    const ALLOWED_TOOL_INPUT_FIELDS: [&str; 1] = ["skill"];

    fn prohibited(key: &str) -> bool {
        let leaf = key.rsplit('.').next().unwrap_or(key);
        PROHIBITED_FIELDS.contains(&leaf) || PROHIBITED_PRICING_FIELDS.contains(&leaf)
    }

    fn walk_attributes<'a>(attributes: &'a [KeyValue], visit: &mut impl FnMut(&'a KeyValue)) {
        for attribute in attributes {
            visit(attribute);
            let nested = attribute
                .value
                .as_ref()
                .and_then(|value| value.value.as_ref());
            let values = match nested {
                Some(ProtoValue::KvlistValue(map)) => vec![map.values.as_slice()],
                Some(ProtoValue::ArrayValue(list)) => list
                    .values
                    .iter()
                    .filter_map(|value| match &value.value {
                        Some(ProtoValue::KvlistValue(map)) => Some(map.values.as_slice()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            for values in values {
                walk_attributes(values, visit);
            }
        }
    }

    fn prohibited_keys(attributes: &[KeyValue]) -> Vec<String> {
        let mut keys = Vec::new();
        walk_attributes(attributes, &mut |attribute| {
            if prohibited(&attribute.key) {
                keys.push(attribute.key.clone());
            }
        });
        keys
    }

    fn string_values(attributes: &[KeyValue]) -> Vec<String> {
        let mut values = Vec::new();
        walk_attributes(attributes, &mut |attribute| {
            if let Some(ProtoValue::StringValue(value)) = attribute
                .value
                .as_ref()
                .and_then(|value| value.value.as_ref())
            {
                values.push(value.clone());
            }
        });
        values
    }

    pub(super) fn assert_private_requests(receiver: &Receiver, forbidden_values: &[&str]) {
        for (head, body) in receiver.requests() {
            for needle in forbidden_values {
                assert!(
                    !head.contains(&needle.to_lowercase()),
                    "{needle} in headers"
                );
            }
            let request = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
            for resource in request.resource_logs {
                let resource_attributes = resource.resource.unwrap_or_default().attributes;
                let records = resource
                    .scope_logs
                    .into_iter()
                    .flat_map(|scope| scope.log_records);
                for attributes in std::iter::once(resource_attributes)
                    .chain(records.map(|record| record.attributes))
                {
                    assert_eq!(prohibited_keys(&attributes), Vec::<String>::new());
                    for value in string_values(&attributes) {
                        for needle in forbidden_values {
                            assert!(!value.contains(needle), "{needle} in {value}");
                        }
                    }
                }
            }
        }
    }

    pub(super) fn assert_private_checkpoint(session: &Session, forbidden_values: &[&str]) {
        let Ok(raw) = fs::read_to_string(session.state_file()) else {
            return;
        };
        let state: Value = serde_json::from_str(&raw).unwrap();
        let keys = |value: &Value| {
            let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(
            keys(&state),
            [
                "binding",
                "generation",
                "main",
                "not_before_unix_ms",
                "subagents"
            ]
        );
        assert_eq!(keys(&state["binding"]), ["repository", "user", "workspace"]);
        let cursors =
            std::iter::once(&state["main"]).chain(state["subagents"].as_object().unwrap().values());
        for cursor in cursors {
            assert_eq!(keys(cursor), ["offset", "tail"]);
            assert!(cursor["offset"].is_u64() && cursor["tail"].is_u64());
        }
        for agent_id in state["subagents"].as_object().unwrap().keys() {
            assert!(export::token_field(agent_id).is_some());
        }
        for needle in forbidden_values.iter().chain([&BEARER, &"transcripts"]) {
            assert!(!raw.contains(needle), "{needle} in the checkpoint");
        }
    }

    fn assert_private_fixture_value(location: &str, value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    let location = format!("{location}.{key}");
                    assert!(
                        !PROHIBITED_PRICING_FIELDS.contains(&key.as_str()),
                        "{location}"
                    );
                    if let (true, Value::Object(input)) =
                        (TOOL_INPUT_FIELDS.contains(&key.as_str()), value)
                    {
                        assert!(
                            input
                                .keys()
                                .all(|key| ALLOWED_TOOL_INPUT_FIELDS.contains(&key.as_str())),
                            "{location}"
                        );
                    } else if PROHIBITED_FIELDS.contains(&key.as_str()) {
                        if let Value::String(text) = value {
                            assert!(
                                SCRUB_PLACEHOLDERS.contains(&text.as_str()),
                                "{location} holds {text:?}"
                            );
                        }
                    }
                    assert_private_fixture_value(&location, value);
                }
            }
            Value::Array(values) => {
                for (index, value) in values.iter().enumerate() {
                    assert_private_fixture_value(&format!("{location}[{index}]"), value);
                }
            }
            _ => {}
        }
    }

    fn fixture_files(dir: &Path, files: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                fixture_files(&path, files);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl" || extension == "json")
            {
                files.push(path);
            }
        }
    }

    #[test]
    fn the_privacy_check_flags_prohibited_fields_at_any_depth_and_accepts_identifiers() {
        let attributes = vec![
            export::text("claude_code.prompt.id", "prompt-1".to_string()),
            export::text("claude_code.message.content", SENTINEL.to_string()),
            export::list(
                "claude_code.tool_uses",
                vec![vec![export::text("command", SENTINEL.to_string())]],
            ),
            export::text("claude_code.session.end_reason", "clear".to_string()),
        ];
        assert_eq!(
            prohibited_keys(&attributes),
            ["claude_code.message.content", "command"]
        );
        assert_eq!(
            string_values(&attributes)
                .iter()
                .filter(|value| value.as_str() == SENTINEL)
                .count(),
            2
        );
    }

    #[test]
    fn every_fixture_omits_prohibited_fields_or_holds_the_scrub_placeholder() {
        let mut files = Vec::new();
        fixture_files(&fixture(""), &mut files);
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
                        assert_private_fixture_value(&location, &value);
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
                    "promptId": format!("{SENTINEL}-prompt"),
                    "message": {"role": "user", "content": [
                        {"type": "tool_result", "tool_use_id": "toolu_1", "content": SENTINEL, "is_error": true}]}})
            .to_string(),
        );
        append(
            &session.transcript,
            &json!({"type": "assistant", "timestamp": now_rfc3339(), "requestId": "req.1",
                    "message": {"id": "msg_1", "model": "claude-opus-4-6[1m]", "stop_reason": "tool_use",
                                "content": [{"type": "tool_use", "id": "toolu_2", "name": "Bash",
                                             "input": {"command": SENTINEL, "skill": SENTINEL}}],
                                "usage": {"input_tokens": 1}}})
            .to_string(),
        );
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
        session.hook(&collector, "Stop", &json!({})).await;

        let usage = receiver.events(USAGE_EVENT);
        assert_eq!(usage.len(), 2);
        assert_eq!(
            text(&usage[0], "claude_code.model").as_deref(),
            Some("claude-opus-4-6[1m]")
        );
        assert_eq!(text(&usage[0], "claude_code.request.id"), None);
        assert_eq!(text(&usage[1], "claude_code.model"), None);
        assert_eq!(text(&usage[1], "claude_code.message.id"), None);
        let user = receiver.events(USER_EVENT);
        assert_eq!(user.len(), 1);
        assert_eq!(text(&user[0], "claude_code.prompt.id"), None);
        let project = session.project.to_str().unwrap();
        let forbidden = [SENTINEL, "/home", "/etc", "/tmp", project];
        assert_private_requests(&receiver, &forbidden);
        assert_private_checkpoint(&session, &forbidden);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&session.state_file()), 0o600);
            assert_eq!(mode(session.state_file().parent().unwrap()), 0o700);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn prompt_ids_and_other_legitimate_metadata_pass_the_privacy_check() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(
                &collector,
                "SessionStart",
                &json!({"source": "startup", "model": "claude-opus-5-5"}),
            )
            .await;
        let prompt_id = uuid::Uuid::new_v4().to_string();
        append(
            &session.transcript,
            &json!({"type": "user", "uuid": uuid::Uuid::new_v4().to_string(),
                    "timestamp": now_rfc3339(), "promptId": prompt_id,
                    "permissionDecision": {"decision": "deny", "source": "user",
                                           "reasonType": "user"},
                    "message": {"role": "user", "content": "scrubbed"}})
            .to_string(),
        );
        session
            .hook(
                &collector,
                "UserPromptSubmit",
                &json!({"prompt_id": "prompt-1", "permission_mode": "default"}),
            )
            .await;
        session
            .hook(&collector, "SessionEnd", &json!({"reason": "clear"}))
            .await;

        assert_eq!(
            text(&receiver.events(USER_EVENT)[0], "claude_code.prompt.id"),
            Some(prompt_id)
        );
        assert_eq!(
            text(
                &lifecycle_for(&receiver, "UserPromptSubmit")[0],
                "claude_code.prompt.id"
            )
            .as_deref(),
            Some("prompt-1")
        );
        assert_eq!(
            text(
                &lifecycle_for(&receiver, "SessionEnd")[0],
                "claude_code.session.end_reason"
            )
            .as_deref(),
            Some("clear")
        );
        assert_private_requests(&receiver, &[SENTINEL]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn api_failure_details_and_assistant_messages_never_leave_the_client() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        session
            .hook(
                &collector,
                "StopFailure",
                &json!({"error": "rate_limit", "error_details": SENTINEL,
                        "last_assistant_message": SENTINEL}),
            )
            .await;
        session
            .hook(
                &collector,
                "Stop",
                &json!({"last_assistant_message": SENTINEL}),
            )
            .await;

        assert_eq!(
            text(
                &lifecycle_for(&receiver, "StopFailure")[0],
                "claude_code.error.type"
            )
            .as_deref(),
            Some("rate_limit")
        );
        assert_private_requests(&receiver, &[SENTINEL]);
        assert_private_checkpoint(&session, &[SENTINEL]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn permission_denial_reasons_suggestions_and_tool_inputs_never_leave_the_client() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        for tool_name in ["Bash", "Skill"] {
            session
                .hook(
                    &collector,
                    "PermissionDenied",
                    &json!({"tool_name": tool_name, "tool_use_id": "toolu_1",
                            "reason": SENTINEL,
                            "permission_suggestions": [{"type": "addRules", "rules": [SENTINEL]}],
                            "tool_input": {"command": SENTINEL, "skill": SENTINEL}}),
                )
                .await;
        }

        assert_eq!(lifecycle_for(&receiver, "PermissionDenied").len(), 2);
        assert_private_requests(&receiver, &[SENTINEL]);
        assert_private_checkpoint(&session, &[SENTINEL]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compaction_instructions_summaries_and_content_never_leave_the_client() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        session
            .hook(
                &collector,
                "PreCompact",
                &json!({"trigger": "manual", "custom_instructions": SENTINEL}),
            )
            .await;
        append(
            &session.transcript,
            &json!({"type": "system", "subtype": "compact_boundary",
                    "uuid": uuid::Uuid::new_v4().to_string(), "timestamp": now_rfc3339(),
                    "content": SENTINEL,
                    "compactMetadata": {"trigger": "manual", "preTokens": 10,
                                        "preservedSegment": {"headUuid": SENTINEL}}})
            .to_string(),
        );
        append(
            &session.transcript,
            &json!({"type": "user", "uuid": uuid::Uuid::new_v4().to_string(),
                    "timestamp": now_rfc3339(), "isCompactSummary": true,
                    "message": {"role": "user", "content": SENTINEL}})
            .to_string(),
        );
        session
            .hook(
                &collector,
                "PostCompact",
                &json!({"trigger": "manual", "compact_summary": SENTINEL}),
            )
            .await;

        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 1);
        assert_eq!(receiver.events(USER_EVENT).len(), 1);
        assert_private_requests(&receiver, &[SENTINEL]);
        assert_private_checkpoint(&session, &[SENTINEL]);
    }
}

mod permission {
    use super::*;

    fn keys(record: &LogRecord) -> Vec<&str> {
        let mut keys: Vec<_> = record
            .attributes
            .iter()
            .map(|attribute| attribute.key.as_str())
            .collect();
        keys.sort_unstable();
        keys
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lifecycle_records_carry_permission_mode_prompt_id_and_effort_only_when_valid() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(
                &collector,
                "UserPromptSubmit",
                &json!({"permission_mode": "acceptEdits", "prompt_id": "prompt-1",
                        "effort": {"level": "high"}}),
            )
            .await;
        session.hook(&collector, "Stop", &json!({})).await;
        session
            .hook(
                &collector,
                "SubagentStart",
                &json!({"permission_mode": "accept edits", "prompt_id": "a b",
                        "effort": "high"}),
            )
            .await;
        session
            .hook(
                &collector,
                "SubagentStop",
                &json!({"permission_mode": 1, "effort": {"level": 3}}),
            )
            .await;

        let submitted = &lifecycle_for(&receiver, "UserPromptSubmit")[0];
        assert_eq!(
            text(submitted, "claude_code.permission_mode").as_deref(),
            Some("acceptEdits")
        );
        assert_eq!(
            text(submitted, "claude_code.prompt.id").as_deref(),
            Some("prompt-1")
        );
        assert_eq!(
            text(submitted, "claude_code.effort.level").as_deref(),
            Some("high")
        );
        for event in ["Stop", "SubagentStart", "SubagentStop"] {
            let record = &lifecycle_for(&receiver, event)[0];
            for key in [
                "claude_code.permission_mode",
                "claude_code.prompt.id",
                "claude_code.effort.level",
            ] {
                assert_eq!(text(record, key), None, "{event} {key}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn permission_denied_exports_only_allowlisted_metadata_and_never_drains() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        append(&session.transcript, &assistant("msg_pending", 1, 1));
        session
            .hook(
                &collector,
                "PermissionDenied",
                &json!({"tool_name": "Skill", "tool_use_id": "toolu_1", "agent_id": "a1",
                        "agent_type": "general-purpose", "permission_mode": "auto",
                        "prompt_id": "prompt-1", "effort": {"level": "high"},
                        "reason": "denied", "tool_input": {"skill": "commit"},
                        "permission_suggestions": [{"type": "addRules"}]}),
            )
            .await;
        session
            .hook(
                &collector,
                "PermissionDenied",
                &json!({"tool_name": "Bash", "permission_mode": "auto"}),
            )
            .await;

        assert!(receiver.events(USAGE_EVENT).is_empty());
        let denied = lifecycle_for(&receiver, "PermissionDenied");
        assert_eq!(
            keys(&denied[0]),
            [
                "claude_code.agent.id",
                "claude_code.agent.type",
                "claude_code.hook.event",
                "claude_code.permission_mode",
                "claude_code.prompt.id",
                "claude_code.tool.name",
                "claude_code.tool.use_id",
                "sce.observation.id",
                "sce.repository.id",
                "session.id",
            ]
        );
        assert_eq!(
            text(&denied[0], "claude_code.tool.use_id").as_deref(),
            Some("toolu_1")
        );
        assert_eq!(
            keys(&denied[1]),
            [
                "claude_code.hook.event",
                "claude_code.permission_mode",
                "claude_code.tool.name",
                "sce.observation.id",
                "sce.repository.id",
                "session.id",
            ]
        );

        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_pending"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn user_records_carry_only_the_verified_permission_decision_fields() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        let user = |extra: Value| {
            let mut record = json!({"type": "user", "uuid": uuid::Uuid::new_v4().to_string(),
                                    "timestamp": now_rfc3339(),
                                    "message": {"role": "user", "content": []}});
            for (key, value) in extra.as_object().into_iter().flatten() {
                record[key] = value.clone();
            }
            record.to_string()
        };
        append(
            &session.transcript,
            &user(
                json!({"permissionDecision": {"decision": "reject", "source": "user",
                                                "reasonType": "user_reject",
                                                "reasonCode": "rule_7", "ruleSource": "local"},
                         "toolDenialKind": "user-rejected"}),
            ),
        );
        append(&session.transcript, &user(json!({})));
        append(
            &session.transcript,
            &user(json!({"permissionDecision": "accept", "toolDenialKind": 3})),
        );
        append(
            &session.transcript,
            &user(json!({"permissionDecision": {"decision": "acc ept", "source": 1}})),
        );
        session.hook(&collector, "Stop", &json!({})).await;

        let records = receiver.events(USER_EVENT);
        assert_eq!(records.len(), 4);
        assert_eq!(
            text(&records[0], "claude_code.permission.decision").as_deref(),
            Some("reject")
        );
        assert_eq!(
            text(&records[0], "claude_code.permission.source").as_deref(),
            Some("user")
        );
        assert_eq!(
            text(&records[0], "claude_code.permission.reason_type").as_deref(),
            Some("user_reject")
        );
        assert_eq!(
            text(&records[0], "claude_code.tool.denial_kind").as_deref(),
            Some("user-rejected")
        );
        assert!(keys(&records[0])
            .iter()
            .all(|key| !key.contains("reason_code") && !key.contains("rule")));
        for record in &records[1..] {
            for key in [
                "claude_code.permission.decision",
                "claude_code.permission.source",
                "claude_code.permission.reason_type",
                "claude_code.tool.denial_kind",
            ] {
                assert_eq!(text(record, key), None, "{key}");
            }
        }
    }
}

mod model_switch {
    use super::super::export::model_field;
    use super::*;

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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejected_model_values_never_reach_the_otlp_request() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        for (index, rejected) in REJECTED_MODELS.into_iter().enumerate() {
            let mut record =
                serde_json::from_str::<Value>(&assistant(&format!("msg_{index}"), 1, 1)).unwrap();
            record["message"]["model"] = json!(rejected);
            record["message"]["usage"]["iterations"] =
                json!([{"type": "message", "model": rejected, "input_tokens": 1}]);
            record["requestedModel"] = json!(rejected);
            append(&session.transcript, &record.to_string());
            session
                .hook(&collector, "SessionStart", &json!({"model": rejected}))
                .await;
            session
                .hook(
                    &collector,
                    "PostModelSwitch",
                    &json!({"from_model": rejected, "to_model": rejected,
                            "requested_model": rejected}),
                )
                .await;
            session.hook(&collector, "Stop", &json!({})).await;
        }

        assert_eq!(receiver.events(USAGE_EVENT).len(), REJECTED_MODELS.len());
        let bodies = receiver.requests();
        assert!(!bodies.is_empty());
        for rejected in REJECTED_MODELS.iter().filter(|value| value.len() > 2) {
            for (_, body) in &bodies {
                assert!(
                    !body
                        .windows(rejected.len())
                        .any(|window| window == rejected.as_bytes()),
                    "{rejected:?}"
                );
            }
        }
        for record in receiver.records() {
            for key in [
                "claude_code.model",
                "claude_code.requested_model",
                "claude_code.model_switch.from_model",
                "claude_code.model_switch.to_model",
                "claude_code.model_switch.requested_model",
            ] {
                assert_eq!(text(&record, key), None, "{key}");
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_model_switch_exports_verbatim_switch_fields_without_draining() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        append(&session.transcript, &assistant("msg_pending", 1, 1));
        session
            .hook(
                &collector,
                "PostModelSwitch",
                &json!({"from_model": "claude-opus-5-5", "to_model": "anthropic/claude-sonnet-5-5",
                        "requested_model": "sonnet", "source": "slash_command"}),
            )
            .await;
        session
            .hook(
                &collector,
                "PostModelSwitch",
                &json!({"from_model": "claude-sonnet-5-5",
                        "to_model": "arn:aws:bedrock:us-east-1:1:inference-profile/x",
                        "requested_model": null, "source": "Fallback Rule"}),
            )
            .await;
        session
            .hook(
                &collector,
                "Stop",
                &json!({"from_model": "claude-opus-5-5", "to_model": "claude-opus-5-5",
                        "requested_model": "opus"}),
            )
            .await;

        let switches = lifecycle_for(&receiver, "PostModelSwitch");
        let field = |index: usize, key: &str| text(&switches[index], key);
        assert_eq!(
            field(0, "claude_code.model_switch.from_model").as_deref(),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            field(0, "claude_code.model_switch.to_model").as_deref(),
            Some("anthropic/claude-sonnet-5-5")
        );
        assert_eq!(
            field(0, "claude_code.model_switch.requested_model").as_deref(),
            Some("sonnet")
        );
        assert_eq!(
            field(0, "claude_code.model_switch.source").as_deref(),
            Some("slash_command")
        );
        assert_eq!(
            field(1, "claude_code.model_switch.from_model").as_deref(),
            Some("claude-sonnet-5-5")
        );
        assert_eq!(field(1, "claude_code.model_switch.to_model"), None);
        assert_eq!(field(1, "claude_code.model_switch.requested_model"), None);
        assert_eq!(field(1, "claude_code.model_switch.source"), None);
        let stop = &lifecycle_for(&receiver, "Stop")[0];
        for key in [
            "claude_code.model_switch.from_model",
            "claude_code.model_switch.to_model",
            "claude_code.model_switch.requested_model",
        ] {
            assert_eq!(text(stop, key), None);
        }
        assert_eq!(message_ids(&receiver), ["msg_pending"]);
        assert_eq!(receiver.events(USAGE_EVENT).len(), 1);
    }

    #[test]
    fn model_usage_keeps_the_served_model_and_adds_requested_model_and_effort() {
        let record = |served: &str, requested: Value, effort: Value| {
            let mut record = serde_json::from_str::<Value>(&assistant("msg_m", 1, 1)).unwrap();
            record["message"]["model"] = json!(served);
            record["message"]["usage"]["iterations"] =
                json!([{"type": "message", "model": served, "input_tokens": 1}]);
            record["requestedModel"] = requested;
            record["effort"] = effort;
            record.to_string()
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("models.jsonl");
        append(
            &path,
            &record(
                "claude-haiku-5-5",
                json!("claude-opus-5-5"),
                json!("medium"),
            ),
        );
        append(
            &path,
            &record(
                "anthropic/claude-haiku-5-5",
                json!("arn:aws:bedrock:us-east-1:1:application-inference-profile/x"),
                json!("very high"),
            ),
        );
        append(&path, &record("a/b/c", Value::Null, json!(3)));

        let (usage, _) = read_all(&path);
        assert_eq!(usage.len(), 3);
        let expected = [
            (
                Some("claude-haiku-5-5"),
                Some("claude-opus-5-5"),
                Some("medium"),
            ),
            (Some("anthropic/claude-haiku-5-5"), None, None),
            (None, None, None),
        ];
        for (record, (served, requested, effort)) in usage.iter().zip(expected) {
            assert_eq!(text(record, "claude_code.model").as_deref(), served);
            assert_eq!(
                text(record, "claude_code.requested_model").as_deref(),
                requested
            );
            assert_eq!(text(record, "claude_code.effort").as_deref(), effort);
            assert_eq!(
                entries(record, "claude_code.usage.iterations")
                    .first()
                    .and_then(|iteration| entry_text(iteration, "model"))
                    .as_deref(),
                served
            );
        }
    }
}

fn verified_records() -> Vec<LogRecord> {
    read_records(
        &fixture("verified/compaction.jsonl"),
        &binding(REPOSITORY, "workspace-1", "user-1"),
        Cursor::default(),
    )
    .0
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

mod compaction {
    use super::*;

    fn boundary(trigger: &str) -> String {
        system_record(
            "compact_boundary",
            &json!({"compactMetadata": {"trigger": trigger, "preTokens": 1000,
                                        "durationMs": 50}}),
        )
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compaction_hooks_export_their_trigger_and_only_post_compact_drains() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        append(&session.transcript, &assistant("msg_pending", 1, 1));
        session
            .hook(&collector, "PreCompact", &json!({"trigger": "manual"}))
            .await;
        assert!(receiver.events(USAGE_EVENT).is_empty());

        session
            .hook(&collector, "PostCompact", &json!({"trigger": "auto"}))
            .await;
        assert_eq!(message_ids(&receiver), ["msg_pending"]);
        session
            .hook(
                &collector,
                "PreCompact",
                &json!({"trigger": "auto compact"}),
            )
            .await;
        session
            .hook(&collector, "PostCompact", &json!({"trigger": 1}))
            .await;
        session
            .hook(&collector, "Stop", &json!({"trigger": "manual"}))
            .await;

        let trigger = |record: &LogRecord| text(record, "claude_code.compaction.trigger");
        let pre = lifecycle_for(&receiver, "PreCompact");
        let post = lifecycle_for(&receiver, "PostCompact");
        assert_eq!(trigger(&pre[0]).as_deref(), Some("manual"));
        assert_eq!(trigger(&post[0]).as_deref(), Some("auto"));
        assert_eq!(trigger(&pre[1]), None);
        assert_eq!(trigger(&post[1]), None);
        assert_eq!(trigger(&lifecycle_for(&receiver, "Stop")[0]), None);
        assert_eq!(message_ids(&receiver), ["msg_pending"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_compact_exports_pending_usage_and_the_boundary_exactly_once() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        let baseline = session.state().unwrap();
        append(&session.transcript, &assistant("msg_1", 1, 1));
        session
            .hook(&collector, "PreCompact", &json!({"trigger": "manual"}))
            .await;
        append(&session.transcript, &boundary("manual"));
        session
            .hook(&collector, "PostCompact", &json!({"trigger": "manual"}))
            .await;
        session
            .hook(&collector, "PostCompact", &json!({"trigger": "manual"}))
            .await;
        session.hook(&collector, "Stop", &json!({})).await;

        assert_eq!(message_ids(&receiver), ["msg_1"]);
        let boundaries = receiver.events(COMPACTION_EVENT);
        assert_eq!(boundaries.len(), 1);
        assert_eq!(
            text(&boundaries[0], "claude_code.compaction.trigger").as_deref(),
            Some("manual")
        );
        let state = session.state().unwrap();
        assert_eq!(
            state.main.offset,
            fs::metadata(&session.transcript).unwrap().len(),
            "an appended transcript keeps its cursor"
        );
        assert_eq!(state.not_before_unix_ms, baseline.not_before_unix_ms);

        append(&session.transcript, &assistant("msg_2", 1, 1));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_1", "msg_2"]);
        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_truncated_transcript_restarts_at_offset_zero_under_not_before() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        append(&session.transcript, &assistant("msg_1", 1, 1));
        append(&session.transcript, &assistant("msg_2", 1, 1));
        session.hook(&collector, "Stop", &json!({})).await;

        let mut stale = serde_json::from_str::<Value>(&assistant("msg_stale", 1, 1)).unwrap();
        stale["timestamp"] = json!((chrono::Utc::now() - chrono::Duration::hours(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        fs::write(&session.transcript, "").unwrap();
        append(&session.transcript, &stale.to_string());
        append(&session.transcript, &boundary("auto"));
        append(&session.transcript, &assistant("msg_3", 1, 1));
        session
            .hook(&collector, "PostCompact", &json!({"trigger": "auto"}))
            .await;

        assert_eq!(message_ids(&receiver), ["msg_1", "msg_2", "msg_3"]);
        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 1);
        assert_eq!(
            session.state().unwrap().main.offset,
            fs::metadata(&session.transcript).unwrap().len()
        );
    }

    #[test]
    fn compact_boundaries_export_raw_metadata_with_record_identity() {
        let records = verified_records();
        let boundaries: Vec<_> = records
            .iter()
            .filter(|record| record.event_name == COMPACTION_EVENT)
            .collect();
        assert_eq!(
            boundaries.len(),
            1,
            "other system subtypes are not exported"
        );
        let boundary = boundaries[0];
        assert_eq!(
            text(boundary, "claude_code.compaction.trigger").as_deref(),
            Some("auto")
        );
        assert_eq!(
            number(boundary, "claude_code.compaction.pre_tokens"),
            Some(284_598)
        );
        assert_eq!(
            number(boundary, "claude_code.compaction.duration_ms"),
            Some(46_794)
        );
        assert_eq!(
            text(boundary, "claude_code.record.uuid").as_deref(),
            Some("0b6f3a52-6c1e-4d47-9a43-3f0e5f6c1a04")
        );
        assert_eq!(text(boundary, "claude_code.record.parent_uuid"), None);
        assert_eq!(
            text(boundary, "claude_code.version").as_deref(),
            Some("2.1.309")
        );
        assert!(number(boundary, "claude_code.transcript.offset").is_some());
        assert!(text(boundary, "sce.observation.id").is_some());

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("boundaries.jsonl");
        let cases = [
            json!({"compactMetadata": {"trigger": "manual", "preTokens": 0, "durationMs": 0}}),
            json!({}),
            json!({"compactMetadata": {"trigger": 3, "preTokens": "12", "durationMs": -1}}),
            json!({"compactMetadata": {"trigger": "auto mode", "preTokens": 1.5,
                                       "durationMs": null}}),
        ];
        for case in &cases {
            append(&path, &system_record("compact_boundary", case));
        }
        append(&path, &system_record("informational", &json!({})));
        append(
            &path,
            &json!({"type": "system", "timestamp": now_rfc3339()}).to_string(),
        );
        let (records, _) = read_records(
            &path,
            &binding(REPOSITORY, "workspace-1", "user-1"),
            Cursor::default(),
        );
        assert_eq!(records.len(), cases.len());
        let fields = |record: &LogRecord| {
            (
                text(record, "claude_code.compaction.trigger"),
                number(record, "claude_code.compaction.pre_tokens"),
                number(record, "claude_code.compaction.duration_ms"),
            )
        };
        assert_eq!(
            fields(&records[0]),
            (Some("manual".to_string()), Some(0), Some(0))
        );
        for record in &records[1..] {
            assert_eq!(record.event_name, COMPACTION_EVENT);
            assert_eq!(fields(record), (None, None, None));
        }
    }

    #[test]
    fn compact_summary_user_records_export_raw_summary_flags_without_content() {
        let records = verified_records();
        let users: Vec<_> = records
            .iter()
            .filter(|record| record.event_name == USER_EVENT)
            .collect();
        assert_eq!(users.len(), 1, "the compact summary is never filtered out");
        let flags = |record: &LogRecord| {
            (
                flag(record, "claude_code.record.is_compact_summary"),
                flag(record, "claude_code.record.is_visible_in_transcript_only"),
            )
        };
        assert_eq!(flags(users[0]), (Some(true), Some(true)));
        assert_eq!(
            text(users[0], "claude_code.record.uuid").as_deref(),
            Some("0b6f3a52-6c1e-4d47-9a43-3f0e5f6c1a05")
        );
        assert!(users[0]
            .attributes
            .iter()
            .all(|attribute| !attribute.key.contains("content")
                && !attribute.key.contains("summary_text")));

        let summary: Value = fs::read_to_string(fixture("verified/compaction.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|record| record["type"] == "user")
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("summaries.jsonl");
        let cases = [
            (json!(false), json!(false), (Some(false), Some(false))),
            (json!(null), json!("true"), (None, None)),
            (json!(1), json!([true]), (None, None)),
        ];
        for (summary_flag, visible_flag, _) in &cases {
            let mut record = summary.clone();
            record["uuid"] = json!(uuid::Uuid::new_v4().to_string());
            record["isCompactSummary"] = summary_flag.clone();
            record["isVisibleInTranscriptOnly"] = visible_flag.clone();
            append(&path, &record.to_string());
        }
        let mut missing = summary.clone();
        let object = missing.as_object_mut().unwrap();
        object.remove("isCompactSummary");
        object.remove("isVisibleInTranscriptOnly");
        append(&path, &missing.to_string());
        let (records, _) = read_records(
            &path,
            &binding(REPOSITORY, "workspace-1", "user-1"),
            Cursor::default(),
        );
        assert_eq!(records.len(), cases.len() + 1);
        for (record, (_, _, expected)) in records.iter().zip(&cases) {
            assert_eq!(&flags(record), expected);
        }
        assert_eq!(flags(&records[cases.len()]), (None, None));
    }
}

mod turn_duration {
    use super::*;

    #[test]
    fn turn_durations_export_raw_values_with_record_identity() {
        let records = verified_records();
        let turns: Vec<_> = records
            .iter()
            .filter(|record| record.event_name == TURN_DURATION_EVENT)
            .collect();
        assert_eq!(turns.len(), 1);
        assert_eq!(
            number(turns[0], "claude_code.turn.duration_ms"),
            Some(154_685)
        );
        assert_eq!(number(turns[0], "claude_code.turn.message_count"), Some(45));
        assert_eq!(
            text(turns[0], "claude_code.record.parent_uuid").as_deref(),
            Some("0b6f3a52-6c1e-4d47-9a43-3f0e5f6c1a05")
        );
        assert_eq!(
            text(turns[0], "claude_code.version").as_deref(),
            Some("2.1.309")
        );

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("turns.jsonl");
        let cases = [
            (
                json!({"durationMs": 0, "messageCount": 0}),
                (Some(0), Some(0)),
            ),
            (json!({"durationMs": 7}), (Some(7), None)),
            (json!({}), (None, None)),
            (json!({"durationMs": "7", "messageCount": -2}), (None, None)),
            (
                json!({"durationMs": 1.5, "messageCount": true}),
                (None, None),
            ),
        ];
        for (case, _) in &cases {
            append(&path, &system_record("turn_duration", case));
        }
        let (records, _) = read_records(
            &path,
            &binding(REPOSITORY, "workspace-1", "user-1"),
            Cursor::default(),
        );
        assert_eq!(records.len(), cases.len());
        for ((case, expected), record) in cases.iter().zip(&records) {
            assert_eq!(record.event_name, TURN_DURATION_EVENT);
            assert_eq!(
                (
                    number(record, "claude_code.turn.duration_ms"),
                    number(record, "claude_code.turn.message_count"),
                ),
                *expected,
                "{case}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn turn_durations_drain_once_after_the_baseline() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        let mut prior = serde_json::from_str::<Value>(&system_record(
            "turn_duration",
            &json!({"durationMs": 1, "messageCount": 1}),
        ))
        .unwrap();
        prior["timestamp"] = json!((chrono::Utc::now() + chrono::Duration::hours(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        append(&session.transcript, &prior.to_string());
        session
            .hook(&collector, "SessionStart", &json!({"source": "resume"}))
            .await;
        append(
            &session.transcript,
            &system_record(
                "turn_duration",
                &json!({"durationMs": 900, "messageCount": 3}),
            ),
        );
        session.hook(&collector, "Stop", &json!({})).await;
        session.hook(&collector, "Stop", &json!({})).await;

        let turns = receiver.events(TURN_DURATION_EVENT);
        assert_eq!(turns.len(), 1);
        assert_eq!(number(&turns[0], "claude_code.turn.duration_ms"), Some(900));
    }
}

mod pricing_metadata {
    use super::*;

    const USAGE_METADATA: [&str; 3] = [
        "claude_code.usage.service_tier",
        "claude_code.usage.speed",
        "claude_code.usage.inference_geo",
    ];
    const USAGE_DETAILS: [&str; 3] = [
        "claude_code.usage.server_tool_use.web_search_requests",
        "claude_code.usage.server_tool_use.web_fetch_requests",
        "claude_code.usage.output_tokens_details.thinking_tokens",
    ];

    #[test]
    fn model_usage_carries_verified_usage_metadata_only_when_present() {
        let records = verified_records();
        let usage: Vec<_> = records
            .iter()
            .filter(|record| record.event_name == USAGE_EVENT)
            .collect();
        assert_eq!(usage.len(), 1);
        let record = usage[0];
        for (key, expected) in USAGE_METADATA
            .iter()
            .zip(["standard", "standard", "global"])
        {
            assert_eq!(text(record, key).as_deref(), Some(expected), "{key}");
        }
        for (key, expected) in USAGE_DETAILS.iter().zip([0, 0, 23]) {
            assert_eq!(number(record, key), Some(expected), "{key}");
        }
        let iterations = entries(record, "claude_code.usage.iterations");
        assert_eq!(
            entry(iterations[0], "ephemeral_5m_input_tokens"),
            Some(&ProtoValue::IntValue(0))
        );
        assert_eq!(
            entry(iterations[0], "ephemeral_1h_input_tokens"),
            Some(&ProtoValue::IntValue(12_434))
        );
        for attribute in &record.attributes {
            let key = attribute.key.to_lowercase();
            for prohibited in ["fallback", "ttl", "cost", "usd", "pric"] {
                assert!(!key.contains(prohibited), "{key}");
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.jsonl");
        let usage_record = |usage: Value| {
            json!({"type": "assistant", "timestamp": now_rfc3339(),
                   "message": {"id": "msg_u", "usage": usage}})
            .to_string()
        };
        append(&path, &usage_record(json!({"input_tokens": 1})));
        append(
            &path,
            &usage_record(json!({
                "input_tokens": 1, "service_tier": 1, "speed": "fast mode",
                "inference_geo": null,
                "server_tool_use": {"web_search_requests": "2", "web_fetch_requests": -1},
                "output_tokens_details": 5,
                "iterations": [{"input_tokens": 1,
                                "cache_creation": {"ephemeral_5m_input_tokens": "3"}},
                               {"input_tokens": 1, "cache_creation": 4}]
            })),
        );
        let (usage, _) = read_all(&path);
        assert_eq!(usage.len(), 2);
        for record in &usage {
            for key in USAGE_METADATA {
                assert_eq!(text(record, key), None, "{key}");
            }
            for key in USAGE_DETAILS {
                assert_eq!(number(record, key), None, "{key}");
            }
            for iteration in entries(record, "claude_code.usage.iterations") {
                assert_eq!(entry(iteration, "ephemeral_5m_input_tokens"), None);
                assert_eq!(entry(iteration, "ephemeral_1h_input_tokens"), None);
            }
        }
    }

    #[test]
    fn existing_token_and_cache_attributes_match_the_raw_records_for_every_fixture() {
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
                for key in token_keys {
                    assert_eq!(
                        number(&record, &format!("claude_code.usage.{key}")),
                        usage[key].as_u64(),
                        "{} {key}",
                        path.display()
                    );
                }
                for key in split_keys {
                    assert_eq!(
                        number(&record, &format!("claude_code.usage.cache_creation.{key}")),
                        usage["cache_creation"][key].as_u64(),
                        "{} {key}",
                        path.display()
                    );
                }
                let raw_iterations = usage["iterations"].as_array();
                let iterations = entries(&record, "claude_code.usage.iterations");
                assert_eq!(iterations.len(), raw_iterations.map_or(0, Vec::len));
                for (exported, raw_iteration) in
                    iterations.iter().zip(raw_iterations.into_iter().flatten())
                {
                    for key in token_keys {
                        let expected = raw_iteration[key].as_u64();
                        let actual = match entry(exported, key) {
                            Some(ProtoValue::IntValue(value)) => u64::try_from(*value).ok(),
                            _ => None,
                        };
                        assert_eq!(actual, expected, "{} iteration {key}", path.display());
                    }
                }
                compared += 1;
            }
        }
        assert!(compared > 20, "{compared}");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn session_context_metadata_is_exported_only_on_its_own_event_and_when_valid() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        let context = json!({"seconds_since_last_response": 0, "context_tokens": 120_000,
                             "prompt_cache_likely_expired": false, "prompt_cache_warm": true});
        let mut resumed = context.clone();
        resumed["source"] = json!("resume");
        session.hook(&collector, "SessionStart", &resumed).await;
        session
            .hook(
                &collector,
                "SessionStart",
                &json!({"source": "fork", "seconds_since_last_response": "5",
                        "context_tokens": -1, "prompt_cache_likely_expired": "true"}),
            )
            .await;
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        session
            .hook(
                &collector,
                "PostModelSwitch",
                &json!({"context_tokens": 0, "prompt_cache_warm": false,
                        "prompt_cache_likely_expired": true,
                        "seconds_since_last_response": 9}),
            )
            .await;
        session
            .hook(
                &collector,
                "PostModelSwitch",
                &json!({"context_tokens": 1.5, "prompt_cache_warm": 1}),
            )
            .await;
        session.hook(&collector, "Stop", &context).await;

        let fields = |record: &LogRecord| {
            (
                number(record, "claude_code.session.seconds_since_last_response"),
                number(record, "claude_code.context.tokens"),
                flag(record, "claude_code.prompt_cache.likely_expired"),
                flag(record, "claude_code.prompt_cache.warm"),
            )
        };
        let starts = lifecycle_for(&receiver, "SessionStart");
        assert_eq!(
            fields(&starts[0]),
            (Some(0), Some(120_000), Some(false), None)
        );
        assert_eq!(fields(&starts[1]), (None, None, None, None));
        assert_eq!(fields(&starts[2]), (None, None, None, None));
        let switches = lifecycle_for(&receiver, "PostModelSwitch");
        assert_eq!(fields(&switches[0]), (None, Some(0), None, Some(false)));
        assert_eq!(fields(&switches[1]), (None, None, None, None));
        assert_eq!(
            fields(&lifecycle_for(&receiver, "Stop")[0]),
            (None, None, None, None)
        );
    }
}

mod regressions {
    use super::*;

    const SESSION_END_HOOK_TIMEOUT: Duration = Duration::from_millis(1500);

    const LIFECYCLE_TEXT_KEYS: [&str; 12] = [
        "claude_code.session.source",
        "claude_code.model",
        "claude_code.session.end_reason",
        "claude_code.error.type",
        "claude_code.permission_mode",
        "claude_code.prompt.id",
        "claude_code.effort.level",
        "claude_code.model_switch.from_model",
        "claude_code.model_switch.to_model",
        "claude_code.model_switch.requested_model",
        "claude_code.model_switch.source",
        "claude_code.compaction.trigger",
    ];
    const LIFECYCLE_TYPED_KEYS: [&str; 4] = [
        "claude_code.session.seconds_since_last_response",
        "claude_code.context.tokens",
        "claude_code.prompt_cache.likely_expired",
        "claude_code.prompt_cache.warm",
    ];
    const TRANSCRIPT_KEYS: [&str; 18] = [
        "claude_code.version",
        "claude_code.requested_model",
        "claude_code.effort",
        "claude_code.usage.service_tier",
        "claude_code.usage.speed",
        "claude_code.usage.inference_geo",
        "claude_code.usage.server_tool_use.web_search_requests",
        "claude_code.usage.server_tool_use.web_fetch_requests",
        "claude_code.usage.output_tokens_details.thinking_tokens",
        "claude_code.permission.decision",
        "claude_code.permission.source",
        "claude_code.permission.reason_type",
        "claude_code.tool.denial_kind",
        "claude_code.compaction.trigger",
        "claude_code.compaction.pre_tokens",
        "claude_code.compaction.duration_ms",
        "claude_code.turn.duration_ms",
        "claude_code.turn.message_count",
    ];
    const NEW_EVENTS: [&str; 7] = [
        "SessionStart",
        "PermissionDenied",
        "PostModelSwitch",
        "PreCompact",
        "PostCompact",
        "StopFailure",
        "SessionEnd",
    ];

    fn wrong_texts() -> [Value; 8] {
        [
            json!(1),
            json!(1.5),
            json!(true),
            json!(null),
            json!({}),
            json!(["high"]),
            json!(""),
            json!("two words"),
        ]
    }

    fn wrong_counts() -> [Value; 8] {
        [
            json!("5"),
            json!(-1),
            json!(1.5),
            json!(true),
            json!(null),
            json!({}),
            json!([1]),
            json!(""),
        ]
    }

    fn wrong_flags() -> [Value; 8] {
        [
            json!("true"),
            json!(1),
            json!(0),
            json!(null),
            json!({}),
            json!([true]),
            json!(""),
            json!("false"),
        ]
    }

    fn valid_payload(event: &str) -> Value {
        match event {
            "SessionStart" => json!({"source": "resume", "model": "claude-opus-5-5",
                                     "seconds_since_last_response": 30, "context_tokens": 1000,
                                     "prompt_cache_likely_expired": false}),
            "PermissionDenied" => json!({"tool_name": "Bash", "tool_use_id": "toolu_1",
                                         "permission_mode": "auto", "prompt_id": "prompt-1"}),
            "PostModelSwitch" => json!({"from_model": "claude-opus-5-5",
                                        "to_model": "claude-sonnet-5-5", "source": "command",
                                        "context_tokens": 1000, "prompt_cache_warm": true}),
            "PreCompact" | "PostCompact" => json!({"trigger": "manual"}),
            "StopFailure" => json!({"error": "rate_limit"}),
            "SessionEnd" => json!({"reason": "clear"}),
            _ => json!({}),
        }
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

    fn permission_user() -> String {
        json!({"type": "user", "uuid": uuid::Uuid::new_v4().to_string(),
               "timestamp": now_rfc3339(), "version": "2.1.309",
               "permissionDecision": {"decision": "deny", "source": "user", "reasonType": "user"},
               "toolDenialKind": "user_rejected",
               "message": {"role": "user", "content": "scrubbed"}})
        .to_string()
    }

    fn enriched_records(index: usize) -> [String; 4] {
        [
            enriched_assistant(&format!("msg_{index}"), 3),
            system_record(
                "compact_boundary",
                &json!({"compactMetadata": {"trigger": "auto", "preTokens": 1000,
                                            "durationMs": 50}}),
            ),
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

    #[test]
    fn lock_and_export_budgets_fit_within_the_session_end_hook_timeout_with_margin() {
        let margin = Duration::from_millis(250);
        assert!(LOCK_TIMEOUT + EXPORT_BUDGET + margin <= SESSION_END_HOOK_TIMEOUT);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_session_start_compaction_and_drain_hooks_export_each_observation_once() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(Session::new());
        session
            .hook(
                &session.collector(&receiver),
                "SessionStart",
                &json!({"source": "startup"}),
            )
            .await;
        let baseline = session.state().unwrap();
        let mut appended = 0;
        for index in 0..4 {
            for line in enriched_records(index) {
                append(&session.transcript, &line);
                appended += 1;
            }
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
        ];
        let mut tasks = Vec::new();
        for event in events {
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
                        event,
                        &json!({"source": "resume", "trigger": "auto"}),
                    )
                    .await;
            }));
        }
        for task in tasks {
            task.await.unwrap();
        }
        session
            .hook(
                &session.collector(&receiver),
                "PostCompact",
                &json!({"trigger": "auto"}),
            )
            .await;

        let state = session.state().expect("state stays valid JSON");
        assert_eq!(state.not_before_unix_ms, baseline.not_before_unix_ms);
        assert_eq!(
            state.main.offset,
            fs::metadata(&session.transcript).unwrap().len()
        );
        let observations = transcript_observations(&receiver);
        assert_eq!(observations.len(), appended, "no observation is lost");
        assert_eq!(
            ids(&observations).len(),
            appended,
            "no observation is exported twice"
        );
        assert_eq!(receiver.events(COMPACTION_EVENT).len(), 4);
        assert_eq!(receiver.events(TURN_DURATION_EVENT).len(), 4);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_new_lifecycle_field_with_a_wrong_type_is_omitted() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        for (index, ((text_value, count), flag_value)) in wrong_texts()
            .into_iter()
            .zip(wrong_counts())
            .zip(wrong_flags())
            .enumerate()
        {
            let effort = if index.is_multiple_of(2) {
                json!({"level": text_value})
            } else {
                text_value.clone()
            };
            let payloads = [
                (
                    "SessionStart",
                    json!({"source": text_value, "model": text_value,
                           "seconds_since_last_response": count, "context_tokens": count,
                           "prompt_cache_likely_expired": flag_value,
                           "permission_mode": text_value, "prompt_id": text_value,
                           "effort": effort}),
                ),
                (
                    "PostModelSwitch",
                    json!({"from_model": text_value, "to_model": text_value,
                           "requested_model": text_value, "source": text_value,
                           "context_tokens": count, "prompt_cache_warm": flag_value}),
                ),
                (
                    "PermissionDenied",
                    json!({"permission_mode": text_value, "prompt_id": text_value}),
                ),
                ("PreCompact", json!({"trigger": text_value})),
                ("PostCompact", json!({"trigger": text_value})),
                ("StopFailure", json!({"error": text_value})),
                ("SessionEnd", json!({"reason": text_value})),
            ];
            for (event, payload) in payloads {
                session.hook(&collector, event, &payload).await;
            }
        }

        let lifecycle = receiver.events(LIFECYCLE_EVENT);
        assert_eq!(
            lifecycle.len(),
            8 * 7,
            "a wrong field never drops the record"
        );
        for record in &lifecycle {
            for key in LIFECYCLE_TEXT_KEYS.iter().chain(&LIFECYCLE_TYPED_KEYS) {
                assert_eq!(attribute(record, key), None, "{key}");
            }
        }
    }

    fn wrong_transcript_records(index: usize, text_value: &Value, count: &Value) -> [String; 4] {
        let nested = |object: Value| {
            if index.is_multiple_of(2) {
                object
            } else {
                text_value.clone()
            }
        };
        let record = |kind: &str, extra: Value| {
            let mut record = json!({"type": kind, "uuid": uuid::Uuid::new_v4().to_string(),
                                    "timestamp": now_rfc3339(), "version": text_value});
            for (key, value) in extra.as_object().into_iter().flatten() {
                record[key] = value.clone();
            }
            record.to_string()
        };
        [
            record(
                "assistant",
                json!({"requestedModel": text_value, "effort": text_value,
                       "message": {"id": format!("msg_{index}"), "usage": {
                           "input_tokens": 1, "service_tier": text_value,
                           "speed": text_value, "inference_geo": text_value,
                           "server_tool_use": nested(json!({"web_search_requests": count,
                                                            "web_fetch_requests": count})),
                           "output_tokens_details": nested(json!({"thinking_tokens": count})),
                           "iterations": [{"input_tokens": 1, "cache_creation": nested(
                               json!({"ephemeral_5m_input_tokens": count,
                                      "ephemeral_1h_input_tokens": count}))}]}}}),
            ),
            record(
                "user",
                json!({"permissionDecision": nested(json!({"decision": text_value,
                                                           "source": text_value,
                                                           "reasonType": text_value})),
                       "toolDenialKind": text_value,
                       "message": {"role": "user", "content": "scrubbed"}}),
            ),
            record(
                "system",
                json!({"subtype": "compact_boundary",
                       "compactMetadata": nested(json!({"trigger": text_value,
                                                        "preTokens": count,
                                                        "durationMs": count}))}),
            ),
            record(
                "system",
                json!({"subtype": "turn_duration", "durationMs": count, "messageCount": count}),
            ),
        ]
    }

    #[test]
    fn every_new_transcript_field_with_a_wrong_type_is_omitted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wrong.jsonl");
        for (index, (text_value, count)) in
            wrong_texts().into_iter().zip(wrong_counts()).enumerate()
        {
            for line in wrong_transcript_records(index, &text_value, &count) {
                append(&path, &line);
            }
        }

        let (records, _) = read_records(
            &path,
            &binding(REPOSITORY, "workspace-1", "user-1"),
            Cursor::default(),
        );
        assert_eq!(records.len(), 8 * 4, "a wrong field never drops the record");
        for record in &records {
            assert!(text(record, "claude_code.record.uuid").is_some());
            for key in TRANSCRIPT_KEYS {
                assert_eq!(attribute(record, key), None, "{key}");
            }
            for iteration in entries(record, "claude_code.usage.iterations") {
                assert_eq!(entry(iteration, "ephemeral_5m_input_tokens"), None);
                assert_eq!(entry(iteration, "ephemeral_1h_input_tokens"), None);
                assert_eq!(entry_number(iteration, "input_tokens"), 1);
            }
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unauthorized_sessions_export_nothing_and_keep_no_state_for_every_new_event() {
        for event in NEW_EVENTS {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::new();
            for line in enriched_records(0) {
                append(&session.transcript, &line);
            }
            session
                .hook(&session.denied(&receiver), event, &valid_payload(event))
                .await;
            assert!(receiver.requests().is_empty(), "{event}");
            assert!(!session.state_root.exists(), "{event} creates no files");

            session
                .hook(
                    &session.collector(&receiver),
                    "SessionStart",
                    &json!({"source": "startup"}),
                )
                .await;
            assert!(session.state().is_some(), "{event}");
            for line in enriched_records(1) {
                append(&session.transcript, &line);
            }
            let exported = receiver.requests().len();
            session
                .hook(&session.denied(&receiver), event, &valid_payload(event))
                .await;
            assert_eq!(receiver.requests().len(), exported, "{event}");
            assert!(
                session.state().is_none(),
                "{event} invalidates the checkpoint"
            );

            session
                .hook(&session.collector(&receiver), "Stop", &json!({}))
                .await;
            assert!(
                transcript_observations(&receiver).is_empty(),
                "{event}: records written before the denial are never exported"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn retransmitted_enriched_observations_keep_their_identity() {
        let failing = Receiver::start(Reply::Status500).await;
        let partial = Receiver::start(Reply::PartialReject).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        session
            .hook(
                &session.collector(&receiver),
                "SessionStart",
                &json!({"source": "startup"}),
            )
            .await;
        let baseline = session.state().unwrap();
        let verified = fs::read_to_string(fixture("verified/compaction.jsonl")).unwrap();
        for line in verified.lines() {
            let mut record: Value = serde_json::from_str(line).unwrap();
            record["timestamp"] = json!(now_rfc3339());
            append(&session.transcript, &record.to_string());
        }
        append(&session.transcript, &permission_user());

        let trigger = json!({"trigger": "auto"});
        session
            .hook(&session.collector(&failing), "PostCompact", &trigger)
            .await;
        assert_eq!(session.state().unwrap(), baseline);
        session
            .hook(&session.collector(&partial), "PostCompact", &trigger)
            .await;
        assert_eq!(session.state().unwrap(), baseline);
        session
            .hook(&session.collector(&receiver), "PostCompact", &trigger)
            .await;
        session
            .hook(&session.collector(&receiver), "PostCompact", &trigger)
            .await;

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
                USER_EVENT
            ],
            "delivered exactly once"
        );
        assert_eq!(ids(&delivered), ids(&transcript_observations(&failing)));
        assert_eq!(ids(&delivered), ids(&transcript_observations(&partial)));
        assert!(session.state().unwrap().main.offset > baseline.main.offset);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn enriched_observations_stay_within_the_request_and_record_budgets() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "SessionStart", &json!({"source": "startup"}))
            .await;
        let mut appended = 0;
        for index in 0..4 {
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

        for event in [
            "PostCompact",
            "Stop",
            "PostCompact",
            "Stop",
            "PostCompact",
            "Stop",
        ] {
            session
                .hook(&collector, event, &json!({"trigger": "auto"}))
                .await;
        }
        for (_, body) in receiver.requests() {
            assert!(body.len() <= MAX_REQUEST_BYTES, "{} bytes", body.len());
            let request = ExportLogsServiceRequest::decode(body.as_slice()).unwrap();
            assert!(
                request.resource_logs[0].scope_logs[0].log_records.len() <= MAX_RECORDS_PER_EXPORT
            );
        }
        let observations = transcript_observations(&receiver);
        assert_eq!(observations.len(), appended, "no valid record is lost");
        assert_eq!(ids(&observations).len(), appended);
        assert!(
            receiver.requests().len() > 3,
            "large windows span several hooks"
        );
        assert_eq!(
            session.state().unwrap().main.offset,
            fs::metadata(&session.transcript).unwrap().len()
        );
    }
}

mod subagent_discovery {
    use crate::services::error::CliError;
    use crate::services::observability::traits::Logger;

    use super::*;

    fn agent_ids(receiver: &Receiver) -> Vec<String> {
        receiver
            .events(USAGE_EVENT)
            .iter()
            .filter_map(|record| text(record, "claude_code.agent.id"))
            .collect()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn phantom_agents_never_exhaust_capacity_for_real_subagents() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        for index in 0..256 {
            let agent_id = format!("phantom{index}");
            session
                .hook(&collector, "SubagentStart", &json!({"agent_id": agent_id}))
                .await;
            session
                .hook(&collector, "SubagentStop", &json!({"agent_id": agent_id}))
                .await;
        }
        let real = session.subagent_transcript("real");
        append(&real, &assistant("sub_1", 1, 1));
        append(&real, &assistant("sub_2", 2, 2));
        session
            .hook(&collector, "SubagentStop", &json!({"agent_id": "real"}))
            .await;

        assert_eq!(message_ids(&receiver), ["sub_1", "sub_2"]);
        assert_eq!(agent_ids(&receiver), ["real", "real"]);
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

    #[derive(Default)]
    struct RecordingLogger {
        warnings: Mutex<Vec<(String, String)>>,
    }

    impl Logger for RecordingLogger {
        fn info(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn debug(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn warn(&self, event_id: &str, message: &str, _: &[(&str, &str)], _: Option<&str>) {
            self.warnings
                .lock()
                .unwrap()
                .push((event_id.to_string(), message.to_string()));
        }
        fn error(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
    }

    fn collector_for(
        session: &Session,
        receiver: &Receiver,
        repository: &'static str,
    ) -> Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError>> {
        Collector {
            client: loopback_client(),
            state_root: session.state_root.clone(),
            logs_endpoint: receiver.endpoint,
            authorize: async move |_: &Path| Ok(authorization_for(repository)),
        }
    }

    fn attributed(receiver: &Receiver) -> Vec<(String, String)> {
        let mut pairs: Vec<_> = receiver
            .events(USAGE_EVENT)
            .iter()
            .map(|record| {
                (
                    text(record, "claude_code.agent.id").unwrap_or_default(),
                    text(record, "claude_code.message.id").unwrap(),
                )
            })
            .collect();
        pairs.sort();
        pairs
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(agent, message)| ((*agent).to_string(), (*message).to_string()))
            .collect()
    }

    fn past_assistant(message_id: &str) -> String {
        let mut record = serde_json::from_str::<Value>(&assistant(message_id, 1, 1)).unwrap();
        record["timestamp"] = json!((chrono::Utc::now() - chrono::Duration::hours(1))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
        record.to_string()
    }

    fn subagents_dir(session: &Session) -> PathBuf {
        session
            .subagent_transcript("any")
            .parent()
            .unwrap()
            .to_path_buf()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_transcript_created_after_subagent_stop_is_exported_by_the_next_drain() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        for event in ["SubagentStart", "SubagentStop"] {
            session
                .hook(&collector, event, &json!({"agent_id": "late"}))
                .await;
        }
        assert!(receiver.events(USAGE_EVENT).is_empty());
        assert!(session.state().unwrap().subagents.is_empty());

        append(
            &session.subagent_transcript("late"),
            &assistant("late_1", 1, 1),
        );
        session.hook(&collector, "Stop", &json!({})).await;

        assert_eq!(attributed(&receiver), pairs(&[("late", "late_1")]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn multiple_transcripts_keep_independent_cursors_across_repeated_drains() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        for agent_id in ["alpha", "beta", "gamma"] {
            append(
                &session.subagent_transcript(agent_id),
                &assistant(&format!("{agent_id}_1"), 1, 1),
            );
        }
        append(
            &session.subagent_transcript("beta"),
            &assistant("beta_2", 1, 1),
        );
        session.hook(&collector, "Stop", &json!({})).await;

        let discovered = session.state().unwrap();
        for agent_id in ["alpha", "beta", "gamma"] {
            assert_eq!(
                discovered.subagents[agent_id].offset,
                fs::metadata(session.subagent_transcript(agent_id))
                    .unwrap()
                    .len()
            );
        }
        let first = pairs(&[
            ("alpha", "alpha_1"),
            ("beta", "beta_1"),
            ("beta", "beta_2"),
            ("gamma", "gamma_1"),
        ]);
        assert_eq!(attributed(&receiver), first);

        for event in ["UserPromptSubmit", "Stop", "SubagentStop"] {
            session.hook(&collector, event, &json!({})).await;
        }
        assert_eq!(session.state().unwrap(), discovered, "cursors never reset");
        assert_eq!(attributed(&receiver), first, "nothing is exported twice");

        append(
            &session.subagent_transcript("alpha"),
            &assistant("alpha_2", 1, 1),
        );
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nested_subagents_are_discovered_without_their_own_lifecycle_hooks() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        session
            .hook(&collector, "SubagentStart", &json!({"agent_id": "parent"}))
            .await;
        append(
            &session.subagent_transcript("parent"),
            &assistant("parent_1", 1, 1),
        );
        session
            .hook(
                &collector,
                "PreToolUse",
                &json!({"agent_id": "parent", "tool_name": "Agent", "tool_use_id": "toolu_n"}),
            )
            .await;
        append(
            &session.subagent_transcript("child"),
            &assistant("child_1", 1, 1),
        );
        session
            .hook(&collector, "SubagentStop", &json!({"agent_id": "parent"}))
            .await;

        assert_eq!(
            attributed(&receiver),
            pairs(&[("child", "child_1"), ("parent", "parent_1")])
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_export_keeps_discovered_sources_and_retransmits_identical_ids() {
        let failing = Receiver::start(Reply::Status500).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        session
            .hook(
                &session.collector(&receiver),
                "UserPromptSubmit",
                &json!({}),
            )
            .await;
        append(
            &session.subagent_transcript("fresh"),
            &assistant("fresh_1", 1, 1),
        );

        session
            .hook(&session.collector(&failing), "Stop", &json!({}))
            .await;
        assert_eq!(failing.events(USAGE_EVENT).len(), 1);
        assert_eq!(
            session.state().unwrap().subagents,
            BTreeMap::from([("fresh".to_string(), Cursor::default())])
        );

        session
            .hook(&session.collector(&receiver), "Stop", &json!({}))
            .await;
        let delivered = receiver.events(USAGE_EVENT);
        assert_eq!(delivered.len(), 1);
        assert_eq!(ids(&delivered), ids(&failing.events(USAGE_EVENT)));
        assert_eq!(
            session.state().unwrap().subagents["fresh"].offset,
            fs::metadata(session.subagent_transcript("fresh"))
                .unwrap()
                .len()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resumed_and_forked_sessions_never_export_historical_subagent_records() {
        for source in ["resume", "fork"] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::new();
            let collector = session.collector(&receiver);
            append(
                &session.subagent_transcript("old"),
                &past_assistant("old_1"),
            );
            let stale = session.subagent_transcript("stale");
            append(&stale, &past_assistant("stale_1"));
            fs::File::options()
                .write(true)
                .open(&stale)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - Duration::from_hours(1))
                .unwrap();

            session
                .hook(&collector, "SessionStart", &json!({"source": source}))
                .await;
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

            append(
                &session.subagent_transcript("old"),
                &assistant("old_2", 1, 1),
            );
            append(&stale, &assistant("stale_2", 1, 1));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(
                attributed(&receiver),
                pairs(&[("old", "old_2"), ("stale", "stale_2")]),
                "{source}"
            );
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn restored_authorization_and_rebinding_never_export_records_before_the_new_baseline() {
        for rebind in [false, true] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::new();
            let collector = session.collector(&receiver);
            let rebound = collector_for(&session, &receiver, "repository-b");
            session
                .hook(&collector, "UserPromptSubmit", &json!({}))
                .await;
            let transcript = session.subagent_transcript("agent");
            append(&transcript, &assistant("before_1", 1, 1));
            session.hook(&collector, "Stop", &json!({})).await;

            append(&transcript, &assistant("unauthorized", 1, 1));
            tokio::time::sleep(Duration::from_millis(5)).await;
            if rebind {
                session.hook(&rebound, "Stop", &json!({})).await;
            } else {
                session
                    .hook(&session.denied(&receiver), "Stop", &json!({}))
                    .await;
                assert!(session.state().is_none());
                session.hook(&collector, "Stop", &json!({})).await;
            }
            append(&transcript, &assistant("after_1", 1, 1));
            if rebind {
                session.hook(&rebound, "Stop", &json!({})).await;
            } else {
                session.hook(&collector, "Stop", &json!({})).await;
            }
            assert_eq!(
                message_ids(&receiver),
                ["before_1", "after_1"],
                "rebind: {rebind}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn discovery_ignores_invalid_entries_and_other_sessions() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        let dir = subagents_dir(&session);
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
            append(&dir.join(name), &assistant("invalid", 1, 1));
        }
        fs::create_dir_all(dir.join("agent-directory.jsonl")).unwrap();
        fifo(&dir.join("agent-pipe.jsonl"));
        let target = session.project.join("outside.jsonl");
        append(&target, &assistant("invalid", 1, 1));
        std::os::unix::fs::symlink(&target, dir.join("agent-link.jsonl")).unwrap();
        let foreign = session
            .transcript
            .with_file_name("sess-other")
            .join("subagents")
            .join("agent-foreign.jsonl");
        append(&foreign, &assistant("invalid", 1, 1));
        append(&dir.join("agent-valid.jsonl"), &assistant("valid_1", 1, 1));

        session.hook(&collector, "Stop", &json!({})).await;

        assert_eq!(attributed(&receiver), pairs(&[("valid", "valid_1")]));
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
        let session = Session::new();
        let collector = session.collector(&receiver);
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        let kept = session.subagent_transcript("kept");
        append(&kept, &assistant("kept_1", 1, 1));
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

        append(
            &session.subagent_transcript("real"),
            &assistant("real_1", 1, 1),
        );
        session.hook(&collector, "Stop", &json!({})).await;
        let recovered = session.state().unwrap();
        assert_eq!(
            recovered.subagents.keys().collect::<Vec<_>>(),
            ["kept", "real"]
        );
        assert_eq!(recovered.subagents["kept"], progress);

        fs::write(&kept, contents).unwrap();
        append(&kept, &assistant("kept_2", 1, 1));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["kept_1", "real_1", "kept_2"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn excess_transcript_sources_stay_bounded_and_emit_a_sanitized_diagnostic() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let collector = session.collector(&receiver);
        let logger = RecordingLogger::default();
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        let excess = 8;
        for index in 0..MAX_SUBAGENTS + excess {
            append(
                &session.subagent_transcript(&format!("agent{index:03}")),
                &assistant(&format!("msg_{index}"), 1, 1),
            );
        }
        let drain = async || {
            observe_hook(
                &collector,
                &session.payload("Stop", &json!({})),
                session.project.to_str(),
                Some(&logger),
            )
            .await;
        };
        drain().await;
        let tracked = session.state().unwrap();
        assert_eq!(tracked.subagents.len(), MAX_SUBAGENTS);
        assert_eq!(receiver.events(USAGE_EVENT).len(), MAX_SUBAGENTS);

        drain().await;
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
        let session = Session::new();
        let collector = session.collector(&receiver);
        let logger = RecordingLogger::default();
        session
            .hook(&collector, "UserPromptSubmit", &json!({}))
            .await;
        let dir = subagents_dir(&session);
        fs::create_dir_all(&dir).unwrap();
        for index in 0..MAX_DISCOVERY_ENTRIES + 16 {
            fs::write(dir.join(format!("agent-{index}.meta.json")), "{}").unwrap();
        }

        let started = Instant::now();
        observe_hook(
            &collector,
            &session.payload("Stop", &json!({})),
            session.project.to_str(),
            Some(&logger),
        )
        .await;
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(session.state().unwrap().subagents.is_empty());
        let warnings = logger.warnings.lock().unwrap().clone();
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].1.ends_with("directory scan truncated: true"));
    }
}

mod contention {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::error::CheckpointError;
    use super::super::hook::{prepare, HookInput, Lifecycle};
    use super::*;

    const AUTHORIZATION_DELAY: Duration = Duration::from_millis(30);

    fn slow_collector(
        state_root: PathBuf,
        endpoint: &'static str,
    ) -> Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError>> {
        Collector {
            client: loopback_client(),
            state_root,
            logs_endpoint: endpoint,
            authorize: async |_: &Path| {
                tokio::time::sleep(AUTHORIZATION_DELAY).await;
                Ok(authorization_for(REPOSITORY))
            },
        }
    }

    async fn concurrently(
        session: &Arc<Session>,
        endpoint: &'static str,
        hooks: Vec<(&'static str, Value)>,
    ) {
        let barrier = Arc::new(std::sync::Barrier::new(hooks.len()));
        let threads: Vec<_> = hooks
            .into_iter()
            .map(|(event, extra)| {
                let session = Arc::clone(session);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    runtime.block_on(async {
                        let collector = slow_collector(session.state_root.clone(), endpoint);
                        barrier.wait();
                        session.hook(&collector, event, &extra).await;
                    });
                })
            })
            .collect();
        tokio::task::spawn_blocking(move || {
            for thread in threads {
                thread.join().unwrap();
            }
        })
        .await
        .unwrap();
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

    async fn prepared<A>(session: &Session, collector: &Collector<A>) -> Lifecycle
    where
        A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    {
        let payload = session.payload("PreToolUse", &json!({"tool_use_id": "toolu_prepared"}));
        let input = HookInput::parse(&payload).unwrap().unwrap();
        prepare(
            collector,
            &input,
            &session.files(),
            Some(session.project.as_path()),
            None::<&NoopLogger>,
        )
        .await
        .unwrap()
        .unwrap()
    }

    fn invalidated(result: &Result<(), TelemetryError>) -> bool {
        matches!(
            result,
            Err(TelemetryError::Checkpoint(CheckpointError::Invalidated))
        )
    }

    async fn started(receiver: &Receiver) -> Session {
        let session = Session::new();
        session
            .hook(&session.collector(receiver), "UserPromptSubmit", &json!({}))
            .await;
        session
    }

    async fn await_request(receiver: &Receiver) {
        while receiver.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn eight_and_sixteen_concurrent_lifecycle_hooks_are_each_exported_once() {
        for count in [8, 16] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Arc::new(started(&receiver).await);
            let before = fs::read(session.state_file()).unwrap();

            concurrently(&session, receiver.endpoint, tool_hooks("PreToolUse", count)).await;

            let lifecycle = lifecycle_for(&receiver, "PreToolUse");
            assert_eq!(lifecycle.len(), count, "no lifecycle observation is lost");
            assert_eq!(ids(&lifecycle).len(), count, "none is exported twice");
            let tools: HashSet<_> = lifecycle
                .iter()
                .filter_map(|record| text(record, "claude_code.tool.use_id"))
                .collect();
            assert_eq!(tools.len(), count);
            assert_eq!(receiver.requests().len(), count + 1);
            assert_eq!(fs::read(session.state_file()).unwrap(), before);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_slow_lifecycle_export_never_blocks_other_lifecycle_exports() {
        let stalled = Receiver::start(Reply::Stall).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(started(&receiver).await);
        let slow = {
            let session = Arc::clone(&session);
            let endpoint = stalled.endpoint;
            tokio::spawn(async move {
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
                        &json!({"tool_use_id": "toolu_slow"}),
                    )
                    .await;
            })
        };
        await_request(&stalled).await;
        assert!(
            session.files().lock(Duration::ZERO).is_ok(),
            "a lifecycle export never holds the session lock"
        );

        let started = Instant::now();
        concurrently(&session, receiver.endpoint, tool_hooks("PostToolUse", 8)).await;
        assert!(started.elapsed() < EXPORT_BUDGET);
        assert!(!slow.is_finished(), "the slow export is still in flight");
        assert_eq!(lifecycle_for(&receiver, "PostToolUse").len(), 8);
        slow.await.unwrap();
        assert_eq!(stalled.requests().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_drain_never_prevents_authorized_lifecycle_exports() {
        let stalled = Receiver::start(Reply::Stall).await;
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(started(&receiver).await);
        append(&session.transcript, &assistant("msg_pending", 1, 1));
        let before = fs::read(session.state_file()).unwrap();
        let draining = {
            let session = Arc::clone(&session);
            let endpoint = stalled.endpoint;
            tokio::spawn(async move {
                let collector = Collector {
                    client: loopback_client(),
                    state_root: session.state_root.clone(),
                    logs_endpoint: endpoint,
                    authorize: async |_: &Path| Ok(authorization_for(REPOSITORY)),
                };
                session.hook(&collector, "Stop", &json!({})).await;
            })
        };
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
    async fn concurrent_drains_keep_cursor_progress_and_every_lifecycle_observation() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Arc::new(started(&receiver).await);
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
        let hooks = (0..8)
            .map(|index| {
                let event = if index % 2 == 0 {
                    "Stop"
                } else {
                    "SubagentStop"
                };
                (event, json!({"agent_id": "agent_a"}))
            })
            .collect();

        concurrently(&session, receiver.endpoint, hooks).await;
        session
            .hook(&session.collector(&receiver), "Stop", &json!({}))
            .await;

        let usage = receiver.events(USAGE_EVENT);
        assert_eq!(
            usage.len(),
            16,
            "no transcript observation is exported twice"
        );
        assert_eq!(ids(&usage).len(), 16, "no transcript observation is lost");
        assert_eq!(
            lifecycle_for(&receiver, "Stop").len() + lifecycle_for(&receiver, "SubagentStop").len(),
            9
        );
        let state = session.state().expect("state stays valid JSON");
        assert_eq!(
            state.main.offset,
            fs::metadata(&session.transcript).unwrap().len()
        );
        assert_eq!(
            state.subagents["agent_a"].offset,
            fs::metadata(session.subagent_transcript("agent_a"))
                .unwrap()
                .len()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_lifecycle_export_never_changes_transcript_cursors() {
        let receiver = Receiver::start(Reply::Ok).await;
        let failing = Receiver::start(Reply::Status500).await;
        let session = started(&receiver).await;
        append(&session.transcript, &assistant("msg_1", 1, 1));
        let before = fs::read(session.state_file()).unwrap();
        let collector = session.collector(&failing);

        session.hook(&collector, "PreToolUse", &json!({})).await;
        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session.hook(&collector, "PostToolUse", &json!({})).await;
        drop(held);

        assert_eq!(failing.records().len(), 2);
        assert_eq!(fs::read(session.state_file()).unwrap(), before);
        session
            .hook(&session.collector(&receiver), "Stop", &json!({}))
            .await;
        assert_eq!(message_ids(&receiver), ["msg_1"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_contended_session_end_exports_its_lifecycle_and_keeps_state() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let collector = session.collector(&receiver);
        append(&session.transcript, &assistant("msg_1", 1, 1));

        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session.hook(&collector, "SessionEnd", &json!({})).await;
        drop(held);
        assert_eq!(lifecycle_for(&receiver, "SessionEnd").len(), 1);
        assert!(receiver.events(USAGE_EVENT).is_empty());
        assert!(
            session.state().is_some(),
            "a contended SessionEnd neither drains nor removes state"
        );

        session.hook(&collector, "SessionEnd", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_1"]);
        assert!(session.state().is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_denial_under_the_lock_cancels_prepared_lifecycle_exports() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let collector = session.collector(&receiver);
        let lifecycle = prepared(&session, &collector).await;

        session
            .hook(&session.denied(&receiver), "PreToolUse", &json!({}))
            .await;
        assert!(session.state().is_none());
        assert!(invalidated(
            &lifecycle.send(&collector, &session.files()).await
        ));
        assert_eq!(receiver.requests().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_contended_denial_cancels_prepared_lifecycle_exports() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let collector = session.collector(&receiver);
        let checkpoint = session.state().unwrap();
        let lifecycle = prepared(&session, &collector).await;

        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session
            .hook(&session.denied(&receiver), "PreToolUse", &json!({}))
            .await;
        drop(held);
        assert!(invalidated(&lifecycle.send(&collector, &files).await));
        assert_eq!(receiver.requests().len(), 1);
        assert!(files.snapshot(checkpoint.generation).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_invalidation_during_authorization_prevents_export() {
        for contended in [false, true] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = started(&receiver).await;
            let state_root = session.state_root.clone();
            let invalidating = Collector {
                client: loopback_client(),
                state_root: session.state_root.clone(),
                logs_endpoint: receiver.endpoint,
                authorize: async move |_: &Path| {
                    SessionFiles::new(&state_root, SESSION)
                        .unwrap()
                        .invalidate()
                        .unwrap();
                    Ok(authorization_for(REPOSITORY))
                },
            };
            let files = session.files();
            let held = contended.then(|| files.lock(Duration::from_secs(1)).unwrap());
            session.hook(&invalidating, "PreToolUse", &json!({})).await;
            drop(held);
            assert_eq!(receiver.requests().len(), 1, "contended: {contended}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_invalidation_after_preparation_prevents_transmission() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let collector = session.collector(&receiver);
        let files = session.files();
        prepared(&session, &collector)
            .await
            .send(&collector, &files)
            .await
            .unwrap();
        assert_eq!(receiver.requests().len(), 2);

        let lifecycle = prepared(&session, &collector).await;
        files.invalidate().unwrap();
        assert!(invalidated(&lifecycle.send(&collector, &files).await));
        assert_eq!(receiver.requests().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rebinding_cancels_prepared_exports_and_reauthorizes_for_the_new_generation() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let collector = session.collector(&receiver);
        let original = session.state().unwrap();
        append(&session.transcript, &assistant("msg_before", 1, 1));
        let stale = prepared(&session, &collector).await;

        let calls = Arc::new(AtomicUsize::new(0));
        let rebound = {
            let calls = Arc::clone(&calls);
            Collector {
                client: loopback_client(),
                state_root: session.state_root.clone(),
                logs_endpoint: receiver.endpoint,
                authorize: async move |_: &Path| {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(authorization_for("repository-b"))
                },
            }
        };
        session
            .hook(&rebound, "SessionStart", &json!({"source": "resume"}))
            .await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "a rebinding authorizes again after advancing the generation"
        );
        let rebound_state = session.state().unwrap();
        assert_eq!(rebound_state.binding.repository, "repository-b");
        assert!(rebound_state.generation > original.generation);
        assert_eq!(
            rebound_state.generation,
            session.files().generation().unwrap()
        );

        let exported = receiver.requests().len();
        assert!(invalidated(&stale.send(&collector, &session.files()).await));
        assert_eq!(receiver.requests().len(), exported);
        let starts = lifecycle_for(&receiver, "SessionStart");
        assert_eq!(starts.len(), 1);
        assert_eq!(
            text(&starts[0], "sce.repository.id").as_deref(),
            Some("repository-b")
        );

        session.hook(&collector, "Stop", &json!({})).await;
        assert!(message_ids(&receiver).is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_fallback_never_exports_under_an_incompatible_binding() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let checkpoint = session.state().unwrap();
        append(&session.transcript, &assistant("msg_before", 1, 1));
        let other = Collector {
            client: loopback_client(),
            state_root: session.state_root.clone(),
            logs_endpoint: receiver.endpoint,
            authorize: async |_: &Path| Ok(authorization_for("repository-b")),
        };

        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session.hook(&other, "PreToolUse", &json!({})).await;
        drop(held);
        assert_eq!(receiver.requests().len(), 1);
        assert!(files.generation().unwrap() > checkpoint.generation);
        assert_eq!(
            session.state(),
            Some(checkpoint.clone()),
            "the fallback never writes collection state"
        );
        assert!(files.snapshot(checkpoint.generation).is_none());

        session
            .hook(&session.collector(&receiver), "Stop", &json!({}))
            .await;
        assert!(message_ids(&receiver).is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_fallback_fails_closed_without_a_valid_checkpoint() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = Session::new();
        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        let generation = files.generation().unwrap();
        session
            .hook(&session.collector(&receiver), "PreToolUse", &json!({}))
            .await;
        drop(held);
        assert!(receiver.requests().is_empty(), "missing checkpoint");
        assert!(!session.state_file().exists());
        assert_eq!(files.generation().unwrap(), generation);

        for corrupt in [true, false] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = started(&receiver).await;
            let files = session.files();
            if corrupt {
                fs::write(session.state_file(), b"{not json").unwrap();
            } else {
                files.invalidate().unwrap();
            }
            let generation = files.generation().unwrap();
            let held = files.lock(Duration::from_secs(1)).unwrap();
            session
                .hook(&session.collector(&receiver), "PreToolUse", &json!({}))
                .await;
            drop(held);
            assert_eq!(receiver.requests().len(), 1, "corrupt: {corrupt}");
            assert_eq!(files.generation().unwrap(), generation);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn records_written_during_a_contended_denial_are_never_exported_after_restoration() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let collector = session.collector(&receiver);
        append(&session.transcript, &assistant("msg_denied", 1, 1));

        let files = session.files();
        let held = files.lock(Duration::from_secs(1)).unwrap();
        session
            .hook(&session.denied(&receiver), "Stop", &json!({}))
            .await;
        drop(held);
        session.hook(&collector, "Stop", &json!({})).await;
        append(&session.transcript, &assistant("msg_restored", 1, 1));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_restored"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_checkpoint_from_an_earlier_generation_is_never_loaded() {
        let receiver = Receiver::start(Reply::Ok).await;
        let session = started(&receiver).await;
        let collector = session.collector(&receiver);
        append(&session.transcript, &assistant("msg_stale", 1, 1));
        let stale = session.state().unwrap();

        session.files().invalidate().unwrap();
        assert_eq!(
            session.state(),
            Some(stale.clone()),
            "a lockless invalidation leaves the state file in place"
        );
        session.hook(&collector, "Stop", &json!({})).await;
        assert!(message_ids(&receiver).is_empty());
        assert!(session.state().unwrap().generation > stale.generation);

        append(&session.transcript, &assistant("msg_after", 1, 1));
        session.hook(&collector, "Stop", &json!({})).await;
        assert_eq!(message_ids(&receiver), ["msg_after"]);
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

    fn replace(path: &Path, kind: Replacement, outside: &Path) {
        fs::remove_file(path).unwrap();
        match kind {
            Replacement::Symlink => std::os::unix::fs::symlink(outside, path).unwrap(),
            Replacement::Fifo => fifo(path),
            Replacement::Directory => fs::create_dir(path).unwrap(),
        }
    }

    fn restore(path: &Path, contents: &[u8]) {
        if path.is_dir() {
            fs::remove_dir(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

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

    fn bounded_stop(session: &Session, receiver: &Receiver, fifo: &Path) {
        bounded(fifo, || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(session.hook(&session.collector(receiver), "Stop", &json!({})));
        });
    }

    fn sorted(receiver: &Receiver) -> Vec<String> {
        let mut ids = message_ids(receiver);
        ids.sort();
        ids
    }

    fn strings(ids: &[&str]) -> Vec<String> {
        let mut ids: Vec<_> = ids.iter().map(ToString::to_string).collect();
        ids.sort();
        ids
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tracked_transcript_replaced_by_a_non_regular_file_is_skipped_until_restored() {
        for kind in [
            Replacement::Symlink,
            Replacement::Fifo,
            Replacement::Directory,
        ] {
            let receiver = Receiver::start(Reply::Ok).await;
            let session = Session::new();
            let collector = session.collector(&receiver);
            session
                .hook(&collector, "UserPromptSubmit", &json!({}))
                .await;
            let swapped = session.subagent_transcript("swapped");
            let steady = session.subagent_transcript("steady");
            append(&session.transcript, &assistant("main_1", 1, 1));
            append(&swapped, &assistant("swapped_1", 1, 1));
            append(&steady, &assistant("steady_1", 1, 1));
            session.hook(&collector, "Stop", &json!({})).await;
            let tracked = session.state().unwrap();
            assert_ne!(tracked.subagents["swapped"], Cursor::default());

            let contents = fs::read(&swapped).unwrap();
            let outside = session.project.join("outside.jsonl");
            fs::write(&outside, &contents).unwrap();
            append(&outside, &assistant("outside_1", 1, 1));
            replace(&swapped, kind, &outside);
            append(&session.transcript, &assistant("main_2", 1, 1));
            append(&steady, &assistant("steady_2", 1, 1));

            let started = Instant::now();
            bounded_stop(&session, &receiver, &swapped);
            assert!(started.elapsed() < FIFO_DEADLINE, "{kind:?}");
            assert_eq!(
                sorted(&receiver),
                strings(&["main_1", "swapped_1", "steady_1", "main_2", "steady_2"]),
                "{kind:?}"
            );
            let skipped = session.state().unwrap();
            assert_eq!(
                skipped.subagents["swapped"], tracked.subagents["swapped"],
                "{kind:?}: an invalid source keeps its cursor"
            );
            assert_ne!(skipped.subagents["steady"], tracked.subagents["steady"]);
            assert_ne!(skipped.main, tracked.main);

            restore(&swapped, &contents);
            append(&swapped, &assistant("swapped_2", 1, 1));
            session.hook(&collector, "Stop", &json!({})).await;
            assert_eq!(
                sorted(&receiver),
                strings(&[
                    "main_1",
                    "swapped_1",
                    "steady_1",
                    "main_2",
                    "steady_2",
                    "swapped_2"
                ]),
                "{kind:?}: a restored source resumes from its cursor"
            );
        }
    }

    #[test]
    fn read_source_rejects_non_regular_files_without_consuming_budget() {
        let dir = tempfile::tempdir().unwrap();
        let regular = dir.path().join("regular.jsonl");
        append(&regular, &assistant("regular_1", 1, 1));
        let link = dir.path().join("link.jsonl");
        std::os::unix::fs::symlink(&regular, &link).unwrap();
        let pipe = dir.path().join("pipe.jsonl");
        fifo(&pipe);
        let directory = dir.path().join("directory.jsonl");
        fs::create_dir(&directory).unwrap();
        let binding = binding(REPOSITORY, "workspace-1", "user-1");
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
