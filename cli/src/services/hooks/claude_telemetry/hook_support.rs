use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::services::managed_telemetry::claude_helper::repository_id_for;
use crate::services::observability::traits::NoopLogger;
use crate::services::telemetry_credential_storage::{TelemetryCredential, TelemetryIdentity};

use super::gate::{CredentialSource, TelemetryRuntime};
use super::hook::observe_hook;
use super::sender::ExportEndpoints;
use super::test_support::append;

pub const SESSION: &str = "sess-hook";
pub const BEARER: &str = "bearer-secret-token";
pub const MODEL: &str = "claude-opus-4-5";
pub const REMOTE: &str = "https://github.com/acme/widgets.git";

#[derive(Clone, Debug)]
pub struct Captured {
    pub path: String,
    pub head: String,
    pub body: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reply {
    Ok,
    Status500,
    Stall,
}

pub struct Receiver {
    pub address: std::net::SocketAddr,
    captured: Arc<Mutex<Vec<Captured>>>,
}

impl Receiver {
    pub async fn start(reply: Reply) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let captured = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&captured);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let sink = Arc::clone(&sink);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0_u8; 8192];
                    let (head_end, length) = loop {
                        let Ok(read) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        if let Some(position) =
                            buffer.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            let head = String::from_utf8_lossy(&buffer[..position]).to_lowercase();
                            let length = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length:"))
                                .and_then(|value| value.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            break (position + 4, length);
                        }
                    };
                    while buffer.len() < head_end + length {
                        let Ok(read) = stream.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                    }
                    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                    let path = head
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .to_string();
                    sink.lock().expect("sink").push(Captured {
                        path,
                        head,
                        body: buffer[head_end..head_end + length].to_vec(),
                    });
                    let response = match reply {
                        Reply::Ok => "HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                        Reply::Status500 => {
                            "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        }
                        Reply::Stall => {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            return;
                        }
                    };
                    let _ = stream.write_all(response.as_bytes()).await;
                });
            }
        });
        Self { address, captured }
    }

    pub fn base(&self) -> String {
        format!("http://{}", self.address)
    }

    pub fn requests(&self) -> Vec<Captured> {
        self.captured.lock().expect("sink").clone()
    }

    pub fn traces(&self) -> Vec<ExportTraceServiceRequest> {
        self.requests()
            .iter()
            .filter(|request| request.path == "/v1/traces")
            .map(|request| {
                ExportTraceServiceRequest::decode(request.body.as_slice()).expect("traces")
            })
            .collect()
    }

    pub fn metrics(&self) -> Vec<ExportMetricsServiceRequest> {
        self.requests()
            .iter()
            .filter(|request| request.path == "/v1/metrics")
            .map(|request| {
                ExportMetricsServiceRequest::decode(request.body.as_slice()).expect("metrics")
            })
            .collect()
    }
}

pub struct FixtureCredentials {
    pub enrolled_repository: Option<String>,
    pub credential: Mutex<Option<TelemetryCredential>>,
}

pub fn credential(user: &str, workspace: &str, expires: u64) -> TelemetryCredential {
    TelemetryCredential {
        token: BEARER.to_string(),
        accessor: "accessor".to_string(),
        expires_at_unix_seconds: expires,
        identity: TelemetryIdentity {
            user_id: user.to_string(),
            workspace_id: workspace.to_string(),
        },
    }
}

impl CredentialSource for FixtureCredentials {
    async fn credential(&self, project_root: &Path) -> Option<TelemetryCredential> {
        let enrolled = self.enrolled_repository.clone();
        let credential = self.credential.lock().expect("credential").clone();
        crate::services::auth_command::authorized_repository_credential_with(
            project_root.to_path_buf(),
            || true,
            repository_id_for,
            move |repository_id| async move {
                Ok(credential
                    .filter(|_| enrolled.as_deref() == Some(repository_id.as_str()))
                    .filter(|credential| {
                        credential.expires_at_unix_seconds > super::gate::current_unix_seconds()
                    }))
            },
        )
        .await
    }
}

pub fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub repo: PathBuf,
    pub transcript: PathBuf,
    pub state_root: PathBuf,
    pub user_settings: PathBuf,
    pub managed_settings: PathBuf,
    pub global_config: PathBuf,
    pub repository_id: String,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("src/nested")).expect("repo dirs");
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["remote", "add", "origin", REMOTE]);
        let transcript = root
            .join("claude/projects/p")
            .join(format!("{SESSION}.jsonl"));
        fs::create_dir_all(transcript.parent().expect("parent")).expect("transcript dir");
        fs::write(&transcript, "").expect("transcript");
        let global_config = root.join("global-config.json");
        fs::write(&global_config, r#"{"telemetry":{"enabled":true}}"#).expect("config");
        let repository_id = repository_id_for(&repo).expect("repository id");
        Self {
            state_root: root.join("state"),
            user_settings: root.join("claude-home/settings.json"),
            managed_settings: root.join("managed-settings.json"),
            global_config,
            repository_id,
            repo,
            transcript,
            dir,
        }
    }

    pub fn runtime(
        &self,
        receiver: &Receiver,
        marker: Option<&str>,
    ) -> TelemetryRuntime<FixtureCredentials> {
        TelemetryRuntime {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_millis(500))
                .timeout(Duration::from_secs(1))
                .no_proxy()
                .tls_certs_only(Vec::new())
                .build()
                .expect("client"),
            endpoints: ExportEndpoints::at_base(&receiver.base()),
            state_root: self.state_root.clone(),
            activation_marker: marker.map(str::to_string),
            user_settings: Some(self.user_settings.clone()),
            managed_settings: self.managed_settings.clone(),
            global_config: Some(self.global_config.clone()),
            credentials: FixtureCredentials {
                enrolled_repository: Some(self.repository_id.clone()),
                credential: Mutex::new(Some(credential("user_a", "workspace_a", u64::MAX / 2))),
            },
        }
    }

    pub fn payload(&self, event: &str, extra: &Value) -> String {
        let mut payload = json!({
            "hook_event_name": event,
            "session_id": SESSION,
            "cwd": self.repo.to_string_lossy(),
            "transcript_path": self.transcript.to_string_lossy(),
        });
        if let (Some(target), Some(source)) = (payload.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
        payload.to_string()
    }

    pub fn project_dir(&self) -> String {
        self.repo.to_string_lossy().to_string()
    }

    pub async fn fire<C: CredentialSource>(
        &self,
        runtime: &TelemetryRuntime<C>,
        event: &str,
        extra: Value,
    ) {
        observe_hook(
            runtime,
            &self.payload(event, &extra),
            Some(&self.project_dir()),
            None::<&NoopLogger>,
        )
        .await;
    }

    pub fn append_turn(&self, offset_seconds: i64, prompt_id: &str, text: &str) {
        let at = |extra: i64| {
            (chrono::Utc::now() + chrono::Duration::seconds(offset_seconds + extra))
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
        };
        let user = json!({
            "type": "user",
            "timestamp": at(0),
            "promptId": prompt_id,
            "message": {"role": "user", "content": [{"type": "text", "text": text}]},
        });
        let assistant = json!({
            "type": "assistant",
            "timestamp": at(1),
            "requestId": format!("req_{prompt_id}"),
            "message": {
                "role": "assistant",
                "model": MODEL,
                "content": [{"type": "text", "text": "reply"}],
                "usage": super::test_support::full_usage(11, 5, 0, 0),
            },
        });
        append(&self.transcript, &format!("{user}\n{assistant}\n"));
    }

    pub fn session_state_exists(&self) -> bool {
        self.state_root
            .join("sce/claude-telemetry")
            .join(SESSION)
            .exists()
    }
}
