use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::services::agent_trace_db::repository::RepositoryAgentTraceDb;
use crate::services::agent_trace_db::TurnOutcome;

use super::{current_unix_time_ms, open_agent_trace_db_for_hook_runtime, read_hook_stdin};

mod apply_patch;
pub(crate) mod bash_policy;
mod execution;
mod lifecycle;
#[cfg(test)]
#[path = "lifecycle_replay_tests.rs"]
mod lifecycle_replay;
#[cfg(test)]
#[path = "shared_contract_export_tests.rs"]
mod shared_contract_export;
mod stop;
#[cfg(test)]
mod tests;
mod user_prompt_submit;

use lifecycle::LifecycleHook;

const CODEX_HOOK_EVENT_USER_PROMPT_SUBMIT: &str = "UserPromptSubmit";
const CODEX_HOOK_EVENT_STOP: &str = "Stop";
const CODEX_HOOK_EVENT_INTERRUPT: &str = "Interrupt";
const CODEX_HOOK_EVENT_PRE_MODEL_REQUEST: &str = "PreModelRequest";
const CODEX_HOOK_EVENT_POST_MODEL_REQUEST: &str = "PostModelRequest";
const CODEX_HOOK_EVENT_PRE_TOOL_USE: &str = "PreToolUse";
const CODEX_HOOK_EVENT_POST_TOOL_USE: &str = "PostToolUse";
const CODEX_HOOK_EVENT_SESSION_START: &str = "SessionStart";
const CODEX_HOOK_EVENT_SESSION_END: &str = "SessionEnd";
const CODEX_HOOK_EVENT_SUBAGENT_START: &str = "SubagentStart";
const CODEX_HOOK_EVENT_SUBAGENT_STOP: &str = "SubagentStop";
const CODEX_HOOK_EVENT_PRE_COMPACT: &str = "PreCompact";
const CODEX_HOOK_EVENT_POST_COMPACT: &str = "PostCompact";
const CODEX_HOOK_EVENT_PERMISSION_REQUEST: &str = "PermissionRequest";
const CODEX_HOOK_TOOL_BASH: &str = "Bash";
const CODEX_HOOK_TOOL_APPLY_PATCH: &str = "apply_patch";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum NullableField<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

impl<T> NullableField<T> {}

fn deserialize_nullable_field<'de, T, D>(
    deserializer: D,
) -> std::result::Result<NullableField<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Ok(match Option::<T>::deserialize(deserializer)? {
        Some(value) => NullableField::Value(value),
        None => NullableField::Null,
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct CodexHookEvent {
    pub(crate) hook_event_name: String,
    #[serde(default)]
    pub(crate) session_id: Option<String>,
    #[serde(default)]
    pub(crate) turn_id: Option<String>,
    #[serde(default)]
    pub(crate) cwd: Option<String>,
    #[serde(default)]
    pub(crate) model: Option<String>,
    #[serde(default)]
    pub(crate) tool_name: Option<String>,
    #[serde(default)]
    pub(crate) tool_use_id: Option<String>,
    #[serde(default)]
    pub(crate) tool_input: Option<Value>,
    #[serde(default)]
    pub(crate) prompt: Option<String>,
    #[serde(default, deserialize_with = "deserialize_nullable_field")]
    pub(crate) last_assistant_message: NullableField<String>,
    #[serde(default)]
    pub(crate) thread_id: Option<String>,
    #[serde(default)]
    pub(crate) agent_id: Option<String>,
    #[serde(default)]
    pub(crate) request_id: Option<String>,
    #[serde(default)]
    pub(crate) attempt_number: Option<u32>,
    #[serde(default)]
    pub(crate) kind: Option<String>,
    #[serde(default)]
    pub(crate) status: Option<String>,
    #[serde(default)]
    pub(crate) error: Option<String>,
    #[serde(default)]
    pub(crate) response_id: Option<String>,
    #[serde(default)]
    pub(crate) token_usage: Option<Value>,
    #[serde(default)]
    pub(crate) source: Option<String>,
    #[serde(default)]
    pub(crate) reason: Option<String>,
    #[serde(default)]
    pub(crate) agent_type: Option<String>,
    #[serde(default)]
    pub(crate) trigger: Option<String>,
    #[serde(default)]
    pub(crate) permission_mode: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CodexDispatchArm {
    UserPromptSubmit,
    Stop,
    Interrupt,
    PreModelRequest,
    PostModelRequest,
    PreToolUseBash,
    PostToolUseApplyPatch,
    Lifecycle(LifecycleHook),
    NoOp,
}

pub(crate) fn classify_codex_event(event: &CodexHookEvent) -> CodexDispatchArm {
    match (event.hook_event_name.as_str(), event.tool_name.as_deref()) {
        (CODEX_HOOK_EVENT_USER_PROMPT_SUBMIT, _) => CodexDispatchArm::UserPromptSubmit,
        (CODEX_HOOK_EVENT_STOP, _) => CodexDispatchArm::Stop,
        (CODEX_HOOK_EVENT_INTERRUPT, _) => CodexDispatchArm::Interrupt,
        (CODEX_HOOK_EVENT_PRE_MODEL_REQUEST, _) => CodexDispatchArm::PreModelRequest,
        (CODEX_HOOK_EVENT_POST_MODEL_REQUEST, _) => CodexDispatchArm::PostModelRequest,
        (CODEX_HOOK_EVENT_PRE_TOOL_USE, Some(CODEX_HOOK_TOOL_BASH)) => {
            CodexDispatchArm::PreToolUseBash
        }
        (CODEX_HOOK_EVENT_POST_TOOL_USE, Some(CODEX_HOOK_TOOL_APPLY_PATCH)) => {
            CodexDispatchArm::PostToolUseApplyPatch
        }
        (CODEX_HOOK_EVENT_SESSION_START, _) => {
            CodexDispatchArm::Lifecycle(LifecycleHook::SessionStart)
        }
        (CODEX_HOOK_EVENT_SESSION_END, _) => CodexDispatchArm::Lifecycle(LifecycleHook::SessionEnd),
        (CODEX_HOOK_EVENT_SUBAGENT_START, _) => {
            CodexDispatchArm::Lifecycle(LifecycleHook::SubagentStart)
        }
        (CODEX_HOOK_EVENT_SUBAGENT_STOP, _) => {
            CodexDispatchArm::Lifecycle(LifecycleHook::SubagentStop)
        }
        (CODEX_HOOK_EVENT_PRE_COMPACT, _) => CodexDispatchArm::Lifecycle(LifecycleHook::PreCompact),
        (CODEX_HOOK_EVENT_POST_COMPACT, _) => {
            CodexDispatchArm::Lifecycle(LifecycleHook::PostCompact)
        }
        (CODEX_HOOK_EVENT_PERMISSION_REQUEST, _) => {
            CodexDispatchArm::Lifecycle(LifecycleHook::PermissionRequest)
        }
        _ => CodexDispatchArm::NoOp,
    }
}

pub(super) async fn run_codex_subcommand<L: crate::services::observability::traits::Logger>(
    repository_root: &Path,
    logger: Option<&L>,
) -> String {
    let stdin_payload = match read_hook_stdin() {
        Ok(payload) => payload,
        Err(error) => return log_codex_fail_open(&error, logger),
    };

    match run_codex_subcommand_from_payload(repository_root, &stdin_payload, logger).await {
        Ok(output) => output,
        Err(error) => log_codex_fail_open(&error, logger),
    }
}

async fn run_codex_subcommand_from_payload<L: crate::services::observability::traits::Logger>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
) -> Result<String> {
    run_codex_subcommand_from_payload_with(
        repository_root,
        stdin_payload,
        logger,
        None,
        current_unix_time_ms,
        open_agent_trace_db_for_hook_runtime,
    )
    .await
}

async fn run_codex_subcommand_from_payload_with<
    L: crate::services::observability::traits::Logger,
    F,
    O,
>(
    repository_root: &Path,
    stdin_payload: &str,
    logger: Option<&L>,
    state_root: Option<&Path>,
    now: F,
    open_db: O,
) -> Result<String>
where
    F: FnOnce() -> Result<i64>,
    O: std::ops::AsyncFnOnce(&Path, &'static str) -> Result<RepositoryAgentTraceDb>,
{
    let event: CodexHookEvent = serde_json::from_str(stdin_payload)
        .context("Invalid Codex hook payload from STDIN: expected valid JSON.")?;

    Ok(match classify_codex_event(&event) {
        CodexDispatchArm::UserPromptSubmit => {
            user_prompt_submit::handle(repository_root, &event, logger, now, open_db).await?
        }
        CodexDispatchArm::Stop => {
            stop::handle(repository_root, &event, logger, now, open_db).await?
        }
        CodexDispatchArm::Interrupt => {
            let observation = execution::turn_ended(&event, TurnOutcome::Interrupted, now()?)?;
            let db = open_db(
                repository_root,
                "Failed to open Agent Trace DB for Codex Interrupt persistence.",
            )
            .await?;
            execution::record(&db, vec![observation], logger).await;
            String::new()
        }
        CodexDispatchArm::PreModelRequest => {
            let observations = execution::request_started(&event, now()?)?;
            let db = open_db(
                repository_root,
                "Failed to open Agent Trace DB for Codex PreModelRequest persistence.",
            )
            .await?;
            execution::record(&db, observations, logger).await;
            String::new()
        }
        CodexDispatchArm::PostModelRequest => {
            let observations = execution::request_ended(&event, now()?)?;
            let db = open_db(
                repository_root,
                "Failed to open Agent Trace DB for Codex PostModelRequest persistence.",
            )
            .await?;
            execution::record(&db, observations, logger).await;
            String::new()
        }
        CodexDispatchArm::PreToolUseBash => bash_policy::handle(repository_root, &event)?,
        CodexDispatchArm::PostToolUseApplyPatch => match state_root {
            Some(state_root) => {
                apply_patch::handle_with_state_root(
                    repository_root,
                    &event,
                    Some(state_root),
                    logger,
                )
                .await?
            }
            None => apply_patch::handle(repository_root, &event, logger).await?,
        },
        CodexDispatchArm::Lifecycle(hook) => {
            let observed_at_ms = now()?;
            let observation = lifecycle::observation(&event, hook, observed_at_ms)?;
            let response = lifecycle::subagent_response(&event, hook, observed_at_ms);
            let mut db = open_db(repository_root, hook.open_db_context()).await?;
            lifecycle::record(&db, observation, logger).await;
            if let Some(response) = response {
                lifecycle::record_subagent_response(&mut db, response, logger).await;
            }
            String::new()
        }
        CodexDispatchArm::NoOp => String::new(),
    })
}

fn log_codex_fail_open<L: crate::services::observability::traits::Logger>(
    error: &anyhow::Error,
    logger: Option<&L>,
) -> String {
    if let Some(log) = logger {
        log.error("sce.hooks.codex.error", &error.to_string(), &[], None);
    }

    String::new()
}
