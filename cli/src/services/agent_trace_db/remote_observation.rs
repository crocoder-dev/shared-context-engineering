use serde::Serialize;
use serde_json::{Map, Number, Value};

use super::{
    AgentObservationPayload, ClaudeModelSwitchLocal, ClaudePermissionDeniedLocal,
    ClaudePermissionRequestLocal, ClaudeSessionStartLocal, ClaudeSubagentStopLocal, ConsumptionKey,
    OpenCodeRequestSource, RequestKey, RequestOutcome, RequestUsage, TokenCounters, TurnKey,
};
use crate::services::agent_trace_export::remote_bounds::{
    capture_value, json_string_bytes, non_negative_safe_integer, ID_BOUND_BYTES, LONG_BOUND_BYTES,
    NESTED_BOUND_BYTES, NESTED_ELEMENTS_MAX, OBSERVATION_PAYLOAD_MAX_BYTES,
};
use crate::services::agent_trace_export::JS_MAX_SAFE_INTEGER;

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum RemoteAgentObservationPayload {
    Projected(Box<AgentObservationPayload>),
    CwdChanged(RemoteCwdChanged),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename = "claude_cwd_changed")]
pub struct RemoteCwdChanged {
    #[serde(skip_serializing_if = "Option::is_none")]
    old_cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_id: Option<String>,
}

impl AgentObservationPayload {
    pub fn to_remote(&self) -> Option<RemoteAgentObservationPayload> {
        if let Self::ClaudeCwdChanged {
            old_cwd,
            new_cwd,
            prompt_id,
        } = self
        {
            return Some(RemoteAgentObservationPayload::CwdChanged(
                RemoteCwdChanged {
                    old_cwd: long_string(Some(old_cwd)),
                    new_cwd: long_string(Some(new_cwd)),
                    prompt_id: id_string(prompt_id.as_ref()),
                },
            ));
        }
        let mut remote = self.project_new_fields()?;
        remote.fit_payload_bound();
        Some(RemoteAgentObservationPayload::Projected(Box::new(remote)))
    }

    fn project_new_fields(&self) -> Option<Self> {
        let mut remote = self.clone();
        remote.project_existing_variant();
        remote.project_new_variant()?;
        Some(remote.project_compaction_request())
    }

    /// The remote contract has no consumption key for `OpenCode`, so a compaction that
    /// names its native input is exported as a request.
    fn project_compaction_request(self) -> Self {
        match self {
            Self::SessionConsumptionObserved {
                consumption: ConsumptionKey::OpenCode { session_id, .. },
                kind,
                model_id,
                trigger: _,
                input_id: Some(native_id),
                outcome,
                usage,
            } => Self::RequestEnded {
                request: RequestKey::OpenCode {
                    session_id,
                    source: OpenCodeRequestSource::CompactionInput,
                    native_id,
                },
                kind,
                model_id,
                outcome: outcome.unwrap_or(RequestOutcome::Unknown),
                response_id: None,
                api_request_id: None,
                provider_request_id: None,
                started_at_ms: None,
                error: None,
                usage,
            },
            payload => payload,
        }
    }

    fn project_existing_variant(&mut self) {
        match self {
            Self::ClaudeSessionStart { local, .. } => *local = local.remote(),
            Self::ClaudeModelSwitch { local, .. } => *local = local.remote(),
            Self::ClaudePreCompact {
                custom_instructions,
                prompt_id,
                ..
            } => {
                *custom_instructions = long_string(custom_instructions.as_ref());
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudePostCompact {
                compact_summary,
                prompt_id,
                ..
            } => {
                *compact_summary = long_string(compact_summary.as_ref());
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudeSessionEnd { prompt_id, .. }
            | Self::ClaudeSubagentStart { prompt_id, .. } => {
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudePermissionRequest { local, .. } => *local = local.remote(),
            Self::ClaudePermissionDenied { local, .. } => *local = local.remote(),
            Self::ClaudeSubagentStop { local, .. } => *local = local.remote(),
            Self::ClaudeStop { .. }
            | Self::ClaudeUserPromptSubmit { .. }
            | Self::ClaudeConfigChange { .. }
            | Self::ClaudeCwdChanged { .. }
            | Self::ClaudePreSkillShellCommand { .. }
            | Self::ClaudeTaskCreated { .. }
            | Self::ClaudeTaskCompleted { .. }
            | Self::ClaudeNotification { .. }
            | Self::ClaudeSetup { .. }
            | Self::ClaudeModelUsage(_)
            | Self::ClaudeModelInvocationTime { .. }
            | Self::TurnStarted { .. }
            | Self::TurnEnded { .. }
            | Self::RequestStarted { .. }
            | Self::RequestEnded { .. }
            | Self::RequestTurnLinked { .. }
            | Self::InputObserved { .. }
            | Self::SessionConsumptionObserved { .. }
            | Self::SessionUsageReported { .. }
            | Self::SessionStarted { .. }
            | Self::SessionEnded { .. }
            | Self::ModelChanged { .. }
            | Self::SubagentStarted { .. }
            | Self::SubagentEnded { .. }
            | Self::CompactionStarted { .. }
            | Self::CompactionEnded { .. }
            | Self::PermissionRequested { .. }
            | Self::PermissionDenied { .. }
            | Self::WorkingDirectoryChanged { .. } => {}
        }
    }

    #[allow(clippy::too_many_lines)]
    fn project_new_variant(&mut self) -> Option<()> {
        if let Some(identifiers) = self.execution_identifiers() {
            for identifier in identifiers {
                required(identifier, ID_BOUND_BYTES)?;
            }
        }
        match self {
            Self::RequestStarted { model_id, .. } => {
                *model_id = id_string(model_id.as_ref());
            }
            Self::RequestEnded {
                model_id,
                response_id,
                api_request_id,
                provider_request_id,
                started_at_ms,
                error,
                usage,
                ..
            } => {
                *model_id = id_string(model_id.as_ref());
                *response_id = id_string(response_id.as_ref());
                *api_request_id = id_string(api_request_id.as_ref());
                *provider_request_id = id_string(provider_request_id.as_ref());
                *started_at_ms = started_at_ms.filter(|ms| (0..=JS_MAX_SAFE_INTEGER).contains(ms));
                *error = long_string(error.as_ref());
                usage.project_remote();
            }
            Self::InputObserved { delivery, .. } => *delivery = id_string(delivery.as_ref()),
            Self::SessionConsumptionObserved {
                model_id,
                trigger,
                usage,
                ..
            } => {
                *model_id = id_string(model_id.as_ref());
                *trigger = id_string(trigger.as_ref());
                usage.project_remote();
            }
            Self::SessionUsageReported { tokens, .. } => tokens.project_remote(),
            Self::ClaudeStop {
                stop_hook_active: _,
                background_tasks,
                session_crons,
                permission_mode,
                effort_level,
                prompt_id,
            } => {
                *background_tasks =
                    nested_array(background_tasks.as_ref(), RemoteBackgroundTask::project);
                *session_crons = nested_array(session_crons.as_ref(), RemoteCron::project);
                *permission_mode = id_string(permission_mode.as_ref());
                *effort_level = id_string(effort_level.as_ref());
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudeUserPromptSubmit {
                prompt_id,
                session_title,
                permission_mode,
            } => {
                *prompt_id = id_string(prompt_id.as_ref());
                *session_title = long_string(session_title.as_ref());
                *permission_mode = id_string(permission_mode.as_ref());
            }
            Self::ClaudeConfigChange {
                source,
                file_path,
                prompt_id,
            } => {
                required(source, ID_BOUND_BYTES)?;
                *file_path = long_string(file_path.as_ref());
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudePreSkillShellCommand {
                tool_name,
                tool_use_id,
                tool_input: input,
                command_name,
                command_source,
                invoked_by,
                permission_mode,
                effort_level,
                prompt_id,
            } => {
                required(tool_name, ID_BOUND_BYTES)?;
                required(tool_use_id, ID_BOUND_BYTES)?;
                *input = tool_input(input.as_ref());
                *command_name = id_string(command_name.as_ref());
                *command_source = id_string(command_source.as_ref());
                *invoked_by = id_string(invoked_by.as_ref());
                *permission_mode = id_string(permission_mode.as_ref());
                *effort_level = id_string(effort_level.as_ref());
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudeTaskCreated {
                task_id,
                task_subject,
                task_description,
                teammate_name,
                team_name,
                prompt_id,
            }
            | Self::ClaudeTaskCompleted {
                task_id,
                task_subject,
                task_description,
                teammate_name,
                team_name,
                prompt_id,
            } => {
                required(task_id, ID_BOUND_BYTES)?;
                *task_subject = long_string(task_subject.as_ref());
                *task_description = long_string(task_description.as_ref());
                *teammate_name = id_string(teammate_name.as_ref());
                *team_name = id_string(team_name.as_ref());
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudeNotification {
                notification_type,
                message,
                title,
                prompt_id,
            } => {
                required(notification_type, ID_BOUND_BYTES)?;
                *message = long_string(message.as_ref());
                *title = long_string(title.as_ref());
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::ClaudeSetup { trigger, prompt_id } => {
                required(trigger, ID_BOUND_BYTES)?;
                *prompt_id = id_string(prompt_id.as_ref());
            }
            Self::SessionStarted { source, model_id } => {
                *source = id_string(source.as_ref());
                *model_id = id_string(model_id.as_ref());
            }
            Self::SessionEnded { reason } => *reason = id_string(reason.as_ref()),
            Self::ModelChanged {
                from_model,
                to_model,
                source,
            } => {
                *from_model = id_string(from_model.as_ref());
                *to_model = id_string(to_model.as_ref());
                *source = id_string(source.as_ref());
            }
            Self::SubagentStarted { agent_type, turn }
            | Self::SubagentEnded { agent_type, turn } => {
                required_turn(turn.as_ref())?;
                *agent_type = id_string(agent_type.as_ref());
            }
            Self::CompactionStarted { trigger, turn } | Self::CompactionEnded { trigger, turn } => {
                required_turn(turn.as_ref())?;
                *trigger = id_string(trigger.as_ref());
            }
            Self::PermissionRequested {
                tool_name,
                tool_call_id,
                permission_mode,
            } => {
                required(tool_name, ID_BOUND_BYTES)?;
                *tool_call_id = id_string(tool_call_id.as_ref());
                *permission_mode = id_string(permission_mode.as_ref());
            }
            Self::PermissionDenied {
                tool_name,
                tool_call_id,
                reason,
                permission_mode,
            } => {
                required(tool_name, ID_BOUND_BYTES)?;
                *tool_call_id = id_string(tool_call_id.as_ref());
                *reason = None;
                *permission_mode = id_string(permission_mode.as_ref());
            }
            Self::WorkingDirectoryChanged { old_cwd, new_cwd } => {
                *old_cwd = long_string(old_cwd.as_ref());
                *new_cwd = long_string(new_cwd.as_ref());
            }
            Self::ClaudeCwdChanged { .. }
            | Self::ClaudeSessionStart { .. }
            | Self::ClaudeModelSwitch { .. }
            | Self::ClaudeSessionEnd { .. }
            | Self::ClaudePreCompact { .. }
            | Self::ClaudePostCompact { .. }
            | Self::ClaudePermissionRequest { .. }
            | Self::ClaudePermissionDenied { .. }
            | Self::ClaudeSubagentStart { .. }
            | Self::ClaudeSubagentStop { .. }
            | Self::ClaudeModelUsage(_)
            | Self::ClaudeModelInvocationTime { .. }
            | Self::TurnStarted { .. }
            | Self::TurnEnded { .. }
            | Self::RequestTurnLinked { .. } => {}
        }
        Some(())
    }

    fn fit_payload_bound(&mut self) {
        while self.stored_bytes() > OBSERVATION_PAYLOAD_MAX_BYTES {
            let Some((field, _)) = self
                .new_content_fields()
                .into_iter()
                .min_by_key(|(field, bytes)| (std::cmp::Reverse(*bytes), field.name()))
            else {
                return;
            };
            self.drop_new_content(field);
        }
    }

    fn stored_bytes(&self) -> usize {
        let Ok(Value::Object(mut object)) = serde_json::to_value(self) else {
            return 0;
        };
        if let Some(input) = object.get_mut("tool_input") {
            *input = Value::String(input.to_string());
        }
        Value::Object(object).to_string().len()
    }

    fn new_content_fields(&self) -> Vec<(NewContentField, usize)> {
        let string = |field, value: &Option<String>| {
            value
                .as_deref()
                .map(|text| (field, json_string_bytes(text)))
        };
        let value = |field, value: &Option<Value>| {
            value.as_ref().map(|value| (field, value.to_string().len()))
        };
        let stored_input = |value: &Option<Value>| {
            value.as_ref().map(|value| {
                (
                    NewContentField::ToolInput,
                    json_string_bytes(&value.to_string()),
                )
            })
        };
        let fields = match self {
            Self::ClaudeSessionStart { local, .. } => vec![
                string(NewContentField::Cwd, &local.cwd),
                string(NewContentField::SessionTitle, &local.session_title),
            ],
            Self::ClaudePreCompact {
                custom_instructions,
                ..
            } => vec![string(
                NewContentField::CustomInstructions,
                custom_instructions,
            )],
            Self::ClaudePostCompact {
                compact_summary, ..
            } => vec![string(NewContentField::CompactSummary, compact_summary)],
            Self::ClaudePermissionRequest { local, .. } => vec![
                stored_input(&local.tool_input),
                value(
                    NewContentField::PermissionSuggestions,
                    &local.permission_suggestions,
                ),
            ],
            Self::ClaudePermissionDenied { local, .. } => vec![stored_input(&local.tool_input)],
            Self::ClaudeSubagentStop { local, .. } => vec![
                string(
                    NewContentField::AgentTranscriptPath,
                    &local.agent_transcript_path,
                ),
                value(NewContentField::BackgroundTasks, &local.background_tasks),
                value(NewContentField::SessionCrons, &local.session_crons),
            ],
            _ => Vec::new(),
        };
        fields.into_iter().flatten().collect()
    }

    fn drop_new_content(&mut self, field: NewContentField) {
        match (self, field) {
            (Self::ClaudeSessionStart { local, .. }, NewContentField::Cwd) => local.cwd = None,
            (Self::ClaudeSessionStart { local, .. }, NewContentField::SessionTitle) => {
                local.session_title = None;
            }
            (
                Self::ClaudePreCompact {
                    custom_instructions,
                    ..
                },
                NewContentField::CustomInstructions,
            ) => *custom_instructions = None,
            (
                Self::ClaudePostCompact {
                    compact_summary, ..
                },
                NewContentField::CompactSummary,
            ) => *compact_summary = None,
            (Self::ClaudePermissionRequest { local, .. }, NewContentField::ToolInput) => {
                local.tool_input = None;
            }
            (
                Self::ClaudePermissionRequest { local, .. },
                NewContentField::PermissionSuggestions,
            ) => {
                local.permission_suggestions = None;
            }
            (Self::ClaudePermissionDenied { local, .. }, NewContentField::ToolInput) => {
                local.tool_input = None;
            }
            (Self::ClaudeSubagentStop { local, .. }, NewContentField::AgentTranscriptPath) => {
                local.agent_transcript_path = None;
            }
            (Self::ClaudeSubagentStop { local, .. }, NewContentField::BackgroundTasks) => {
                local.background_tasks = None;
            }
            (Self::ClaudeSubagentStop { local, .. }, NewContentField::SessionCrons) => {
                local.session_crons = None;
            }
            _ => {}
        }
    }
}

impl RequestUsage {
    fn project_remote(&mut self) {
        if let Self::Final(counters) | Self::Provisional(counters) = self {
            counters.project_remote();
        }
    }
}

impl TokenCounters {
    fn project_remote(&mut self) {
        for counter in [
            &mut self.input_tokens,
            &mut self.output_tokens,
            &mut self.cache_read_tokens,
            &mut self.cache_write_tokens,
            &mut self.reasoning_tokens,
            &mut self.total_tokens,
        ] {
            *counter = counter.and_then(|value| non_negative_safe_integer(&Number::from(value)));
        }
    }
}

impl ClaudeSessionStartLocal {
    fn remote(&self) -> Self {
        Self {
            cwd: long_string(self.cwd.as_ref()),
            session_title: long_string(self.session_title.as_ref()),
            agent_type: id_string(self.agent_type.as_ref()),
            permission_mode: id_string(self.permission_mode.as_ref()),
            prompt_id: id_string(self.prompt_id.as_ref()),
            seconds_since_last_response: non_negative_number(
                self.seconds_since_last_response.as_ref(),
            ),
            context_tokens: safe_integer(self.context_tokens.as_ref()),
            prompt_cache_likely_expired: self.prompt_cache_likely_expired,
            estimated_cache_write_usd: non_negative_number(self.estimated_cache_write_usd.as_ref()),
            sce_version: id_string(self.sce_version.as_ref()),
            claude_path_version: id_string(self.claude_path_version.as_ref()),
        }
    }
}

impl ClaudeModelSwitchLocal {
    fn remote(&self) -> Self {
        Self {
            requested_model: id_string(self.requested_model.as_ref()),
            context_tokens: safe_integer(self.context_tokens.as_ref()),
            prompt_cache_warm: self.prompt_cache_warm,
            cache_ttl: id_string(self.cache_ttl.as_ref()),
            estimated_cache_write_usd: non_negative_number(self.estimated_cache_write_usd.as_ref()),
            pricing: id_string(self.pricing.as_ref()),
            prompt_id: id_string(self.prompt_id.as_ref()),
        }
    }
}

impl ClaudePermissionRequestLocal {
    fn remote(&self) -> Self {
        Self {
            tool_input: tool_input(self.tool_input.as_ref()),
            permission_suggestions: nested_array(
                self.permission_suggestions.as_ref(),
                RemotePermissionSuggestion::project,
            ),
            mcp_server: mcp_server(self.mcp_server.as_ref()),
            effort_level: id_string(self.effort_level.as_ref()),
            prompt_id: id_string(self.prompt_id.as_ref()),
        }
    }
}

impl ClaudePermissionDeniedLocal {
    fn remote(&self) -> Self {
        Self {
            tool_input: tool_input(self.tool_input.as_ref()),
            mcp_server: mcp_server(self.mcp_server.as_ref()),
            effort_level: id_string(self.effort_level.as_ref()),
            prompt_id: id_string(self.prompt_id.as_ref()),
        }
    }
}

impl ClaudeSubagentStopLocal {
    fn remote(&self) -> Self {
        Self {
            agent_transcript_path: long_string(self.agent_transcript_path.as_ref()),
            stop_hook_active: self.stop_hook_active,
            effort_level: id_string(self.effort_level.as_ref()),
            background_tasks: nested_array(
                self.background_tasks.as_ref(),
                RemoteBackgroundTask::project,
            ),
            session_crons: nested_array(self.session_crons.as_ref(), RemoteCron::project),
            prompt_id: id_string(self.prompt_id.as_ref()),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NewContentField {
    Cwd,
    SessionTitle,
    CustomInstructions,
    CompactSummary,
    ToolInput,
    PermissionSuggestions,
    AgentTranscriptPath,
    BackgroundTasks,
    SessionCrons,
}

impl NewContentField {
    fn name(self) -> &'static str {
        match self {
            Self::Cwd => "cwd",
            Self::SessionTitle => "session_title",
            Self::CustomInstructions => "custom_instructions",
            Self::CompactSummary => "compact_summary",
            Self::ToolInput => "tool_input",
            Self::PermissionSuggestions => "permission_suggestions",
            Self::AgentTranscriptPath => "agent_transcript_path",
            Self::BackgroundTasks => "background_tasks",
            Self::SessionCrons => "session_crons",
        }
    }
}

#[derive(Debug, Serialize)]
struct RemoteMcpServer {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

#[derive(Debug, Serialize)]
struct RemoteBackgroundTask {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    task_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
}

impl RemoteBackgroundTask {
    fn project(object: &Map<String, Value>) -> Self {
        Self {
            id: id_field(object, "id"),
            task_type: id_field(object, "type"),
            status: id_field(object, "status"),
            agent_type: id_field(object, "agent_type"),
            server: id_field(object, "server"),
            tool: id_field(object, "tool"),
            name: id_field(object, "name"),
            description: long_field(object, "description"),
            command: long_field(object, "command"),
        }
    }
}

#[derive(Debug, Serialize)]
struct RemoteCron {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    schedule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recurring: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt: Option<String>,
}

impl RemoteCron {
    fn project(object: &Map<String, Value>) -> Self {
        Self {
            id: id_field(object, "id"),
            schedule: id_field(object, "schedule"),
            recurring: object.get("recurring").and_then(Value::as_bool),
            prompt: long_field(object, "prompt"),
        }
    }
}

#[derive(Debug, Serialize)]
struct RemotePermissionSuggestion {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    suggestion_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    behavior: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    destination: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rules: Option<Vec<RemotePermissionRule>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    directories: Option<Vec<String>>,
}

impl RemotePermissionSuggestion {
    fn project(object: &Map<String, Value>) -> Self {
        Self {
            suggestion_type: id_field(object, "type"),
            behavior: id_field(object, "behavior"),
            mode: id_field(object, "mode"),
            destination: id_field(object, "destination"),
            rules: bounded_elements(object.get("rules"), |rule| {
                rule.as_object().map(RemotePermissionRule::project)
            }),
            directories: bounded_elements(object.get("directories"), |directory| {
                bounded_str(directory.as_str(), LONG_BOUND_BYTES)
            }),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemotePermissionRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rule_content: Option<String>,
}

impl RemotePermissionRule {
    fn project(object: &Map<String, Value>) -> Self {
        Self {
            tool_name: id_field(object, "toolName"),
            rule_content: long_field(object, "ruleContent"),
        }
    }
}

fn required(value: &str, bound: usize) -> Option<()> {
    (!value.is_empty() && json_string_bytes(value) <= bound).then_some(())
}

fn required_turn(turn: Option<&TurnKey>) -> Option<()> {
    turn.map_or(Some(()), |turn| {
        turn.identifiers()
            .into_iter()
            .try_for_each(|identifier| required(identifier, ID_BOUND_BYTES))
    })
}

fn bounded_str(value: Option<&str>, bound: usize) -> Option<String> {
    value
        .filter(|text| !text.is_empty() && json_string_bytes(text) <= bound)
        .map(str::to_owned)
}

fn id_string(value: Option<&String>) -> Option<String> {
    bounded_str(value.map(String::as_str), ID_BOUND_BYTES)
}

fn long_string(value: Option<&String>) -> Option<String> {
    bounded_str(value.map(String::as_str), LONG_BOUND_BYTES)
}

fn string_field(object: &Map<String, Value>, key: &str, bound: usize) -> Option<String> {
    bounded_str(object.get(key).and_then(Value::as_str), bound)
}

fn id_field(object: &Map<String, Value>, key: &str) -> Option<String> {
    string_field(object, key, ID_BOUND_BYTES)
}

fn long_field(object: &Map<String, Value>, key: &str) -> Option<String> {
    string_field(object, key, LONG_BOUND_BYTES)
}

fn safe_integer(value: Option<&Number>) -> Option<Number> {
    value.and_then(non_negative_safe_integer).map(Number::from)
}

fn non_negative_number(value: Option<&Number>) -> Option<Number> {
    value
        .filter(|number| {
            number
                .as_f64()
                .is_some_and(|float| float.is_finite() && float >= 0.0)
        })
        .cloned()
}

fn tool_input(value: Option<&Value>) -> Option<Value> {
    value
        .filter(|value| !value.is_null())
        .map(|value| capture_value(value.clone(), LONG_BOUND_BYTES).value)
}

fn mcp_server(value: Option<&Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let server = RemoteMcpServer {
        name: id_field(object, "name"),
        source: id_field(object, "source"),
    };
    if server.name.is_none() && server.source.is_none() {
        return None;
    }
    within_nested_bound(&server)
}

fn nested_array<T: Serialize>(
    value: Option<&Value>,
    project: impl Fn(&Map<String, Value>) -> T,
) -> Option<Value> {
    let elements = bounded_elements(value, |element| element.as_object().map(&project))?;
    within_nested_bound(&elements)
}

fn bounded_elements<T>(
    value: Option<&Value>,
    project: impl Fn(&Value) -> Option<T>,
) -> Option<Vec<T>> {
    let elements = value?.as_array()?;
    if elements.len() > NESTED_ELEMENTS_MAX {
        return None;
    }
    elements.iter().map(project).collect()
}

fn within_nested_bound(value: &impl Serialize) -> Option<Value> {
    let value = serde_json::to_value(value).ok()?;
    (value.to_string().len() <= NESTED_BOUND_BYTES).then_some(value)
}

#[cfg(test)]
mod tests;
