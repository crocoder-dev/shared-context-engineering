use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use opentelemetry::logs::AnyValue;
use opentelemetry::Key;
use serde_json::{Map, Value};

use crate::services::auth_command::authorized_repository_credential_with;
use crate::services::config::resolver::resolve_observability_runtime_config;
use crate::services::default_paths::{enclosing_repository_root, resolve_state_data_root};
use crate::services::hooks::claude_model_resolver::claude_subagent_transcript_path;
use crate::services::managed_telemetry::repository::repository_id_for;
use crate::services::managed_telemetry::trace_export::pinned_http_client;
use crate::services::managed_telemetry::{
    auth_db_present, select_mode, ManagedBearerToken, ManagedTelemetryMode,
    MANAGED_OTLP_LOGS_ENDPOINT,
};
use crate::services::observability::traits::Logger;
use crate::services::telemetry_credential_storage::load_repository_telemetry_credential;

use super::checkpoint::{Binding, CollectionState, SessionFiles, LOCK_TIMEOUT};
use super::error::TelemetryError;
use super::export::{export, identifier, Observation};
use super::transcript::{read_usage, Source};

pub(super) const LIFECYCLE_EVENT: &str = "claude_code.hook";
pub(super) const MAX_RECORDS_PER_EXPORT: usize = 512;
const SKIPPED_EVENT_ID: &str = "sce.claude_telemetry.skipped";

const OBSERVED_EVENTS: [&str; 9] = [
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "StopFailure",
    "SessionEnd",
];
const SESSION_END: &str = "SessionEnd";
const LIFECYCLE_FIELDS: [(&str, &str); 4] = [
    ("tool_name", "claude_code.tool.name"),
    ("tool_use_id", "claude_code.tool.use_id"),
    ("agent_id", "claude_code.agent.id"),
    ("agent_type", "claude_code.agent.type"),
];

pub(crate) struct Authorization {
    pub(crate) binding: Binding,
    pub(crate) bearer: ManagedBearerToken,
}

pub(crate) struct Collector<A> {
    pub(crate) client: reqwest::Client,
    pub(crate) state_root: PathBuf,
    pub(crate) logs_endpoint: &'static str,
    pub(crate) authorize: A,
}

/// The production collector: SCE state root, the pinned managed logs
/// endpoint, and the existing consent, repository, and credential services.
pub(crate) fn managed_collector(
) -> Option<Collector<impl AsyncFn(&Path) -> Result<Authorization, TelemetryError>>> {
    Some(Collector {
        client: pinned_http_client().ok()?,
        state_root: resolve_state_data_root().ok()?,
        logs_endpoint: MANAGED_OTLP_LOGS_ENDPOINT,
        authorize: authorize_repository,
    })
}

async fn authorize_repository(project_root: &Path) -> Result<Authorization, TelemetryError> {
    let config = resolve_observability_runtime_config(project_root)
        .map_err(|_| TelemetryError::PolicyUnavailable)?;
    if !config.validation_errors.is_empty() {
        return Err(TelemetryError::PolicyUnavailable);
    }
    if !config.access_policy.telemetry_enabled() {
        return Err(TelemetryError::TelemetryDisabled);
    }
    let repository_id =
        repository_id_for(project_root).ok_or(TelemetryError::RepositoryUnidentified)?;
    let bound_repository_id = repository_id.clone();
    let credential = authorized_repository_credential_with(
        project_root.to_path_buf(),
        auth_db_present,
        move |_: &Path| Some(bound_repository_id),
        load_repository_telemetry_credential,
    )
    .await
    .ok_or(TelemetryError::CredentialUnavailable)?;
    let binding = Binding {
        repository: repository_id,
        workspace: credential.identity.workspace_id.clone(),
        user: credential.identity.user_id.clone(),
    };
    match select_mode(Some(credential), unix_seconds()) {
        ManagedTelemetryMode::Managed { bearer, .. } => Ok(Authorization { binding, bearer }),
        ManagedTelemetryMode::Noop => Err(TelemetryError::CredentialUnavailable),
    }
}

/// Collects and exports observations for one hook invocation. It never fails:
/// every error is logged at debug level and the hook result is unaffected.
pub(crate) async fn observe_hook<A, L>(
    collector: &Collector<A>,
    payload: &str,
    project_dir: Option<&str>,
    logger: Option<&L>,
) where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    L: Logger,
{
    if let Err(error) = observe(collector, payload, project_dir).await {
        if let Some(logger) = logger {
            logger.debug(SKIPPED_EVENT_ID, &error.to_string(), &[], None);
        }
    }
}

struct HookInput {
    event: &'static str,
    session_id: String,
    transcript_path: Option<PathBuf>,
    agent_id: Option<String>,
    payload: Map<String, Value>,
}

impl HookInput {
    fn parse(payload: &str) -> Result<Option<Self>, TelemetryError> {
        let Ok(Value::Object(payload)) = serde_json::from_str(payload) else {
            return Err(TelemetryError::InvalidPayload("not a JSON object"));
        };
        let text = |field: &str| {
            payload
                .get(field)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let Some(event) = text("hook_event_name")
            .and_then(|name| OBSERVED_EVENTS.into_iter().find(|known| *known == name))
        else {
            return Ok(None);
        };
        let session_id =
            text("session_id").ok_or(TelemetryError::InvalidPayload("missing session_id"))?;
        Ok(Some(Self {
            event,
            session_id,
            transcript_path: text("transcript_path").map(PathBuf::from),
            agent_id: text("agent_id"),
            payload,
        }))
    }

    fn lifecycle_observation(&self) -> Observation {
        let mut attributes = vec![
            (
                Key::from_static_str("sce.observation.id"),
                AnyValue::from(uuid::Uuid::now_v7().to_string()),
            ),
            (
                Key::from_static_str("claude_code.hook.event"),
                AnyValue::from(self.event),
            ),
        ];
        for (field, key) in LIFECYCLE_FIELDS {
            if let Some(value) = self
                .payload
                .get(field)
                .and_then(Value::as_str)
                .and_then(identifier)
            {
                attributes.push((Key::from_static_str(key), value));
            }
        }
        Observation {
            event_name: LIFECYCLE_EVENT,
            time: Some(SystemTime::now()),
            attributes,
        }
    }
}

async fn observe<A>(
    collector: &Collector<A>,
    payload: &str,
    project_dir: Option<&str>,
) -> Result<(), TelemetryError>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
{
    let Some(input) = HookInput::parse(payload)? else {
        return Ok(());
    };
    let files = SessionFiles::new(&collector.state_root, &input.session_id)?;
    let authorization = match project_dir.and_then(|dir| enclosing_repository_root(Path::new(dir)))
    {
        Some(project_root) => (collector.authorize)(project_root).await,
        None => Err(TelemetryError::NoRepository),
    };
    let authorization = match authorization {
        Ok(authorization) => authorization,
        Err(error) => {
            files.forget();
            return Err(error);
        }
    };

    let mut observations = vec![input.lifecycle_observation()];
    let lock = files.lock(LOCK_TIMEOUT);
    let checkpoint = match (&lock, input.transcript_path.as_deref()) {
        (Ok(lock), Some(transcript)) => {
            let loaded = lock
                .load()
                .filter(|state| state.binding == authorization.binding);
            let session_end = input.event == SESSION_END;
            if loaded.is_none() && session_end {
                None
            } else {
                let mut state = loaded.unwrap_or_else(|| baseline(&authorization, transcript));
                if let Some(agent_id) = input.agent_id.as_deref() {
                    state.track_subagent(agent_id);
                }
                let advanced = collect(&state, &input.session_id, transcript, &mut observations);
                Some((state, advanced))
            }
        }
        _ => None,
    };

    let identity = [
        (
            Key::from_static_str("session.id"),
            AnyValue::from(input.session_id.clone()),
        ),
        (
            Key::from_static_str("sce.repository.id"),
            AnyValue::from(authorization.binding.repository.clone()),
        ),
    ];
    let exported = export(
        collector.client.clone(),
        collector.logs_endpoint,
        &authorization.bearer,
        &identity,
        &observations,
    )
    .await;

    if input.event == SESSION_END {
        files.forget();
    } else if let (Ok(lock), Some((state, advanced))) = (lock, checkpoint) {
        lock.save(if exported.is_ok() { &advanced } else { &state })?;
    }
    exported.map_err(TelemetryError::from)
}

fn baseline(authorization: &Authorization, transcript: &Path) -> CollectionState {
    CollectionState {
        binding: authorization.binding.clone(),
        not_before_unix_ms: unix_millis(),
        main_offset: std::fs::metadata(transcript).map_or(0, |metadata| metadata.len()),
        subagent_offsets: std::collections::BTreeMap::new(),
    }
}

/// Reads every tracked transcript from its checkpoint. A transcript that
/// cannot be read keeps its checkpoint and is retried by a later hook.
fn collect(
    state: &CollectionState,
    session_id: &str,
    transcript: &Path,
    observations: &mut Vec<Observation>,
) -> CollectionState {
    let mut advanced = state.clone();
    let mut read = |path: &Path, agent_id: Option<&str>, offset: u64| {
        let remaining = MAX_RECORDS_PER_EXPORT.saturating_sub(observations.len() - 1);
        let source = Source {
            path,
            session_id,
            agent_id,
            offset,
            not_before_unix_ms: state.not_before_unix_ms,
        };
        match read_usage(&source, remaining) {
            Ok(window) => {
                observations.extend(window.observations);
                window.next_offset
            }
            Err(_) => offset,
        }
    };

    advanced.main_offset = read(transcript, None, state.main_offset);
    for (agent_id, offset) in &state.subagent_offsets {
        if let Some(path) = claude_subagent_transcript_path(transcript, session_id, agent_id) {
            let next = read(&path, Some(agent_id), *offset);
            advanced.subagent_offsets.insert(agent_id.clone(), next);
        }
    }
    advanced
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}
