use std::path::Path;

use anyhow::{Context, Result};
use serde_json::json;

use crate::services::bash_policy::bash_policy_block_reason;

use super::CodexHookEvent;

pub(crate) enum CodexBashPolicyDecision {
    Allowed,
    Blocked(String),
}

pub(crate) fn evaluate_codex_bash_policy(
    repository_root: &Path,
    command: &str,
) -> Result<CodexBashPolicyDecision> {
    let block_reason = bash_policy_block_reason(repository_root, command)
        .context("Failed to resolve bash policy configuration for Codex PreToolUse Bash.")?;

    Ok(match block_reason {
        None => CodexBashPolicyDecision::Allowed,
        Some(reason) => CodexBashPolicyDecision::Blocked(codex_bash_policy_deny_response(&reason)?),
    })
}

fn codex_bash_policy_deny_response(reason: &str) -> Result<String> {
    serde_json::to_string(&json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": reason
        }
    }))
    .context("Failed to serialize Codex PreToolUse Bash deny response.")
}

pub(crate) fn bash_command_from_tool_input(tool_input: Option<&serde_json::Value>) -> Result<&str> {
    tool_input
        .and_then(|value| value.get("command"))
        .and_then(serde_json::Value::as_str)
        .filter(|command| !command.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Invalid Codex PreToolUse Bash payload: tool_input.command must be a non-empty string."
            )
        })
}

pub(super) fn handle(repository_root: &Path, event: &CodexHookEvent) -> Result<String> {
    let command = bash_command_from_event(event)?;

    Ok(
        match evaluate_codex_bash_policy(repository_root, command)? {
            CodexBashPolicyDecision::Allowed => String::new(),
            CodexBashPolicyDecision::Blocked(response) => response,
        },
    )
}

fn bash_command_from_event(event: &CodexHookEvent) -> Result<&str> {
    bash_command_from_tool_input(event.tool_input.as_ref())
}
