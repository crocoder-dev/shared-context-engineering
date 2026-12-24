use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use turso::Value as TursoValue;
use uuid::Uuid;

use crate::services::{
    db::{DbSpec, InsertPairIfAbsent, TransactionStatement, TursoDb},
    patch::{parse_patch, ParsedPatch},
    structured_patch::{derive_claude_structured_patch, ClaudeStructuredPatchDerivationResult},
};

pub mod lifecycle;

mod remote_observation;

pub mod repository;

#[cfg(test)]
mod agent_observation_tests;

#[cfg(test)]
mod part_metadata_tests;

#[cfg(test)]
pub(crate) mod transaction_tests;

pub const LOCAL_MESSAGE_ID_PREFIX: &str = "cc:local:";
pub const LOCAL_OBSERVATION_ID_PREFIX: &str = "local-";
pub const SUBAGENT_RESPONSE_MESSAGE_ID_PREFIX: &str = "cc:subagent:";

pub const PAYLOAD_TYPE_PATCH: &str = "patch";
pub const PAYLOAD_TYPE_STRUCTURED: &str = "structured";

pub const INSERT_DIFF_TRACE_SQL: &str =
    "INSERT INTO diff_traces (time_ms, session_id, patch, model_id, tool_name, tool_version, payload_type) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

pub const SELECT_RECENT_DIFF_TRACE_PATCHES_SQL: &str =
    "SELECT id, time_ms, session_id, patch, model_id, tool_name, tool_version, payload_type
FROM diff_traces
WHERE time_ms >= ?1 AND time_ms <= ?2
ORDER BY time_ms ASC, id ASC";

pub const SELECT_DIFF_TRACE_PATCHES_BEFORE_COMMIT_SQL: &str =
    "SELECT id, time_ms, session_id, patch, model_id, tool_name, tool_version, payload_type
FROM diff_traces
WHERE time_ms >= ?1
  AND time_ms < ?2
  AND created_at < strftime('%Y-%m-%dT%H:%M:%fZ', ?3, 'unixepoch')
ORDER BY time_ms ASC, id ASC";

const MAX_CUTOFF_UNIX_SECONDS: i64 = 253_402_300_799;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommitTimeCutoff {
    unix_seconds: i64,
}

impl CommitTimeCutoff {
    pub fn from_commit_time_ms(commit_time_ms: i64) -> Option<Self> {
        if commit_time_ms.checked_rem(1_000)? != 0 {
            return None;
        }
        let unix_seconds = commit_time_ms.checked_div(1_000)?;
        (0..=MAX_CUTOFF_UNIX_SECONDS)
            .contains(&unix_seconds)
            .then_some(CommitTimeCutoff { unix_seconds })
    }

    pub fn unix_seconds(self) -> i64 {
        self.unix_seconds
    }

    pub fn start_ms(self) -> i64 {
        self.unix_seconds * 1_000
    }
}

pub const INSERT_AGENT_TRACE_SQL: &str =
    "INSERT INTO agent_traces (commit_id, commit_time_ms, trace_json, agent_trace_id, url, remote_url, commit_patch_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)";

pub const INSERT_MESSAGE_SQL: &str =
    "INSERT INTO messages (session_id, message_id, role, generated_at_unix_ms)
VALUES (?1, ?2, ?3, ?4)
ON CONFLICT (session_id, message_id) DO NOTHING";

pub const INSERT_PART_SQL: &str = "INSERT INTO parts (
    type, text, message_id, session_id, generated_at_unix_ms, tool_call_id, agent_id, agent_type
)
VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)";

const SELECT_MESSAGE_EXISTS_SQL: &str =
    "SELECT 1 FROM messages WHERE session_id = ?1 AND message_id = ?2 LIMIT 1";

pub const UPSERT_CLAUDE_MODEL_STATE_SQL: &str = "INSERT INTO claude_model_state (
    session_id,
    agent_id,
    model_id,
    observation_kind,
    source,
    observed_at_ms
) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
ON CONFLICT (session_id, agent_id) DO UPDATE SET
    model_id = excluded.model_id,
    observation_kind = excluded.observation_kind,
    source = excluded.source,
    observed_at_ms = excluded.observed_at_ms
WHERE excluded.observed_at_ms > claude_model_state.observed_at_ms
   OR (
       excluded.observed_at_ms = claude_model_state.observed_at_ms
       AND (
           (excluded.observation_kind = 'post_model_switch'
            AND claude_model_state.observation_kind = 'session_start')
           OR (
               excluded.observation_kind = claude_model_state.observation_kind
               AND (
                   excluded.model_id > claude_model_state.model_id
                   OR (
                       excluded.model_id = claude_model_state.model_id
                       AND excluded.source > claude_model_state.source
                   )
               )
           )
       )
   )";

pub const SELECT_CLAUDE_MODEL_STATE_SQL: &str = "SELECT
    session_id,
    agent_id,
    model_id,
    observation_kind,
    source,
    observed_at_ms
FROM claude_model_state
WHERE session_id = ?1 AND agent_id = ?2
LIMIT 1";

pub const INSERT_AGENT_OBSERVATION_SQL: &str = "INSERT INTO agent_observations (
    observation_id,
    session_id,
    agent_id,
    harness,
    observed_at_ms,
    payload
) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

const AGENT_OBSERVATION_COLUMNS: &str =
    "observation_id, session_id, agent_id, harness, observed_at_ms, payload";
const AGENT_OBSERVATION_PARAMS_PER_ROW: usize = 6;
const CONTENT_ADDRESSED_ROWS_PER_STATEMENT: usize = 150;
const CLAUDE_MODEL_USAGE_OBSERVATION_ID_PREFIX: &str = "claude-usage-";
const CLAUDE_MODEL_INVOCATION_TIME_OBSERVATION_ID_PREFIX: &str = "claude-invocation-time-";
const CLAUDE_HARNESS: &str = "claude";
const CODEX_HARNESS: &str = "codex";
const PI_HARNESS: &str = "pi";
const OPENCODE_HARNESS: &str = "opencode";
pub(crate) const EXECUTION_OBSERVATION_ID_PREFIX: &str = "exec-";
const LIFECYCLE_OBSERVATION_ID_PREFIX: &str = "life-";

const CONVERSATION_EVENT_OPERATION_NAME: &str = "insert conversation event";
const CONVERSATION_EVENT_RETRY_HINT: &str = "retry after the database lock clears; if the issue persists, stop other SCE processes using this database and rerun the command";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DiffTraceInsert<'a> {
    pub time_ms: i64,
    pub session_id: &'a str,
    pub patch: &'a str,
    pub model_id: Option<&'a str>,
    pub tool_name: &'a str,
    pub tool_version: Option<&'a str>,
    pub payload_type: &'a str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ObservationKind {
    SessionStart,
    PostModelSwitch,
}

impl ObservationKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::SessionStart => "session_start",
            Self::PostModelSwitch => "post_model_switch",
        }
    }

    fn from_str(value: &str) -> Result<Self> {
        match value {
            "session_start" => Ok(Self::SessionStart),
            "post_model_switch" => Ok(Self::PostModelSwitch),
            other => anyhow::bail!("invalid Claude model-state observation kind: {other}"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeModelStateObservation {
    pub session_id: String,
    pub agent_id: String,
    pub model_id: String,
    pub observation_kind: ObservationKind,
    pub source: String,
    pub observed_at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::enum_variant_names)]
pub enum AgentObservationPayload {
    ClaudeSessionStart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
        source: String,
        #[serde(flatten)]
        local: ClaudeSessionStartLocal,
    },
    ClaudeModelSwitch {
        from_model: String,
        to_model: String,
        source: String,
        #[serde(flatten)]
        local: ClaudeModelSwitchLocal,
    },
    ClaudeSessionEnd {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudePreCompact {
        trigger: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        custom_instructions: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudePostCompact {
        trigger: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        compact_summary: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudePermissionRequest {
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
        #[serde(flatten)]
        local: ClaudePermissionRequestLocal,
    },
    ClaudePermissionDenied {
        tool_name: String,
        tool_use_id: String,
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
        #[serde(flatten)]
        local: ClaudePermissionDeniedLocal,
    },
    ClaudeSubagentStart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeSubagentStop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_type: Option<String>,
        #[serde(flatten)]
        local: ClaudeSubagentStopLocal,
    },
    ClaudeStop {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_hook_active: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background_tasks: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_crons: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort_level: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeUserPromptSubmit {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
    },
    ClaudeConfigChange {
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file_path: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeCwdChanged {
        old_cwd: String,
        new_cwd: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudePreSkillShellCommand {
        tool_name: String,
        tool_use_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_input: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command_source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invoked_by: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort_level: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeTaskCreated {
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_subject: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        teammate_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeTaskCompleted {
        task_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_subject: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_description: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        teammate_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        team_name: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeNotification {
        notification_type: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeSetup {
        trigger: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    ClaudeModelUsage(ClaudeModelUsageSnapshot),
    ClaudeModelInvocationTime {
        message_id: String,
        invocation_at_ms: i64,
    },
    TurnStarted {
        turn: TurnKey,
    },
    TurnEnded {
        turn: TurnKey,
        outcome: TurnOutcome,
    },
    RequestStarted {
        request: RequestKey,
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
    },
    RequestEnded {
        request: RequestKey,
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
        outcome: RequestOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        response_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_request_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        started_at_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        usage: RequestUsage,
    },
    RequestTurnLinked {
        request: RequestKey,
        turn: TurnKey,
    },
    InputObserved {
        turn: TurnKey,
        entry_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<String>,
    },
    SessionConsumptionObserved {
        consumption: ConsumptionKey,
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        outcome: Option<RequestOutcome>,
        usage: RequestUsage,
    },
    SessionUsageReported {
        snapshot: UsageSnapshotKey,
        source: UsageSnapshotSource,
        tokens: TokenCounters,
    },
    SessionStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_id: Option<String>,
    },
    SessionEnded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ModelChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to_model: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
    },
    SubagentStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnKey>,
    },
    SubagentEnded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_type: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnKey>,
    },
    CompactionStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnKey>,
    },
    CompactionEnded {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trigger: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<TurnKey>,
    },
    PermissionRequested {
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
    },
    PermissionDenied {
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permission_mode: Option<String>,
    },
    WorkingDirectoryChanged {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        new_cwd: Option<String>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SubagentIdentityError {
    MissingAgentId,
    TurnThreadMismatch { agent_id: String, thread_id: String },
}

impl std::fmt::Display for SubagentIdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingAgentId => write!(
                f,
                "subagent lifecycle observation requires a non-empty native agent_id"
            ),
            Self::TurnThreadMismatch {
                agent_id,
                thread_id,
            } => write!(
                f,
                "subagent lifecycle observation turn thread_id {thread_id} does not equal agent_id {agent_id}"
            ),
        }
    }
}

impl std::error::Error for SubagentIdentityError {}

impl AgentObservationPayload {
    pub fn is_extended_lifecycle_event(&self) -> bool {
        matches!(
            self,
            Self::ClaudeStop { .. }
                | Self::ClaudeUserPromptSubmit { .. }
                | Self::ClaudeConfigChange { .. }
                | Self::ClaudeCwdChanged { .. }
                | Self::ClaudePreSkillShellCommand { .. }
                | Self::ClaudeTaskCreated { .. }
                | Self::ClaudeTaskCompleted { .. }
                | Self::ClaudeNotification { .. }
                | Self::ClaudeSetup { .. }
        )
    }

    pub fn execution_harness(&self) -> Option<&'static str> {
        match self {
            Self::TurnStarted { turn }
            | Self::TurnEnded { turn, .. }
            | Self::InputObserved { turn, .. } => Some(turn.harness()),
            Self::SessionConsumptionObserved { consumption, .. } => Some(consumption.harness()),
            Self::SessionUsageReported { snapshot, .. } => Some(snapshot.harness()),
            Self::RequestStarted { request, .. }
            | Self::RequestEnded { request, .. }
            | Self::RequestTurnLinked { request, .. } => Some(request.harness()),
            _ => None,
        }
    }

    fn is_subagent_lifecycle_event(&self) -> bool {
        matches!(
            self,
            Self::SubagentStarted { .. } | Self::SubagentEnded { .. }
        )
    }

    fn subagent_turn(&self) -> Option<&TurnKey> {
        match self {
            Self::SubagentStarted { turn, .. } | Self::SubagentEnded { turn, .. } => turn.as_ref(),
            _ => None,
        }
    }

    pub fn validate_subagent_identity(
        &self,
        agent_id: Option<&str>,
    ) -> std::result::Result<(), SubagentIdentityError> {
        if !self.is_subagent_lifecycle_event() {
            return Ok(());
        }
        let agent_id = agent_id
            .filter(|agent_id| !agent_id.trim().is_empty())
            .ok_or(SubagentIdentityError::MissingAgentId)?;
        match self.subagent_turn().and_then(TurnKey::thread_id) {
            Some(thread_id) if thread_id != agent_id => {
                Err(SubagentIdentityError::TurnThreadMismatch {
                    agent_id: agent_id.to_string(),
                    thread_id: thread_id.to_string(),
                })
            }
            _ => Ok(()),
        }
    }

    fn execution_identifiers(&self) -> Option<Vec<&str>> {
        let identifiers = match self {
            Self::TurnStarted { turn } | Self::TurnEnded { turn, .. } => turn.identifiers(),
            Self::RequestStarted { request, kind, .. }
            | Self::RequestEnded { request, kind, .. } => {
                let mut identifiers = request.identifiers();
                identifiers.push(kind);
                identifiers
            }
            Self::RequestTurnLinked { request, turn } => {
                let mut identifiers = request.identifiers();
                identifiers.extend(turn.identifiers());
                identifiers
            }
            Self::InputObserved { turn, entry_id, .. } => {
                let mut identifiers = turn.identifiers();
                identifiers.push(entry_id);
                identifiers
            }
            Self::SessionConsumptionObserved {
                consumption,
                kind,
                input_id,
                ..
            } => {
                let mut identifiers = consumption.identifiers();
                identifiers.push(kind);
                identifiers.extend(input_id.as_deref());
                identifiers
            }
            Self::SessionUsageReported { snapshot, .. } => snapshot.identifiers(),
            _ => return None,
        };
        Some(identifiers)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum RequestKey {
    Codex {
        thread_id: String,
        request_id: String,
        attempt_number: u32,
    },
    Claude {
        source: ClaudeRequestSource,
        native_id: String,
    },
    Pi {
        session_id: String,
        entry_id: String,
    },
    #[serde(rename = "opencode")]
    OpenCode {
        session_id: String,
        source: OpenCodeRequestSource,
        native_id: String,
    },
}

/// Which Claude record supplies a request's `native_id`: an API message's
/// `message.id` (`msg_…`) or a model-call side file's `came.requestId`
/// (`req_…`), which has no message id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeRequestSource {
    ApiMessage,
    ModelCall,
}

/// Which native `OpenCode` ID supplies a request's `native_id`: a model step's
/// `assistantMessageID` or a manual compaction's `inputID`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenCodeRequestSource {
    AssistantMessage,
    CompactionInput,
}

impl RequestKey {
    pub fn harness(&self) -> &'static str {
        match self {
            Self::Codex { .. } => CODEX_HARNESS,
            Self::Claude { .. } => CLAUDE_HARNESS,
            Self::Pi { .. } => PI_HARNESS,
            Self::OpenCode { .. } => OPENCODE_HARNESS,
        }
    }

    fn identifiers(&self) -> Vec<&str> {
        match self {
            Self::Codex {
                thread_id,
                request_id,
                ..
            } => vec![thread_id, request_id],
            Self::Claude { native_id, .. } => vec![native_id],
            Self::Pi {
                session_id,
                entry_id,
            } => vec![session_id, entry_id],
            Self::OpenCode {
                session_id,
                native_id,
                ..
            } => vec![session_id, native_id],
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum TurnKey {
    Codex {
        thread_id: String,
        turn_id: String,
    },
    Claude {
        prompt_id: String,
    },
    Pi {
        session_id: String,
        entry_id: String,
    },
    #[serde(rename = "opencode")]
    OpenCode {
        session_id: String,
        first_user_message_id: String,
    },
}

impl TurnKey {
    pub fn harness(&self) -> &'static str {
        match self {
            Self::Codex { .. } => CODEX_HARNESS,
            Self::Claude { .. } => CLAUDE_HARNESS,
            Self::Pi { .. } => PI_HARNESS,
            Self::OpenCode { .. } => OPENCODE_HARNESS,
        }
    }

    fn identifiers(&self) -> Vec<&str> {
        match self {
            Self::Codex { thread_id, turn_id } => vec![thread_id, turn_id],
            Self::Claude { prompt_id } => vec![prompt_id],
            Self::Pi {
                session_id,
                entry_id,
            } => vec![session_id, entry_id],
            Self::OpenCode {
                session_id,
                first_user_message_id,
            } => vec![session_id, first_user_message_id],
        }
    }

    fn thread_id(&self) -> Option<&str> {
        match self {
            Self::Codex { thread_id, .. } => Some(thread_id),
            Self::Claude { .. } | Self::Pi { .. } | Self::OpenCode { .. } => None,
        }
    }
}

/// Identifies token consumption that no request key covers, such as a Pi
/// compaction entry.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum ConsumptionKey {
    Pi {
        session_id: String,
        entry_id: String,
    },
    #[serde(rename = "opencode")]
    OpenCode {
        session_id: String,
        event_id: String,
    },
}

impl ConsumptionKey {
    pub fn harness(&self) -> &'static str {
        match self {
            Self::Pi { .. } => PI_HARNESS,
            Self::OpenCode { .. } => OPENCODE_HARNESS,
        }
    }

    fn identifiers(&self) -> Vec<&str> {
        match self {
            Self::Pi {
                session_id,
                entry_id,
            } => vec![session_id, entry_id],
            Self::OpenCode {
                session_id,
                event_id,
            } => vec![session_id, event_id],
        }
    }
}

/// Identifies one report of a session's cumulative token totals. The totals
/// already include request and compaction usage, so a snapshot is never additive.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "snake_case")]
pub enum UsageSnapshotKey {
    #[serde(rename = "opencode")]
    OpenCode {
        session_id: String,
        event_id: String,
    },
}

impl UsageSnapshotKey {
    pub fn harness(&self) -> &'static str {
        match self {
            Self::OpenCode { .. } => OPENCODE_HARNESS,
        }
    }

    fn identifiers(&self) -> Vec<&str> {
        match self {
            Self::OpenCode {
                session_id,
                event_id,
            } => vec![session_id, event_id],
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum UsageSnapshotSource {
    #[serde(rename = "session.usage.updated")]
    SessionUsageUpdated,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestOutcome {
    Completed,
    Failed,
    Cancelled,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Interrupted,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RequestUsage {
    Final(TokenCounters),
    Provisional(TokenCounters),
    Unreported,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_field_names)]
pub struct TokenCounters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClaudeSessionStartLocal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seconds_since_last_response: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_likely_expired: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cache_write_usd: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sce_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_path_version: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClaudeModelSwitchLocal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_warm: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_ttl: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_cache_write_usd: Option<Number>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClaudePermissionRequestLocal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_suggestions: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClaudePermissionDeniedLocal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClaudeSubagentStopLocal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_transcript_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_hook_active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_tasks: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_crons: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct ClaudeModelUsageSnapshot {
    pub message_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(flatten)]
    pub counters: ClaudeModelUsageCounters,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterations: Option<Vec<ClaudeModelUsageCounters>>,
}

#[derive(Clone, Debug, Default, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_field_names)]
pub struct ClaudeModelUsageCounters {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_5m_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_1h_input_tokens: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeModelUsageInsert {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub observed_at_ms: i64,
    pub snapshot: ClaudeModelUsageSnapshot,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClaudeModelInvocationTimeInsert {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub observed_at_ms: i64,
    pub message_id: String,
    pub invocation_at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionObservationInsert {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub observed_at_ms: i64,
    pub payload: AgentObservationPayload,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AgentObservation {
    pub session_id: String,
    pub agent_id: Option<String>,
    pub harness: &'static str,
    pub observed_at_ms: i64,
    pub payload: AgentObservationPayload,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiffTracePatchRow {
    pub id: i64,
    pub time_ms: i64,
    pub session_id: String,
    pub patch: String,
    pub model_id: Option<String>,
    pub tool_name: Option<String>,
    pub tool_version: Option<String>,
    pub payload_type: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParsedDiffTracePatch {
    pub id: i64,
    pub time_ms: i64,
    pub session_id: String,
    pub patch: ParsedPatch,
    pub tool_name: Option<String>,
    pub tool_version: Option<String>,
    pub payload_type: String,
    pub path_origin: DiffTracePathOrigin,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DiffTracePathOrigin {
    RepositoryRelative,
    WorkingDirectory(String),
    AbsoluteOnly,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AgentTraceInsert<'a> {
    pub commit_id: &'a str,
    pub commit_time_ms: i64,
    pub trace_json: &'a str,
    pub agent_trace_id: &'a str,
    pub url: &'a str,
    pub remote_url: &'a str,
    pub commit_patch_id: Option<&'a str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MessageRole {
    User,
    Assistant,
}

impl std::fmt::Display for MessageRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::User => write!(f, "user"),
            Self::Assistant => write!(f, "assistant"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InsertMessageInsert {
    pub session_id: String,
    pub message_id: String,
    pub role: MessageRole,
    pub generated_at_unix_ms: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PartType {
    Text,
    Reasoning,
    Patch,
    Question,
    McpTool,
    ToolFailure,
    TurnFailure,
    ToolResult,
    ToolCall,
    PromptExpansion,
}

impl std::fmt::Display for PartType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text => write!(f, "text"),
            Self::Reasoning => write!(f, "reasoning"),
            Self::Patch => write!(f, "patch"),
            Self::Question => write!(f, "question"),
            Self::McpTool => write!(f, "mcp_tool"),
            Self::ToolFailure => write!(f, "tool_failure"),
            Self::TurnFailure => write!(f, "turn_failure"),
            Self::ToolResult => write!(f, "tool_result"),
            Self::ToolCall => write!(f, "tool_call"),
            Self::PromptExpansion => write!(f, "prompt_expansion"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolCallId(String);

impl ToolCallId {
    pub fn new(native_tool_use_id: impl Into<String>) -> Self {
        Self(native_tool_use_id.into())
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InsertPartInsert {
    pub part_type: PartType,
    pub text: String,
    pub session_id: String,
    pub message_id: String,
    pub generated_at_unix_ms: i64,
    pub tool_call_id: Option<ToolCallId>,
    pub agent_id: Option<String>,
    pub agent_type: Option<String>,
}

async fn insert_diff_trace_with<M: DbSpec>(
    db: &TursoDb<M>,
    input: DiffTraceInsert<'_>,
) -> Result<u64> {
    db.execute(
        INSERT_DIFF_TRACE_SQL,
        (
            input.time_ms,
            input.session_id,
            input.patch,
            input.model_id,
            input.tool_name,
            input.tool_version,
            input.payload_type,
        ),
    )
    .await
}

async fn insert_agent_trace_with<M: DbSpec>(
    db: &TursoDb<M>,
    input: AgentTraceInsert<'_>,
) -> Result<u64> {
    db.execute(
        INSERT_AGENT_TRACE_SQL,
        (
            input.commit_id,
            input.commit_time_ms,
            input.trace_json,
            input.agent_trace_id,
            input.url,
            input.remote_url,
            input.commit_patch_id,
        ),
    )
    .await
}

async fn upsert_claude_model_state_with<M: DbSpec>(
    db: &TursoDb<M>,
    input: ClaudeModelStateObservation,
) -> Result<u64> {
    db.execute(
        UPSERT_CLAUDE_MODEL_STATE_SQL,
        (
            input.session_id,
            input.agent_id,
            input.model_id,
            input.observation_kind.as_str(),
            input.source,
            input.observed_at_ms,
        ),
    )
    .await
}

async fn insert_agent_observation_with<M: DbSpec>(
    db: &TursoDb<M>,
    input: AgentObservation,
) -> Result<u64> {
    input
        .payload
        .validate_subagent_identity(input.agent_id.as_deref())?;
    if input.payload.subagent_turn().is_some() {
        let row = ContentAddressedObservationRow::new(
            LIFECYCLE_OBSERVATION_ID_PREFIX,
            input.harness,
            input.session_id,
            input.agent_id,
            input.observed_at_ms,
            &input.payload,
        )?;
        return insert_content_addressed_observations_with(db, vec![row]).await;
    }
    let payload = serde_json::to_string(&input.payload)
        .context("failed to serialize agent observation payload")?;
    db.execute(
        INSERT_AGENT_OBSERVATION_SQL,
        (
            Uuid::now_v7().to_string(),
            input.session_id,
            input.agent_id,
            input.harness,
            input.observed_at_ms,
            payload,
        ),
    )
    .await
}

struct ContentAddressedObservationRow {
    observation_id: String,
    harness: &'static str,
    session_id: String,
    agent_id: Option<String>,
    observed_at_ms: i64,
    payload: String,
}

impl ContentAddressedObservationRow {
    fn new(
        observation_id_prefix: &str,
        harness: &'static str,
        session_id: String,
        agent_id: Option<String>,
        observed_at_ms: i64,
        payload: &AgentObservationPayload,
    ) -> Result<Self> {
        let payload = serde_json::to_string(payload)
            .context("failed to serialize agent observation payload")?;
        let observation_id = Sha256::digest(payload.as_bytes()).iter().fold(
            String::from(observation_id_prefix),
            |mut id, byte| {
                let _ = write!(id, "{byte:02x}");
                id
            },
        );
        Ok(Self {
            observation_id,
            harness,
            session_id,
            agent_id,
            observed_at_ms,
            payload,
        })
    }
}

async fn insert_claude_model_usage_snapshots_with<M: DbSpec>(
    db: &TursoDb<M>,
    inputs: Vec<ClaudeModelUsageInsert>,
) -> Result<u64> {
    let rows = inputs
        .into_iter()
        .map(|input| {
            ContentAddressedObservationRow::new(
                CLAUDE_MODEL_USAGE_OBSERVATION_ID_PREFIX,
                CLAUDE_HARNESS,
                input.session_id,
                input.agent_id,
                input.observed_at_ms,
                &AgentObservationPayload::ClaudeModelUsage(input.snapshot),
            )
        })
        .collect::<Result<Vec<_>>>()?;
    insert_content_addressed_observations_with(db, rows).await
}

async fn insert_claude_model_invocation_times_with<M: DbSpec>(
    db: &TursoDb<M>,
    inputs: Vec<ClaudeModelInvocationTimeInsert>,
) -> Result<u64> {
    let rows = inputs
        .into_iter()
        .map(|input| {
            if input.invocation_at_ms < 0 {
                bail!(
                    "Claude model invocation time must be non-negative, got {}",
                    input.invocation_at_ms
                );
            }
            ContentAddressedObservationRow::new(
                CLAUDE_MODEL_INVOCATION_TIME_OBSERVATION_ID_PREFIX,
                CLAUDE_HARNESS,
                input.session_id,
                input.agent_id,
                input.observed_at_ms,
                &AgentObservationPayload::ClaudeModelInvocationTime {
                    message_id: input.message_id,
                    invocation_at_ms: input.invocation_at_ms,
                },
            )
        })
        .collect::<Result<Vec<_>>>()?;
    insert_content_addressed_observations_with(db, rows).await
}

async fn insert_execution_observations_with<M: DbSpec>(
    db: &TursoDb<M>,
    inputs: Vec<ExecutionObservationInsert>,
) -> Result<u64> {
    let rows = inputs
        .into_iter()
        .map(|input| {
            let (Some(harness), Some(identifiers)) = (
                input.payload.execution_harness(),
                input.payload.execution_identifiers(),
            ) else {
                bail!("payload is not an execution observation");
            };
            if identifiers.iter().any(|identifier| identifier.is_empty()) {
                bail!("execution observation is missing a required native identifier");
            }
            ContentAddressedObservationRow::new(
                EXECUTION_OBSERVATION_ID_PREFIX,
                harness,
                input.session_id,
                input.agent_id,
                input.observed_at_ms,
                &input.payload,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    insert_content_addressed_observations_with(db, rows).await
}

async fn insert_content_addressed_observations_with<M: DbSpec>(
    db: &TursoDb<M>,
    rows: Vec<ContentAddressedObservationRow>,
) -> Result<u64> {
    let mut inserted = 0;
    let mut rows = rows.into_iter().peekable();

    while rows.peek().is_some() {
        let mut params = Vec::with_capacity(
            CONTENT_ADDRESSED_ROWS_PER_STATEMENT * AGENT_OBSERVATION_PARAMS_PER_ROW,
        );
        let mut placeholders = Vec::with_capacity(CONTENT_ADDRESSED_ROWS_PER_STATEMENT);

        for (row_index, row) in rows
            .by_ref()
            .take(CONTENT_ADDRESSED_ROWS_PER_STATEMENT)
            .enumerate()
        {
            let param_start = row_index * AGENT_OBSERVATION_PARAMS_PER_ROW + 1;
            placeholders.push(numbered_placeholders(
                param_start,
                AGENT_OBSERVATION_PARAMS_PER_ROW,
            ));
            params.push(TursoValue::Text(row.observation_id));
            params.push(TursoValue::Text(row.session_id));
            params.push(row.agent_id.map_or(TursoValue::Null, TursoValue::Text));
            params.push(TursoValue::Text(String::from(row.harness)));
            params.push(TursoValue::Integer(row.observed_at_ms));
            params.push(TursoValue::Text(row.payload));
        }

        let sql = format!(
            "INSERT INTO agent_observations ({AGENT_OBSERVATION_COLUMNS})\nVALUES {}\nON CONFLICT (observation_id) DO NOTHING",
            placeholders.join(", ")
        );
        inserted += db.execute_idempotent_write(&sql, params).await?;
    }

    Ok(inserted)
}

async fn claude_model_state_by_session_and_agent_with<M: DbSpec>(
    db: &TursoDb<M>,
    session_id: &str,
    agent_id: &str,
) -> Result<Option<ClaudeModelStateObservation>> {
    let rows = db
        .query_map(
            SELECT_CLAUDE_MODEL_STATE_SQL,
            (session_id, agent_id),
            claude_model_state_observation_from_turso,
        )
        .await?;

    Ok(rows.into_iter().next())
}

fn claude_model_state_observation_from_turso(
    row: &turso::Row,
) -> Result<ClaudeModelStateObservation> {
    Ok(ClaudeModelStateObservation {
        session_id: row
            .get(0)
            .context("failed to read claude_model_state.session_id")?,
        agent_id: row
            .get(1)
            .context("failed to read claude_model_state.agent_id")?,
        model_id: row
            .get(2)
            .context("failed to read claude_model_state.model_id")?,
        observation_kind: ObservationKind::from_str(
            row.get::<String>(3)
                .context("failed to read claude_model_state.observation_kind")?
                .as_str(),
        )?,
        source: row
            .get(4)
            .context("failed to read claude_model_state.source")?,
        observed_at_ms: row
            .get(5)
            .context("failed to read claude_model_state.observed_at_ms")?,
    })
}

async fn insert_messages_with<M: DbSpec>(
    db: &TursoDb<M>,
    inputs: Vec<InsertMessageInsert>,
) -> Result<u64> {
    if inputs.is_empty() {
        return Ok(0);
    }

    let mut params = Vec::with_capacity(inputs.len() * 4);
    let mut rows = Vec::with_capacity(inputs.len());

    for (row_index, input) in inputs.into_iter().enumerate() {
        let param_start = row_index * 4 + 1;
        rows.push(numbered_placeholders(param_start, 4));
        params.push(TursoValue::Text(input.session_id));
        params.push(TursoValue::Text(input.message_id));
        params.push(TursoValue::Text(input.role.to_string()));
        params.push(TursoValue::Integer(input.generated_at_unix_ms));
    }

    let sql = format!(
        "INSERT INTO messages (session_id, message_id, role, generated_at_unix_ms)\nVALUES {}\nON CONFLICT (session_id, message_id) DO NOTHING",
        rows.join(", ")
    );

    db.execute(&sql, params).await
}

async fn insert_parts_with<M: DbSpec>(
    db: &TursoDb<M>,
    inputs: Vec<InsertPartInsert>,
) -> Result<u64> {
    const PART_COLUMNS: usize = 8;
    if inputs.is_empty() {
        return Ok(0);
    }

    let mut params = Vec::with_capacity(inputs.len() * PART_COLUMNS);
    let mut rows = Vec::with_capacity(inputs.len());
    let optional_text = |value: Option<String>| value.map_or(TursoValue::Null, TursoValue::Text);

    for (row_index, input) in inputs.into_iter().enumerate() {
        let param_start = row_index * PART_COLUMNS + 1;
        rows.push(numbered_placeholders(param_start, PART_COLUMNS));
        params.push(TursoValue::Text(input.part_type.to_string()));
        params.push(TursoValue::Text(input.text));
        params.push(TursoValue::Text(input.message_id));
        params.push(TursoValue::Text(input.session_id));
        params.push(TursoValue::Integer(input.generated_at_unix_ms));
        params.push(optional_text(
            input.tool_call_id.map(ToolCallId::into_inner),
        ));
        params.push(optional_text(input.agent_id));
        params.push(optional_text(input.agent_type));
    }

    let sql = format!(
        "INSERT INTO parts (type, text, message_id, session_id, generated_at_unix_ms, tool_call_id, agent_id, agent_type)\nVALUES {}",
        rows.join(", ")
    );

    db.execute(&sql, params).await
}

async fn insert_conversation_events_with<M: DbSpec>(
    db: &mut TursoDb<M>,
    events: Vec<(InsertMessageInsert, InsertPartInsert)>,
    fail_before_part_insert_at: Option<usize>,
) -> Result<Vec<bool>> {
    let pairs = events
        .into_iter()
        .map(|(message, part)| conversation_event_pair(message, part))
        .collect::<Result<Vec<_>>>()?;

    db.execute_transactional_insert_pairs_if_absent(
        CONVERSATION_EVENT_OPERATION_NAME,
        CONVERSATION_EVENT_RETRY_HINT,
        &pairs,
        fail_before_part_insert_at,
    )
    .await
}

fn conversation_event_pair(
    message: InsertMessageInsert,
    part: InsertPartInsert,
) -> Result<InsertPairIfAbsent<'static>> {
    if message.session_id != part.session_id || message.message_id != part.message_id {
        bail!(
            "conversation event part ({}, {}) does not belong to message ({}, {})",
            part.session_id,
            part.message_id,
            message.session_id,
            message.message_id
        );
    }

    Ok(InsertPairIfAbsent {
        exists: TransactionStatement::new(
            SELECT_MESSAGE_EXISTS_SQL,
            (message.session_id.clone(), message.message_id.clone()),
        )?,
        first: TransactionStatement::new(
            INSERT_MESSAGE_SQL,
            (
                message.session_id,
                message.message_id,
                message.role.to_string(),
                message.generated_at_unix_ms,
            ),
        )?,
        second: TransactionStatement::new(
            INSERT_PART_SQL,
            (
                part.part_type.to_string(),
                part.text,
                part.message_id,
                part.session_id,
                part.generated_at_unix_ms,
                part.tool_call_id.map(ToolCallId::into_inner),
                part.agent_id,
                part.agent_type,
            ),
        )?,
    })
}

fn numbered_placeholders(start: usize, count: usize) -> String {
    let placeholders = (start..start + count)
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(", ");

    format!("({placeholders})")
}

async fn recent_diff_trace_patches_with<M: DbSpec>(
    db: &TursoDb<M>,
    cutoff_time_ms: i64,
    end_time_ms: i64,
) -> Result<Vec<ParsedDiffTracePatch>> {
    let rows = db
        .query_map(
            SELECT_RECENT_DIFF_TRACE_PATCHES_SQL,
            (cutoff_time_ms, end_time_ms),
            diff_trace_patch_row_from_turso,
        )
        .await?;

    Ok(parse_recent_diff_trace_patch_rows(rows))
}

async fn diff_trace_patches_before_commit_with<M: DbSpec>(
    db: &TursoDb<M>,
    lower_time_ms: i64,
    cutoff: CommitTimeCutoff,
) -> Result<Vec<ParsedDiffTracePatch>> {
    if lower_time_ms >= cutoff.start_ms() {
        return Ok(Vec::new());
    }
    let rows = db
        .query_map(
            SELECT_DIFF_TRACE_PATCHES_BEFORE_COMMIT_SQL,
            (lower_time_ms, cutoff.start_ms(), cutoff.unix_seconds()),
            diff_trace_patch_row_from_turso,
        )
        .await?;

    Ok(parse_recent_diff_trace_patch_rows(rows))
}

fn diff_trace_patch_row_from_turso(row: &turso::Row) -> Result<DiffTracePatchRow> {
    Ok(DiffTracePatchRow {
        id: row.get(0).context("failed to read diff_traces.id")?,
        time_ms: row.get(1).context("failed to read diff_traces.time_ms")?,
        session_id: row
            .get(2)
            .context("failed to read diff_traces.session_id")?,
        patch: row.get(3).context("failed to read diff_traces.patch")?,
        model_id: row.get(4).context("failed to read diff_traces.model_id")?,
        tool_name: row.get(5).context("failed to read diff_traces.tool_name")?,
        tool_version: row
            .get(6)
            .context("failed to read diff_traces.tool_version")?,
        payload_type: row
            .get(7)
            .context("failed to read diff_traces.payload_type")?,
    })
}

fn parse_recent_diff_trace_patch_rows(rows: Vec<DiffTracePatchRow>) -> Vec<ParsedDiffTracePatch> {
    rows.into_iter()
        .filter_map(parse_diff_trace_patch_row)
        .collect()
}

fn parse_diff_trace_patch_row(row: DiffTracePatchRow) -> Option<ParsedDiffTracePatch> {
    let is_structured = row.payload_type == PAYLOAD_TYPE_STRUCTURED;
    let (mut patch, path_origin) = match row.payload_type.as_str() {
        PAYLOAD_TYPE_PATCH => (
            parse_patch(&row.patch, Some(row.session_id.as_str())).ok()?,
            DiffTracePathOrigin::RepositoryRelative,
        ),
        PAYLOAD_TYPE_STRUCTURED => {
            let payload = serde_json::from_str::<Value>(&row.patch).ok()?;
            match derive_claude_structured_patch(
                "PostToolUse",
                &payload,
                u64::try_from(row.time_ms).expect("diff trace time_ms should be non-negative"),
                row.tool_version.as_deref(),
            ) {
                ClaudeStructuredPatchDerivationResult::Derived(derived) => {
                    let path_origin = derived.working_directory.map_or(
                        DiffTracePathOrigin::AbsoluteOnly,
                        DiffTracePathOrigin::WorkingDirectory,
                    );
                    (derived.patch, path_origin)
                }
                ClaudeStructuredPatchDerivationResult::Skipped(_) => return None,
            }
        }
        _ => return None,
    };

    for file in &mut patch.files {
        for hunk in &mut file.hunks {
            hunk.model_id.clone_from(&row.model_id);
            if is_structured {
                for line in &mut hunk.lines {
                    line.session_id = Some(row.session_id.clone());
                }
            }
        }
    }

    Some(ParsedDiffTracePatch {
        id: row.id,
        time_ms: row.time_ms,
        session_id: row.session_id,
        patch,
        tool_name: row.tool_name,
        tool_version: row.tool_version,
        payload_type: row.payload_type,
        path_origin,
    })
}
