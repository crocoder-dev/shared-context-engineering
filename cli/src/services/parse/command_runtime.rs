use crate::{cli_schema, services};
use clap::{ArgAction, CommandFactory};
use services::command_registry::RuntimeCommand;
use services::error::{CliError, FailureClass};
use services::observability::traits::Logger as LoggerTrait;

const RETIRED_AUTH_TELEMETRY_HEADERS: &str = "telemetry-headers";
const RETIRED_AUTH_TELEMETRY_HEADERS_MESSAGE: &str = "Command 'sce auth telemetry-headers' has been removed; SCE no longer provides native harness telemetry credentials. Try: remove the 'otelHeadersHelper' setting that invokes it from your Claude settings.";

pub fn parse_runtime_command<I>(
    args: I,
    logger: Option<&dyn LoggerTrait>,
) -> Result<RuntimeCommand, CliError>
where
    I: IntoIterator<Item = String>,
{
    let args_vec: Vec<String> = args.into_iter().collect();

    if let Some(log) = logger {
        let args_summary = if args_vec.len() <= 1 {
            args_vec.join(" ")
        } else {
            format!("{} ...", args_vec[0])
        };
        log.debug(
            "sce.command.raw_args",
            "Parsing command arguments",
            &[("args_summary", &args_summary)],
            None,
        );
    }

    if args_vec.len() <= 1 {
        return Ok(help_command());
    }

    let cli = match cli_schema::Cli::try_parse_from(&args_vec) {
        Ok(cli) => cli,
        Err(error) => return handle_clap_error(&args_vec, &error),
    };

    let Some(command) = cli.command else {
        return Ok(help_command());
    };

    convert_clap_command(command)
}

fn handle_clap_error(args: &[String], error: &clap::Error) -> Result<RuntimeCommand, CliError> {
    if error.kind() == clap::error::ErrorKind::DisplayHelp {
        if let Some((name, text)) = render_subcommand_help_from_args(args) {
            return Ok(RuntimeCommand::HelpText(
                services::help::command::HelpTextCommand { name, text },
            ));
        }

        return Ok(help_command());
    }

    if error.kind() == clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand {
        if let Some(help_text) = render_missing_subcommand_help(args) {
            return Ok(help_text);
        }

        return Err(CliError::parse(
            "Missing required subcommand. Try: run 'sce --help' to see valid commands.",
        ));
    }

    if error.kind() == clap::error::ErrorKind::InvalidSubcommand {
        if is_retired_auth_telemetry_headers(args, error) {
            return Err(CliError::parse(RETIRED_AUTH_TELEMETRY_HEADERS_MESSAGE));
        }
        if let Some((name, text)) = render_unknown_subcommand_help(args, error) {
            return Ok(RuntimeCommand::HelpText(
                services::help::command::HelpTextCommand { name, text },
            ));
        }

        return Ok(help_command());
    }

    if error.kind() == clap::error::ErrorKind::DisplayVersion {
        return convert_clap_command(cli_schema::Commands::Version {
            format: services::output_format::OutputFormat::Text,
        });
    }

    Err(classify_clap_error(error))
}

fn help_command() -> RuntimeCommand {
    RuntimeCommand::Help(services::help::command::HelpCommand)
}

fn classify_clap_error(error: &clap::Error) -> CliError {
    use clap::error::ErrorKind;

    let message = error.to_string();
    let class = match error.kind() {
        ErrorKind::MissingRequiredArgument | ErrorKind::ArgumentConflict | ErrorKind::NoEquals => {
            FailureClass::Validation
        }
        _ => FailureClass::Parse,
    };
    let cleaned_message = clean_clap_error_message(&message, error.kind());

    match class {
        FailureClass::Validation => CliError::validation(cleaned_message),
        _ => CliError::parse(cleaned_message),
    }
}

fn render_subcommand_help_from_args(args: &[String]) -> Option<(String, String)> {
    let command_path = command_path_from_args(args, args.len());

    render_help_for_command_path(&command_path)
}

fn render_unknown_subcommand_help(
    args: &[String],
    error: &clap::Error,
) -> Option<(String, String)> {
    let unknown = extract_quoted_value(&error.to_string())?;
    let unknown_index = args
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(index, arg)| (arg == &unknown).then_some(index))?;
    let command_path = command_path_from_args(args, unknown_index);

    render_help_for_command_path(&command_path)
}

// Stale native harness settings may still invoke the retired helper; it must fail
// without stdout instead of falling back to help text on success.
fn is_retired_auth_telemetry_headers(args: &[String], error: &clap::Error) -> bool {
    let Some(unknown) = extract_quoted_value(&error.to_string()) else {
        return false;
    };
    if unknown != RETIRED_AUTH_TELEMETRY_HEADERS {
        return false;
    }
    let Some(unknown_index) = args.iter().skip(1).position(|arg| arg == &unknown) else {
        return false;
    };
    command_path_from_args(args, unknown_index + 1) == [services::auth_command::NAME]
}

fn render_help_for_command_path(command_path: &[String]) -> Option<(String, String)> {
    let command_name = command_path.first()?.clone();

    if command_path.len() == 1 && command_path[0] == services::auth_command::NAME {
        return Some((command_name, cli_schema::auth_help_text()));
    }

    let command_path = command_path.iter().map(String::as_str).collect::<Vec<_>>();
    cli_schema::render_help_for_path(&command_path).map(|text| (command_name, text))
}

fn command_path_from_args(args: &[String], end: usize) -> Vec<String> {
    let mut command = cli_schema::Cli::command();
    let mut command_path = Vec::new();
    let mut index = 1;

    while index < end {
        let arg = &args[index];
        if arg == "--" {
            break;
        }
        if arg.starts_with('-') {
            if option_takes_value(&command, arg) && !arg.contains('=') {
                index += 2;
            } else {
                index += 1;
            }
            continue;
        }

        let Some(subcommand) = command.find_subcommand(arg) else {
            break;
        };

        command_path.push(arg.clone());
        command = subcommand.clone();
        index += 1;
    }

    command_path
}

fn option_takes_value(command: &clap::Command, token: &str) -> bool {
    let (long_name, short_name) = if let Some(name) = token.strip_prefix("--") {
        (name.split('=').next(), None)
    } else if let Some(name) = token.strip_prefix('-') {
        (None, name.chars().next().filter(|_| name.len() == 1))
    } else {
        return false;
    };

    command.get_arguments().any(|argument| {
        let matches_name = long_name.is_some_and(|name| argument.get_long() == Some(name))
            || short_name.is_some_and(|name| argument.get_short() == Some(name));
        matches_name && matches!(argument.get_action(), ArgAction::Set | ArgAction::Append)
    })
}

fn render_missing_subcommand_help(args: &[String]) -> Option<RuntimeCommand> {
    let command_name = args.get(1)?.as_str();

    match command_name {
        services::auth_command::NAME => Some(RuntimeCommand::HelpText(
            services::help::command::HelpTextCommand {
                name: services::auth_command::NAME.to_string(),
                text: cli_schema::auth_help_text(),
            },
        )),
        services::config::NAME => Some(RuntimeCommand::HelpText(
            services::help::command::HelpTextCommand {
                name: services::config::NAME.to_string(),
                text: cli_schema::render_help_for_path(&[services::config::NAME])?,
            },
        )),
        _ => None,
    }
}

fn clean_clap_error_message(message: &str, kind: clap::error::ErrorKind) -> String {
    use clap::error::ErrorKind;

    let message = message.strip_prefix("error: ").unwrap_or(message);

    match kind {
        ErrorKind::InvalidSubcommand => {
            if let Some(subcommand) = extract_quoted_value(message) {
                if subcommand == services::help::NAME
                    || cli_schema::Cli::command()
                        .find_subcommand(&subcommand)
                        .is_some()
                {
                    format!(
                        "Command '{subcommand}' is currently unavailable in this build. Try: run 'sce --help' to see available commands in this build."
                    )
                } else {
                    format!(
                        "Unknown command '{subcommand}'. Try: run 'sce --help' to list valid commands, then rerun with a valid command such as 'sce version' or 'sce setup --help'."
                    )
                }
            } else {
                format!("{message}. Try: run 'sce --help' to see valid usage.")
            }
        }
        ErrorKind::UnknownArgument => {
            if let Some(arg) = extract_quoted_value(message) {
                format!(
                    "Unknown option '{arg}'. Try: run 'sce --help' to see top-level usage, or use 'sce <command> --help' for command-specific options."
                )
            } else {
                format!("{message}. Try: run 'sce --help' to see valid usage.")
            }
        }
        ErrorKind::MissingRequiredArgument => {
            if message.contains("required") {
                format!("{message}. Try: run 'sce --help' to see required arguments.")
            } else {
                format!("{message}. Try: run 'sce --help' to see valid usage.")
            }
        }
        ErrorKind::ArgumentConflict => {
            if message.contains("cannot be used with") || message.contains("conflicts with") {
                format!("{message}. Try: use only one of the conflicting options.")
            } else {
                format!("{message}. Try: run 'sce --help' to see valid usage.")
            }
        }
        _ => {
            if message.contains("Try:") {
                message.to_string()
            } else {
                format!("{message}. Try: run 'sce --help' to see valid usage.")
            }
        }
    }
}

fn extract_quoted_value(message: &str) -> Option<String> {
    let start = message.find('\'')?;
    let end = message[start + 1..].find('\'')?;
    Some(message[start + 1..start + 1 + end].to_string())
}

fn convert_clap_command(command: cli_schema::Commands) -> Result<RuntimeCommand, CliError> {
    match command {
        cli_schema::Commands::Config { subcommand } => convert_config_subcommand(subcommand),
        cli_schema::Commands::Auth { subcommand } => convert_auth_subcommand(subcommand),
        cli_schema::Commands::Setup {
            opencode,
            claude,
            pi,
            codex,
            all,
            non_interactive,
            hooks,
            repo,
            bootstrap_context,
            workflow,
            reconfigure,
        } => convert_setup_command(services::setup::SetupCliOptions {
            target: [
                (opencode, services::setup::SetupTarget::OpenCode),
                (claude, services::setup::SetupTarget::Claude),
                (pi, services::setup::SetupTarget::Pi),
                (codex, services::setup::SetupTarget::Codex),
                (all, services::setup::SetupTarget::All),
            ]
            .into_iter()
            .find_map(|(selected, target)| selected.then_some(target)),
            non_interactive,
            hooks,
            repo_path: repo,
            bootstrap_context,
            workflows: workflow,
            reconfigure,
        }),
        cli_schema::Commands::Doctor { fix, format } => Ok(convert_doctor_command(fix, format)),
        cli_schema::Commands::Hooks { subcommand } => convert_hooks_subcommand(subcommand),
        cli_schema::Commands::Policy { subcommand } => Ok(convert_policy_subcommand(&subcommand)),
        cli_schema::Commands::Version { format } => Ok(RuntimeCommand::Version(
            services::version::command::VersionCommand {
                request: services::version::VersionRequest { format },
            },
        )),
        cli_schema::Commands::Completion { shell } => Ok(RuntimeCommand::Completion(
            services::completion::command::CompletionCommand {
                request: services::completion::CompletionRequest {
                    shell: convert_completion_shell(shell),
                },
            },
        )),
        cli_schema::Commands::Sync { format } => {
            Ok(RuntimeCommand::Sync(services::sync::command::SyncCommand {
                request: services::sync::SyncRequest { format },
            }))
        }
        cli_schema::Commands::Plan {
            subcommand: cli_schema::PlanSubcommand::Status { path, format },
        } => Ok(RuntimeCommand::PlanStatus(
            services::plan::command::PlanStatusCommand {
                request: services::plan::PlanStatusRequest { path, format },
            },
        )),
    }
}

fn convert_doctor_command(
    fix: bool,
    format: services::output_format::OutputFormat,
) -> RuntimeCommand {
    let request = services::doctor::DoctorRequest {
        mode: if fix {
            services::doctor::DoctorMode::Fix
        } else {
            services::doctor::DoctorMode::Diagnose
        },
        format,
    };

    RuntimeCommand::Doctor(services::doctor::command::DoctorCommand { request })
}

fn convert_policy_subcommand(subcommand: &cli_schema::PolicySubcommand) -> RuntimeCommand {
    let request = match subcommand {
        cli_schema::PolicySubcommand::Bash { input, output } => {
            services::bash_policy::BashPolicyRequest {
                input: convert_policy_input_mode(*input),
                output: convert_policy_output_mode(*output),
            }
        }
    };

    RuntimeCommand::Policy(services::bash_policy::command::PolicyCommand { request })
}

fn convert_policy_input_mode(
    input: cli_schema::PolicyInputMode,
) -> services::bash_policy::PolicyInputMode {
    match input {
        cli_schema::PolicyInputMode::ClaudePreToolUse => {
            services::bash_policy::PolicyInputMode::ClaudePreToolUse
        }
        cli_schema::PolicyInputMode::Normalized => {
            services::bash_policy::PolicyInputMode::Normalized
        }
    }
}

fn convert_policy_output_mode(
    output: cli_schema::PolicyOutputMode,
) -> services::bash_policy::PolicyOutputMode {
    match output {
        cli_schema::PolicyOutputMode::ClaudeHook => {
            services::bash_policy::PolicyOutputMode::ClaudeHook
        }
        cli_schema::PolicyOutputMode::Json => services::bash_policy::PolicyOutputMode::Json,
    }
}

#[allow(clippy::unnecessary_wraps, clippy::needless_pass_by_value)]
fn convert_auth_subcommand(
    subcommand: cli_schema::AuthSubcommand,
) -> Result<RuntimeCommand, CliError> {
    let subcommand = match subcommand {
        cli_schema::AuthSubcommand::Login { format } => {
            services::auth_command::AuthSubcommand::Login { format }
        }
        cli_schema::AuthSubcommand::Logout { format } => {
            services::auth_command::AuthSubcommand::Logout { format }
        }
        cli_schema::AuthSubcommand::Whoami { format } => {
            services::auth_command::AuthSubcommand::Whoami { format }
        }
    };

    Ok(RuntimeCommand::Auth(
        services::auth_command::command::AuthCommand {
            request: services::auth_command::AuthRequest { subcommand },
        },
    ))
}

fn convert_completion_shell(
    shell: cli_schema::CompletionShell,
) -> services::completion::CompletionShell {
    match shell {
        cli_schema::CompletionShell::Bash => services::completion::CompletionShell::Bash,
        cli_schema::CompletionShell::Zsh => services::completion::CompletionShell::Zsh,
        cli_schema::CompletionShell::Fish => services::completion::CompletionShell::Fish,
    }
}

#[allow(clippy::unnecessary_wraps)]
fn convert_config_subcommand(
    subcommand: cli_schema::ConfigSubcommand,
) -> Result<RuntimeCommand, CliError> {
    match subcommand {
        cli_schema::ConfigSubcommand::Show {
            format,
            config,
            log_level,
        } => Ok(RuntimeCommand::Config(
            services::config::command::ConfigCommand {
                subcommand: services::config::ConfigSubcommand::Show(
                    services::config::ConfigRequest {
                        report_format: format,
                        config_path: config,
                        log_level,
                    },
                ),
            },
        )),
        cli_schema::ConfigSubcommand::Validate {
            format,
            config,
            log_level,
        } => Ok(RuntimeCommand::Config(
            services::config::command::ConfigCommand {
                subcommand: services::config::ConfigSubcommand::Validate(
                    services::config::ConfigRequest {
                        report_format: format,
                        config_path: config,
                        log_level,
                    },
                ),
            },
        )),
    }
}

fn convert_setup_command(
    options: services::setup::SetupCliOptions,
) -> Result<RuntimeCommand, CliError> {
    let request = services::setup::resolve_setup_request(options)
        .map_err(|error| CliError::validation(error.to_string()))?;

    Ok(RuntimeCommand::Setup(
        services::setup::command::SetupCommand { request },
    ))
}

#[allow(clippy::unnecessary_wraps)]
fn convert_hooks_subcommand(
    subcommand: cli_schema::HooksSubcommand,
) -> Result<RuntimeCommand, CliError> {
    let subcommand = convert_hooks_subcommand_request(subcommand)?;

    Ok(RuntimeCommand::Hooks(
        services::hooks::command::HooksCommand { subcommand },
    ))
}

fn convert_hooks_subcommand_request(
    subcommand: cli_schema::HooksSubcommand,
) -> Result<services::hooks::HookSubcommand, CliError> {
    match subcommand {
        cli_schema::HooksSubcommand::PreCommit => Ok(services::hooks::HookSubcommand::PreCommit),
        cli_schema::HooksSubcommand::CommitMsg { message_file } => {
            Ok(services::hooks::HookSubcommand::CommitMsg { message_file })
        }
        cli_schema::HooksSubcommand::PostCommit { vcs, remote_url } => {
            let vcs_type =
                parse_optional_hook_vcs_type(vcs.as_deref()).map_err(CliError::validation)?;
            let remote_url =
                parse_optional_hook_remote_url(remote_url).map_err(CliError::validation)?;

            Ok(services::hooks::HookSubcommand::PostCommit {
                vcs_type,
                remote_url: Some(remote_url),
            })
        }
        cli_schema::HooksSubcommand::PostRewrite { rewrite_method } => {
            Ok(services::hooks::HookSubcommand::PostRewrite { rewrite_method })
        }
        cli_schema::HooksSubcommand::DiffTrace => Ok(services::hooks::HookSubcommand::DiffTrace),
        cli_schema::HooksSubcommand::ConversationTrace => {
            Ok(services::hooks::HookSubcommand::ConversationTrace)
        }
        cli_schema::HooksSubcommand::Codex => Ok(services::hooks::HookSubcommand::Codex),
        cli_schema::HooksSubcommand::ClaudeObservation => {
            Ok(services::hooks::HookSubcommand::ClaudeObservation)
        }
        cli_schema::HooksSubcommand::MutationScope => {
            Ok(services::hooks::HookSubcommand::MutationScope)
        }
        cli_schema::HooksSubcommand::ClaudeMutationScope => {
            Ok(services::hooks::HookSubcommand::ClaudeMutationScope)
        }
        cli_schema::HooksSubcommand::CodexMutationScope => {
            Ok(services::hooks::HookSubcommand::CodexMutationScope)
        }
        cli_schema::HooksSubcommand::OpenCodeMutationScope => {
            Ok(services::hooks::HookSubcommand::OpenCodeMutationScope)
        }
        cli_schema::HooksSubcommand::PiMutationScope => {
            Ok(services::hooks::HookSubcommand::PiMutationScope)
        }
        cli_schema::HooksSubcommand::PiObservation => {
            Ok(services::hooks::HookSubcommand::PiObservation)
        }
        cli_schema::HooksSubcommand::ExternalMutationGuard => {
            Ok(services::hooks::HookSubcommand::ExternalMutationGuard)
        }
    }
}

fn parse_optional_hook_vcs_type(
    vcs: Option<&str>,
) -> Result<Option<services::agent_trace::AgentTraceVcsType>, String> {
    let Some(vcs) = vcs else {
        return Ok(None);
    };

    let normalized = vcs.trim().to_ascii_lowercase();

    match normalized.as_str() {
        "git" => Ok(Some(services::agent_trace::AgentTraceVcsType::Git)),
        "jj" => Ok(Some(services::agent_trace::AgentTraceVcsType::Jj)),
        "hg" => Ok(Some(services::agent_trace::AgentTraceVcsType::Hg)),
        "svn" => Ok(Some(services::agent_trace::AgentTraceVcsType::Svn)),
        _ => Err(format!(
            "Unsupported value for '--vcs': '{vcs}'. Supported values: git, jj, hg, svn."
        )),
    }
}

fn parse_optional_hook_remote_url(remote_url: Option<String>) -> Result<String, String> {
    match remote_url {
        Some(url) if !url.trim().is_empty() => Ok(url),
        _ => Err("Missing required option '--remote-url' for 'sce hooks post-commit'.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::ExitCode;

    fn parse(args: &[&str]) -> RuntimeCommand {
        parse_runtime_command(args.iter().map(|arg| (*arg).to_string()), None)
            .expect("command should parse")
    }

    fn help_payload(command: RuntimeCommand) -> String {
        match command {
            RuntimeCommand::Help(_) => services::help::help_text(),
            RuntimeCommand::HelpText(command) => command.text,
            _ => panic!("expected a help command"),
        }
    }

    #[test]
    fn global_version_flag_uses_version_command() {
        let RuntimeCommand::Version(command) = parse(&["sce", "--version"]) else {
            panic!("expected version command");
        };

        assert_eq!(
            command.request.format,
            services::output_format::OutputFormat::Text
        );
    }

    #[test]
    fn sync_parses_to_sync_request_with_default_text_format() {
        let command = parse(&["sce", "sync"]);

        let RuntimeCommand::Sync(command) = command else {
            panic!("expected sync command");
        };

        assert_eq!(
            command.request.format,
            services::output_format::OutputFormat::Text
        );
    }

    #[test]
    fn claude_observation_hook_and_alias_parse_to_same_hook_request() {
        for name in ["claude-observation", "claude-model-state"] {
            let command = parse(&["sce", "hooks", name]);

            let RuntimeCommand::Hooks(command) = command else {
                panic!("expected hooks command for {name}");
            };

            assert_eq!(
                command.subcommand,
                services::hooks::HookSubcommand::ClaudeObservation,
                "{name}"
            );
        }
    }

    #[test]
    fn mutation_scope_hook_parses_to_hook_subcommand() {
        let command = parse(&["sce", "hooks", "mutation-scope"]);

        let RuntimeCommand::Hooks(command) = command else {
            panic!("expected hooks command");
        };

        assert_eq!(
            command.subcommand,
            services::hooks::HookSubcommand::MutationScope
        );
    }

    #[test]
    fn claude_mutation_scope_hook_parses_to_hook_subcommand() {
        let command = parse(&["sce", "hooks", "claude-mutation-scope"]);

        let RuntimeCommand::Hooks(command) = command else {
            panic!("expected hooks command");
        };

        assert_eq!(
            command.subcommand,
            services::hooks::HookSubcommand::ClaudeMutationScope
        );
    }

    #[test]
    fn claude_mutation_scope_hook_is_hidden_from_hooks_help() {
        let help =
            cli_schema::render_help_for_path(&["hooks"]).expect("hooks help should be renderable");

        assert!(
            !help.contains("claude-mutation-scope"),
            "AC1: claude-mutation-scope must not be listed in `sce hooks --help`, got: {help}"
        );
        assert!(
            help.contains("mutation-scope"),
            "sanity check: the still-visible mutation-scope command should remain listed, got: {help}"
        );
    }

    #[test]
    fn codex_mutation_scope_hook_parses_to_hook_subcommand() {
        let command = parse(&["sce", "hooks", "codex-mutation-scope"]);

        let RuntimeCommand::Hooks(command) = command else {
            panic!("expected hooks command");
        };

        assert_eq!(
            command.subcommand,
            services::hooks::HookSubcommand::CodexMutationScope
        );
    }

    #[test]
    fn codex_mutation_scope_hook_is_hidden_from_hooks_help() {
        let help =
            cli_schema::render_help_for_path(&["hooks"]).expect("hooks help should be renderable");

        assert!(
            !help.contains("codex-mutation-scope"),
            "AC1: codex-mutation-scope must not be listed in `sce hooks --help`, got: {help}"
        );
    }

    #[test]
    fn opencode_mutation_scope_hook_parses_to_hook_subcommand() {
        let command = parse(&["sce", "hooks", "opencode-mutation-scope"]);

        let RuntimeCommand::Hooks(command) = command else {
            panic!("expected hooks command");
        };

        assert_eq!(
            command.subcommand,
            services::hooks::HookSubcommand::OpenCodeMutationScope
        );
    }

    #[test]
    fn opencode_mutation_scope_hook_is_hidden_from_hooks_help() {
        let help =
            cli_schema::render_help_for_path(&["hooks"]).expect("hooks help should be renderable");

        assert!(
            !help.contains("opencode-mutation-scope"),
            "opencode-mutation-scope must not be listed in `sce hooks --help`, got: {help}"
        );
    }

    #[test]
    fn pi_mutation_scope_hook_parses_to_hook_subcommand() {
        let command = parse(&["sce", "hooks", "pi-mutation-scope"]);

        let RuntimeCommand::Hooks(command) = command else {
            panic!("expected hooks command");
        };

        assert_eq!(
            command.subcommand,
            services::hooks::HookSubcommand::PiMutationScope
        );
    }

    #[test]
    fn pi_mutation_scope_hook_is_hidden_from_hooks_help() {
        let help =
            cli_schema::render_help_for_path(&["hooks"]).expect("hooks help should be renderable");

        assert!(
            !help.contains("pi-mutation-scope"),
            "pi-mutation-scope must not be listed in `sce hooks --help`, got: {help}"
        );
    }

    #[test]
    fn pi_observation_hook_parses_to_hook_subcommand_and_is_hidden() {
        let command = parse(&["sce", "hooks", "pi-observation"]);

        let RuntimeCommand::Hooks(command) = command else {
            panic!("expected hooks command");
        };
        assert_eq!(
            command.subcommand,
            services::hooks::HookSubcommand::PiObservation
        );

        let help =
            cli_schema::render_help_for_path(&["hooks"]).expect("hooks help should be renderable");
        assert!(
            !help.contains("pi-observation"),
            "pi-observation must not be listed in `sce hooks --help`, got: {help}"
        );
    }

    #[test]
    fn external_mutation_guard_hook_parses_to_hook_subcommand() {
        let command = parse(&["sce", "hooks", "external-mutation-guard"]);

        let RuntimeCommand::Hooks(command) = command else {
            panic!("expected hooks command");
        };

        assert_eq!(
            command.subcommand,
            services::hooks::HookSubcommand::ExternalMutationGuard
        );
    }

    #[test]
    fn external_mutation_guard_hook_is_hidden_from_hooks_help() {
        let help =
            cli_schema::render_help_for_path(&["hooks"]).expect("hooks help should be renderable");

        assert!(
            !help.contains("external-mutation-guard"),
            "external-mutation-guard must not be listed in `sce hooks --help`, got: {help}"
        );
    }

    #[test]
    fn sync_json_format_parses_to_sync_request() {
        let command = parse(&["sce", "sync", "--format", "json"]);

        let RuntimeCommand::Sync(command) = command else {
            panic!("expected sync command");
        };

        assert_eq!(
            command.request.format,
            services::output_format::OutputFormat::Json
        );
    }

    #[test]
    fn unknown_top_level_command_routes_to_top_level_help() {
        let fallback = help_payload(parse(&["sce", "some_random_non_existing_command"]));
        let expected = help_payload(parse(&["sce", "--help"]));

        assert_eq!(fallback, expected);
    }

    #[test]
    fn unknown_auth_subcommand_routes_to_auth_help() {
        let fallback = help_payload(parse(&["sce", "auth", "some_random_non_existing_command"]));
        let expected = cli_schema::auth_help_text();

        assert_eq!(fallback, expected);
    }

    #[test]
    fn unknown_non_auth_subcommand_routes_to_closest_parent_help() {
        let fallback = help_payload(parse(&["sce", "hooks", "some_random_non_existing_command"]));
        let expected = help_payload(parse(&["sce", "hooks", "--help"]));

        assert_eq!(fallback, expected);
    }

    #[test]
    fn unknown_command_help_uses_the_success_rendering_path() {
        let payload = help_payload(parse(&["sce", "some_random_non_existing_command"]));
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();

        let exit_code = services::app_support::render_run_outcome(
            services::app_support::RunOutcome {
                result: Ok(payload.clone()),
                logger: None::<services::observability::traits::NoopLogger>,
                startup_diagnostic: None,
            },
            &mut stdout,
            &mut stderr,
        );

        assert_eq!(exit_code, ExitCode::SUCCESS);
        assert_eq!(stdout, format!("{payload}\n").as_bytes());
        assert!(stderr.is_empty());
    }

    #[test]
    fn valid_command_and_unknown_option_keep_existing_routing() {
        assert!(matches!(parse(&["sce", "sync"]), RuntimeCommand::Sync(_)));

        let Err(error) = parse_runtime_command(
            ["sce", "--not-an-option"].into_iter().map(String::from),
            None,
        ) else {
            panic!("unknown option should remain an error");
        };

        assert_eq!(error.class(), FailureClass::Parse);
        assert!(error.to_string().contains("Unknown option"));
    }

    #[test]
    fn auth_help_lists_only_supported_subcommands() {
        let command = parse(&["sce", "auth", "--help"]);

        let RuntimeCommand::HelpText(command) = command else {
            panic!("expected help text command");
        };

        assert!(command.text.contains("login"));
        assert!(command.text.contains("whoami"));
        assert!(command.text.contains("logout"));
        assert!(!command.text.contains("renew"));
    }

    #[test]
    fn retired_telemetry_headers_command_fails_instead_of_rendering_help() {
        for args in [
            &["sce", "auth", "telemetry-headers"][..],
            &["sce", "auth", "telemetry-headers", "--format", "json"][..],
        ] {
            let Err(error) = parse_runtime_command(args.iter().map(|arg| (*arg).to_string()), None)
            else {
                panic!("retired helper must not parse to a successful command");
            };
            assert_ne!(error.class().exit_code(), 0);
            assert!(error.to_string().contains("has been removed"));
            assert!(!error.to_string().contains("Bearer"));
        }

        assert!(!cli_schema::auth_help_text().contains("telemetry-headers"));
        assert!(!services::help::help_text().contains("telemetry-headers"));
    }

    #[test]
    fn telemetry_headers_outside_auth_keeps_unknown_subcommand_help() {
        assert_eq!(
            help_payload(parse(&["sce", "hooks", "telemetry-headers"])),
            help_payload(parse(&["sce", "hooks", "--help"]))
        );
        assert_eq!(
            help_payload(parse(&["sce", "auth", "telemetry-header"])),
            cli_schema::auth_help_text()
        );
    }

    #[test]
    fn removed_auth_renew_command_routes_to_auth_help() {
        assert_eq!(
            help_payload(parse(&["sce", "auth", "renew"])),
            cli_schema::auth_help_text()
        );
    }
}
