use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::logs::v1::LogRecord;
use serde_json::{Map, Value};

use crate::services::auth_command::authorized_repository_credential_with;
use crate::services::config::resolver::resolve_observability_runtime_config;
use crate::services::default_paths::{enclosing_repository_root, resolve_state_data_root};
use crate::services::hooks::claude_model_resolver::{
    claude_subagent_id, claude_subagent_transcript_path, claude_subagents_dir,
};
use crate::services::managed_telemetry::repository::repository_id_for;
use crate::services::managed_telemetry::trace_export::pinned_http_client;
use crate::services::managed_telemetry::{
    auth_db_present, select_mode, ManagedBearerToken, ManagedTelemetryMode,
    MANAGED_OTLP_LOGS_ENDPOINT,
};
use crate::services::observability::traits::Logger;
use crate::services::telemetry_credential_storage::load_repository_telemetry_credential;

use super::checkpoint::{
    Binding, CollectionState, Cursor, SessionFiles, SessionLock, LOCK_TIMEOUT, MAX_SUBAGENTS,
};
use super::error::{CheckpointError, TelemetryError};
use super::export::{
    boolean, encoded_size, export, int, model_field, name_field, request_budget, text, token_field,
    FieldRule, Scope,
};
use super::transcript::{end_cursor, read_source, Budget, Source, MAX_READ_BYTES};

pub(super) const LIFECYCLE_EVENT: &str = "claude_code.hook";
pub(super) const MAX_RECORDS_PER_EXPORT: usize = 512;
pub(super) const MAX_DISCOVERY_ENTRIES: usize = 4 * 1024;
const SKIPPED_EVENT_ID: &str = "sce.claude_telemetry.skipped";
const UNTRACKED_EVENT_ID: &str = "sce.claude_telemetry.subagents_untracked";
const MODIFIED_SLACK_MS: i64 = 2_000;
const SKILL_TOOL: &str = "Skill";

pub(crate) const OBSERVED_EVENTS: [&str; 14] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    PERMISSION_DENIED,
    POST_MODEL_SWITCH,
    PRE_COMPACT,
    POST_COMPACT,
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "StopFailure",
    "SessionEnd",
];
const DRAIN_EVENTS: [&str; 6] = [
    "UserPromptSubmit",
    POST_COMPACT,
    "SubagentStop",
    "Stop",
    "StopFailure",
    "SessionEnd",
];
const SESSION_START: &str = "SessionStart";
const SESSION_END: &str = "SessionEnd";
const PERMISSION_DENIED: &str = "PermissionDenied";
const POST_MODEL_SWITCH: &str = "PostModelSwitch";
const PRE_COMPACT: &str = "PreCompact";
const POST_COMPACT: &str = "PostCompact";
const LIFECYCLE_FIELDS: [(&str, &str, FieldRule); 6] = [
    ("tool_name", "claude_code.tool.name", name_field),
    ("tool_use_id", "claude_code.tool.use_id", token_field),
    ("agent_id", "claude_code.agent.id", token_field),
    ("agent_type", "claude_code.agent.type", name_field),
    (
        "permission_mode",
        "claude_code.permission_mode",
        token_field,
    ),
    ("prompt_id", "claude_code.prompt.id", token_field),
];
const EVENT_FIELDS: [(&str, &str, &str, FieldRule); 10] = [
    (
        SESSION_START,
        "source",
        "claude_code.session.source",
        token_field,
    ),
    (SESSION_START, "model", "claude_code.model", model_field),
    (
        SESSION_END,
        "reason",
        "claude_code.session.end_reason",
        token_field,
    ),
    (
        "StopFailure",
        "error",
        "claude_code.error.type",
        token_field,
    ),
    (
        POST_MODEL_SWITCH,
        "from_model",
        "claude_code.model_switch.from_model",
        model_field,
    ),
    (
        POST_MODEL_SWITCH,
        "to_model",
        "claude_code.model_switch.to_model",
        model_field,
    ),
    (
        POST_MODEL_SWITCH,
        "requested_model",
        "claude_code.model_switch.requested_model",
        model_field,
    ),
    (
        POST_MODEL_SWITCH,
        "source",
        "claude_code.model_switch.source",
        token_field,
    ),
    (
        PRE_COMPACT,
        "trigger",
        "claude_code.compaction.trigger",
        token_field,
    ),
    (
        POST_COMPACT,
        "trigger",
        "claude_code.compaction.trigger",
        token_field,
    ),
];
const EVENT_COUNTS: [(&str, &str, &str); 3] = [
    (
        SESSION_START,
        "seconds_since_last_response",
        "claude_code.session.seconds_since_last_response",
    ),
    (
        SESSION_START,
        "context_tokens",
        "claude_code.context.tokens",
    ),
    (
        POST_MODEL_SWITCH,
        "context_tokens",
        "claude_code.context.tokens",
    ),
];
const EVENT_FLAGS: [(&str, &str, &str); 2] = [
    (
        SESSION_START,
        "prompt_cache_likely_expired",
        "claude_code.prompt_cache.likely_expired",
    ),
    (
        POST_MODEL_SWITCH,
        "prompt_cache_warm",
        "claude_code.prompt_cache.warm",
    ),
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

pub(crate) async fn observe_hook<A, L>(
    collector: &Collector<A>,
    payload: &str,
    project_dir: Option<&str>,
    logger: Option<&L>,
) where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    L: Logger,
{
    if let Err(error) = observe(collector, payload, project_dir, logger).await {
        if let Some(logger) = logger {
            logger.debug(SKIPPED_EVENT_ID, &error.to_string(), &[], None);
        }
    }
}

pub(super) struct HookInput {
    event: &'static str,
    session_id: String,
    transcript_path: Option<PathBuf>,
    agent_id: Option<String>,
    payload: Map<String, Value>,
}

impl HookInput {
    pub(super) fn parse(payload: &str) -> Result<Option<Self>, TelemetryError> {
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
            agent_id: text("agent_id").and_then(|id| token_field(&id)),
            payload,
        }))
    }

    fn field(&self, name: &str) -> Option<&str> {
        self.payload.get(name).and_then(Value::as_str)
    }

    fn lifecycle_record(&self, scope: &Scope<'_>) -> LogRecord {
        let mut attributes = vec![text("claude_code.hook.event", self.event.to_string())];
        for (field, key, parse) in LIFECYCLE_FIELDS {
            if let Some(value) = self.field(field).and_then(parse) {
                attributes.push(text(key, value));
            }
        }
        for (_, field, key, parse) in EVENT_FIELDS
            .into_iter()
            .filter(|(event, ..)| *event == self.event)
        {
            if let Some(value) = self.field(field).and_then(parse) {
                attributes.push(text(key, value));
            }
        }
        for (_, field, key) in EVENT_COUNTS
            .into_iter()
            .filter(|(event, ..)| *event == self.event)
        {
            if let Some(value) = self.payload.get(field).and_then(Value::as_u64) {
                attributes.push(int(key, value));
            }
        }
        for (_, field, key) in EVENT_FLAGS
            .into_iter()
            .filter(|(event, ..)| *event == self.event)
        {
            if let Some(value) = self.payload.get(field).and_then(Value::as_bool) {
                attributes.push(boolean(key, value));
            }
        }
        if self.event != PERMISSION_DENIED {
            if let Some(level) = self
                .payload
                .get("effort")
                .and_then(|effort| effort.get("level"))
                .and_then(Value::as_str)
                .and_then(token_field)
            {
                attributes.push(text("claude_code.effort.level", level));
            }
            if self.field("tool_name") == Some(SKILL_TOOL) {
                if let Some(skill) = self
                    .payload
                    .get("tool_input")
                    .and_then(|input| input.get("skill"))
                    .and_then(Value::as_str)
                    .and_then(name_field)
                {
                    attributes.push(text("claude_code.skill.name", skill));
                }
            }
        }
        scope.record(
            LIFECYCLE_EVENT,
            SystemTime::now(),
            uuid::Uuid::now_v7().to_string(),
            attributes,
        )
    }
}

async fn observe<A, L>(
    collector: &Collector<A>,
    payload: &str,
    project_dir: Option<&str>,
    logger: Option<&L>,
) -> Result<(), TelemetryError>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    L: Logger,
{
    let Some(input) = HookInput::parse(payload)? else {
        return Ok(());
    };
    let files = SessionFiles::new(&collector.state_root, &input.session_id)?;
    let project_root = project_dir.and_then(|dir| enclosing_repository_root(Path::new(dir)));
    match prepare(collector, &input, &files, project_root, logger).await? {
        Some(lifecycle) => lifecycle.send(collector, &files).await,
        None => Ok(()),
    }
}

impl<A> Collector<A>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
{
    async fn authorization(
        &self,
        project_root: Option<&Path>,
    ) -> Result<Authorization, TelemetryError> {
        match project_root {
            Some(project_root) => (self.authorize)(project_root).await,
            None => Err(TelemetryError::NoRepository),
        }
    }
}

pub(super) struct Lifecycle {
    generation: u64,
    bearer: ManagedBearerToken,
    record: LogRecord,
}

impl Lifecycle {
    fn new(input: &HookInput, generation: u64, authorization: Authorization) -> Self {
        let scope = Scope {
            session_id: &input.session_id,
            binding: &authorization.binding,
        };
        Self {
            generation,
            record: input.lifecycle_record(&scope),
            bearer: authorization.bearer,
        }
    }

    pub(super) async fn send<A>(
        self,
        collector: &Collector<A>,
        files: &SessionFiles,
    ) -> Result<(), TelemetryError> {
        if files.generation()? != self.generation {
            return Err(CheckpointError::Invalidated.into());
        }
        export(
            &collector.client,
            collector.logs_endpoint,
            &self.bearer,
            vec![self.record],
        )
        .await
        .map_err(TelemetryError::from)
    }
}

pub(super) async fn prepare<A, L>(
    collector: &Collector<A>,
    input: &HookInput,
    files: &SessionFiles,
    project_root: Option<&Path>,
    logger: Option<&L>,
) -> Result<Option<Lifecycle>, TelemetryError>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    L: Logger,
{
    if !files.has_lock() {
        if let Err(error) = collector.authorization(project_root).await {
            if !files.has_lock() {
                return Err(error);
            }
        }
    }
    match files.lock(LOCK_TIMEOUT) {
        Ok(lock) => synchronize(collector, input, lock, project_root, logger).await,
        Err(CheckpointError::LockTimedOut) => contended(collector, input, files, project_root)
            .await
            .map(Some),
        Err(error) => Err(error.into()),
    }
}

async fn contended<A>(
    collector: &Collector<A>,
    input: &HookInput,
    files: &SessionFiles,
    project_root: Option<&Path>,
) -> Result<Lifecycle, TelemetryError>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
{
    let generation = files.generation()?;
    let authorization = match collector.authorization(project_root).await {
        Ok(authorization) => authorization,
        Err(error) => {
            files.invalidate()?;
            return Err(error);
        }
    };
    let state = files
        .snapshot(generation)
        .ok_or(CheckpointError::LockTimedOut)?;
    if state.binding != authorization.binding {
        files.invalidate()?;
        return Err(CheckpointError::Invalidated.into());
    }
    Ok(Lifecycle::new(input, generation, authorization))
}

async fn authorize_locked<A>(
    collector: &Collector<A>,
    lock: &mut SessionLock<'_>,
    project_root: Option<&Path>,
) -> Result<Authorization, TelemetryError>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
{
    let authorization = collector.authorization(project_root).await;
    if authorization.is_err() {
        lock.invalidate()?;
    }
    authorization
}

async fn synchronize<A, L>(
    collector: &Collector<A>,
    input: &HookInput,
    mut lock: SessionLock<'_>,
    project_root: Option<&Path>,
    logger: Option<&L>,
) -> Result<Option<Lifecycle>, TelemetryError>
where
    A: AsyncFn(&Path) -> Result<Authorization, TelemetryError>,
    L: Logger,
{
    let mut authorization = authorize_locked(collector, &mut lock, project_root).await?;
    let current = match lock.load() {
        Some(state) if state.binding != authorization.binding => {
            lock.invalidate()?;
            authorization = authorize_locked(collector, &mut lock, project_root).await?;
            None
        }
        current => current,
    };

    let drains = DRAIN_EVENTS.contains(&input.event);
    let starts = input.event == SESSION_START;
    let session_end = input.event == SESSION_END;
    let transcript = match input.transcript_path.as_deref() {
        Some(transcript)
            if (drains || starts || input.agent_id.is_some())
                && !(session_end && current.is_none()) =>
        {
            transcript
        }
        _ => {
            if session_end {
                lock.remove()?;
            }
            return Ok(Some(Lifecycle::new(input, lock.generation, authorization)));
        }
    };
    let fresh = current.is_none();
    let mut state =
        current.unwrap_or_else(|| baseline(&authorization.binding, lock.generation, transcript));
    if !drains {
        if fresh {
            lock.save(&state)?;
        }
        return Ok(Some(Lifecycle::new(input, lock.generation, authorization)));
    }

    let scope = Scope {
        session_id: &input.session_id,
        binding: &authorization.binding,
    };
    let lifecycle = input.lifecycle_record(&scope);
    let request_bytes = request_budget().saturating_sub(encoded_size(&lifecycle));
    let mut budget = Budget {
        read_bytes: MAX_READ_BYTES,
        records: MAX_RECORDS_PER_EXPORT - 1,
        request_bytes,
        record_bytes: request_bytes,
    };
    let mut records = vec![lifecycle];
    let discovery = discover(&mut state, transcript, &input.session_id);
    if let Some(logger) = logger.filter(|_| discovery.untracked > 0 || discovery.truncated) {
        logger.warn(
            UNTRACKED_EVENT_ID,
            &format!(
                "{} subagent transcript(s) exceed the {MAX_SUBAGENTS}-source limit; \
                 directory scan truncated: {}",
                discovery.untracked, discovery.truncated
            ),
            &[],
            None,
        );
    }
    let advanced = collect(&state, &scope, transcript, &mut budget, &mut records);
    if !lock.is_current()? {
        lock.remove()?;
        return Err(CheckpointError::Invalidated.into());
    }
    let exported = export(
        &collector.client,
        collector.logs_endpoint,
        &authorization.bearer,
        records,
    )
    .await
    .map_err(TelemetryError::from);
    if session_end {
        lock.remove()?;
    } else {
        lock.save(if exported.is_ok() { &advanced } else { &state })?;
    }
    exported.map(|()| None)
}

fn baseline(binding: &Binding, generation: u64, transcript: &Path) -> CollectionState {
    CollectionState {
        binding: binding.clone(),
        generation,
        not_before_unix_ms: unix_millis(),
        main: end_cursor(transcript),
        subagents: BTreeMap::new(),
    }
}

#[derive(Default)]
struct Discovery {
    untracked: usize,
    truncated: bool,
}

/// Tracks every regular `agent-<agent-id>.jsonl` file in the session's
/// subagents directory, and forgets tracked sources that were never read and
/// whose transcript no longer exists. Transcripts last modified well before
/// `not_before_unix_ms` cannot hold eligible records and are left untracked
/// until they change, so historical transcripts never consume capacity.
fn discover(state: &mut CollectionState, transcript: &Path, session_id: &str) -> Discovery {
    state.subagents.retain(|agent_id, cursor| {
        *cursor != Cursor::default()
            || claude_subagent_transcript_path(transcript, session_id, agent_id)
                .is_some_and(|path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file()))
    });
    let mut discovery = Discovery::default();
    let Some(mut entries) =
        claude_subagents_dir(transcript, session_id).and_then(|dir| fs::read_dir(dir).ok())
    else {
        return discovery;
    };
    for entry in entries.by_ref().take(MAX_DISCOVERY_ENTRIES).flatten() {
        let name = entry.file_name();
        let Some(agent_id) = name.to_str().and_then(claude_subagent_id) else {
            continue;
        };
        if state.subagents.contains_key(agent_id) || token_field(agent_id).is_none() {
            continue;
        }
        let eligible = entry
            .metadata()
            .is_ok_and(|meta| meta.is_file() && !modified_before(&meta, state.not_before_unix_ms));
        if !eligible {
            continue;
        }
        if state.subagents.len() < MAX_SUBAGENTS {
            state
                .subagents
                .insert(agent_id.to_string(), Cursor::default());
        } else {
            discovery.untracked += 1;
        }
    }
    discovery.truncated = entries.next().is_some();
    discovery
}

fn modified_before(metadata: &fs::Metadata, not_before_unix_ms: i64) -> bool {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .is_some_and(|modified| modified.saturating_add(MODIFIED_SLACK_MS) < not_before_unix_ms)
}

fn collect(
    state: &CollectionState,
    scope: &Scope<'_>,
    transcript: &Path,
    budget: &mut Budget,
    records: &mut Vec<LogRecord>,
) -> CollectionState {
    let mut advanced = state.clone();
    let mut read = |path: &Path, agent_id: Option<&str>, cursor| {
        if budget.exhausted() {
            return cursor;
        }
        let source = Source {
            path,
            agent_id,
            cursor,
            not_before_unix_ms: state.not_before_unix_ms,
        };
        read_source(&source, scope, budget, records).unwrap_or(cursor)
    };

    advanced.main = read(transcript, None, state.main);
    for (agent_id, cursor) in &state.subagents {
        if let Some(path) = claude_subagent_transcript_path(transcript, scope.session_id, agent_id)
        {
            let next = read(&path, Some(agent_id), *cursor);
            advanced.subagents.insert(agent_id.clone(), next);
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
