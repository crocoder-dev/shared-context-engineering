use std::cmp::Reverse;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

use ascent::{aggregators::min, ascent};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::services::config;
use crate::services::config::policy::{
    runtime_bash_policy_presets, BashPolicyConfig, CustomBashPolicyEntry, RuntimeBashPolicyPreset,
};
use crate::services::error::CliError;

mod scripts;
mod syntax;
mod wrappers;

pub mod command {
    use crate::services::bash_policy;
    use crate::services::error::CliError;

    pub struct PolicyCommand {
        pub request: bash_policy::BashPolicyRequest,
    }

    impl PolicyCommand {
        pub fn execute(&self) -> Result<String, CliError> {
            bash_policy::run_bash_policy_request(&self.request)
        }
    }
}

pub const NAME: &str = "policy";

const ENV_ASSIGNMENT_PREFIX_CHARS: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz_";
const SHELL_BINARIES: &[&str] = &["sh", "bash"];
const SHELL_OPERATORS: &[&str] = &["|", "&&", "||", ";", "&"];

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum PolicySource {
    Custom,
    Preset,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PolicyMatch {
    pub(crate) id: String,
    pub(crate) message: String,
    pub(crate) argv_prefix: Vec<String>,
    pub(crate) satisfied_by: Vec<Vec<String>>,
    pub(crate) source: PolicySource,
    pub(crate) order: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct NormalizedSegment {
    argv: Vec<String>,
    wrappers: Vec<Vec<String>>,
    executable: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PolicyEvaluation {
    Allowed {
        normalized_argv: Option<Vec<String>>,
    },
    Blocked {
        normalized_argv: Vec<String>,
        policy: PolicyMatch,
    },
}

#[cfg(test)]
fn evaluate_bash_command_policy(
    command: &str,
    config: Option<&BashPolicyConfig>,
) -> PolicyEvaluation {
    evaluate_in_directory(command, config, None, Path::new("."))
}

pub(crate) fn evaluate_in_directory(
    command: &str,
    config: Option<&BashPolicyConfig>,
    root: Option<&Path>,
    cwd: &Path,
) -> PolicyEvaluation {
    let report = analyze(command, config, root, cwd);
    report.warn();
    report.decision
}

struct Report {
    decision: PolicyEvaluation,
    unresolved: Vec<&'static str>,
}

impl Report {
    fn warn(&self) {
        if !self.unresolved.is_empty() {
            eprintln!(
                "SCE Bash policy analysis incomplete ({})",
                self.unresolved.join(", ")
            );
        }
    }
}

fn analyze(
    command: &str,
    config: Option<&BashPolicyConfig>,
    root: Option<&Path>,
    cwd: &Path,
) -> Report {
    let policies = config.map(build_active_policies).unwrap_or_default();
    let mut rules = BashPolicyRules::default();
    let mut scanner = scripts::Scanner::new(root.filter(|_| !policies.is_empty()));
    scanner.collect(command, cwd, &mut rules);
    let unresolved = if policies.is_empty() {
        vec![]
    } else {
        scanner.unresolved
    };
    let matched = if policies.is_empty() {
        None
    } else {
        select_matching_policy(&policies, &mut rules)
    };
    let decision = if let Some((origin, policy)) = matched {
        PolicyEvaluation::Blocked {
            normalized_argv: scanner.origins[origin].clone(),
            policy,
        }
    } else if !policies.is_empty()
        && !unresolved.is_empty()
        && std::env::var("SCE_BASH_STRICT").as_deref() == Ok("1")
    {
        PolicyEvaluation::Blocked {
            normalized_argv: scanner.origins.into_iter().next().unwrap_or_default(),
            policy: PolicyMatch {
                id: "incomplete-analysis".into(),
                message: unresolved.join(", "),
                argv_prefix: vec![],
                satisfied_by: vec![],
                source: PolicySource::Custom,
                order: 0,
            },
        }
    } else {
        PolicyEvaluation::Allowed {
            normalized_argv: scanner.origins.into_iter().next(),
        }
    };
    Report {
        decision,
        unresolved,
    }
}

pub(crate) fn bash_policy_block_reason(
    repository_root: &Path,
    command: &str,
) -> anyhow::Result<Option<String>> {
    let policy_config = config::resolve_bash_policy_runtime_config(repository_root)?;
    Ok(
        match evaluate_in_directory(command, policy_config.as_ref(), None, Path::new(".")) {
            PolicyEvaluation::Allowed { .. } => None,
            PolicyEvaluation::Blocked { policy, .. } => Some(format_policy_block_message(&policy)),
        },
    )
}

pub(crate) fn format_policy_block_message(policy: &PolicyMatch) -> String {
    format!(
        "Blocked by SCE bash-tool policy '{}': {}",
        policy.id, policy.message
    )
}

#[cfg(test)]
fn parse_command_segments(command: &str) -> Option<Vec<Vec<String>>> {
    fn append(body: Vec<syntax::Statement>, out: &mut Vec<Vec<String>>) {
        for stmt in body {
            match stmt {
                syntax::Statement::Command(argv) => out.push(argv),
                syntax::Statement::Local(nested) => append(nested, out),
                syntax::Statement::Branch(yes, no) => {
                    append(yes, out);
                    append(no, out);
                }
                _ => {}
            }
        }
    }
    if command.trim().is_empty() {
        return None;
    }
    let Some(program) = syntax::program(command) else {
        return legacy_segments(command);
    };
    let mut out = Vec::new();
    append(program, &mut out);
    Some(out)
}

fn legacy_segments(command: &str) -> Option<Vec<Vec<String>>> {
    let tokens = tokenize_shell_command(command)?;
    if tokens.is_empty() {
        return None;
    }

    let mut segments = Vec::new();
    let mut current_segment = Vec::new();
    for token in tokens {
        if is_shell_operator(&token) {
            if !current_segment.is_empty() {
                segments.push(current_segment);
                current_segment = Vec::new();
            }
        } else {
            current_segment.push(token);
        }
    }
    if !current_segment.is_empty() {
        segments.push(current_segment);
    }

    Some(segments)
}

fn extract_nix_command_argv(segment: &[String]) -> Option<Vec<String>> {
    for (index, token) in segment.iter().enumerate().skip(1) {
        if token == "-c" || token == "--command" {
            let nested_argv = segment[index + 1..].to_vec();
            return (!nested_argv.is_empty()).then_some(nested_argv);
        }
    }
    None
}

fn build_active_policies(policy_config: &BashPolicyConfig) -> Vec<PolicyMatch> {
    let preset_catalog = runtime_bash_policy_presets();
    build_active_policies_from_catalog(policy_config, &preset_catalog)
}

fn build_active_policies_from_catalog(
    policy_config: &BashPolicyConfig,
    preset_catalog: &[RuntimeBashPolicyPreset],
) -> Vec<PolicyMatch> {
    let mut policies = Vec::new();

    for preset_id in &policy_config.presets {
        let Some(preset) = preset_catalog.iter().find(|preset| &preset.id == preset_id) else {
            continue;
        };
        for argv_prefix in &preset.argv_prefixes {
            if argv_prefix.is_empty() || argv_prefix.iter().any(String::is_empty) {
                continue;
            }
            policies.push(PolicyMatch {
                id: preset.id.clone(),
                message: preset.message.clone(),
                argv_prefix: argv_prefix.clone(),
                satisfied_by: Vec::new(),
                source: PolicySource::Preset,
                order: preset.order,
            });
        }
    }

    policies.extend(
        policy_config
            .custom
            .iter()
            .enumerate()
            .filter_map(|(order, policy)| custom_policy_match(policy, order)),
    );

    policies
}

fn custom_policy_match(policy: &CustomBashPolicyEntry, order: usize) -> Option<PolicyMatch> {
    if policy.id.is_empty()
        || policy.message.is_empty()
        || policy.argv_prefix.is_empty()
        || policy.argv_prefix.iter().any(String::is_empty)
    {
        return None;
    }
    Some(PolicyMatch {
        id: policy.id.clone(),
        message: policy.message.clone(),
        argv_prefix: policy.argv_prefix.clone(),
        satisfied_by: policy.satisfied_by.clone(),
        source: PolicySource::Custom,
        order,
    })
}

type PolicyPriority = (usize, Reverse<usize>, PolicySource, usize, usize);

ascent! {
    struct BashPolicyRules;

    relation command(usize, Vec<String>);
    relation wrapper(usize, Vec<String>);
    relation invokes(usize, usize);
    relation entry(usize, usize);
    relation active_policy(usize, Vec<String>, PolicySource, usize);
    relation satisfying_prefix(usize, Vec<String>);

    relation satisfied(usize, usize);
    satisfied(id, index) <-- satisfying_prefix(index, prefix), wrapper(id, argv),
        if argv.starts_with(prefix);
    satisfied(child, index) <-- invokes(parent, child), satisfied(parent, index);

    relation denied(usize, PolicyPriority);
    denied(id, (*id, Reverse(prefix.len()), *source, *order, *index)) <--
        active_policy(index, prefix, source, order), command(id, argv),
        if argv.starts_with(prefix), !satisfied(id, index);
    denied(parent, priority) <-- invokes(parent, child), denied(child, priority);

    relation selected((PolicyPriority, usize));
    relation ranked((PolicyPriority, usize));
    ranked((*priority, *origin)) <-- entry(id, origin), denied(id, priority);
    selected(best) <-- agg best = min(rank) in ranked(rank);
}

fn select_matching_policy(
    active_policies: &[PolicyMatch],
    rules: &mut BashPolicyRules,
) -> Option<(usize, PolicyMatch)> {
    for (index, policy) in active_policies.iter().enumerate() {
        rules.active_policy.push((
            index,
            policy.argv_prefix.clone(),
            policy.source,
            policy.order,
        ));
        rules.satisfying_prefix.extend(
            policy
                .satisfied_by
                .iter()
                .cloned()
                .map(|prefix| (index, prefix)),
        );
    }
    rules.run();

    let (((_, _, _, _, index), origin),) = rules.selected.first()?;
    Some((*origin, active_policies[*index].clone()))
}

fn is_env_assignment(token: &str) -> bool {
    let Some((name, _value)) = token.split_once('=') else {
        return false;
    };
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    ENV_ASSIGNMENT_PREFIX_CHARS.contains(first)
        && chars.all(|character| character == '_' || character.is_ascii_alphanumeric())
}

fn tokenize_shell_command(command: &str) -> Option<Vec<String>> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaping = false;
    let mut chars = command.chars().peekable();

    while let Some(character) = chars.next() {
        if escaping {
            current.push(character);
            escaping = false;
            continue;
        }
        if character == '\\' && quote != Some('\'') {
            escaping = true;
            continue;
        }
        if let Some(active_quote) = quote {
            if character == active_quote {
                quote = None;
            } else {
                current.push(character);
            }
            continue;
        }
        if character == '"' || character == '\'' {
            quote = Some(character);
            continue;
        }
        if character.is_whitespace() {
            push_current_token(&mut tokens, &mut current);
            continue;
        }
        if matches!(character, '&' | '|' | ';') {
            push_current_token(&mut tokens, &mut current);
            if matches!(character, '&' | '|') && chars.peek() == Some(&character) {
                chars.next();
                tokens.push(format!("{character}{character}"));
            } else {
                tokens.push(character.to_string());
            }
            continue;
        }
        current.push(character);
    }

    if escaping || quote.is_some() {
        return None;
    }
    push_current_token(&mut tokens, &mut current);
    Some(tokens)
}

fn push_current_token(tokens: &mut Vec<String>, current: &mut String) {
    if !current.is_empty() {
        tokens.push(std::mem::take(current));
    }
}

fn is_shell_operator(token: &str) -> bool {
    SHELL_OPERATORS.contains(&token)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyInputMode {
    ClaudePreToolUse,
    Normalized,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyOutputMode {
    ClaudeHook,
    Json,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BashPolicyRequest {
    pub input: PolicyInputMode,
    pub output: PolicyOutputMode,
}

#[derive(Debug, Deserialize)]
struct NormalizedBashPolicyRequest {
    cwd: Option<PathBuf>,
    command: String,
}

#[derive(Debug, Deserialize)]
struct ClaudePreToolUseEvent {
    #[serde(default)]
    tool_name: Option<String>,
    cwd: Option<PathBuf>,
    tool_input: ClaudeBashToolInput,
}

#[derive(Debug, Deserialize)]
struct ClaudeBashToolInput {
    command: String,
}

#[derive(Serialize)]
struct JsonPolicyResult<'a> {
    status: &'static str,
    decision: &'static str,
    command: &'a str,
    normalized_argv: Option<&'a [String]>,
    reason: Option<&'a str>,
    policy_id: Option<&'a str>,
    #[serde(skip_serializing_if = "<[&str]>::is_empty")]
    unresolved: &'a [&'static str],
}

pub fn run_bash_policy_request(request: &BashPolicyRequest) -> Result<String, CliError> {
    let stdin_payload = read_stdin_payload()?;
    run_bash_policy_request_from_payload(request, &stdin_payload)
}

fn run_bash_policy_request_from_payload(
    request: &BashPolicyRequest,
    stdin_payload: &str,
) -> Result<String, CliError> {
    let (command, directory) = parse_request(request.input, stdin_payload)?;
    let process = std::env::current_dir().map_err(CliError::runtime)?;
    let cwd = directory.map_or_else(|| process.clone(), |path| process.join(path));
    let root = resolve_git_root(&cwd);
    let policy_config = config::resolve_bash_policy_runtime_config(root.as_deref().unwrap_or(&cwd))
        .map_err(|error| {
            CliError::runtime(anyhow::Error::msg(format!(
                "Failed to resolve bash policy configuration for '{}': {error}",
                cwd.display()
            )))
        })?;
    let report = analyze(&command, policy_config.as_ref(), root.as_deref(), &cwd);
    report.warn();
    render_policy_result(
        request.output,
        &command,
        &report.decision,
        &report.unresolved,
    )
}

fn read_stdin_payload() -> Result<String, CliError> {
    let mut payload = String::new();
    io::stdin().read_to_string(&mut payload).map_err(|error| {
        CliError::validation(format!(
            "Failed to read bash policy request from STDIN: {error}. Try: pipe a JSON payload to 'sce policy bash'."
        ))
    })?;
    if payload.trim().is_empty() {
        return Err(CliError::validation(
            "Missing bash policy request on STDIN. Try: pipe Claude PreToolUse JSON or normalized {\"command\":...} JSON to 'sce policy bash'.",
        ));
    }
    Ok(payload)
}

#[cfg(test)]
fn parse_command_from_stdin(input: PolicyInputMode, payload: &str) -> Result<String, CliError> {
    parse_request(input, payload).map(|r| r.0)
}

fn parse_request(
    input: PolicyInputMode,
    stdin_payload: &str,
) -> Result<(String, Option<PathBuf>), CliError> {
    match input {
        PolicyInputMode::ClaudePreToolUse => parse_claude_pre_tool_use_command(stdin_payload),
        PolicyInputMode::Normalized => parse_normalized_command(stdin_payload),
    }
}

fn parse_claude_pre_tool_use_command(
    stdin_payload: &str,
) -> Result<(String, Option<PathBuf>), CliError> {
    let event: ClaudePreToolUseEvent = parse_json_payload(stdin_payload, "Claude PreToolUse")?;
    if let Some(tool_name) = event.tool_name.as_deref() {
        if tool_name != "Bash" {
            return Err(CliError::validation(format!(
                "Invalid Claude PreToolUse payload: expected tool_name 'Bash' but received '{tool_name}'."
            )));
        }
    }
    validate_non_empty_command(event.tool_input.command, "Claude PreToolUse")
        .map(|c| (c, event.cwd))
}

fn parse_normalized_command(stdin_payload: &str) -> Result<(String, Option<PathBuf>), CliError> {
    let request: NormalizedBashPolicyRequest =
        parse_json_payload(stdin_payload, "normalized bash policy")?;
    validate_non_empty_command(request.command, "normalized bash policy").map(|c| (c, request.cwd))
}

fn parse_json_payload<T>(stdin_payload: &str, label: &str) -> Result<T, CliError>
where
    T: for<'de> Deserialize<'de>,
{
    serde_json::from_str(stdin_payload).map_err(|error| {
        CliError::validation(format!(
            "Invalid {label} JSON from STDIN: {error}. Try: pipe a valid JSON object to 'sce policy bash'."
        ))
    })
}

fn validate_non_empty_command(command: String, label: &str) -> Result<String, CliError> {
    if command.trim().is_empty() {
        return Err(CliError::validation(format!(
            "Invalid {label} payload: command must be a non-empty string."
        )));
    }
    Ok(command)
}

fn resolve_git_root(cwd: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8(output.stdout).ok()?;
    let root = root.trim();
    (!root.is_empty()).then(|| PathBuf::from(root))
}

fn render_policy_result(
    output: PolicyOutputMode,
    command: &str,
    evaluation: &PolicyEvaluation,
    unresolved: &[&'static str],
) -> Result<String, CliError> {
    match output {
        PolicyOutputMode::ClaudeHook => render_claude_hook_result(evaluation),
        PolicyOutputMode::Json => render_json_result(command, evaluation, unresolved),
    }
}

fn render_claude_hook_result(evaluation: &PolicyEvaluation) -> Result<String, CliError> {
    match evaluation {
        PolicyEvaluation::Allowed { .. } => Ok(String::new()),
        PolicyEvaluation::Blocked { policy, .. } => serialize_json(&json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": format_policy_block_message(policy)
            }
        })),
    }
}

fn render_json_result(
    command: &str,
    evaluation: &PolicyEvaluation,
    unresolved: &[&'static str],
) -> Result<String, CliError> {
    match evaluation {
        PolicyEvaluation::Allowed { normalized_argv } => serialize_json(&JsonPolicyResult {
            unresolved,
            status: "ok",
            decision: "allow",
            command,
            normalized_argv: normalized_argv.as_deref(),
            reason: None,
            policy_id: None,
        }),
        PolicyEvaluation::Blocked {
            normalized_argv,
            policy,
        } => {
            let reason = format_policy_block_message(policy);
            serialize_json(&JsonPolicyResult {
                unresolved,
                status: "ok",
                decision: "deny",
                command,
                normalized_argv: Some(normalized_argv.as_slice()),
                reason: Some(&reason),
                policy_id: Some(&policy.id),
            })
        }
    }
}

fn serialize_json<T: ?Sized + Serialize>(value: &T) -> Result<String, CliError> {
    serde_json::to_string(value).map_err(|error| {
        CliError::runtime(anyhow::Error::msg(format!(
            "Failed to serialize bash policy result JSON: {error}"
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde_json::Value;

    fn config(presets: &[&str], custom: Vec<CustomBashPolicyEntry>) -> BashPolicyConfig {
        BashPolicyConfig {
            presets: presets.iter().map(|preset| (*preset).to_string()).collect(),
            custom,
        }
    }

    fn custom(id: &str, argv_prefix: &[&str], message: &str) -> CustomBashPolicyEntry {
        CustomBashPolicyEntry {
            id: id.to_string(),
            argv_prefix: argv_prefix
                .iter()
                .map(|token| (*token).to_string())
                .collect(),
            satisfied_by: Vec::new(),
            message: message.to_string(),
        }
    }

    fn custom_satisfied_by(
        id: &str,
        argv_prefix: &[&str],
        satisfied_by: &[&[&str]],
        message: &str,
    ) -> CustomBashPolicyEntry {
        CustomBashPolicyEntry {
            satisfied_by: satisfied_by
                .iter()
                .map(|prefix| prefix.iter().map(|token| (*token).to_string()).collect())
                .collect(),
            ..custom(id, argv_prefix, message)
        }
    }

    fn blocked_policy_id(command: &str, config: &BashPolicyConfig) -> Option<String> {
        match evaluate_bash_command_policy(command, Some(config)) {
            PolicyEvaluation::Blocked { policy, .. } => Some(policy.id),
            PolicyEvaluation::Allowed { .. } => None,
        }
    }

    #[test]
    fn checks_all_conditional_definitions_and_honors_redefinition() {
        let config = config(&["forbid-git-all"], vec![]);
        for command in [
            "if cond; then f(){ git push; }; else f(){ echo ok; }; fi; f",
            "if cond; then f(){ echo ok; }; else f(){ git push; }; fi; f",
            "f(){ git push; }; if cond; then f(){ echo ok; }; fi; f",
        ] {
            assert_eq!(
                blocked_policy_id(command, &config).as_deref(),
                Some("forbid-git-all"),
                "{command}"
            );
        }
        for command in [
            "f(){ git push; }; f(){ echo ok; }; f",
            "f(){ git push; }; command f",
            "f(){ git push; }; env f",
            "command -v git",
            "command -V git",
            "bash -o noexec -c 'git push'",
        ] {
            assert_eq!(blocked_policy_id(command, &config), None, "{command}");
        }
        assert!(blocked_policy_id("command -p git status", &config).is_some());
    }

    #[test]
    fn wrapper_directories_are_local_and_noexec_suppresses_script_calls() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("run.sh"), "echo ok").unwrap();
        std::fs::write(root.join("sub/run.sh"), "git push").unwrap();
        let config = config(&["forbid-git-all"], vec![]);
        let check = |command| analyze(command, Some(&config), Some(root), root);
        for command in [
            "env -C sub bash run.sh",
            "env --chdir=sub sh run.sh",
            "env -Csub ./run.sh",
            "sudo -D sub bash run.sh",
            "bash -o noexec +n sub/run.sh",
        ] {
            assert!(
                matches!(check(command).decision,PolicyEvaluation::Blocked{policy,..} if policy.id=="forbid-git-all"),
                "{command}"
            );
        }
        for command in [
            "env -C sub echo ok; sh run.sh",
            "bash -o noexec sub/run.sh",
            "bash -n sub/run.sh",
        ] {
            let report = check(command);
            assert!(
                matches!(report.decision, PolicyEvaluation::Allowed { .. }),
                "{command}"
            );
            assert!(report.unresolved.is_empty());
        }
        assert!(check("env -C missing bash run.sh")
            .unresolved
            .contains(&"unresolved wrapper directory"));
        assert!(check("env --unknown sh run.sh")
            .unresolved
            .contains(&"unsupported wrapper option"));
    }

    #[test]
    fn resolves_calls_and_directory_changes_in_their_shell_scope() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("run.sh"), "git push").unwrap();
        std::fs::write(root.join("sub/run.sh"), "echo ok").unwrap();
        std::fs::write(root.join("sub/other.sh"), "git push").unwrap();
        std::fs::write(root.join("defs"), "publish(){ git push; }").unwrap();
        let config = config(&["forbid-git-all"], vec![]);
        for command in [
            "(cd sub); bash run.sh",
            "echo $(cd sub); bash run.sh",
            "cd sub | cat; bash run.sh",
            "false && cd sub; bash run.sh",
            "f(){ cd sub; }; bash run.sh",
            "cd -- sub && sh other.sh",
            "if true; then cd sub; else bash run.sh; fi",
            "if condition; then cd sub; fi; bash other.sh",
            "source ./defs; publish",
            "env -i bash run.sh",
            "env -u FOO -- sh run.sh",
            "sudo -u nobody -- bash run.sh",
            "bash -c -- 'git push'",
            "bash -c '(cd sub); sh run.sh'",
        ] {
            let report = analyze(command, Some(&config), Some(root), root);
            assert!(
                matches!(report.decision, PolicyEvaluation::Blocked {ref policy,..} if policy.id=="forbid-git-all"),
                "{command}"
            );
        }
        for command in [
            "f(){ git push; }; echo ok",
            "source ./defs; echo ok",
            "f(){ cd sub; }; f; sh run.sh",
            "bash -n run.sh",
            "bash -n -c 'git push'",
            "bash -c 'publish(){ git push; }'; publish",
        ] {
            assert!(
                matches!(
                    evaluate_in_directory(command, Some(&config), Some(root), root),
                    PolicyEvaluation::Allowed { .. }
                ),
                "{command}"
            );
        }
    }

    #[test]
    fn partial_analysis_retains_definite_denials() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let config = config(&["forbid-git-all"], vec![]);
        let report = analyze("sh missing; git status", Some(&config), Some(root), root);
        assert!(report.unresolved.contains(&"unresolved script"));
        assert!(
            matches!(report.decision,PolicyEvaluation::Blocked{policy,..} if policy.id=="forbid-git-all")
        );
    }

    #[test]
    fn reads_claude_working_directory() {
        let (_, cwd) = parse_request(
            PolicyInputMode::ClaudePreToolUse,
            r#"{"cwd":"sub","tool_name":"Bash","tool_input":{"command":"bash run.sh"}}"#,
        )
        .unwrap();
        assert_eq!(cwd.as_deref(), Some(Path::new("sub")));
    }

    #[test]
    fn propagates_denials_through_script_calls_and_cycles() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        std::fs::create_dir(root.join("scripts")).unwrap();
        std::fs::write(root.join("scripts/top.sh"), "source ./common\n").unwrap();
        std::fs::write(root.join("common"), "sh scripts/top.sh\n. ./publish\n").unwrap();
        std::fs::write(root.join("publish"), "git push private-argument").unwrap();
        let config = config(&["forbid-git-all"], vec![]);
        for command in [
            "sh scripts/top.sh",
            "bash -ex scripts/top.sh",
            "bash -- scripts/top.sh -c echo",
            "./scripts/top.sh",
            "bash -c 'sh scripts/top.sh'",
        ] {
            let result = evaluate_in_directory(command, Some(&config), Some(root), root);
            assert!(
                matches!(result, PolicyEvaluation::Blocked { normalized_argv, policy }
                if policy.id == "forbid-git-all" && !normalized_argv.contains(&"private-argument".to_owned())),
                "{command}"
            );
        }
    }

    #[test]
    fn follows_static_cd_and_preserves_earliest_denial() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let sub = root.join("sub dir");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("run.sh"), "cargo test").unwrap();
        let config = config(
            &["forbid-git-all"],
            vec![custom_satisfied_by(
                "cargo",
                &["cargo"],
                &[&["nix", "develop"]],
                "use nix",
            )],
        );
        let run = |cmd, cwd: &Path| evaluate_in_directory(cmd, Some(&config), Some(root), cwd);
        assert!(
            matches!(run("cd 'sub dir' && bash run.sh; git push", root), PolicyEvaluation::Blocked{policy,..} if policy.id=="cargo")
        );
        assert!(matches!(
            run("nix develop -c sh run.sh", &sub),
            PolicyEvaluation::Allowed { .. }
        ));
        assert!(
            matches!(run("nix develop -c sh run.sh; sh run.sh", &sub), PolicyEvaluation::Blocked{policy,..} if policy.id=="cargo")
        );
    }

    #[test]
    fn skips_unresolved_and_out_of_repo_files_without_skipping_later_commands() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("repo");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(temp.path().join("external.sh"), "git push").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../external.sh", root.join("link.sh")).unwrap();
        let config = config(&["forbid-git-all"], vec![]);
        let run = |cmd| evaluate_in_directory(cmd, Some(&config), Some(&root), &root);
        for cmd in [
            "bash ../external.sh",
            "./link.sh",
            "sh missing",
            "bash $FILE",
            "sh -s ../external.sh",
        ] {
            assert!(matches!(run(cmd), PolicyEvaluation::Allowed { .. }));
        }
        assert!(matches!(
            run("bash missing; git status"),
            PolicyEvaluation::Blocked { .. }
        ));
    }

    #[test]
    fn distinguishes_literal_text_from_nested_commands() {
        let config = config(&["forbid-git-all"], Vec::new());
        for command in [
            "echo '$(git push)'",
            "echo 'ok' # git push",
            "cat <<'EOF'\ngit push\nEOF",
        ] {
            assert_eq!(blocked_policy_id(command, &config), None, "{command}");
        }
        for command in [
            r#"echo "$(git push)""#,
            "cat <(git status)",
            "echo ok\nif true; then git push; fi",
            "cat <<EOF\n$(git status)\nEOF",
            "bash -c 'echo ok; (git push)'",
        ] {
            assert_eq!(
                blocked_policy_id(command, &config).as_deref(),
                Some("forbid-git-all"),
                "{command}"
            );
        }
    }

    #[test]
    fn extracts_quoted_words_and_excludes_redirect_targets() {
        assert_eq!(
            parse_command_segments(r#"FOO=x g"it" >log 'push' "" "#).unwrap(),
            vec![vec!["git", "push", ""]]
        );
    }

    #[test]
    fn script_input_checks_called_function_bodies() {
        let script = "#!/bin/bash\npublish() { git push; }\npublish";
        let payload = json!({"command": script}).to_string();
        let source = parse_command_from_stdin(PolicyInputMode::Normalized, &payload).unwrap();
        let config = config(&["forbid-git-all"], Vec::new());
        assert!(matches!(
            evaluate_bash_command_policy(&source, Some(&config)),
            PolicyEvaluation::Blocked { normalized_argv, .. } if normalized_argv == ["publish"]
        ));
        assert_eq!(syntax::program("echo 'unclosed"), None);
    }

    #[test]
    fn bash_policy_blocks_and_allows_preset_commands() {
        let config = config(&["forbid-git-all"], Vec::new());

        assert_eq!(
            blocked_policy_id("git status", &config).as_deref(),
            Some("forbid-git-all")
        );
        assert_eq!(blocked_policy_id("echo git", &config), None);
        assert_eq!(blocked_policy_id("npm install", &config), None);
    }

    #[test]
    fn bash_policy_normalizes_wrappers_env_assignments_and_basename() {
        let config = config(&["forbid-git-all"], Vec::new());

        let evaluation =
            evaluate_bash_command_policy("env FOO=bar sudo /usr/bin/git commit", Some(&config));

        assert!(matches!(
            evaluation,
            PolicyEvaluation::Blocked { normalized_argv, .. }
                if normalized_argv == ["git", "commit"]
        ));
    }

    #[test]
    fn bash_policy_splits_shell_operator_segments() {
        assert_eq!(
            parse_command_segments("cat abc | git diff && npm run build; ls &"),
            Some(vec![
                vec!["cat".into(), "abc".into()],
                vec!["git".into(), "diff".into()],
                vec!["npm".into(), "run".into(), "build".into()],
                vec!["ls".into()],
            ])
        );
        assert_eq!(parse_command_segments("echo 'unclosed"), None);
    }

    #[test]
    fn bash_policy_blocks_shell_operator_segments() {
        let config = config(&["forbid-git-commit"], Vec::new());

        assert_eq!(
            blocked_policy_id("ls; git push", &config).as_deref(),
            Some("forbid-git-commit")
        );
        assert_eq!(blocked_policy_id("cat file | ls", &config), None);
    }

    #[test]
    fn bash_policy_recurses_into_shell_and_nix_payloads() {
        let config = config(
            &[],
            vec![custom(
                "use-nix-flake-check-over-cargo-fmt-check",
                &["cargo", "fmt", "--check"],
                "Use nix flake check.",
            )],
        );

        let evaluation = evaluate_bash_command_policy(
            "nix develop -c sh -c 'cd cli && cargo fmt --check'",
            Some(&config),
        );

        assert!(matches!(
            evaluation,
            PolicyEvaluation::Blocked { normalized_argv, policy }
                if normalized_argv == ["cargo", "fmt", "--check"]
                    && policy.id == "use-nix-flake-check-over-cargo-fmt-check"
        ));
    }

    #[test]
    fn bash_policy_skips_policies_satisfied_by_the_wrapping_command() {
        let config = config(
            &[],
            vec![custom_satisfied_by(
                "use-nix-for-ripgrep",
                &["rg"],
                &[&["nix", "shell", "nixpkgs#ripgrep"]],
                "Run rg through nix.",
            )],
        );

        assert_eq!(
            blocked_policy_id("rg pattern src", &config).as_deref(),
            Some("use-nix-for-ripgrep"),
            "a bare invocation still blocks"
        );
        assert_eq!(
            blocked_policy_id("nix shell nixpkgs#ripgrep -c rg pattern src", &config),
            None,
            "the satisfying wrapper exempts the policy"
        );
        assert_eq!(
            blocked_policy_id(
                "nix shell nixpkgs#ripgrep -c sh -c 'rg pattern src'",
                &config
            ),
            None,
            "the exemption survives a nested shell payload"
        );
        assert_eq!(
            blocked_policy_id("nix shell nixpkgs#fd -c rg pattern src", &config).as_deref(),
            Some("use-nix-for-ripgrep"),
            "a different nix package does not satisfy the policy"
        );
        assert_eq!(
            blocked_policy_id("sh -c 'rg pattern src'", &config).as_deref(),
            Some("use-nix-for-ripgrep"),
            "a plain shell wrapper does not satisfy the policy"
        );
    }

    #[test]
    fn bash_policy_keeps_blocking_policies_without_satisfied_by_under_wrappers() {
        let config = config(
            &[],
            vec![custom(
                "use-nix-flake-check-over-cargo-test",
                &["cargo", "test"],
                "Use nix flake check.",
            )],
        );

        assert_eq!(
            blocked_policy_id("nix shell nixpkgs#cargo -c cargo test", &config).as_deref(),
            Some("use-nix-flake-check-over-cargo-test"),
            "wrapping does not launder a policy that declares no satisfying wrapper"
        );
    }

    #[test]
    fn bash_policy_uses_longest_prefix_then_custom_then_order_priority() {
        let config = config(
            &["forbid-git-all", "forbid-git-commit"],
            vec![custom("custom-git", &["git"], "Custom git block")],
        );

        assert_eq!(
            blocked_policy_id("git commit -m test", &config).as_deref(),
            Some("forbid-git-commit")
        );
        assert_eq!(
            blocked_policy_id("git status", &config).as_deref(),
            Some("custom-git")
        );
    }

    #[test]
    fn bash_policy_exemption_only_suppresses_the_satisfied_policy() {
        let config = config(
            &["forbid-git-all"],
            vec![custom_satisfied_by(
                "custom-git-push",
                &["git", "push"],
                &[&["nix", "shell", "nixpkgs#git"]],
                "Run git push through nix.",
            )],
        );

        assert_eq!(
            blocked_policy_id("nix shell nixpkgs#git -c git push", &config).as_deref(),
            Some("forbid-git-all")
        );
    }

    #[test]
    fn bash_policy_prioritizes_earlier_segment_over_more_specific_later_match() {
        let config = config(&["forbid-git-all", "forbid-git-commit"], Vec::new());

        let evaluation = evaluate_bash_command_policy("git status; git push", Some(&config));
        assert!(matches!(
            evaluation,
            PolicyEvaluation::Blocked { normalized_argv, policy }
                if normalized_argv == ["git", "status"] && policy.id == "forbid-git-all"
        ));
    }

    #[test]
    fn bash_policy_resolves_equal_prefixes_by_config_or_catalog_order() {
        let config = config(
            &["use-bun-over-npm", "use-pnpm-over-npm"],
            vec![
                custom("first", &["git"], "First message"),
                custom("second", &["git"], "Second message"),
            ],
        );
        assert_eq!(
            blocked_policy_id("git status", &config).as_deref(),
            Some("first")
        );
        assert_eq!(
            blocked_policy_id("npm install", &config).as_deref(),
            Some("use-pnpm-over-npm")
        );
    }

    #[test]
    fn bash_policy_fail_opens_without_config_or_matching_catalog_entries() {
        let unknown_only = config(&["missing-preset"], Vec::new());

        assert!(matches!(
            evaluate_bash_command_policy("git status", None),
            PolicyEvaluation::Allowed { .. }
        ));
        assert_eq!(blocked_policy_id("git status", &unknown_only), None);
        assert!(matches!(
            evaluate_bash_command_policy("echo 'unterminated", Some(&unknown_only)),
            PolicyEvaluation::Allowed { .. }
        ));
    }

    #[test]
    fn bash_policy_formats_canonical_block_message() {
        let policy = custom_policy_match(&custom("test-policy", &["test"], "Test message"), 0)
            .expect("valid custom policy");

        assert_eq!(
            format_policy_block_message(&policy),
            "Blocked by SCE bash-tool policy 'test-policy': Test message"
        );
    }

    #[test]
    fn policy_adapter_parses_claude_pre_tool_use_bash_command() {
        let command = parse_command_from_stdin(
            PolicyInputMode::ClaudePreToolUse,
            r#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"git status"}}"#,
        )
        .expect("payload should parse");

        assert_eq!(command, "git status");
    }

    #[test]
    fn policy_adapter_rejects_claude_pre_tool_use_non_bash_tool() {
        let error = parse_command_from_stdin(
            PolicyInputMode::ClaudePreToolUse,
            r#"{"tool_name":"Read","tool_input":{"command":"git status"}}"#,
        )
        .expect_err("payload should fail");

        assert!(error.to_string().contains("expected tool_name 'Bash'"));
    }

    #[test]
    fn policy_adapter_parses_normalized_policy_request() {
        let command = parse_command_from_stdin(
            PolicyInputMode::Normalized,
            r#"{"command":"nix develop -c git commit"}"#,
        )
        .expect("payload should parse");

        assert_eq!(command, "nix develop -c git commit");
    }

    #[test]
    fn policy_adapter_renders_claude_deny_json_for_blocked_policy() {
        let config = config(&["forbid-git-commit"], Vec::new());
        let evaluation = evaluate_bash_command_policy("git commit -m test", Some(&config));
        let rendered =
            render_policy_result(PolicyOutputMode::ClaudeHook, "git commit", &evaluation, &[])
                .expect("result should render");
        let value: Value = serde_json::from_str(&rendered).expect("result should be JSON");

        assert_eq!(
            value["hookSpecificOutput"]["hookEventName"],
            Value::String("PreToolUse".to_string())
        );
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"],
            Value::String("deny".to_string())
        );
        assert!(value["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .expect("reason should be a string")
            .starts_with("Blocked by SCE bash-tool policy 'forbid-git-commit':"));
    }

    #[test]
    fn policy_adapter_renders_empty_claude_output_for_allowed_policy() {
        let evaluation = evaluate_bash_command_policy("git status", None);
        let rendered =
            render_policy_result(PolicyOutputMode::ClaudeHook, "git status", &evaluation, &[])
                .expect("result should render");

        assert_eq!(rendered, "");
    }

    #[test]
    fn policy_adapter_renders_normalized_json_result_for_blocked_policy() {
        let config = config(&["forbid-git-commit"], Vec::new());
        let evaluation = evaluate_bash_command_policy("git commit -m test", Some(&config));
        let rendered = render_policy_result(
            PolicyOutputMode::Json,
            "git commit -m test",
            &evaluation,
            &[],
        )
        .expect("result should render");
        let value: Value = serde_json::from_str(&rendered).expect("result should be JSON");

        assert_eq!(value["status"], Value::String("ok".to_string()));
        assert_eq!(value["decision"], Value::String("deny".to_string()));
        assert_eq!(
            value["policy_id"],
            Value::String("forbid-git-commit".to_string())
        );
    }

    #[test]
    fn bash_policy_ignores_custom_policy_with_empty_id() {
        let config = config(
            &[],
            vec![CustomBashPolicyEntry {
                id: String::new(),
                argv_prefix: vec!["rm".to_string()],
                satisfied_by: Vec::new(),
                message: "Empty id".to_string(),
            }],
        );

        assert!(matches!(
            evaluate_bash_command_policy("rm -rf /tmp", Some(&config)),
            PolicyEvaluation::Allowed { .. }
        ));
    }

    #[test]
    fn bash_policy_ignores_custom_policy_with_empty_message() {
        let config = config(
            &[],
            vec![CustomBashPolicyEntry {
                id: "missing-message".to_string(),
                argv_prefix: vec!["rm".to_string()],
                satisfied_by: Vec::new(),
                message: String::new(),
            }],
        );

        assert!(matches!(
            evaluate_bash_command_policy("rm -rf /tmp", Some(&config)),
            PolicyEvaluation::Allowed { .. }
        ));
    }

    #[test]
    fn bash_policy_ignores_custom_policy_with_empty_argv_prefix() {
        let config = config(
            &[],
            vec![CustomBashPolicyEntry {
                id: "empty-prefix".to_string(),
                argv_prefix: vec![],
                satisfied_by: Vec::new(),
                message: "Empty prefix".to_string(),
            }],
        );

        assert!(matches!(
            evaluate_bash_command_policy("rm -rf /tmp", Some(&config)),
            PolicyEvaluation::Allowed { .. }
        ));
    }

    #[test]
    fn bash_policy_ignores_custom_policy_with_empty_string_in_argv_prefix() {
        let config = config(
            &[],
            vec![CustomBashPolicyEntry {
                id: "empty-string-prefix".to_string(),
                argv_prefix: vec!["rm".to_string(), String::new()],
                satisfied_by: Vec::new(),
                message: "Empty string in prefix".to_string(),
            }],
        );

        assert!(matches!(
            evaluate_bash_command_policy("rm -rf /tmp", Some(&config)),
            PolicyEvaluation::Allowed { .. }
        ));
    }

    #[test]
    fn bash_policy_custom_policy_blocks_matching_command() {
        let config = config(
            &[],
            vec![custom(
                "custom-block-rm",
                &["rm"],
                "rm is blocked by custom policy",
            )],
        );

        let evaluation = evaluate_bash_command_policy("rm -rf /tmp", Some(&config));
        assert!(matches!(
            evaluation,
            PolicyEvaluation::Blocked { policy, .. } if policy.id == "custom-block-rm"
        ));
    }

    #[test]
    fn parse_command_segments_returns_none_for_empty_string() {
        assert_eq!(parse_command_segments(""), None);
    }

    #[test]
    fn parse_command_segments_handles_single_token() {
        assert_eq!(
            parse_command_segments("ls"),
            Some(vec![vec!["ls".to_string()]])
        );
    }

    #[test]
    fn parse_command_segments_handles_only_operators() {
        assert_eq!(parse_command_segments("| | |"), Some(vec![]));
    }

    #[test]
    fn parse_command_segments_handles_trailing_operator() {
        assert_eq!(
            parse_command_segments("ls |"),
            Some(vec![vec!["ls".to_string()]])
        );
    }

    #[test]
    fn parse_command_segments_handles_consecutive_operators() {
        let result = parse_command_segments("cat abc || || git diff");
        assert_eq!(
            result,
            Some(vec![
                vec!["cat".to_string(), "abc".to_string()],
                vec!["git".to_string(), "diff".to_string()],
            ])
        );
    }

    #[test]
    fn parse_command_segments_preserves_single_quoted_arguments() {
        assert_eq!(
            parse_command_segments("echo 'hello world' | wc -l"),
            Some(vec![
                vec!["echo".to_string(), "hello world".to_string()],
                vec!["wc".to_string(), "-l".to_string()],
            ])
        );
    }

    #[test]
    fn parse_command_segments_preserves_double_quoted_arguments() {
        assert_eq!(
            parse_command_segments("echo \"hello world\" | wc -l"),
            Some(vec![
                vec!["echo".to_string(), "hello world".to_string()],
                vec!["wc".to_string(), "-l".to_string()],
            ])
        );
    }

    #[test]
    fn parse_command_segments_returns_none_for_unclosed_quotes() {
        assert_eq!(parse_command_segments("echo 'unclosed"), None);
    }

    #[test]
    fn parse_command_segments_does_not_split_operators_inside_quotes() {
        assert_eq!(
            parse_command_segments("nix develop -c sh -c 'cd cli && cargo fmt --check'"),
            Some(vec![vec![
                "nix".to_string(),
                "develop".to_string(),
                "-c".to_string(),
                "sh".to_string(),
                "-c".to_string(),
                "cd cli && cargo fmt --check".to_string(),
            ]])
        );
    }

    #[test]
    fn bash_policy_blocks_or_or_operator_segment() {
        let config = config(&["forbid-git-all"], Vec::new());

        assert_eq!(
            blocked_policy_id("git status || echo fail", &config).as_deref(),
            Some("forbid-git-all")
        );
    }

    #[test]
    fn bash_policy_blocks_background_operator_segment() {
        let config = config(&["forbid-git-commit"], Vec::new());

        assert_eq!(
            blocked_policy_id("npm start & git push", &config).as_deref(),
            Some("forbid-git-commit")
        );
    }

    #[test]
    fn bash_policy_blocks_sh_c_payload_with_forbid_git_commit() {
        let config = config(&["forbid-git-commit"], Vec::new());

        let evaluation = evaluate_bash_command_policy("sh -c 'git commit -m test'", Some(&config));
        assert!(matches!(
            evaluation,
            PolicyEvaluation::Blocked { normalized_argv, policy }
                if normalized_argv == ["git", "commit", "-m", "test"] && policy.id == "forbid-git-commit"
        ));
    }

    #[test]
    fn bash_policy_reports_first_matching_segment_argv() {
        let config = config(&["forbid-git-all"], Vec::new());

        let evaluation = evaluate_bash_command_policy("git diff | cat file", Some(&config));
        assert!(matches!(
            evaluation,
            PolicyEvaluation::Blocked { normalized_argv, .. }
                if normalized_argv == ["git", "diff"]
        ));
    }

    #[test]
    fn bash_policy_allows_pipe_with_no_matching_segments() {
        let config = config(&["forbid-git-all"], Vec::new());

        assert!(matches!(
            evaluate_bash_command_policy("cat file | ls", Some(&config)),
            PolicyEvaluation::Allowed { .. }
        ));
    }

    #[test]
    fn bash_policy_blocks_double_and_segment() {
        let config = config(&["forbid-git-all"], Vec::new());

        assert_eq!(
            blocked_policy_id("git status && npm install", &config).as_deref(),
            Some("forbid-git-all")
        );
    }
}
