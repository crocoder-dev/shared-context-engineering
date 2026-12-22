use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{to_string as serialize_to_json, Value};

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::{
    AgentObservation, ExecutionObservationInsert, InsertMessageInsert, InsertPartInsert,
    MessageRole, PartType, ToolCallId,
};
use crate::services::patch::{load_patch_from_json, parse_patch as parse_patch_from_text};

use super::claude_model_resolver;
use super::claude_transforms::{
    claude_patch_evidence, transform_claude_event, ClaudePatchEnrichment, ClaudePatchEvidence,
    ConversationEvent,
};
use super::opencode_execution::{parse_opencode_execution_item, OpenCodeExecutionItemError};
use super::opencode_lifecycle::{parse_opencode_lifecycle_item, OpenCodeLifecycleItemError};
use super::runtime::{
    current_unix_time_ms, open_agent_trace_db_for_hook_runtime,
    prefixed_conversation_trace_session_id, read_hook_stdin, PayloadValidationError,
    NORMALIZED_CONVERSATION_TRACE_TOOL_NAMES, PI_TOOL_NAME,
};
use super::tool_call_part::{pi_tool_call_event, unidentified_batch_item_count};

const CONVERSATION_TRACE_MESSAGE_UPDATED: &str = "message";
const CONVERSATION_TRACE_MESSAGE_PART_UPDATED: &str = "message.part";
const CONVERSATION_TRACE_EXECUTION: &str = "execution";
const CONVERSATION_TRACE_LIFECYCLE: &str = "lifecycle";
const CONVERSATION_TRACE_FAIL_OPEN_OUTPUT: &str =
    "conversation-trace hook intake failed open; error logged.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationTracePayload {
    pub attempted_count: usize,
    pub message_updated: ConversationTraceMessageBatch,
    pub message_part_updated: ConversationTracePartBatch,
    pub execution: ConversationTraceExecutionBatch,
    pub lifecycle: ConversationTraceLifecycleBatch,
    pub skipped: Vec<SkippedConversationTracePayload>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationTraceMessageBatch {
    pub inserts: Vec<InsertMessageInsert>,
    pub skipped: Vec<SkippedConversationTracePayload>,
    diagnostic_session_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConversationTracePartBatch {
    pub inserts: Vec<InsertPartInsert>,
    pub skipped: Vec<SkippedConversationTracePayload>,
    diagnostic_session_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct ConversationTraceExecutionBatch {
    pub inserts: Vec<ExecutionObservationInsert>,
    pub skipped: Vec<SkippedConversationTracePayload>,
    diagnostic_session_id: Option<String>,
}

impl ConversationTraceExecutionBatch {
    fn push(
        &mut self,
        index: usize,
        session_id: Option<String>,
        parsed: std::result::Result<ExecutionObservationInsert, OpenCodeExecutionItemError>,
    ) {
        match parsed {
            Ok(input) => {
                if self.diagnostic_session_id.is_none() {
                    self.diagnostic_session_id = session_id;
                }
                self.inserts.push(input);
            }
            Err(error) => self.skipped.push(SkippedConversationTracePayload {
                index,
                reason: error.to_string(),
                session_id,
            }),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Default)]
pub struct ConversationTraceLifecycleBatch {
    pub inserts: Vec<AgentObservation>,
    pub skipped: Vec<SkippedConversationTracePayload>,
}

impl ConversationTraceLifecycleBatch {
    fn push(
        &mut self,
        index: usize,
        session_id: Option<String>,
        parsed: std::result::Result<AgentObservation, OpenCodeLifecycleItemError>,
    ) {
        match parsed {
            Ok(input) => self.inserts.push(input),
            Err(error) => self.skipped.push(SkippedConversationTracePayload {
                index,
                reason: error.to_string(),
                session_id,
            }),
        }
    }

    fn is_empty(&self) -> bool {
        self.inserts.is_empty() && self.skipped.is_empty()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SkippedConversationTracePayload {
    pub index: usize,
    pub reason: String,
    pub session_id: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ConversationTracePersistenceSummary {
    attempted: usize,
    persisted_messages: usize,
    persisted_parts: usize,
    persisted_executions: usize,
    persisted_lifecycle: Option<usize>,
    skipped: usize,
}

impl ConversationTracePersistenceSummary {
    fn render(&self) -> String {
        let lifecycle = self
            .persisted_lifecycle
            .map(|persisted| format!(", persisted_lifecycle={persisted}"))
            .unwrap_or_default();
        format!(
            "conversation-trace hook persisted mixed payload batch to AgentTraceDb: attempted={}, persisted_messages={}, persisted_parts={}, skipped={}, persisted_executions={}{lifecycle}.",
            self.attempted,
            self.persisted_messages,
            self.persisted_parts,
            self.skipped,
            self.persisted_executions
        )
    }
}
pub(crate) async fn run_conversation_trace_subcommand<
    L: crate::services::observability::traits::Logger,
>(
    repository_root: &Path,
    logger: Option<&L>,
) -> String {
    match read_hook_stdin() {
        Ok(stdin_payload) => {
            run_conversation_trace_payload(repository_root, &stdin_payload, logger).await
        }
        Err(error) => log_conversation_trace_fail_open(&error, logger, None),
    }
}

async fn run_conversation_trace_payload<L: crate::services::observability::traits::Logger>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
) -> String {
    let session_id = conversation_trace_fail_open_session_id(stdin_payload);

    match run_conversation_trace_subcommand_from_payload(
        repository_root,
        stdin_payload,
        logger,
        session_id.as_deref(),
    )
    .await
    {
        Ok(output) => output,
        Err(error) => log_conversation_trace_fail_open(&error, logger, Some(stdin_payload)),
    }
}

pub(crate) async fn run_conversation_trace_subcommand_from_payload<
    L: crate::services::observability::traits::Logger,
>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
    session_id: Option<&str>,
) -> Result<String> {
    let request = parse_conversation_trace_request(stdin_payload)?;
    let mut db = match open_agent_trace_db_for_hook_runtime(
        repository_root,
        "Failed to open Agent Trace DB for conversation-trace persistence.",
    )
    .await
    {
        Ok(db) => db,
        Err(error) => {
            if let Some(log) = logger {
                log.error(
                    "sce.hooks.conversation_trace.agent_trace_db_open_failed",
                    &error.to_string(),
                    &[],
                    session_id,
                );
            }

            return Ok(conversation_trace_fail_open_output(is_claude_hook_event(
                &request,
            )));
        }
    };

    persist_conversation_trace_request(&mut db, &request, logger).await
}

pub(crate) async fn persist_conversation_trace_request<
    L: crate::services::observability::traits::Logger,
>(
    db: &mut RepositoryAgentTraceDb,
    request: &serde_json::Map<String, Value>,
    logger: Option<&L>,
) -> Result<String> {
    if is_claude_hook_event(request) {
        persist_claude_conversation_event(db, request, logger).await?;
        return Ok(String::new());
    }

    let payload = normalized_conversation_trace_payload(request)?;
    let summary = persist_conversation_trace_payload_to_agent_trace_db_with(
        payload,
        logger,
        async |inserts| db.insert_messages(inserts).await,
        async |inserts| db.insert_parts(inserts).await,
        async |inserts| db.insert_execution_observations(inserts).await,
        async |observation| db.insert_agent_observation(observation).await,
    )
    .await;

    Ok(summary.render())
}

async fn persist_claude_conversation_event<L: crate::services::observability::traits::Logger>(
    db: &mut RepositoryAgentTraceDb,
    request: &serde_json::Map<String, Value>,
    logger: Option<&L>,
) -> Result<()> {
    let session_id = non_empty_string(request.get("session_id"));
    let enrichment = match claude_patch_evidence(request) {
        Some(evidence) => resolve_claude_patch_enrichment(db, &evidence, logger).await,
        None => ClaudePatchEnrichment::default(),
    };
    let events = transform_claude_event(request, enrichment, current_unix_time_ms()?)?;
    if let Some(log) = logger {
        let skipped = unidentified_batch_item_count(request);
        if skipped > 0 {
            log.warn(
                "sce.hooks.conversation_trace.batch_item_skipped",
                "Skipped batch items without a tool_use_id or tool_name.",
                &[("count", skipped.to_string().as_str())],
                session_id,
            );
        }
        if events.iter().any(ConversationEvent::capture_truncated) {
            log.warn(
                "sce.hooks.conversation_trace.capture_truncated",
                "Replaced a tool payload above the local capture limit.",
                &[],
                session_id,
            );
        }
    }
    let events = events
        .into_iter()
        .map(ConversationEvent::into_inserts)
        .collect::<Vec<_>>();
    let Some(part_type) = events.first().map(|(_, part)| part.part_type) else {
        if let Some(log) = logger {
            log.debug(
                "sce.hooks.conversation_trace.claude_event_ignored",
                "Ignored Claude event; nothing written.",
                &[],
                session_id,
            );
        }
        return Ok(());
    };

    let inserted = db
        .insert_conversation_events(events)
        .await
        .with_context(|| format!("Failed to persist Claude {part_type} event to AgentTraceDb."))?
        .contains(&true);

    if let Some(log) = logger {
        let (event_id, message) = if inserted {
            (
                "sce.hooks.conversation_trace.claude_event_persisted",
                "Persisted Claude event to AgentTraceDb.",
            )
        } else {
            (
                "sce.hooks.conversation_trace.claude_event_replayed",
                "Claude event already persisted; nothing written.",
            )
        };
        log.debug(
            event_id,
            message,
            &[("part_type", part_type.to_string().as_str())],
            session_id,
        );
    }

    Ok(())
}

async fn resolve_claude_patch_enrichment<L: crate::services::observability::traits::Logger>(
    db: &RepositoryAgentTraceDb,
    evidence: &ClaudePatchEvidence,
    logger: Option<&L>,
) -> ClaudePatchEnrichment {
    let model_id = match claude_model_resolver::resolve_claude_model(db, &evidence.model).await {
        Ok(model_id) => model_id,
        Err(error) => {
            if let Some(log) = logger {
                log.warn(
                    "sce.hooks.conversation_trace.claude_model_resolution_failed",
                    &error.to_string(),
                    &[],
                    Some(&evidence.model.session_id),
                );
            }
            None
        }
    };

    ClaudePatchEnrichment {
        model_id,
        attribution: claude_model_resolver::resolve_claude_patch_attribution(
            &evidence.model,
            evidence.agent_type.as_deref(),
        ),
    }
}

fn log_conversation_trace_fail_open<L: crate::services::observability::traits::Logger>(
    error: &anyhow::Error,
    logger: Option<&L>,
    stdin_payload: Option<&str>,
) -> String {
    if let Some(log) = logger {
        log.error(
            "sce.hooks.conversation_trace.error",
            &error.to_string(),
            &[],
            stdin_payload
                .and_then(conversation_trace_fail_open_session_id)
                .as_deref(),
        );
    }

    conversation_trace_fail_open_output(
        stdin_payload
            .and_then(|payload| parse_conversation_trace_request(payload).ok())
            .is_some_and(|request| is_claude_hook_event(&request)),
    )
}

fn conversation_trace_fail_open_output(is_claude_event: bool) -> String {
    if is_claude_event {
        String::new()
    } else {
        String::from(CONVERSATION_TRACE_FAIL_OPEN_OUTPUT)
    }
}

fn is_claude_hook_event(request: &serde_json::Map<String, Value>) -> bool {
    request.contains_key("hook_event_name")
}

pub(crate) async fn persist_conversation_trace_payload_to_agent_trace_db_with<
    L: crate::services::observability::traits::Logger,
    IM,
    IP,
    IE,
    IL,
>(
    payload: ConversationTracePayload,
    logger: Option<&L>,
    insert_messages: IM,
    insert_parts: IP,
    insert_executions: IE,
    insert_lifecycle: IL,
) -> ConversationTracePersistenceSummary
where
    IM: std::ops::AsyncFnOnce(Vec<InsertMessageInsert>) -> Result<u64>,
    IP: std::ops::AsyncFnOnce(Vec<InsertPartInsert>) -> Result<u64>,
    IE: std::ops::AsyncFnOnce(Vec<ExecutionObservationInsert>) -> Result<u64>,
    IL: std::ops::AsyncFnMut(AgentObservation) -> Result<u64>,
{
    log_skipped_conversation_trace_payloads(logger, "unsupported", &payload.skipped);

    let message_summary = persist_message_updated_batch_to_agent_trace_db_with(
        payload.message_updated,
        logger,
        insert_messages,
    )
    .await;
    let part_summary = persist_message_part_updated_batch_to_agent_trace_db_with(
        payload.message_part_updated,
        logger,
        insert_parts,
    )
    .await;
    let execution_summary = persist_execution_batch_to_agent_trace_db_with(
        payload.execution,
        logger,
        insert_executions,
    )
    .await;
    let lifecycle_summary = if payload.lifecycle.is_empty() {
        None
    } else {
        Some(
            persist_lifecycle_batch_to_agent_trace_db_with(
                payload.lifecycle,
                logger,
                insert_lifecycle,
            )
            .await,
        )
    };

    ConversationTracePersistenceSummary {
        attempted: payload.attempted_count,
        persisted_messages: message_summary.persisted,
        persisted_parts: part_summary.persisted,
        persisted_executions: execution_summary.persisted,
        persisted_lifecycle: lifecycle_summary.as_ref().map(|summary| summary.persisted),
        skipped: payload.skipped.len()
            + message_summary.skipped
            + part_summary.skipped
            + execution_summary.skipped
            + lifecycle_summary.map_or(0, |summary| summary.skipped),
    }
}

async fn persist_lifecycle_batch_to_agent_trace_db_with<
    L: crate::services::observability::traits::Logger,
    I,
>(
    batch: ConversationTraceLifecycleBatch,
    logger: Option<&L>,
    mut insert_lifecycle: I,
) -> ConversationTraceEventPersistenceSummary
where
    I: std::ops::AsyncFnMut(AgentObservation) -> Result<u64>,
{
    const EVENT_TYPE: &str = "lifecycle";

    let mut skipped = batch.skipped.len();
    let mut persisted = 0;

    log_skipped_conversation_trace_payloads(logger, EVENT_TYPE, &batch.skipped);

    for observation in batch.inserts {
        let session_id = observation.session_id.clone();
        match insert_lifecycle(observation).await {
            Ok(affected_rows) => persisted += usize::from(affected_rows > 0),
            Err(error) => {
                skipped += 1;
                log_conversation_trace_batch_insert_failure(
                    logger,
                    EVENT_TYPE,
                    1,
                    &error,
                    Some(&session_id),
                );
            }
        }
    }

    ConversationTraceEventPersistenceSummary { persisted, skipped }
}

pub(crate) struct ConversationTraceEventPersistenceSummary {
    persisted: usize,
    skipped: usize,
}

pub(crate) async fn persist_message_updated_batch_to_agent_trace_db_with<
    L: crate::services::observability::traits::Logger,
    I,
>(
    batch: ConversationTraceMessageBatch,
    logger: Option<&L>,
    insert_messages: I,
) -> ConversationTraceEventPersistenceSummary
where
    I: std::ops::AsyncFnOnce(Vec<InsertMessageInsert>) -> Result<u64>,
{
    const EVENT_TYPE: &str = "message";

    let mut skipped = batch.skipped.len();

    log_skipped_conversation_trace_payloads(logger, EVENT_TYPE, &batch.skipped);

    let valid_count = batch.inserts.len();
    let session_id = batch.diagnostic_session_id;
    let persisted = if valid_count == 0 {
        0
    } else {
        match insert_messages(batch.inserts).await {
            Ok(affected_rows) => usize::try_from(affected_rows)
                .unwrap_or(usize::MAX)
                .min(valid_count),
            Err(error) => {
                skipped += valid_count;
                log_conversation_trace_batch_insert_failure(
                    logger,
                    EVENT_TYPE,
                    valid_count,
                    &error,
                    session_id.as_deref(),
                );
                0
            }
        }
    };

    ConversationTraceEventPersistenceSummary { persisted, skipped }
}

pub(crate) async fn persist_message_part_updated_batch_to_agent_trace_db_with<
    L: crate::services::observability::traits::Logger,
    I,
>(
    batch: ConversationTracePartBatch,
    logger: Option<&L>,
    insert_parts: I,
) -> ConversationTraceEventPersistenceSummary
where
    I: std::ops::AsyncFnOnce(Vec<InsertPartInsert>) -> Result<u64>,
{
    const EVENT_TYPE: &str = "message.part";

    let mut skipped = batch.skipped.len();

    log_skipped_conversation_trace_payloads(logger, EVENT_TYPE, &batch.skipped);

    let valid_count = batch.inserts.len();
    let session_id = batch.diagnostic_session_id;
    let persisted = if valid_count == 0 {
        0
    } else {
        match insert_parts(batch.inserts).await {
            Ok(affected_rows) => usize::try_from(affected_rows)
                .unwrap_or(usize::MAX)
                .min(valid_count),
            Err(error) => {
                skipped += valid_count;
                log_conversation_trace_batch_insert_failure(
                    logger,
                    EVENT_TYPE,
                    valid_count,
                    &error,
                    session_id.as_deref(),
                );
                0
            }
        }
    };

    ConversationTraceEventPersistenceSummary { persisted, skipped }
}

pub(crate) async fn persist_execution_batch_to_agent_trace_db_with<
    L: crate::services::observability::traits::Logger,
    I,
>(
    batch: ConversationTraceExecutionBatch,
    logger: Option<&L>,
    insert_executions: I,
) -> ConversationTraceEventPersistenceSummary
where
    I: std::ops::AsyncFnOnce(Vec<ExecutionObservationInsert>) -> Result<u64>,
{
    const EVENT_TYPE: &str = "execution";

    let mut skipped = batch.skipped.len();

    log_skipped_conversation_trace_payloads(logger, EVENT_TYPE, &batch.skipped);

    let valid_count = batch.inserts.len();
    let session_id = batch.diagnostic_session_id;
    let persisted = if valid_count == 0 {
        0
    } else {
        match insert_executions(batch.inserts).await {
            Ok(affected_rows) => usize::try_from(affected_rows)
                .unwrap_or(usize::MAX)
                .min(valid_count),
            Err(error) => {
                skipped += valid_count;
                log_conversation_trace_batch_insert_failure(
                    logger,
                    EVENT_TYPE,
                    valid_count,
                    &error,
                    session_id.as_deref(),
                );
                0
            }
        }
    };

    ConversationTraceEventPersistenceSummary { persisted, skipped }
}

pub(crate) fn log_skipped_conversation_trace_payloads<
    L: crate::services::observability::traits::Logger,
>(
    logger: Option<&L>,
    event_type: &str,
    skipped_payloads: &[SkippedConversationTracePayload],
) {
    let Some(log) = logger else {
        return;
    };

    for skipped in skipped_payloads {
        let index = skipped.index.to_string();
        log.warn(
            "sce.hooks.conversation_trace.payload_skipped",
            &skipped.reason,
            &[
                ("event_type", event_type),
                ("payload_index", index.as_str()),
            ],
            skipped.session_id.as_deref(),
        );
    }
}

pub(crate) fn log_conversation_trace_batch_insert_failure<
    L: crate::services::observability::traits::Logger,
>(
    logger: Option<&L>,
    event_type: &str,
    valid_count: usize,
    error: &anyhow::Error,
    session_id: Option<&str>,
) {
    if let Some(log) = logger {
        let count = valid_count.to_string();
        log.warn(
            "sce.hooks.conversation_trace.agent_trace_db_batch_failed",
            &error.to_string(),
            &[("event_type", event_type), ("valid_count", count.as_str())],
            session_id,
        );
    }
}

pub(crate) fn parse_conversation_trace_request(
    stdin_payload: &str,
) -> Result<serde_json::Map<String, Value>> {
    let parsed: Value = serde_json::from_str(stdin_payload)
        .context("Invalid conversation-trace payload from STDIN: expected valid JSON.")?;
    match parsed {
        Value::Object(payload) => Ok(payload),
        _ => bail!(conversation_trace_validation_error(
            "expected a JSON object"
        )),
    }
}

pub(crate) fn normalized_conversation_trace_payload(
    payload: &serde_json::Map<String, Value>,
) -> Result<ConversationTracePayload> {
    let tool_name =
        required_non_empty_string_field(payload, "tool_name", conversation_trace_validation_error)?;
    if !NORMALIZED_CONVERSATION_TRACE_TOOL_NAMES.contains(&tool_name.as_str()) {
        bail!(conversation_trace_validation_error(&format!(
            "unsupported tool_name '{tool_name}': supported producers are 'opencode' and 'pi'"
        )));
    }
    let payloads = required_payloads_array(payload)?;

    Ok(parse_conversation_trace_payloads(payloads, &tool_name))
}

pub(crate) fn required_payloads_array(
    payload: &serde_json::Map<String, Value>,
) -> Result<&Vec<Value>> {
    required_field(payload, "payloads", conversation_trace_validation_error)?
        .as_array()
        .ok_or_else(|| {
            anyhow!(conversation_trace_validation_error(
                "field 'payloads' must be an array"
            ))
        })
}

pub(crate) fn parse_conversation_trace_payloads(
    payloads: &[Value],
    tool_name: &str,
) -> ConversationTracePayload {
    let mut message_inserts = Vec::new();
    let mut message_skipped = Vec::new();
    let mut part_inserts = Vec::new();
    let mut part_skipped = Vec::new();
    let mut execution = ConversationTraceExecutionBatch::default();
    let mut lifecycle = ConversationTraceLifecycleBatch::default();
    let mut skipped = Vec::new();
    let mut message_diagnostic_session_id = None;
    let mut part_diagnostic_session_id = None;

    for (index, item) in payloads.iter().enumerate() {
        let session_id = non_empty_string(item.get("session_id")).map(str::to_owned);
        let Some(item) = conversation_trace_payload_item(item, index, &mut skipped) else {
            continue;
        };

        let event_type =
            match required_string_field(item, "type", conversation_trace_validation_error) {
                Ok(event_type) => event_type,
                Err(error) => {
                    skipped.push(SkippedConversationTracePayload {
                        index,
                        reason: error.to_string(),
                        session_id: session_id.clone(),
                    });
                    continue;
                }
            };

        match event_type.as_str() {
            CONVERSATION_TRACE_MESSAGE_UPDATED => match parse_message_updated_item(item) {
                Ok(mut input) => {
                    if message_diagnostic_session_id.is_none() {
                        message_diagnostic_session_id.clone_from(&session_id);
                    }
                    input.session_id =
                        prefixed_conversation_trace_session_id(tool_name, &input.session_id);
                    message_inserts.push(input);
                }
                Err(error) => message_skipped.push(SkippedConversationTracePayload {
                    index,
                    reason: error.to_string(),
                    session_id: session_id.clone(),
                }),
            },
            CONVERSATION_TRACE_MESSAGE_PART_UPDATED => match parse_part_item(item, tool_name) {
                Ok((message, part)) => {
                    if part_diagnostic_session_id.is_none() {
                        part_diagnostic_session_id.clone_from(&session_id);
                    }
                    if let Some(message) = message {
                        if message_diagnostic_session_id.is_none() {
                            message_diagnostic_session_id.clone_from(&session_id);
                        }
                        message_inserts.push(message);
                    }
                    part_inserts.push(part);
                }
                Err(error) => part_skipped.push(SkippedConversationTracePayload {
                    index,
                    reason: error.to_string(),
                    session_id: session_id.clone(),
                }),
            },
            CONVERSATION_TRACE_EXECUTION => {
                execution.push(
                    index,
                    session_id,
                    parse_opencode_execution_item(item, tool_name),
                );
            }
            CONVERSATION_TRACE_LIFECYCLE => {
                lifecycle.push(
                    index,
                    session_id,
                    parse_opencode_lifecycle_item(item, tool_name),
                );
            }
            _ => skipped.push(SkippedConversationTracePayload {
                index,
                reason: conversation_trace_validation_error(
                    "field 'type' must be one of 'message', 'message.part', 'execution' or 'lifecycle'",
                ),
                session_id,
            }),
        }
    }

    ConversationTracePayload {
        attempted_count: payloads.len(),
        message_updated: ConversationTraceMessageBatch {
            inserts: message_inserts,
            skipped: message_skipped,
            diagnostic_session_id: message_diagnostic_session_id,
        },
        message_part_updated: ConversationTracePartBatch {
            inserts: part_inserts,
            skipped: part_skipped,
            diagnostic_session_id: part_diagnostic_session_id,
        },
        execution,
        lifecycle,
        skipped,
    }
}

pub(crate) fn conversation_trace_payload_item<'a>(
    item: &'a Value,
    index: usize,
    skipped: &mut Vec<SkippedConversationTracePayload>,
) -> Option<&'a serde_json::Map<String, Value>> {
    let Some(payload) = item.as_object() else {
        skipped.push(SkippedConversationTracePayload {
            index,
            reason: conversation_trace_validation_error(&format!(
                "payloads[{index}] must be an object"
            )),
            session_id: None,
        });
        return None;
    };

    Some(payload)
}

pub(crate) fn parse_message_updated_item(
    payload: &serde_json::Map<String, Value>,
) -> Result<InsertMessageInsert> {
    Ok(InsertMessageInsert {
        session_id: required_non_empty_string_field(
            payload,
            "session_id",
            conversation_trace_validation_error,
        )?,
        message_id: required_non_empty_string_field(
            payload,
            "message_id",
            conversation_trace_validation_error,
        )?,
        role: parse_message_role(payload)?,
        generated_at_unix_ms: required_i64_millisecond_field(
            payload,
            "generated_at_unix_ms",
            conversation_trace_validation_error,
        )?,
    })
}

fn parse_part_item(
    item: &serde_json::Map<String, Value>,
    tool_name: &str,
) -> Result<(Option<InsertMessageInsert>, InsertPartInsert)> {
    if tool_name == PI_TOOL_NAME {
        if let Some(event) = pi_tool_call_event(item)? {
            let (message, part) = event.into_inserts();
            return Ok((Some(message), part));
        }
    }
    let mut part = parse_message_part_updated_item(item)?;
    part.session_id = prefixed_conversation_trace_session_id(tool_name, &part.session_id);
    Ok((None, part))
}

pub(crate) fn parse_message_part_updated_item(
    payload: &serde_json::Map<String, Value>,
) -> Result<InsertPartInsert> {
    let part_type = parse_part_type(payload)?;
    let raw_text = required_string_field(payload, "text", conversation_trace_validation_error)?;
    let text = match part_type {
        PartType::Patch => {
            if load_patch_from_json(&raw_text).is_ok() {
                raw_text
            } else {
                match parse_patch_from_text(&raw_text, None) {
                    Ok(parsed_patch) => serialize_to_json(&parsed_patch).map_err(|error| {
                        anyhow!(conversation_trace_validation_error(&format!(
                            "failed to serialize parsed patch for conversation-trace patch part: {error}"
                        )))
                    })?,
                    Err(diff_error) => {
                        bail!(conversation_trace_validation_error(&format!(
                            "field 'text' for patch part is neither valid patch-JSON nor a valid patch: {diff_error}"
                        )));
                    }
                }
            }
        }
        PartType::Text | PartType::Reasoning => raw_text,
        PartType::Question => validate_question_part_text(raw_text)?,
        PartType::McpTool
        | PartType::ToolFailure
        | PartType::TurnFailure
        | PartType::ToolResult
        | PartType::ToolCall
        | PartType::PromptExpansion => {
            bail!(conversation_trace_validation_error(&format!(
                "part_type '{part_type}' is only accepted from Claude hook events"
            )))
        }
    };

    Ok(InsertPartInsert {
        session_id: required_non_empty_string_field(
            payload,
            "session_id",
            conversation_trace_validation_error,
        )?,
        message_id: required_non_empty_string_field(
            payload,
            "message_id",
            conversation_trace_validation_error,
        )?,
        part_type,
        text,
        generated_at_unix_ms: required_i64_millisecond_field(
            payload,
            "generated_at_unix_ms",
            conversation_trace_validation_error,
        )?,
        tool_call_id: optional_part_metadata(payload, "tool_call_id").map(ToolCallId::new),
        agent_id: optional_part_metadata(payload, "agent_id"),
        agent_type: optional_part_metadata(payload, "agent_type"),
    })
}

/// Part metadata is optional enrichment: a blank or non-string value is
/// dropped rather than rejecting the part, so the part text is still stored.
fn optional_part_metadata(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
) -> Option<String> {
    non_empty_string(payload.get(field_name)).map(str::to_owned)
}

pub(crate) fn parse_message_role(payload: &serde_json::Map<String, Value>) -> Result<MessageRole> {
    match required_string_field(payload, "role", conversation_trace_validation_error)?.as_str() {
        "user" => Ok(MessageRole::User),
        "assistant" => Ok(MessageRole::Assistant),
        _ => bail!(conversation_trace_validation_error(
            "field 'role' must be one of 'user' or 'assistant'"
        )),
    }
}

pub(crate) fn parse_part_type(payload: &serde_json::Map<String, Value>) -> Result<PartType> {
    match required_string_field(payload, "part_type", conversation_trace_validation_error)?.as_str()
    {
        "text" => Ok(PartType::Text),
        "reasoning" => Ok(PartType::Reasoning),
        "patch" => Ok(PartType::Patch),
        "question" => Ok(PartType::Question),
        "mcp_tool" => Ok(PartType::McpTool),
        _ => bail!(conversation_trace_validation_error(
            "field 'part_type' must be one of 'text', 'reasoning', 'patch', 'question' or 'mcp_tool'"
        )),
    }
}

pub(crate) fn validate_question_part_text(raw_text: String) -> Result<String> {
    let parsed: Value = serde_json::from_str(&raw_text).map_err(|_| {
        anyhow!(conversation_trace_validation_error(
            "field 'text' for question part must be a JSON array of objects with string 'question' and 'answer' fields"
        ))
    })?;

    let items = parsed.as_array().ok_or_else(|| {
        anyhow!(conversation_trace_validation_error(
            "field 'text' for question part must be a JSON array of objects with string 'question' and 'answer' fields"
        ))
    })?;

    if items.iter().all(|item| {
        item.as_object().is_some_and(|object| {
            object.get("question").is_some_and(Value::is_string)
                && object.get("answer").is_some_and(Value::is_string)
        })
    }) {
        return Ok(raw_text);
    }

    bail!(conversation_trace_validation_error(
        "field 'text' for question part must be a JSON array of objects with string 'question' and 'answer' fields"
    ))
}

pub(crate) fn conversation_trace_validation_error(detail: &str) -> String {
    format!("Invalid conversation-trace payload from STDIN: {detail}.")
}

pub(crate) fn conversation_trace_fail_open_session_id(stdin_payload: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(stdin_payload).ok()?;
    let payload = payload.as_object()?;

    if payload.contains_key("hook_event_name") {
        return non_empty_string(payload.get("session_id")).map(str::to_owned);
    }

    let first_payload = payload.get("payloads")?.as_array()?.first()?;
    non_empty_string(first_payload.get("session_id")).map(str::to_owned)
}

pub(crate) fn diff_trace_fail_open_session_id(stdin_payload: &str) -> Option<String> {
    let payload: Value = serde_json::from_str(stdin_payload).ok()?;
    let payload = payload.as_object()?;
    let field_name = if payload.contains_key("hook_event_name") {
        "session_id"
    } else {
        "sessionID"
    };

    non_empty_string(payload.get(field_name)).map(str::to_owned)
}

pub(crate) fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value?.as_str().filter(|value| !value.trim().is_empty())
}

pub(crate) fn required_non_empty_string_field(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
    format_error: impl Fn(&str) -> String,
) -> Result<String> {
    let raw = required_field(payload, field_name, &format_error)?;

    let value = raw.as_str().ok_or_else(|| {
        anyhow!(format_error(&format!(
            "field '{field_name}' must be a non-empty string"
        )))
    })?;

    if value.trim().is_empty() {
        bail!(format_error(&format!(
            "field '{field_name}' must be a non-empty string"
        )));
    }

    Ok(value.to_string())
}

pub(crate) fn required_string_field(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
    validation_error: PayloadValidationError,
) -> Result<String> {
    let raw = required_field(payload, field_name, validation_error)?;

    raw.as_str().map(ToString::to_string).ok_or_else(|| {
        anyhow!(validation_error(&format!(
            "field '{field_name}' must be a string"
        )))
    })
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(crate) fn required_i64_millisecond_field(
    payload: &serde_json::Map<String, Value>,
    field_name: &str,
    validation_error: PayloadValidationError,
) -> Result<i64> {
    let raw = required_field(payload, field_name, validation_error)?;

    if let Some(value) = raw.as_i64() {
        if value < 0 {
            bail!(validation_error(&format!(
                "field '{field_name}' must be a non-negative signed 64-bit Unix epoch millisecond value"
            )));
        }
        return Ok(value);
    }

    if let Some(value) = raw.as_u64() {
        return i64::try_from(value).map_err(|_| {
            anyhow!(validation_error(&format!(
                "field '{field_name}' must fit in a signed 64-bit Unix epoch millisecond value for Agent Trace DB storage"
            )))
        });
    }

    if raw.as_f64().is_some_and(|value| value.fract() != 0.0) {
        bail!(validation_error(&format!(
            "field '{field_name}' must be a non-negative signed 64-bit Unix epoch millisecond value, got a fractional number"
        )));
    }

    bail!(validation_error(&format!(
        "field '{field_name}' must be a non-negative signed 64-bit Unix epoch millisecond value"
    )))
}

pub(crate) fn required_field<'a>(
    payload: &'a serde_json::Map<String, Value>,
    field_name: &str,
    format_error: impl Fn(&str) -> String,
) -> Result<&'a Value> {
    payload.get(field_name).ok_or_else(|| {
        anyhow!(format_error(&format!(
            "missing required field '{field_name}'"
        )))
    })
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use serde_json::{json, Value};

    use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
    use crate::services::agent_trace_db::{ClaudeModelStateObservation, ObservationKind};
    use crate::services::error::CliError;
    use crate::services::observability::traits::{Logger, NoopLogger};

    use super::{parse_conversation_trace_request, persist_conversation_trace_request};

    #[derive(Default)]
    struct RecordingLogger(Mutex<Vec<String>>);

    impl RecordingLogger {
        fn record(&self, level: &str, event_id: &str, fields: &[(&str, &str)]) {
            let mut entry = format!(
                "{level} {}",
                event_id.trim_start_matches("sce.hooks.conversation_trace.")
            );
            for (_, value) in fields {
                entry.push(' ');
                entry.push_str(value);
            }
            self.0.lock().expect("log lock").push(entry);
        }

        fn entries(&self) -> Vec<String> {
            self.0.lock().expect("log lock").clone()
        }
    }

    impl Logger for RecordingLogger {
        fn info(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
            self.record("info", event_id, fields);
        }
        fn debug(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
            self.record("debug", event_id, fields);
        }
        fn warn(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
            self.record("warn", event_id, fields);
        }
        fn error(&self, event_id: &str, _: &str, fields: &[(&str, &str)], _: Option<&str>) {
            self.record("error", event_id, fields);
        }
        fn log_cli_error(&self, _: &CliError, _: Option<&str>) {}
    }

    const SESSION: &str = "3c9d7e1f-1111-4222-8333-944445555666";
    const CANONICAL_SESSION: &str = "cc_3c9d7e1f-1111-4222-8333-944445555666";
    const AGENT: &str = "a7f3c2e1b9d8";
    const TOOL_USE: &str = "toolu_write_7";
    const PARENT_TOOL_USE: &str = "toolu_agent_parent";

    struct Fixture {
        _dir: tempfile::TempDir,
        project_dir: PathBuf,
        db: RepositoryAgentTraceDb,
    }

    impl Fixture {
        async fn new() -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            let project_dir = dir.path().join("project");
            std::fs::create_dir_all(project_dir.join(SESSION).join("subagents"))
                .expect("subagent dir");
            let db = RepositoryAgentTraceDb::new_at(dir.path().join("agent-trace.db"))
                .await
                .expect("db");
            Self {
                _dir: dir,
                project_dir,
                db,
            }
        }

        fn main_transcript(&self) -> PathBuf {
            self.project_dir.join(format!("{SESSION}.jsonl"))
        }

        fn subagent_file(&self, extension: &str) -> PathBuf {
            self.project_dir
                .join(SESSION)
                .join("subagents")
                .join(format!("agent-{AGENT}.{extension}"))
        }

        async fn seed_main_agent_state(&self, model_id: &str) {
            self.db
                .upsert_claude_model_state(ClaudeModelStateObservation {
                    session_id: CANONICAL_SESSION.to_string(),
                    agent_id: String::new(),
                    model_id: model_id.to_string(),
                    observation_kind: ObservationKind::SessionStart,
                    source: String::from("startup"),
                    observed_at_ms: 1_000,
                })
                .await
                .expect("seed state");
        }

        fn write_event(&self, overrides: &[(&str, &str)]) -> Value {
            let mut event = write_event(SESSION, TOOL_USE);
            let object = event.as_object_mut().expect("fixture object");
            object.insert(
                "transcript_path".into(),
                self.main_transcript().display().to_string().into(),
            );
            for (key, value) in overrides {
                object.insert((*key).into(), (*value).into());
            }
            event
        }

        async fn patch_part(&mut self, overrides: &[(&str, &str)]) -> Value {
            let event = self.write_event(overrides);
            let log = hook(&mut self.db, &event).await.expect("Write persists");
            assert!(
                log.contains(&String::from("debug claude_event_persisted patch")),
                "{log:?}"
            );

            let parts = rows(
                &self.db,
                "SELECT session_id, message_id, type, text FROM parts WHERE type = 'patch'",
            )
            .await;
            assert_eq!(parts.len(), 1, "one patch part per Write");
            assert_eq!(
                parts[0][..3],
                [CANONICAL_SESSION, &format!("cc:patch:{TOOL_USE}"), "patch"]
            );
            serde_json::from_str(&parts[0][3]).expect("patch part text is JSON")
        }
    }

    fn write_event(session_id: &str, tool_use_id: &str) -> Value {
        let mut event: Value = serde_json::from_str(include_str!(
            "../structured_patch/fixtures/write_create_simple/claude-post-tool-use.json"
        ))
        .expect("fixture JSON");
        event["session_id"] = session_id.into();
        event["tool_use_id"] = tool_use_id.into();
        event
    }

    fn mcp_completion(hook_event_name: &str, session_id: &str, tool_use_id: &str) -> Value {
        json!({
            "hook_event_name": hook_event_name,
            "session_id": session_id,
            "tool_use_id": tool_use_id,
            "tool_name": "mcp__dash0__getSpans",
            "tool_input": {"service": "api"},
            "tool_response": null,
            "error": "upstream timeout",
        })
    }

    fn bash_failure(session_id: &str, tool_use_id: &str) -> Value {
        json!({
            "hook_event_name": "PostToolUseFailure",
            "session_id": session_id,
            "tool_use_id": tool_use_id,
            "tool_name": "Bash",
            "tool_input": {"command": "npm test"},
            "error": "Exit code 1\nboom",
        })
    }

    async fn hook(db: &mut RepositoryAgentTraceDb, event: &Value) -> anyhow::Result<Vec<String>> {
        let request = parse_conversation_trace_request(&event.to_string())?;
        let logger = RecordingLogger::default();
        let stdout = persist_conversation_trace_request(db, &request, Some(&logger)).await?;
        assert_eq!(stdout, "", "Claude events write no stdout");
        Ok(logger.entries())
    }

    async fn rows(db: &RepositoryAgentTraceDb, sql: &str) -> Vec<Vec<String>> {
        db.query_map(sql, (), |row| {
            (0..row.column_count())
                .map(|index| row.get::<String>(index).map_err(Into::into))
                .collect()
        })
        .await
        .expect("query rows")
    }

    async fn row_counts(db: &RepositoryAgentTraceDb) -> (usize, usize) {
        (
            rows(db, "SELECT message_id FROM messages").await.len(),
            rows(db, "SELECT message_id FROM parts").await.len(),
        )
    }

    fn write(path: &Path, contents: &str) {
        std::fs::write(path, contents).expect("write fixture file");
    }

    fn tool_use_record(tool_use_id: &str, model: &str) -> String {
        format!(
            "{}\n",
            json!({
                "type": "assistant",
                "message": {
                    "role": "assistant",
                    "model": model,
                    "content": [{"type": "tool_use", "id": tool_use_id, "name": "Write"}]
                }
            })
        )
    }

    fn meta(agent_type: &str, parent_tool_use_id: &str) -> String {
        json!({"agentType": agent_type, "toolUseId": parent_tool_use_id}).to_string()
    }

    fn hunk_models(patch: &Value) -> Vec<Value> {
        patch["files"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|file| file["hunks"].as_array().unwrap().iter())
            .map(|hunk| hunk["model_id"].clone())
            .collect()
    }

    fn line_sessions(patch: &Value) -> Vec<Value> {
        patch["files"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|file| file["hunks"].as_array().unwrap().iter())
            .flat_map(|hunk| hunk["lines"].as_array().unwrap().iter())
            .map(|line| line["session_id"].clone())
            .collect()
    }

    fn assert_no_agent_fields_below_patch(patch: &Value) {
        for file in patch["files"].as_array().unwrap() {
            for hunk in file["hunks"].as_array().unwrap() {
                assert!(hunk.get("agent_id").is_none() && hunk.get("attribution").is_none());
                for line in hunk["lines"].as_array().unwrap() {
                    assert!(line.get("agent_id").is_none() && line.get("attribution").is_none());
                }
            }
        }
    }

    #[tokio::test]
    async fn claude_text_events_persist_one_message_and_text_part_each() {
        let mut fixture = Fixture::new().await;
        let events = [
            json!({"hook_event_name": "UserPromptSubmit", "session_id": SESSION, "prompt": "hi"}),
            json!({"hook_event_name": "Stop", "session_id": SESSION, "last_assistant_message": "done"}),
        ];
        for event in &events {
            let log = hook(&mut fixture.db, event).await.expect("text event");
            assert_eq!(log, ["debug claude_event_persisted text"]);
        }

        let joined = rows(
            &fixture.db,
            "SELECT m.session_id, m.role, p.type, p.text FROM messages m \
             JOIN parts p ON p.session_id = m.session_id AND p.message_id = m.message_id \
             ORDER BY m.role DESC",
        )
        .await;
        assert_eq!(
            joined,
            [
                [CANONICAL_SESSION, "user", "text", "hi"],
                [CANONICAL_SESSION, "assistant", "text", "done"],
            ]
        );
        assert_eq!(row_counts(&fixture.db).await, (2, 2));
    }

    #[tokio::test]
    async fn conversation_trace_claude_main_agent_patch_carries_session_model_and_null_agent() {
        let mut fixture = Fixture::new().await;
        fixture
            .seed_main_agent_state("claude/claude-opus-5-5")
            .await;
        write(
            &fixture.main_transcript(),
            &tool_use_record(TOOL_USE, "claude-haiku-5-5"),
        );

        let patch = fixture.patch_part(&[]).await;

        let sessions = line_sessions(&patch);
        assert_eq!(sessions.len(), 2);
        assert!(sessions.iter().all(|session| session == CANONICAL_SESSION));
        assert_eq!(
            hunk_models(&patch),
            vec![Value::from("claude/claude-haiku-5-5")]
        );
        assert_eq!(
            patch["attribution"],
            json!({
                "agent_id": null,
                "agent_type": null,
                "tool_use_id": TOOL_USE,
                "parent_tool_use_id": null
            })
        );
        assert_no_agent_fields_below_patch(&patch);
    }

    #[tokio::test]
    async fn conversation_trace_claude_subagent_patch_uses_subagent_record_and_meta() {
        let mut fixture = Fixture::new().await;
        fixture
            .seed_main_agent_state("claude/claude-opus-5-5")
            .await;
        write(
            &fixture.main_transcript(),
            &tool_use_record(TOOL_USE, "claude-opus-5-5"),
        );
        write(
            &fixture.subagent_file("jsonl"),
            &tool_use_record(TOOL_USE, "claude-sonnet-5-5"),
        );
        write(
            &fixture.subagent_file("meta.json"),
            &meta("general-purpose", PARENT_TOOL_USE),
        );

        let patch = fixture.patch_part(&[("agent_id", AGENT)]).await;

        assert!(line_sessions(&patch)
            .iter()
            .all(|session| session == CANONICAL_SESSION));
        assert_eq!(
            hunk_models(&patch),
            vec![Value::from("claude/claude-sonnet-5-5")]
        );
        assert_eq!(
            patch["attribution"],
            json!({
                "agent_id": AGENT,
                "agent_type": "general-purpose",
                "tool_use_id": TOOL_USE,
                "parent_tool_use_id": PARENT_TOOL_USE
            })
        );
        assert_no_agent_fields_below_patch(&patch);
    }

    #[tokio::test]
    async fn conversation_trace_claude_subagent_event_agent_type_wins_over_meta() {
        let mut fixture = Fixture::new().await;
        write(
            &fixture.subagent_file("meta.json"),
            &meta("general-purpose", PARENT_TOOL_USE),
        );

        let patch = fixture
            .patch_part(&[("agent_id", AGENT), ("agent_type", "Explore")])
            .await;

        assert_eq!(patch["attribution"]["agent_type"], "Explore");
        assert_eq!(patch["attribution"]["parent_tool_use_id"], PARENT_TOOL_USE);
    }

    #[tokio::test]
    async fn conversation_trace_claude_subagent_missing_files_yield_nulls_and_still_persist() {
        let mut fixture = Fixture::new().await;
        fixture
            .seed_main_agent_state("claude/claude-opus-5-5")
            .await;

        let patch = fixture.patch_part(&[("agent_id", AGENT)]).await;

        assert_eq!(hunk_models(&patch), vec![Value::Null]);
        assert!(line_sessions(&patch)
            .iter()
            .all(|session| session == CANONICAL_SESSION));
        assert_eq!(
            patch["attribution"],
            json!({
                "agent_id": AGENT,
                "agent_type": null,
                "tool_use_id": TOOL_USE,
                "parent_tool_use_id": null
            })
        );
    }

    #[tokio::test]
    async fn claude_mcp_completion_persists_the_structured_part() {
        let cases = [
            (
                "PostToolUse",
                json!({"status": "success", "response": null, "original_bytes": 4}),
            ),
            (
                "PostToolUseFailure",
                json!({"status": "error", "error": "upstream timeout", "original_bytes": 18}),
            ),
        ];
        for (event_name, outcome) in cases {
            let mut fixture = Fixture::new().await;
            let event = mcp_completion(event_name, SESSION, "toolu_mcp_1");

            let log = hook(&mut fixture.db, &event).await.expect(event_name);
            assert_eq!(log, ["debug claude_event_persisted mcp_tool"]);

            assert_eq!(
                rows(
                    &fixture.db,
                    "SELECT session_id, message_id, role FROM messages"
                )
                .await,
                [[CANONICAL_SESSION, "cc:mcp:toolu_mcp_1", "assistant"]]
            );
            let parts = rows(
                &fixture.db,
                "SELECT session_id, message_id, type, text FROM parts",
            )
            .await;
            assert_eq!(parts.len(), 1, "{event_name}");
            assert_eq!(
                parts[0][..3],
                [CANONICAL_SESSION, "cc:mcp:toolu_mcp_1", "mcp_tool"]
            );
            let mut expected = json!({
                "tool_use_id": "toolu_mcp_1",
                "tool_name": "mcp__dash0__getSpans",
                "input": {"service": "api"},
                "input_truncated": false,
                "input_original_bytes": 17,
                "truncated": false,
            });
            expected
                .as_object_mut()
                .unwrap()
                .extend(outcome.as_object().unwrap().clone());
            assert_eq!(
                serde_json::from_str::<Value>(&parts[0][3]).unwrap(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn claude_tool_event_replays_write_nothing() {
        let cases = [
            (
                "patch and tool result",
                write_event(SESSION, TOOL_USE),
                vec![write_event(SESSION, TOOL_USE)],
            ),
            (
                "mcp success",
                mcp_completion("PostToolUse", SESSION, "toolu_mcp_1"),
                vec![
                    mcp_completion("PostToolUse", SESSION, "toolu_mcp_1"),
                    mcp_completion("PostToolUseFailure", SESSION, "toolu_mcp_1"),
                ],
            ),
            (
                "mcp failure",
                mcp_completion("PostToolUseFailure", SESSION, "toolu_mcp_1"),
                vec![
                    mcp_completion("PostToolUseFailure", SESSION, "toolu_mcp_1"),
                    mcp_completion("PostToolUse", SESSION, "toolu_mcp_1"),
                ],
            ),
            (
                "tool failure",
                bash_failure(SESSION, "toolu_bash_1"),
                vec![bash_failure(SESSION, "toolu_bash_1")],
            ),
        ];
        for (case, first, replays) in cases {
            let mut fixture = Fixture::new().await;
            hook(&mut fixture.db, &first).await.expect(case);
            let stored = rows(&fixture.db, "SELECT text FROM parts").await;
            let counts = row_counts(&fixture.db).await;

            for replay in &replays {
                let log = hook(&mut fixture.db, replay).await.expect(case);
                assert!(
                    log.iter()
                        .any(|entry| entry.starts_with("debug claude_event_replayed ")),
                    "{case}: {log:?}"
                );
            }
            assert_eq!(row_counts(&fixture.db).await, counts, "{case}");
            assert_eq!(
                rows(&fixture.db, "SELECT text FROM parts").await,
                stored,
                "{case}: first completion wins"
            );
        }
    }

    #[tokio::test]
    async fn claude_tool_event_identity_is_scoped_by_tool_use_id_and_session() {
        let mut fixture = Fixture::new().await;

        let events = [
            mcp_completion("PostToolUse", SESSION, "toolu_1"),
            mcp_completion("PostToolUse", SESSION, "toolu_2"),
            mcp_completion("PostToolUse", "other-session", "toolu_1"),
            write_event(SESSION, "toolu_1"),
            write_event(SESSION, "toolu_2"),
            write_event("other-session", "toolu_1"),
            bash_failure(SESSION, "toolu_1"),
            bash_failure("other-session", "toolu_1"),
        ];
        let mut expected = 0;
        for event in &events {
            hook(&mut fixture.db, event)
                .await
                .expect("distinct event persists");
            expected += if event["tool_name"] == "Write" { 2 } else { 1 };
            assert_eq!(row_counts(&fixture.db).await, (expected, expected));
        }
    }

    #[tokio::test]
    async fn claude_invalid_events_error_and_ignored_events_write_nothing() {
        let mut fixture = Fixture::new().await;

        let mut missing_tool_use_id = mcp_completion("PostToolUse", SESSION, "toolu_mcp_1");
        missing_tool_use_id
            .as_object_mut()
            .unwrap()
            .remove("tool_use_id");
        let mut missing_session = mcp_completion("PostToolUse", SESSION, "toolu_mcp_1");
        missing_session
            .as_object_mut()
            .unwrap()
            .remove("session_id");
        let mut malformed_mcp_name = mcp_completion("PostToolUse", SESSION, "toolu_mcp_1");
        malformed_mcp_name["tool_name"] = "mcp__dash0".into();
        let invalid = [
            missing_tool_use_id,
            missing_session,
            malformed_mcp_name,
            json!({"hook_event_name": "SessionStart", "session_id": SESSION}),
            json!({"hook_event_name": "UserPromptSubmit", "session_id": SESSION}),
        ];
        for event in &invalid {
            assert!(hook(&mut fixture.db, event).await.is_err(), "{event}");
        }

        assert_eq!(row_counts(&fixture.db).await, (0, 0));
    }

    #[tokio::test]
    async fn claude_write_persists_patch_and_tool_result_once() {
        let mut fixture = Fixture::new().await;
        let event = write_event(SESSION, TOOL_USE);

        for expected in ["claude_event_persisted", "claude_event_replayed"] {
            let log = hook(&mut fixture.db, &event).await.expect(expected);
            assert_eq!(log, [format!("debug {expected} patch")]);
            assert_eq!(
                rows(
                    &fixture.db,
                    "SELECT message_id, type FROM parts ORDER BY id"
                )
                .await,
                [
                    [format!("cc:patch:{TOOL_USE}"), String::from("patch")],
                    [format!("cc:result:{TOOL_USE}"), String::from("tool_result")],
                ]
            );
            assert_eq!(row_counts(&fixture.db).await, (2, 2));
        }
    }

    #[tokio::test]
    async fn claude_failures_persist_tool_failure_and_turn_failure_rows() {
        let mut fixture = Fixture::new().await;
        let turn_failure = json!({
            "hook_event_name": "StopFailure", "session_id": SESSION, "error": "rate_limit",
            "last_assistant_message": "API Error: Rate limit reached",
        });

        for (event, part_type) in [
            (bash_failure(SESSION, "toolu_bash_1"), "tool_failure"),
            (turn_failure, "turn_failure"),
        ] {
            let log = hook(&mut fixture.db, &event).await.expect(part_type);
            assert_eq!(log, [format!("debug claude_event_persisted {part_type}")]);
        }

        let parts = rows(
            &fixture.db,
            "SELECT p.session_id, m.role, p.type, p.text FROM parts p JOIN messages m \
             ON m.session_id = p.session_id AND m.message_id = p.message_id ORDER BY p.type",
        )
        .await;
        assert_eq!(parts.len(), 2);
        assert_eq!(
            parts[0][..3],
            [CANONICAL_SESSION, "assistant", "tool_failure"]
        );
        assert_eq!(
            serde_json::from_str::<Value>(&parts[0][3]).unwrap()["error"],
            "Exit code 1\nboom"
        );
        assert_eq!(
            parts[1][..3],
            [CANONICAL_SESSION, "assistant", "turn_failure"]
        );
        assert_eq!(
            serde_json::from_str::<Value>(&parts[1][3]).unwrap(),
            json!({"error": "rate_limit", "error_details": null, "message": "API Error: Rate limit reached"})
        );
    }

    #[tokio::test]
    async fn conversation_trace_logs_replaced_payloads_without_their_content() {
        let mut fixture = Fixture::new().await;
        let mut event = bash_failure(SESSION, "toolu_big");
        event["error"] = "x"
            .repeat(crate::services::hooks::tool_call_part::TOOL_CALL_LOCAL_CAPTURE_LIMIT_BYTES)
            .into();

        let log = hook(&mut fixture.db, &event).await.expect("persists");

        assert_eq!(
            log,
            [
                "warn capture_truncated",
                "debug claude_event_persisted tool_failure"
            ]
        );
    }

    #[tokio::test]
    async fn normalized_batches_still_persist_and_reject_mcp_tool_parts() {
        let mut fixture = Fixture::new().await;
        let item = |kind: &str, part_type: &str| {
            json!({
                "type": kind, "session_id": "s1", "message_id": "m1", "role": "user",
                "part_type": part_type, "text": "hi", "generated_at_unix_ms": 1
            })
        };
        let batch = json!({
            "tool_name": "opencode",
            "payloads": [item("message", ""), item("message.part", "text"), item("message.part", "mcp_tool")],
        });

        let request = parse_conversation_trace_request(&batch.to_string()).expect("request");
        let output =
            persist_conversation_trace_request(&mut fixture.db, &request, None::<&NoopLogger>)
                .await
                .expect("batch");

        assert!(
            output.contains("attempted=3, persisted_messages=1, persisted_parts=1, skipped=1"),
            "{output}"
        );
        assert_eq!(
            rows(&fixture.db, "SELECT session_id, type FROM parts").await,
            [["oc_s1", "text"]]
        );
    }

    mod pi_tool_parts {
        use super::*;
        use crate::services::agent_trace_db::PartType;
        use crate::services::hooks::tool_call_part::remote_tool_call_part_text;

        const CALL: &str = "call_6acha0TQ|fc_0db7f88e";

        fn item(part_type: &str, fields: &Value) -> Value {
            let mut item = json!({
                "type": "message.part",
                "session_id": "01a27a07-a668",
                "part_type": part_type,
                "tool_use_id": CALL,
                "tool_name": "bash",
                "tool_input": {"command": "exit 7"},
                "generated_at_unix_ms": 5,
            });
            for (key, value) in fields.as_object().expect("fields") {
                item[key] = value.clone();
            }
            item
        }

        async fn persist(fixture: &mut Fixture, producer: &str, payloads: &[Value]) -> String {
            let batch = json!({"tool_name": producer, "payloads": payloads});
            let request = parse_conversation_trace_request(&batch.to_string()).expect("request");
            persist_conversation_trace_request(&mut fixture.db, &request, None::<&NoopLogger>)
                .await
                .expect("batch")
        }

        #[tokio::test]
        async fn stages_share_the_native_call_id_and_store_no_agent_fields() {
            let mut fixture = Fixture::new().await;
            let content = json!([{"type": "text", "text": "ok"}]);
            let output = persist(
                &mut fixture,
                "pi",
                &[
                    item("tool_call", &json!({"agent_id": "a1", "agent_type": "x"})),
                    item("tool_result", &json!({"tool_response": content})),
                    item(
                        "tool_failure",
                        &json!({"error": "Command exited with code 7"}),
                    ),
                ],
            )
            .await;
            assert!(
                output.contains("attempted=3, persisted_messages=3, persisted_parts=3, skipped=0"),
                "{output}"
            );

            let parts = rows(
                &fixture.db,
                "SELECT p.type, p.message_id, p.tool_call_id, p.session_id, m.role,
                    COALESCE(p.agent_id, 'none'), COALESCE(p.agent_type, 'none'), p.text
                 FROM parts p JOIN messages m
                   ON m.session_id = p.session_id AND m.message_id = p.message_id
                 ORDER BY p.id",
            )
            .await;
            let expected = [
                (
                    "tool_call",
                    "pi:attempt",
                    PartType::ToolCall,
                    json!({"status": "requested", "original_bytes": 0}),
                ),
                (
                    "tool_result",
                    "pi:result",
                    PartType::ToolResult,
                    json!({"status": "success", "response": content, "original_bytes": 29}),
                ),
                (
                    "tool_failure",
                    "pi:tool",
                    PartType::ToolFailure,
                    json!({"status": "error", "error": "Command exited with code 7", "original_bytes": 28}),
                ),
            ];
            assert_eq!(parts.len(), expected.len());
            for (row, (name, namespace, part_type, outcome)) in parts.iter().zip(expected) {
                assert_eq!(
                    row[..7],
                    [
                        name,
                        &format!("{namespace}:{CALL}"),
                        CALL,
                        "pi_01a27a07-a668",
                        "assistant",
                        "none",
                        "none"
                    ]
                );
                let mut text = json!({
                    "tool_use_id": CALL,
                    "tool_name": "bash",
                    "input": {"command": "exit 7"},
                    "input_truncated": false,
                    "input_original_bytes": 20,
                    "truncated": false,
                });
                for (key, value) in outcome.as_object().expect("outcome") {
                    text[key] = value.clone();
                }
                assert_eq!(serde_json::from_str::<Value>(&row[7]).expect("text"), text);
                assert_eq!(
                    remote_tool_call_part_text(part_type, &row[7]).as_deref(),
                    Some(row[7].as_str())
                );
            }
        }

        #[tokio::test]
        async fn other_producers_and_unidentified_calls_store_nothing() {
            let mut fixture = Fixture::new().await;
            let stages = ["tool_call", "tool_result", "tool_failure"];
            let ordinary = json!({"message_id": "m1", "text": "{}"});
            let opencode = stages.map(|stage| item(stage, &ordinary));
            let output = persist(&mut fixture, "opencode", &opencode).await;
            assert!(output.contains("attempted=3"), "{output}");
            assert!(output.contains("skipped=3"), "{output}");

            let unidentified = [
                item("tool_call", &json!({"tool_use_id": " "})),
                item("tool_result", &json!({"tool_name": ""})),
                item("mcp_tool", &ordinary),
            ];
            let output = persist(&mut fixture, "pi", &unidentified).await;
            assert!(output.contains("skipped=3"), "{output}");
            assert_eq!(row_counts(&fixture.db).await, (0, 0));
        }
    }

    mod prompt_expansion {
        use super::*;
        use crate::services::hooks::claude_fixture::claude_fixture;

        async fn parts(db: &RepositoryAgentTraceDb) -> Vec<Vec<String>> {
            rows(
                db,
                "SELECT p.message_id, m.role, p.type, p.text FROM parts p JOIN messages m \
                 ON m.session_id = p.session_id AND m.message_id = p.message_id ORDER BY p.id",
            )
            .await
        }

        fn assert_expansion(row: &[String], expected: &Value) {
            let id = row[0]
                .strip_prefix("cc:expansion:")
                .expect("remote expansion ID");
            assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 7);
            assert_eq!(row[1..3], ["user", "prompt_expansion"]);
            assert_eq!(&serde_json::from_str::<Value>(&row[3]).unwrap(), expected);
        }

        #[tokio::test]
        async fn expansions_persist_the_invocation_exactly_as_received() {
            let mut plan = claude_fixture("UserPromptExpansion-slash_command");
            plan["command_name"] = "sce-plan".into();
            plan["command_args"] = " add a cache\n".into();
            plan["prompt"] = "/sce-plan  add a cache\n".into();

            for event in [
                claude_fixture("UserPromptExpansion-slash_command"),
                claude_fixture("UserPromptExpansion-skill"),
                plan,
            ] {
                let mut fixture = Fixture::new().await;
                let log = hook(&mut fixture.db, &event).await.expect("expansion");
                assert_eq!(log, ["debug claude_event_persisted prompt_expansion"]);

                let parts = parts(&fixture.db).await;
                assert_eq!(parts.len(), 1);
                assert_expansion(
                    &parts[0],
                    &json!({
                        "expansion_type": event["expansion_type"],
                        "command_name": event["command_name"],
                        "command_args": event["command_args"],
                        "command_source": event["command_source"],
                        "prompt": event["prompt"],
                        "prompt_id": event["prompt_id"],
                    }),
                );
            }
        }

        #[tokio::test]
        async fn expansions_sharing_a_prompt_id_stay_separate_from_each_other_and_the_prompt() {
            let mut fixture = Fixture::new().await;
            let expansion = claude_fixture("UserPromptExpansion-slash_command");
            let submit = json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": expansion["session_id"],
                "prompt_id": expansion["prompt_id"],
                "prompt": expansion["prompt"],
            });

            for event in [&expansion, &expansion, &submit] {
                hook(&mut fixture.db, event).await.expect("persists");
            }

            let parts = parts(&fixture.db).await;
            let types: Vec<_> = parts.iter().map(|row| row[2].as_str()).collect();
            assert_eq!(types, ["prompt_expansion", "prompt_expansion", "text"]);
            assert_ne!(parts[0][0], parts[1][0]);
            assert_eq!(row_counts(&fixture.db).await, (3, 3));
        }

        #[tokio::test]
        async fn an_expansion_without_a_command_name_or_prompt_writes_nothing() {
            for field in ["command_name", "prompt"] {
                let mut fixture = Fixture::new().await;
                let mut event = claude_fixture("UserPromptExpansion-skill");
                event.as_object_mut().unwrap().remove(field);

                assert!(hook(&mut fixture.db, &event).await.is_err(), "{field}");
                assert_eq!(row_counts(&fixture.db).await, (0, 0), "{field}");
            }
        }
    }

    mod post_tool_batch {
        use super::*;
        use crate::services::agent_trace_db::PartType;
        use crate::services::hooks::claude_fixture::claude_fixture;
        use crate::services::hooks::tool_call_part::remote_tool_call_part_text;

        async fn parts(db: &RepositoryAgentTraceDb) -> Vec<(String, String, Value)> {
            rows(db, "SELECT message_id, type, text FROM parts ORDER BY id")
                .await
                .into_iter()
                .map(|row| {
                    let text = serde_json::from_str(&row[2]).expect("part JSON");
                    (row[0].clone(), row[1].clone(), text)
                })
                .collect()
        }

        fn expected_part(event: &Value, index: usize) -> (String, String, Value) {
            let item = &event["tool_calls"][index];
            let response = &item["tool_response"];
            let mut part = json!({
                "tool_use_id": item["tool_use_id"],
                "tool_name": item["tool_name"],
                "input": item["tool_input"],
                "input_truncated": false,
                "input_original_bytes": item["tool_input"].to_string().len(),
                "status": "delivered",
                "response": response,
                "truncated": false,
                "original_bytes": response.to_string().len(),
                "effort_level": event["effort"]["level"],
                "prompt_id": event["prompt_id"],
                "batch_index": index,
            });
            for key in ["agent_id", "agent_type"] {
                if let Some(value) = event.get(key) {
                    part[key] = value.clone();
                }
            }
            let tool_use_id = item["tool_use_id"].as_str().expect("tool_use_id");
            (
                format!("cc:batch:{tool_use_id}"),
                String::from("tool_result"),
                part,
            )
        }

        #[tokio::test]
        async fn each_item_persists_one_delivered_part_in_batch_order() {
            let mut content_blocks = claude_fixture("PostToolBatch-parallel");
            content_blocks["tool_calls"][0]["tool_response"] =
                json!([{"type": "text", "text": "alpha"}]);
            let events = [
                content_blocks,
                claude_fixture("PostToolBatch-subagent"),
                claude_fixture("PostToolBatch-failed_tool"),
                claude_fixture("PostToolBatch-permission_declined"),
            ];

            for event in &events {
                let mut fixture = Fixture::new().await;
                let log = hook(&mut fixture.db, event).await.expect("batch");
                assert_eq!(log, ["debug claude_event_persisted tool_result"]);

                let count = event["tool_calls"].as_array().expect("items").len();
                let expected: Vec<_> = (0..count).map(|i| expected_part(event, i)).collect();
                assert_eq!(parts(&fixture.db).await, expected);
                for row in rows(&fixture.db, "SELECT text FROM parts").await {
                    assert_eq!(
                        remote_tool_call_part_text(PartType::ToolResult, &row[0]).as_deref(),
                        Some(row[0].as_str())
                    );
                }
            }
        }

        #[tokio::test]
        async fn batch_parts_coexist_with_the_result_part_and_replay_writes_nothing() {
            let mut fixture = Fixture::new().await;
            let result = claude_fixture("PostToolUse-Read");
            let batch = claude_fixture("PostToolBatch-parallel");
            hook(&mut fixture.db, &result).await.expect("result");
            let result_part = parts(&fixture.db).await;

            for expected in ["claude_event_persisted", "claude_event_replayed"] {
                let log = hook(&mut fixture.db, &batch).await.expect(expected);
                assert_eq!(log, [format!("debug {expected} tool_result")]);
                assert_eq!(row_counts(&fixture.db).await, (3, 3));
            }

            let tool_use_id = result["tool_use_id"].as_str().expect("tool_use_id");
            assert_eq!(
                parts(&fixture.db).await,
                [
                    result_part[0].clone(),
                    expected_part(&batch, 0),
                    expected_part(&batch, 1),
                ]
            );
            assert_eq!(result_part[0].0, format!("cc:result:{tool_use_id}"));
            assert_eq!(batch["tool_calls"][0]["tool_use_id"], tool_use_id);
        }

        #[tokio::test]
        async fn unidentified_items_are_skipped_and_reported() {
            let mut fixture = Fixture::new().await;
            let mut batch = claude_fixture("PostToolBatch-parallel");
            let identified = batch["tool_calls"][1].clone();
            let mut without_id = identified.clone();
            without_id.as_object_mut().unwrap().remove("tool_use_id");
            let mut without_name = identified.clone();
            without_name.as_object_mut().unwrap().remove("tool_name");
            batch["tool_calls"] = json!([without_id, identified, without_name, null]);

            let log = hook(&mut fixture.db, &batch).await.expect("batch");

            assert_eq!(
                log,
                [
                    "warn batch_item_skipped 3",
                    "debug claude_event_persisted tool_result"
                ]
            );
            assert_eq!(parts(&fixture.db).await, [expected_part(&batch, 1)]);
        }

        #[tokio::test]
        async fn a_batch_without_an_item_array_is_rejected() {
            let mut fixture = Fixture::new().await;
            let mut batch = claude_fixture("PostToolBatch-parallel");
            batch["tool_calls"] = json!({});

            assert!(hook(&mut fixture.db, &batch).await.is_err());
            assert_eq!(row_counts(&fixture.db).await, (0, 0));
        }
    }

    mod remote_identity {
        use super::*;
        use crate::services::agent_trace_db::{
            InsertMessageInsert, InsertPartInsert, MessageRole, PartType,
        };
        use crate::services::agent_trace_export::control_plane_contract::{
            check_message_row, check_part_row, take_proposed_part_metadata,
        };
        use crate::services::agent_trace_export::AgentTraceExportReader;
        use crate::services::hooks::claude_fixture::claude_fixture;

        const READ_TOOL_USE: &str = "toolu_011ZgxmdfG2yfiMQKQKwGR5H";
        const BATCH_TOOL_USE: &str = "toolu_011TK7AvyeaqWvAfNYu4sV96";

        async fn seed_historical(db: &mut RepositoryAgentTraceDb, session_id: &str) {
            for (message_id, part_type) in [
                (
                    format!("cc:local:result:{READ_TOOL_USE}"),
                    PartType::ToolResult,
                ),
                (
                    format!("cc:local:attempt:{READ_TOOL_USE}"),
                    PartType::ToolCall,
                ),
                (
                    format!("cc:local:batch:{BATCH_TOOL_USE}"),
                    PartType::ToolResult,
                ),
                (
                    String::from("cc:local:expansion:0198c0de-0000-7000-8000-000000000001"),
                    PartType::PromptExpansion,
                ),
            ] {
                db.insert_conversation_event(
                    InsertMessageInsert {
                        session_id: session_id.to_owned(),
                        message_id: message_id.clone(),
                        role: MessageRole::Assistant,
                        generated_at_unix_ms: 1,
                    },
                    InsertPartInsert {
                        part_type,
                        text: String::from(r#"{"historical":"secret"}"#),
                        session_id: session_id.to_owned(),
                        message_id,
                        generated_at_unix_ms: 1,
                        tool_call_id: None,
                        agent_id: None,
                        agent_type: None,
                    },
                )
                .await
                .expect("historical row");
            }
        }

        async fn stored_message_ids(db: &RepositoryAgentTraceDb) -> Vec<String> {
            rows(db, "SELECT message_id FROM parts ORDER BY id")
                .await
                .into_iter()
                .map(|row| row[0].clone())
                .collect()
        }

        fn expansion_uuid(message_id: &str) -> uuid::Uuid {
            let id = message_id
                .strip_prefix("cc:expansion:")
                .expect("remote expansion ID");
            let uuid = uuid::Uuid::parse_str(id).expect("UUID");
            assert_eq!(uuid.get_version_num(), 7, "{message_id}");
            uuid
        }

        #[tokio::test]
        async fn new_captures_use_stable_remote_identities_and_replays_add_no_rows() {
            let mut fixture = Fixture::new().await;
            let stable = [
                claude_fixture("PreToolUse-Read"),
                claude_fixture("PostToolUse-Read"),
                claude_fixture("PostToolBatch-parallel"),
            ];
            for event in &stable {
                hook(&mut fixture.db, event).await.expect("first capture");
            }
            let first = stored_message_ids(&fixture.db).await;
            assert_eq!(
                first,
                [
                    format!("cc:attempt:{READ_TOOL_USE}"),
                    format!("cc:result:{READ_TOOL_USE}"),
                    format!("cc:batch:{READ_TOOL_USE}"),
                    format!("cc:batch:{BATCH_TOOL_USE}"),
                ]
            );

            for event in &stable {
                hook(&mut fixture.db, event).await.expect("replay");
            }
            assert_eq!(stored_message_ids(&fixture.db).await, first);
            assert_eq!(row_counts(&fixture.db).await, (4, 4));
        }

        #[tokio::test]
        async fn every_expansion_gets_a_fresh_uuidv7_identity() {
            let mut fixture = Fixture::new().await;
            let expansion = claude_fixture("UserPromptExpansion-slash_command");

            hook(&mut fixture.db, &expansion).await.expect("first");
            hook(&mut fixture.db, &expansion).await.expect("second");

            let ids = stored_message_ids(&fixture.db).await;
            assert_eq!(ids.len(), 2);
            assert_ne!(expansion_uuid(&ids[0]), expansion_uuid(&ids[1]));
            assert_eq!(row_counts(&fixture.db).await, (2, 2));
        }

        #[tokio::test]
        async fn exported_new_rows_pair_and_conform_while_historical_rows_stay_excluded() {
            let mut fixture = Fixture::new().await;
            let session_id = format!(
                "cc_{}",
                claude_fixture("PostToolUse-Read")["session_id"]
                    .as_str()
                    .expect("session_id")
            );
            seed_historical(&mut fixture.db, &session_id).await;
            for name in [
                "PreToolUse-Read",
                "PostToolUse-Read",
                "PostToolBatch-parallel",
                "UserPromptExpansion-slash_command",
            ] {
                hook(&mut fixture.db, &claude_fixture(name))
                    .await
                    .expect(name);
            }

            let reader = AgentTraceExportReader::new(&fixture.db, &NoopLogger);
            let messages = reader.read_messages_after(0, 100).await.expect("messages");
            let parts = reader.read_parts_after(0, 100).await.expect("parts");

            let exported: Vec<&str> = parts.iter().map(|row| row.message_id.as_str()).collect();
            assert_eq!(
                exported[..4],
                [
                    format!("cc:attempt:{READ_TOOL_USE}"),
                    format!("cc:result:{READ_TOOL_USE}"),
                    format!("cc:batch:{READ_TOOL_USE}"),
                    format!("cc:batch:{BATCH_TOOL_USE}"),
                ]
            );
            assert_eq!(exported.len(), 5);
            expansion_uuid(exported[4]);
            assert_eq!(
                messages
                    .iter()
                    .map(|row| row.message_id.as_str())
                    .collect::<Vec<_>>(),
                exported
            );
            assert_eq!(row_counts(&fixture.db).await, (9, 9));

            let tool_call = |id: &str| [Some(id.to_owned()), None, None];
            let expected_metadata = [
                tool_call(READ_TOOL_USE),
                tool_call(READ_TOOL_USE),
                tool_call(READ_TOOL_USE),
                tool_call(BATCH_TOOL_USE),
                [None, None, None],
            ];
            for (part, expected_metadata) in parts.iter().zip(expected_metadata) {
                let mut part_row = serde_json::to_value(part).expect("part row");
                assert_eq!(
                    take_proposed_part_metadata(&mut part_row),
                    expected_metadata,
                    "{}",
                    part.message_id
                );
                assert_eq!(check_part_row(&part_row), [], "{}", part.message_id);
                let paired: Vec<_> = messages
                    .iter()
                    .filter(|message| {
                        message.session_id == part.session_id
                            && message.message_id == part.message_id
                    })
                    .collect();
                assert_eq!(paired.len(), 1, "{}", part.message_id);
                let message_row = serde_json::to_value(paired[0]).expect("message row");
                assert_eq!(
                    check_message_row(&message_row, &part_row),
                    [],
                    "{}",
                    part.message_id
                );
            }
        }
    }

    mod silent_claude_stdout {
        use super::*;
        use crate::services::hooks::conversation_trace::{
            log_conversation_trace_fail_open, run_conversation_trace_payload,
        };

        const FAILED_OPEN: &str = "conversation-trace hook intake failed open; error logged.";

        #[tokio::test]
        async fn db_open_failure_is_silent_for_claude_only() {
            let not_a_repository = tempfile::tempdir().expect("temp dir");
            let claude = json!({"hook_event_name": "UserPromptSubmit", "session_id": SESSION, "prompt": "hi"});
            let normalized = json!({"tool_name": "opencode", "payloads": []});

            for (payload, expected) in [(claude, ""), (normalized, FAILED_OPEN)] {
                let logger = RecordingLogger::default();
                let stdout = run_conversation_trace_payload(
                    not_a_repository.path(),
                    &payload.to_string(),
                    Some(&logger),
                )
                .await;

                assert_eq!(stdout, expected, "{payload}");
                assert!(
                    logger
                        .entries()
                        .contains(&String::from("error agent_trace_db_open_failed")),
                    "{payload}"
                );
            }
        }

        #[test]
        fn errors_are_silent_only_when_the_payload_is_a_claude_event() {
            let cases = [
                (Some(r#"{"hook_event_name":"SessionStart"}"#), ""),
                (Some(r#"{"hook_event_name":"UserPromptSubmit"}"#), ""),
                (Some(r#"{"tool_name":"pi"}"#), FAILED_OPEN),
                (Some("not json"), FAILED_OPEN),
                (None, FAILED_OPEN),
            ];
            for (payload, expected) in cases {
                let logger = RecordingLogger::default();
                let stdout = log_conversation_trace_fail_open(
                    &anyhow::anyhow!("boom"),
                    Some(&logger),
                    payload,
                );

                assert_eq!(stdout, expected, "{payload:?}");
                assert_eq!(logger.entries(), ["error error"], "{payload:?}");
            }
        }

        #[tokio::test]
        async fn persisted_replayed_and_ignored_outcomes_are_logged_not_printed() {
            let mut fixture = Fixture::new().await;
            let failure = bash_failure(SESSION, "toolu_bash_1");
            let ignored = json!({
                "hook_event_name": "PostToolUse", "session_id": SESSION, "tool_name": "Write",
            });

            for (event, expected) in [
                (&failure, "debug claude_event_persisted tool_failure"),
                (&failure, "debug claude_event_replayed tool_failure"),
                (&ignored, "debug claude_event_ignored"),
            ] {
                let log = hook(&mut fixture.db, event).await.expect(expected);
                assert_eq!(log, [expected]);
            }
        }
    }

    mod opencode_execution {
        use super::*;
        use crate::services::hooks::conversation_trace::{
            normalized_conversation_trace_payload,
            persist_conversation_trace_payload_to_agent_trace_db_with,
        };

        const PARENT: &str = "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ";
        const CHILD: &str = "ses_d8ef8002dffexERRuE2b6CdcDz";
        const PROMPT: &str = "msg_27107f4360018AimcfpYM67krP";
        const STEP: &str = "msg_27107f587001tEg2OxfcyAwLa7";
        const CHILD_STEP: &str = "msg_27107ffe20014F4rgviugREEfX";

        fn model() -> Value {
            json!({"id": "deepseek-v4.1-flash-free", "providerID": "opencode", "variant": "default"})
        }

        fn execution(session_id: &str, observation: &str, fields: Value) -> Value {
            let mut item = json!({
                "type": "execution",
                "observation": observation,
                "session_id": session_id,
                "generated_at_unix_ms": 1_797_192_678_473_i64,
            });
            let Value::Object(fields) = fields else {
                panic!("fields object");
            };
            for (key, value) in fields {
                item[key] = value;
            }
            item
        }

        fn envelope(tool_name: &str, payloads: Vec<Value>) -> Value {
            json!({"tool_name": tool_name, "payloads": Value::Array(payloads)})
        }

        async fn send(db: &mut RepositoryAgentTraceDb, batch: &Value) -> (String, Vec<String>) {
            let request = parse_conversation_trace_request(&batch.to_string()).expect("request");
            let logger = RecordingLogger::default();
            let output = persist_conversation_trace_request(db, &request, Some(&logger))
                .await
                .expect("batch");
            (output, logger.entries())
        }

        async fn executions(db: &RepositoryAgentTraceDb) -> Vec<(String, String, String, Value)> {
            rows(
                db,
                "SELECT session_id, COALESCE(agent_id, ''), harness, payload \
                 FROM agent_observations ORDER BY payload",
            )
            .await
            .into_iter()
            .map(|row| {
                (
                    row[0].clone(),
                    row[1].clone(),
                    row[2].clone(),
                    serde_json::from_str(&row[3]).expect("payload JSON"),
                )
            })
            .collect()
        }

        fn parsed_payloads(items: Vec<Value>) -> Vec<Value> {
            let request = envelope("opencode", items);
            let payload = normalized_conversation_trace_payload(
                request.as_object().expect("envelope object"),
            )
            .expect("payload");
            assert_eq!(payload.execution.skipped, []);
            payload
                .execution
                .inserts
                .into_iter()
                .map(|insert| serde_json::to_value(insert.payload).expect("payload JSON"))
                .collect()
        }

        fn step_request(native_id: &str, session_id: &str) -> Value {
            json!({"harness": "opencode", "session_id": session_id, "source": "assistant_message", "native_id": native_id})
        }

        #[tokio::test]
        async fn step_message_with_request_start_and_link_stores_the_message_and_both_rows() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![
                    json!({"type": "message", "session_id": PARENT, "message_id": STEP, "role": "assistant", "generated_at_unix_ms": 1_797_192_678_473_i64}),
                    execution(
                        PARENT,
                        "step_started",
                        json!({"assistant_message_id": STEP, "model": model()}),
                    ),
                    execution(
                        PARENT,
                        "request_turn_linked",
                        json!({
                            "assistant_message_id": STEP,
                            "turn": {"session_id": PARENT, "first_user_message_id": PROMPT},
                        }),
                    ),
                ],
            );

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.contains(
                    "persisted_messages=1, persisted_parts=0, skipped=0, persisted_executions=2"
                ),
                "{output}"
            );
            assert_eq!(log, Vec::<String>::new());
            assert_eq!(
                rows(
                    &fixture.db,
                    "SELECT session_id, message_id, role FROM messages"
                )
                .await,
                [[
                    format!("oc_{PARENT}"),
                    STEP.to_string(),
                    String::from("assistant")
                ]]
            );
            let session = format!("oc_{PARENT}");
            assert_eq!(
                executions(&fixture.db).await,
                [
                    (
                        session.clone(),
                        String::new(),
                        String::from("opencode"),
                        json!({
                            "type": "request_started",
                            "request": step_request(STEP, PARENT),
                            "kind": "step",
                            "model_id": "opencode/deepseek-v4.1-flash-free",
                        }),
                    ),
                    (
                        session,
                        String::new(),
                        String::from("opencode"),
                        json!({
                            "type": "request_turn_linked",
                            "request": step_request(STEP, PARENT),
                            "turn": {"harness": "opencode", "session_id": PARENT, "first_user_message_id": PROMPT},
                        }),
                    ),
                ]
            );
            let ids = rows(&fixture.db, "SELECT observation_id FROM agent_observations").await;
            assert!(ids.iter().all(|id| id[0].starts_with("exec-")), "{ids:?}");
        }

        #[test]
        fn step_terminal_events_map_to_outcome_error_and_usage() {
            let ended = |fields: Value| {
                let mut fields = fields;
                fields["assistant_message_id"] = STEP.into();
                fields["model"] = model();
                fields["started"] = 1_797_192_676_747_i64.into();
                fields
            };
            let payloads = parsed_payloads(vec![
                execution(
                    PARENT,
                    "step_ended",
                    ended(json!({
                        "finish": "tool-calls",
                        "tokens": {"input": 4303, "output": 152, "reasoning": 0, "cache": {"read": 768, "write": 0}},
                    })),
                ),
                execution(
                    PARENT,
                    "step_ended",
                    ended(json!({"finish": "error", "tokens": null})),
                ),
                execution(
                    PARENT,
                    "step_failed",
                    ended(json!({
                        "error": {"type": "aborted", "message": "Step interrupted"},
                        "tokens": {"input": 4281, "output": 66, "reasoning": 147, "cache": {"read": 768, "write": 0}},
                    })),
                ),
                execution(
                    PARENT,
                    "step_failed",
                    ended(json!({
                        "error": {"type": "api", "message": "Rate limit exceeded"},
                        "tokens": null,
                    })),
                ),
                execution(
                    PARENT,
                    "step_ended",
                    ended(json!({"finish": "stop", "tokens": {"input": 0, "output": 7}})),
                ),
                execution(PARENT, "step_failed", json!({"assistant_message_id": STEP})),
            ]);

            let summary: Vec<_> = payloads
                .iter()
                .map(|payload| {
                    (
                        payload["outcome"].clone(),
                        payload.get("error").cloned(),
                        payload["usage"].clone(),
                    )
                })
                .collect();
            assert_eq!(
                summary,
                [
                    (
                        json!("completed"),
                        None,
                        json!({"state": "final", "input_tokens": 4303, "output_tokens": 152, "cache_read_tokens": 768, "cache_write_tokens": 0, "reasoning_tokens": 0}),
                    ),
                    (json!("failed"), None, json!({"state": "unreported"})),
                    (
                        json!("cancelled"),
                        Some(json!("Step interrupted")),
                        json!({"state": "final", "input_tokens": 4281, "output_tokens": 66, "cache_read_tokens": 768, "cache_write_tokens": 0, "reasoning_tokens": 147}),
                    ),
                    (
                        json!("failed"),
                        Some(json!("Rate limit exceeded")),
                        json!({"state": "unreported"}),
                    ),
                    (
                        json!("completed"),
                        None,
                        json!({"state": "final", "input_tokens": 0, "output_tokens": 7}),
                    ),
                    (json!("failed"), None, json!({"state": "unreported"})),
                ]
            );
            for payload in &payloads[..5] {
                assert_eq!(payload["kind"], "step");
                assert_eq!(payload["model_id"], "opencode/deepseek-v4.1-flash-free");
                assert_eq!(payload["started_at_ms"], 1_797_192_676_747_i64);
                assert_eq!(payload.get("response_id"), None);
            }
            assert_eq!(payloads[5].get("model_id"), None);
            assert_eq!(payloads[5].get("started_at_ms"), None);
        }

        #[test]
        fn turn_items_map_to_opencode_turn_keys_and_outcomes() {
            let payloads = parsed_payloads(vec![
                execution(
                    PARENT,
                    "turn_started",
                    json!({"first_user_message_id": PROMPT}),
                ),
                execution(
                    PARENT,
                    "turn_ended",
                    json!({"first_user_message_id": PROMPT, "outcome": "completed"}),
                ),
                execution(
                    PARENT,
                    "turn_ended",
                    json!({"first_user_message_id": PROMPT, "outcome": "interrupted"}),
                ),
            ]);
            let turn = json!({"harness": "opencode", "session_id": PARENT, "first_user_message_id": PROMPT});

            assert_eq!(
                payloads,
                [
                    json!({"type": "turn_started", "turn": turn}),
                    json!({"type": "turn_ended", "turn": turn, "outcome": "completed"}),
                    json!({"type": "turn_ended", "turn": turn, "outcome": "interrupted"}),
                ]
            );
        }

        #[tokio::test]
        async fn child_step_stores_the_child_agent_and_links_to_the_parent_turn() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![execution(
                    CHILD,
                    "request_turn_linked",
                    json!({
                        "agent_id": CHILD,
                        "assistant_message_id": CHILD_STEP,
                        "turn": {"session_id": PARENT, "first_user_message_id": PROMPT},
                    }),
                )],
            );

            send(&mut fixture.db, &batch).await;

            assert_eq!(
                executions(&fixture.db).await,
                [(
                    format!("oc_{CHILD}"),
                    CHILD.to_string(),
                    String::from("opencode"),
                    json!({
                        "type": "request_turn_linked",
                        "request": step_request(CHILD_STEP, CHILD),
                        "turn": {"harness": "opencode", "session_id": PARENT, "first_user_message_id": PROMPT},
                    }),
                )]
            );
        }

        #[tokio::test]
        async fn replayed_envelope_adds_no_execution_row() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![
                    execution(
                        PARENT,
                        "turn_started",
                        json!({"first_user_message_id": PROMPT}),
                    ),
                    execution(
                        PARENT,
                        "step_started",
                        json!({"assistant_message_id": STEP, "model": model()}),
                    ),
                ],
            );

            let (first, _) = send(&mut fixture.db, &batch).await;
            let (second, _) = send(&mut fixture.db, &batch).await;

            assert!(first.contains("persisted_executions=2"), "{first}");
            assert!(second.contains("persisted_executions=0"), "{second}");
            assert_eq!(executions(&fixture.db).await.len(), 2);
        }

        #[tokio::test]
        async fn rejected_execution_batch_keeps_the_conversation_rows() {
            let fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![
                    json!({"type": "message", "session_id": PARENT, "message_id": STEP, "role": "assistant", "generated_at_unix_ms": 1}),
                    json!({"type": "message.part", "session_id": PARENT, "message_id": STEP, "part_type": "text", "text": "hi", "generated_at_unix_ms": 1}),
                    execution(
                        PARENT,
                        "step_started",
                        json!({"assistant_message_id": STEP}),
                    ),
                ],
            );
            let payload = normalized_conversation_trace_payload(batch.as_object().expect("object"))
                .expect("payload");
            let logger = RecordingLogger::default();

            let summary = persist_conversation_trace_payload_to_agent_trace_db_with(
                payload,
                Some(&logger),
                async |inserts| fixture.db.insert_messages(inserts).await,
                async |inserts| fixture.db.insert_parts(inserts).await,
                async |_| Err(anyhow::anyhow!("execution insert rejected")),
                async |observation| fixture.db.insert_agent_observation(observation).await,
            )
            .await;

            assert_eq!(
                summary.render(),
                "conversation-trace hook persisted mixed payload batch to AgentTraceDb: attempted=3, persisted_messages=1, persisted_parts=1, skipped=1, persisted_executions=0."
            );
            assert_eq!(row_counts(&fixture.db).await, (1, 1));
            assert_eq!(executions(&fixture.db).await, []);
            assert_eq!(
                logger.entries(),
                ["warn agent_trace_db_batch_failed execution 1"]
            );
        }

        #[tokio::test]
        async fn pi_execution_items_are_skipped_and_store_nothing() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "pi",
                vec![
                    json!({"type": "message", "session_id": "pi-s", "message_id": "m1", "role": "user", "generated_at_unix_ms": 1}),
                    execution(
                        "pi-s",
                        "turn_started",
                        json!({"first_user_message_id": "m1"}),
                    ),
                ],
            );

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.contains(
                    "persisted_messages=1, persisted_parts=0, skipped=1, persisted_executions=0"
                ),
                "{output}"
            );
            assert_eq!(log, ["warn payload_skipped execution 1"]);
            assert_eq!(executions(&fixture.db).await, []);
        }

        #[tokio::test]
        async fn invalid_execution_items_are_skipped_without_blocking_valid_ones() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![
                    execution(PARENT, "step_started", json!({"assistant_message_id": " "})),
                    execution(
                        PARENT,
                        "request_turn_linked",
                        json!({
                            "assistant_message_id": STEP,
                            "turn": {"session_id": PARENT, "first_user_message_id": ""},
                        }),
                    ),
                    execution(PARENT, "step_paused", json!({"assistant_message_id": STEP})),
                    execution(
                        PARENT,
                        "compaction_request_started",
                        json!({"input_id": " "}),
                    ),
                    execution(
                        PARENT,
                        "turn_started",
                        json!({"first_user_message_id": PROMPT}),
                    ),
                ],
            );

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.contains("skipped=4, persisted_executions=1"),
                "{output}"
            );
            assert_eq!(
                log,
                [
                    "warn payload_skipped execution 0",
                    "warn payload_skipped execution 1",
                    "warn payload_skipped execution 2",
                    "warn payload_skipped execution 3",
                ]
            );
            assert_eq!(executions(&fixture.db).await.len(), 1);
        }

        mod compaction {
            use super::*;

            const OC_E20_SESSION: &str = "ses_d8eef9d63ffeDHpBrz3NL7olXe";
            const OC_E20_INPUT: &str = "msg_2711085cb0010274HZULdS6Cfp";
            const OC_E27_SESSION: &str = "ses_d8eee791affeII3PGCAwHU2SMu";
            const OC_E27_INPUT: &str = "msg_27111e7c5001iP94CS81INYj29";

            fn compaction_request(session_id: &str, input_id: &str) -> Value {
                json!({"harness": "opencode", "session_id": session_id, "source": "compaction_input", "native_id": input_id})
            }

            #[test]
            fn native_compactions_map_to_one_compaction_request_with_native_model_and_usage() {
                let cases = [
                    (
                        OC_E20_SESSION,
                        OC_E20_INPUT,
                        "big-pickle",
                        "opencode/big-pickle",
                        [5017, 200, 0, 768, 0],
                    ),
                    (
                        OC_E27_SESSION,
                        OC_E27_INPUT,
                        "deepseek-v4.1-flash-free",
                        "opencode/deepseek-v4.1-flash-free",
                        [672, 118, 0, 5120, 0],
                    ),
                ];
                for (session, input, native_model, model_id, [inp, out, reasoning, read, write]) in
                    cases
                {
                    let payloads = parsed_payloads(vec![
                        execution(
                            session,
                            "compaction_request_started",
                            json!({"input_id": input}),
                        ),
                        execution(
                            session,
                            "compaction_request_turn_linked",
                            json!({
                                "input_id": input,
                                "turn": {"session_id": session, "first_user_message_id": PROMPT},
                            }),
                        ),
                        execution(
                            session,
                            "compaction_request_ended",
                            json!({
                                "input_id": input,
                                "model": {"id": native_model, "providerID": "opencode", "variant": "default"},
                                "tokens": {"input": inp, "output": out, "reasoning": reasoning, "cache": {"read": read, "write": write}},
                            }),
                        ),
                    ]);

                    assert_eq!(
                        payloads,
                        [
                            json!({
                                "type": "request_started",
                                "request": compaction_request(session, input),
                                "kind": "compaction",
                            }),
                            json!({
                                "type": "request_turn_linked",
                                "request": compaction_request(session, input),
                                "turn": {"harness": "opencode", "session_id": session, "first_user_message_id": PROMPT},
                            }),
                            json!({
                                "type": "request_ended",
                                "request": compaction_request(session, input),
                                "kind": "compaction",
                                "model_id": model_id,
                                "outcome": "completed",
                                "usage": {
                                    "state": "final",
                                    "input_tokens": inp,
                                    "output_tokens": out,
                                    "cache_read_tokens": read,
                                    "cache_write_tokens": write,
                                    "reasoning_tokens": reasoning,
                                },
                            }),
                        ],
                        "{session}"
                    );
                }
            }

            #[test]
            fn null_or_absent_compaction_tokens_map_to_unreported() {
                let payloads = parsed_payloads(vec![
                    execution(
                        OC_E20_SESSION,
                        "compaction_request_ended",
                        json!({"input_id": OC_E20_INPUT, "tokens": null}),
                    ),
                    execution(
                        OC_E20_SESSION,
                        "compaction_request_ended",
                        json!({"input_id": OC_E20_INPUT}),
                    ),
                ]);

                let usages: Vec<&Value> =
                    payloads.iter().map(|payload| &payload["usage"]).collect();
                assert_eq!(usages, [&json!({"state": "unreported"}); 2]);
            }

            #[tokio::test]
            async fn compaction_envelopes_store_the_lifecycle_fact_and_the_request() {
                let mut fixture = Fixture::new().await;
                let lifecycle = |observation: &str| {
                    json!({
                        "type": "lifecycle",
                        "observation": observation,
                        "reason": "manual",
                        "session_id": OC_E20_SESSION,
                        "generated_at_unix_ms": 1_797_193_237_967_i64,
                    })
                };
                let start = envelope(
                    "opencode",
                    vec![
                        lifecycle("compaction_started"),
                        execution(
                            OC_E20_SESSION,
                            "compaction_request_started",
                            json!({"input_id": OC_E20_INPUT}),
                        ),
                    ],
                );
                let end = envelope(
                    "opencode",
                    vec![
                        lifecycle("compaction_ended"),
                        execution(
                            OC_E20_SESSION,
                            "compaction_request_ended",
                            json!({"input_id": OC_E20_INPUT}),
                        ),
                    ],
                );

                for batch in [start, end] {
                    let (output, log) = send(&mut fixture.db, &batch).await;

                    assert!(
                        output.contains("persisted_executions=1, persisted_lifecycle=1."),
                        "{output}"
                    );
                    assert_eq!(log, Vec::<String>::new());
                }
            }
        }
    }

    mod opencode_lifecycle {
        use super::*;
        use crate::services::agent_trace_db::SubagentIdentityError;
        use crate::services::hooks::conversation_trace::normalized_conversation_trace_payload;

        const PARENT: &str = "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ";
        const CHILD: &str = "ses_d8ef8002dffexERRuE2b6CdcDz";
        const COMPACTED: &str = "ses_d8eef9d63ffeDHpBrz3NL7olXe";
        const PERMISSION_SESSION: &str = "ses_d8ef6c6c7ffeh0eq9cheC4ti0i";
        const TOOL_CALL: &str = "call_adb94838dffe4f3590f3a47f";

        fn lifecycle(session_id: &str, observation: &str, fields: Value) -> Value {
            let mut item = json!({
                "type": "lifecycle",
                "observation": observation,
                "session_id": session_id,
                "generated_at_unix_ms": 1_797_193_237_967_i64,
            });
            let Value::Object(fields) = fields else {
                panic!("fields object");
            };
            for (key, value) in fields {
                item[key] = value;
            }
            item
        }

        fn envelope(tool_name: &str, payloads: Vec<Value>) -> Value {
            json!({"tool_name": tool_name, "payloads": Value::Array(payloads)})
        }

        async fn send(db: &mut RepositoryAgentTraceDb, batch: &Value) -> (String, Vec<String>) {
            let request = parse_conversation_trace_request(&batch.to_string()).expect("request");
            let logger = RecordingLogger::default();
            let output = persist_conversation_trace_request(db, &request, Some(&logger))
                .await
                .expect("batch");
            (output, logger.entries())
        }

        async fn observations(
            db: &RepositoryAgentTraceDb,
        ) -> Vec<(String, Option<String>, String, Value)> {
            rows(
                db,
                "SELECT session_id, COALESCE(agent_id, '<null>'), harness, payload \
                 FROM agent_observations ORDER BY observed_at_ms, payload",
            )
            .await
            .into_iter()
            .map(|row| {
                (
                    row[0].clone(),
                    (row[1] != "<null>").then(|| row[1].clone()),
                    row[2].clone(),
                    serde_json::from_str(&row[3]).expect("payload JSON"),
                )
            })
            .collect()
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn manual_compaction_stores_start_and_end_with_the_trigger_only() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![
                    lifecycle(
                        COMPACTED,
                        "compaction_started",
                        json!({"reason": "manual", "inputID": "msg_2711085cb0010274HZULdS6Cfp"}),
                    ),
                    lifecycle(
                        COMPACTED,
                        "compaction_ended",
                        json!({
                            "reason": "manual",
                            "model": {"id": "big-pickle", "providerID": "opencode"},
                            "text": "## Objective\n- remember KIWI",
                            "tokens": {"input": 5017, "output": 200, "reasoning": 0, "cache": {"read": 768, "write": 0}},
                        }),
                    ),
                ],
            );

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.ends_with("skipped=0, persisted_executions=0, persisted_lifecycle=2."),
                "{output}"
            );
            assert_eq!(log, Vec::<String>::new());
            let session = format!("oc_{COMPACTED}");
            assert_eq!(
                observations(&fixture.db).await,
                [
                    (
                        session.clone(),
                        None,
                        "opencode".to_string(),
                        json!({"type": "compaction_ended", "trigger": "manual"})
                    ),
                    (
                        session,
                        None,
                        "opencode".to_string(),
                        json!({"type": "compaction_started", "trigger": "manual"})
                    ),
                ]
            );
            let stored = rows(&fixture.db, "SELECT payload FROM agent_observations").await;
            assert!(
                stored
                    .iter()
                    .all(|row| !row[0].contains("KIWI") && !row[0].contains("5017")),
                "{stored:?}"
            );
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn child_session_created_stores_subagent_started_on_the_parent_session() {
            let mut fixture = Fixture::new().await;
            let mut item = lifecycle(PARENT, "subagent_started", json!({"agent_type": "general"}));
            item["agent_id"] = json!(CHILD);

            let (output, log) = send(&mut fixture.db, &envelope("opencode", vec![item])).await;

            assert!(output.ends_with("persisted_lifecycle=1."), "{output}");
            assert_eq!(log, Vec::<String>::new());
            assert_eq!(
                observations(&fixture.db).await,
                [(
                    format!("oc_{PARENT}"),
                    Some(CHILD.to_string()),
                    "opencode".to_string(),
                    json!({"type": "subagent_started", "agent_type": "general"})
                )]
            );
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn subagent_without_a_child_id_is_rejected_by_the_identity_check_and_logged() {
            let mut fixture = Fixture::new().await;
            let mut blank = lifecycle(PARENT, "subagent_started", json!({"agent_type": "general"}));
            blank["agent_id"] = json!(" ");
            let missing = lifecycle(PARENT, "subagent_started", json!({"agent_type": "general"}));
            let batch = envelope("opencode", vec![blank, missing]);

            let payload = normalized_conversation_trace_payload(batch.as_object().expect("object"))
                .expect("payload");
            assert_eq!(payload.lifecycle.skipped, []);
            for observation in payload.lifecycle.inserts {
                let error = fixture
                    .db
                    .insert_agent_observation(observation)
                    .await
                    .expect_err("identity rejected");
                assert_eq!(
                    error.downcast_ref::<SubagentIdentityError>(),
                    Some(&SubagentIdentityError::MissingAgentId)
                );
            }

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.ends_with("skipped=2, persisted_executions=0, persisted_lifecycle=0."),
                "{output}"
            );
            assert_eq!(
                log,
                [
                    "warn agent_trace_db_batch_failed lifecycle 1",
                    "warn agent_trace_db_batch_failed lifecycle 1",
                ]
            );
            assert_eq!(observations(&fixture.db).await, []);
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn model_selection_stores_provider_qualified_models_without_a_source() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![lifecycle(
                    "ses_d8ef7520bffeyhLb13uSYQEA5H",
                    "model_changed",
                    json!({
                        "model": {"id": "deepseek-v4.1-flash-free", "providerID": "opencode"},
                        "previous": {"id": "big-pickle", "providerID": "opencode", "variant": "default"},
                    }),
                )],
            );

            send(&mut fixture.db, &batch).await;

            assert_eq!(
                observations(&fixture.db).await,
                [(
                    "oc_ses_d8ef7520bffeyhLb13uSYQEA5H".to_string(),
                    None,
                    "opencode".to_string(),
                    json!({
                        "type": "model_changed",
                        "from_model": "opencode/big-pickle",
                        "to_model": "opencode/deepseek-v4.1-flash-free",
                    })
                )]
            );
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn permission_request_and_denial_store_the_action_and_tool_call() {
            let mut fixture = Fixture::new().await;
            let fields = json!({"action": "edit", "tool_call_id": TOOL_CALL});
            let mut child_request = lifecycle(CHILD, "permission_requested", fields.clone());
            child_request["agent_id"] = json!(CHILD);
            let batch = envelope(
                "opencode",
                vec![
                    lifecycle(PERMISSION_SESSION, "permission_requested", fields.clone()),
                    lifecycle(PERMISSION_SESSION, "permission_denied", fields),
                    child_request,
                ],
            );

            send(&mut fixture.db, &batch).await;

            let session = format!("oc_{PERMISSION_SESSION}");
            let mut stored = observations(&fixture.db).await;
            stored.sort_by(|left, right| {
                left.0
                    .cmp(&right.0)
                    .then(left.3.to_string().cmp(&right.3.to_string()))
            });
            assert_eq!(
                stored,
                [
                    (
                        session.clone(),
                        None,
                        "opencode".to_string(),
                        json!({"type": "permission_denied", "tool_name": "edit", "tool_call_id": TOOL_CALL})
                    ),
                    (
                        session,
                        None,
                        "opencode".to_string(),
                        json!({"type": "permission_requested", "tool_name": "edit", "tool_call_id": TOOL_CALL})
                    ),
                    (
                        format!("oc_{CHILD}"),
                        Some(CHILD.to_string()),
                        "opencode".to_string(),
                        json!({"type": "permission_requested", "tool_name": "edit", "tool_call_id": TOOL_CALL})
                    ),
                ]
            );
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn invalid_and_non_opencode_lifecycle_items_are_skipped_without_blocking_valid_ones()
        {
            let mut fixture = Fixture::new().await;
            let mut blank_agent =
                lifecycle(COMPACTED, "compaction_started", json!({"reason": "manual"}));
            blank_agent["agent_id"] = json!("");
            let batch = envelope(
                "opencode",
                vec![
                    lifecycle(
                        PERMISSION_SESSION,
                        "permission_requested",
                        json!({"action": " "}),
                    ),
                    lifecycle(" ", "compaction_started", json!({"reason": "manual"})),
                    lifecycle(COMPACTED, "session_ended", json!({})),
                    blank_agent,
                    lifecycle(COMPACTED, "compaction_started", json!({"reason": "manual"})),
                ],
            );

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.ends_with("skipped=4, persisted_executions=0, persisted_lifecycle=1."),
                "{output}"
            );
            assert_eq!(
                log,
                [
                    "warn payload_skipped lifecycle 0",
                    "warn payload_skipped lifecycle 1",
                    "warn payload_skipped lifecycle 2",
                    "warn payload_skipped lifecycle 3",
                ]
            );
            assert_eq!(observations(&fixture.db).await.len(), 1);

            let pi = envelope(
                "pi",
                vec![lifecycle(
                    COMPACTED,
                    "compaction_started",
                    json!({"reason": "manual"}),
                )],
            );
            let (output, log) = send(&mut fixture.db, &pi).await;

            assert!(
                output.ends_with("skipped=1, persisted_executions=0, persisted_lifecycle=0."),
                "{output}"
            );
            assert_eq!(log, ["warn payload_skipped lifecycle 0"]);
            assert_eq!(observations(&fixture.db).await.len(), 1);
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn lifecycle_items_add_no_execution_row() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![
                    lifecycle(COMPACTED, "compaction_started", json!({"reason": "manual"})),
                    lifecycle(COMPACTED, "compaction_ended", json!({"reason": "manual"})),
                ],
            );

            send(&mut fixture.db, &batch).await;

            let execution_rows = rows(
                &fixture.db,
                "SELECT observation_id FROM agent_observations \
                 WHERE observation_id LIKE 'exec-%' \
                    OR json_extract(payload, '$.type') LIKE 'request_%' \
                    OR json_extract(payload, '$.type') LIKE 'turn_%'",
            )
            .await;
            assert_eq!(execution_rows, Vec::<Vec<String>>::new());
        }

        const TITLED: &str = "ses_d8eee791affeII3PGCAwHU2SMu";

        fn usage_snapshot(session_id: &str, at_ms: i64, counters: [u64; 5]) -> Value {
            let [input, output, reasoning, cache_read, cache_write] = counters;
            let mut item = lifecycle(
                session_id,
                "session_usage_reported",
                json!({"tokens": {
                    "input": input,
                    "output": output,
                    "reasoning": reasoning,
                    "cache": {"read": cache_read, "write": cache_write},
                }}),
            );
            item["generated_at_unix_ms"] = json!(at_ms);
            item
        }

        fn stored_usage(counters: [u64; 5]) -> Value {
            let [input, output, reasoning, cache_read, cache_write] = counters;
            json!({"type": "session_usage_reported", "tokens": {
                "input_tokens": input,
                "output_tokens": output,
                "cache_read_tokens": cache_read,
                "cache_write_tokens": cache_write,
                "reasoning_tokens": reasoning,
            }})
        }

        async fn replay_usage_snapshots(session_id: &str, snapshots: &[(i64, [u64; 5])]) {
            let mut fixture = Fixture::new().await;
            for (at_ms, counters) in snapshots {
                let batch = envelope(
                    "opencode",
                    vec![usage_snapshot(session_id, *at_ms, *counters)],
                );
                let (output, log) = send(&mut fixture.db, &batch).await;
                assert!(
                    output.ends_with("skipped=0, persisted_executions=0, persisted_lifecycle=1."),
                    "{output}"
                );
                assert_eq!(log, Vec::<String>::new());
            }

            let session = format!("oc_{session_id}");
            let expected: Vec<_> = snapshots
                .iter()
                .map(|(_, counters)| {
                    (
                        session.clone(),
                        None,
                        "opencode".to_string(),
                        stored_usage(*counters),
                    )
                })
                .collect();
            assert_eq!(observations(&fixture.db).await, expected);
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn oc_e20_usage_snapshots_store_native_cumulative_counters_including_post_compaction()
        {
            replay_usage_snapshots(
                COMPACTED,
                &[
                    (1_797_193_231_461, [4283, 65, 25, 768, 0]),
                    (1_797_193_232_080, [4384, 74, 209, 1152, 0]),
                    (1_797_193_232_559, [4588, 107, 209, 6144, 0]),
                    (1_797_193_240_238, [9605, 307, 209, 6912, 0]),
                    (1_797_193_242_795, [9887, 311, 209, 11904, 0]),
                ],
            )
            .await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn oc_e27_usage_snapshots_store_the_pre_step_title_snapshot_and_post_compaction_counters(
        ) {
            replay_usage_snapshots(
                TITLED,
                &[
                    (1_797_193_305_132, [92, 7, 0, 384, 0]),
                    (1_797_193_306_858, [4365, 49, 114, 1152, 0]),
                    (1_797_193_308_306, [4585, 61, 114, 6144, 0]),
                    (1_797_193_331_334, [5257, 179, 114, 11264, 0]),
                    (1_797_193_352_313, [5474, 227, 226, 16256, 0]),
                ],
            )
            .await;
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn usage_snapshot_keeps_absent_counters_absent_zeros_as_zero_and_drops_cost() {
            let mut fixture = Fixture::new().await;
            let mut child = lifecycle(
                CHILD,
                "session_usage_reported",
                json!({"tokens": {"input": 0, "cache": {"write": 12}}, "cost": 0.25}),
            );
            child["agent_id"] = json!(CHILD);
            let batch = envelope(
                "opencode",
                vec![
                    child,
                    lifecycle(
                        TITLED,
                        "session_usage_reported",
                        json!({"tokens": {"output": 7}}),
                    ),
                    lifecycle(TITLED, "session_usage_reported", json!({"tokens": {}})),
                ],
            );

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.ends_with("skipped=0, persisted_executions=0, persisted_lifecycle=3."),
                "{output}"
            );
            assert_eq!(log, Vec::<String>::new());
            assert_eq!(
                observations(&fixture.db).await,
                [
                    (
                        format!("oc_{CHILD}"),
                        Some(CHILD.to_string()),
                        "opencode".to_string(),
                        json!({"type": "session_usage_reported", "tokens": {
                            "input_tokens": 0,
                            "cache_write_tokens": 12,
                        }}),
                    ),
                    (
                        format!("oc_{TITLED}"),
                        None,
                        "opencode".to_string(),
                        json!({"type": "session_usage_reported", "tokens": {"output_tokens": 7}}),
                    ),
                    (
                        format!("oc_{TITLED}"),
                        None,
                        "opencode".to_string(),
                        json!({"type": "session_usage_reported", "tokens": {}}),
                    ),
                ]
            );
        }

        #[tokio::test(flavor = "multi_thread")]
        async fn usage_snapshot_without_a_tokens_object_is_skipped() {
            let mut fixture = Fixture::new().await;
            let batch = envelope(
                "opencode",
                vec![
                    lifecycle(TITLED, "session_usage_reported", json!({})),
                    lifecycle(TITLED, "session_usage_reported", json!({"tokens": null})),
                    lifecycle(
                        TITLED,
                        "session_usage_reported",
                        json!({"tokens": {"input": -1}}),
                    ),
                ],
            );

            let (output, log) = send(&mut fixture.db, &batch).await;

            assert!(
                output.ends_with("skipped=3, persisted_executions=0, persisted_lifecycle=0."),
                "{output}"
            );
            assert_eq!(
                log,
                [
                    "warn payload_skipped lifecycle 0",
                    "warn payload_skipped lifecycle 1",
                    "warn payload_skipped lifecycle 2",
                ]
            );
            assert_eq!(observations(&fixture.db).await, []);
        }
    }

    mod opencode_part_metadata {
        use super::*;
        use crate::services::hooks::conversation_trace::parse_message_part_updated_item;

        const ROOT: &str = "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ";
        const CHILD: &str = "ses_d8ef8002dffexERRuE2b6CdcDz";
        const ROOT_STEP: &str = "msg_27107f587001tEg2OxfcyAwLa7";
        const CHILD_STEP: &str = "msg_27107ffe20014F4rgviugREEfX";
        const CHILD_PROMPT: &str = "msg_27107ffd5002tTQz30FqQBnErG";
        const PATCH_CALL: &str = "call_244da0fa0bfd4a7d8be9cdcd";
        const QUESTION_CALL: &str = "call_6f1c0b2a9e";
        const NONE: [&str; 3] = ["<null>"; 3];
        const PATCH: &str = "Index: a.txt\n===================================================================\n--- a.txt\n+++ a.txt\n@@ -1,1 +1,1 @@\n-hello\n+bye\n";

        fn part(session_id: &str, message_id: &str, part_type: &str, text: &str) -> Value {
            json!({
                "type": "message.part",
                "session_id": session_id,
                "message_id": message_id,
                "part_type": part_type,
                "text": text,
                "generated_at_unix_ms": 1_797_192_678_473_i64,
            })
        }

        fn with(mut item: Value, fields: Value) -> Value {
            let Value::Object(fields) = fields else {
                panic!("fields object");
            };
            for (key, value) in fields {
                item[key] = value;
            }
            item
        }

        async fn send(db: &mut RepositoryAgentTraceDb, tool_name: &str, payloads: Vec<Value>) {
            let batch = json!({"tool_name": tool_name, "payloads": payloads});
            let request = parse_conversation_trace_request(&batch.to_string()).expect("request");
            persist_conversation_trace_request(db, &request, None::<&NoopLogger>)
                .await
                .expect("batch");
        }

        async fn part_rows(db: &RepositoryAgentTraceDb) -> Vec<[String; 6]> {
            rows(
                db,
                "SELECT session_id, message_id, type, COALESCE(tool_call_id, '<null>'), \
                 COALESCE(agent_id, '<null>'), COALESCE(agent_type, '<null>') \
                 FROM parts ORDER BY id",
            )
            .await
            .into_iter()
            .map(|row| row.try_into().expect("six columns"))
            .collect()
        }

        fn row(
            session_id: &str,
            message_id: &str,
            part_type: &str,
            metadata: [&str; 3],
        ) -> [String; 6] {
            [
                session_id,
                message_id,
                part_type,
                metadata[0],
                metadata[1],
                metadata[2],
            ]
            .map(str::to_owned)
        }

        #[tokio::test]
        async fn tool_parts_store_the_tool_call_id_and_child_parts_store_the_child_agent() {
            let mut fixture = Fixture::new().await;
            let answers = r#"[{"question":"Pick?","answer":"a, b"}]"#;
            let child = json!({"agent_id": CHILD, "agent_type": "general"});

            send(
                &mut fixture.db,
                "opencode",
                vec![
                    with(
                        part(ROOT, ROOT_STEP, "patch", PATCH),
                        json!({"tool_call_id": PATCH_CALL}),
                    ),
                    with(
                        part(ROOT, ROOT_STEP, "question", answers),
                        json!({"tool_call_id": QUESTION_CALL}),
                    ),
                    part(ROOT, ROOT_STEP, "text", "root text"),
                    part(CHILD, CHILD_PROMPT, "text", "child prompt"),
                    with(part(CHILD, CHILD_STEP, "text", "child text"), child.clone()),
                    with(part(CHILD, CHILD_STEP, "reasoning", "child thought"), child),
                    with(
                        part(CHILD, CHILD_STEP, "patch", PATCH),
                        json!({"tool_call_id": PATCH_CALL, "agent_id": CHILD, "agent_type": "general"}),
                    ),
                ],
            )
            .await;

            let root = format!("oc_{ROOT}");
            let child = format!("oc_{CHILD}");
            assert_eq!(
                part_rows(&fixture.db).await,
                [
                    row(&root, ROOT_STEP, "patch", [PATCH_CALL, "<null>", "<null>"]),
                    row(
                        &root,
                        ROOT_STEP,
                        "question",
                        [QUESTION_CALL, "<null>", "<null>"]
                    ),
                    row(&root, ROOT_STEP, "text", NONE),
                    row(&child, CHILD_PROMPT, "text", NONE),
                    row(&child, CHILD_STEP, "text", ["<null>", CHILD, "general"]),
                    row(
                        &child,
                        CHILD_STEP,
                        "reasoning",
                        ["<null>", CHILD, "general"]
                    ),
                    row(&child, CHILD_STEP, "patch", [PATCH_CALL, CHILD, "general"]),
                ]
            );
            assert_eq!(
                rows(
                    &fixture.db,
                    "SELECT text FROM parts WHERE type IN ('text', 'reasoning', 'question') ORDER BY id"
                )
                .await,
                [
                    [answers],
                    ["root text"],
                    ["child prompt"],
                    ["child text"],
                    ["child thought"]
                ]
            );
        }

        #[test]
        fn a_part_item_without_metadata_parses_as_before() {
            let item = part(ROOT, ROOT_STEP, "text", "hi");

            let parsed =
                parse_message_part_updated_item(item.as_object().expect("object")).expect("part");

            assert_eq!(parsed.tool_call_id, None);
            assert_eq!(parsed.agent_id, None);
            assert_eq!(parsed.agent_type, None);
            assert_eq!(parsed.text, "hi");
            assert_eq!(parsed.session_id, ROOT);
            assert_eq!(parsed.message_id, ROOT_STEP);
        }

        #[tokio::test]
        async fn blank_or_non_string_metadata_is_dropped_and_the_part_is_still_stored() {
            let mut fixture = Fixture::new().await;

            send(
                &mut fixture.db,
                "opencode",
                vec![
                    with(
                        part(CHILD, CHILD_STEP, "text", "kept"),
                        json!({"tool_call_id": 7, "agent_id": " ", "agent_type": null}),
                    ),
                    with(
                        part(CHILD, CHILD_STEP, "reasoning", "also kept"),
                        json!({"tool_call_id": "", "agent_id": {"id": CHILD}, "agent_type": ["general"]}),
                    ),
                ],
            )
            .await;

            let child = format!("oc_{CHILD}");
            assert_eq!(
                part_rows(&fixture.db).await,
                [
                    row(&child, CHILD_STEP, "text", ["<null>"; 3]),
                    row(&child, CHILD_STEP, "reasoning", ["<null>"; 3]),
                ]
            );
        }

        #[tokio::test]
        async fn a_pi_envelope_without_metadata_stores_unchanged_rows() {
            let mut fixture = Fixture::new().await;

            send(
                &mut fixture.db,
                "pi",
                vec![
                    json!({"type": "message", "session_id": "pi-1", "message_id": "m1", "role": "assistant", "generated_at_unix_ms": 1}),
                    part("pi-1", "m1", "text", "hello"),
                    part("pi-1", "m1", "patch", PATCH),
                ],
            )
            .await;

            assert_eq!(
                part_rows(&fixture.db).await,
                [
                    row("pi_pi-1", "m1", "text", ["<null>"; 3]),
                    row("pi_pi-1", "m1", "patch", ["<null>"; 3]),
                ]
            );
        }
    }
}
