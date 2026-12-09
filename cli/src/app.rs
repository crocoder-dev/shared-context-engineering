use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use crate::services;
use services::app_support::{self, RunOutcome};
use services::error::CliError;
use services::observability::traits::Logger as LoggerTrait;

const MIN_WORKER_THREADS: usize = 2;
const RUNTIME_SHUTDOWN_GRACE: Duration = Duration::from_millis(500);

struct StartupContext {
    observability_config: services::config::ResolvedObservabilityRuntimeConfig,
    startup_diagnostic: Option<String>,
}

struct AppRuntime {
    logger: services::observability::Logger,
    fs: services::capabilities::StdFsOps,
    git: services::capabilities::ProcessGitOps,
    startup_diagnostic: Option<String>,
}

pub struct AppContext<
    'a,
    L: LoggerTrait = services::observability::Logger,
    F: services::capabilities::FsOps = services::capabilities::StdFsOps,
    G: services::capabilities::GitOps = services::capabilities::ProcessGitOps,
> {
    logger: &'a L,
    fs: &'a F,
    git: &'a G,
    repo_root: Option<PathBuf>,
}

type ProductionAppContext<'a> = AppContext<
    'a,
    services::observability::Logger,
    services::capabilities::StdFsOps,
    services::capabilities::ProcessGitOps,
>;

pub(crate) trait HasLogger {
    type Logger: LoggerTrait;

    fn logger(&self) -> &Self::Logger;
}

pub(crate) trait HasFs {
    type Fs: services::capabilities::FsOps;

    fn fs(&self) -> &Self::Fs;
}

pub(crate) trait HasGit {
    type Git: services::capabilities::GitOps;

    fn git(&self) -> &Self::Git;
}

pub(crate) trait HasRepoRoot {
    fn repo_root(&self) -> Option<&Path>;
}

pub(crate) trait ContextWithRepoRoot: HasRepoRoot {
    fn with_repo_root(&self, repo_root: impl Into<PathBuf>) -> Self;
}

impl<'a, L, F, G> AppContext<'a, L, F, G>
where
    L: LoggerTrait,
    F: services::capabilities::FsOps,
    G: services::capabilities::GitOps,
{
    pub(crate) fn new(logger: &'a L, fs: &'a F, git: &'a G, repo_root: Option<PathBuf>) -> Self {
        Self {
            logger,
            fs,
            git,
            repo_root,
        }
    }

    pub(crate) fn logger(&self) -> &L {
        HasLogger::logger(self)
    }

    pub(crate) fn with_repo_root(&self, repo_root: impl Into<PathBuf>) -> Self {
        Self {
            logger: self.logger,
            fs: self.fs,
            git: self.git,
            repo_root: Some(repo_root.into()),
        }
    }
}

impl<L, F, G> HasLogger for AppContext<'_, L, F, G>
where
    L: LoggerTrait,
    F: services::capabilities::FsOps,
    G: services::capabilities::GitOps,
{
    type Logger = L;

    fn logger(&self) -> &Self::Logger {
        self.logger
    }
}

impl<L, F, G> HasFs for AppContext<'_, L, F, G>
where
    L: LoggerTrait,
    F: services::capabilities::FsOps,
    G: services::capabilities::GitOps,
{
    type Fs = F;

    fn fs(&self) -> &Self::Fs {
        self.fs
    }
}

impl<L, F, G> HasGit for AppContext<'_, L, F, G>
where
    L: LoggerTrait,
    F: services::capabilities::FsOps,
    G: services::capabilities::GitOps,
{
    type Git = G;

    fn git(&self) -> &Self::Git {
        self.git
    }
}

impl<L, F, G> HasRepoRoot for AppContext<'_, L, F, G>
where
    L: LoggerTrait,
    F: services::capabilities::FsOps,
    G: services::capabilities::GitOps,
{
    fn repo_root(&self) -> Option<&Path> {
        self.repo_root.as_deref()
    }
}

impl<L, F, G> ContextWithRepoRoot for AppContext<'_, L, F, G>
where
    L: LoggerTrait,
    F: services::capabilities::FsOps,
    G: services::capabilities::GitOps,
{
    fn with_repo_root(&self, repo_root: impl Into<PathBuf>) -> Self {
        AppContext::with_repo_root(self, repo_root)
    }
}

impl AppRuntime {
    fn context(&self) -> ProductionAppContext<'_> {
        AppContext::new(&self.logger, &self.fs, &self.git, None)
    }
}

pub fn run_process<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = String>,
{
    let runtime = match build_runtime() {
        Ok(runtime) => runtime,
        Err(error) => {
            return app_support::render_run_outcome(
                RunOutcome::<services::observability::Logger> {
                    result: Err(CliError::runtime(anyhow::Error::msg(format!(
                        "Failed to start async runtime: {error}"
                    )))),
                    logger: None,
                    startup_diagnostic: None,
                },
                &mut io::stdout(),
                &mut io::stderr(),
            );
        }
    };
    let exit_code = runtime.block_on(run(args));
    finish_runtime(runtime);
    exit_code
}

pub(crate) fn build_runtime() -> io::Result<tokio::runtime::Runtime> {
    let worker_threads = std::thread::available_parallelism().map_or(MIN_WORKER_THREADS, |count| {
        count.get().max(MIN_WORKER_THREADS)
    });
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(worker_threads)
        .enable_all()
        .build()
}

pub(crate) fn finish_runtime(runtime: tokio::runtime::Runtime) {
    runtime.shutdown_timeout(RUNTIME_SHUTDOWN_GRACE);
}

pub async fn run<I>(args: I) -> ExitCode
where
    I: IntoIterator<Item = String>,
{
    run_with_dependency_check(args, || Ok(())).await
}

async fn run_with_dependency_check<I, F>(args: I, dependency_check: F) -> ExitCode
where
    I: IntoIterator<Item = String>,
    F: FnOnce() -> anyhow::Result<()>,
{
    let mut stdout = io::stdout();
    let mut stderr = io::stderr();
    run_with_dependency_check_and_streams(args, dependency_check, &mut stdout, &mut stderr).await
}

async fn run_with_dependency_check_and_streams<I, F, StdoutW, StderrW>(
    args: I,
    dependency_check: F,
    stdout: &mut StdoutW,
    stderr: &mut StderrW,
) -> ExitCode
where
    I: IntoIterator<Item = String>,
    F: FnOnce() -> anyhow::Result<()>,
    StdoutW: Write,
    StderrW: Write,
{
    let startup = perform_dependency_check(dependency_check)
        .and_then(|()| build_startup_context())
        .and_then(initialize_runtime);
    let runtime = match startup {
        Ok(runtime) => runtime,
        Err(error) => {
            return app_support::render_run_outcome(
                RunOutcome::<services::observability::Logger> {
                    result: Err(error),
                    logger: None,
                    startup_diagnostic: None,
                },
                stdout,
                stderr,
            );
        }
    };
    let rendered = run_command_lifecycle(args, &runtime, stdout, stderr).await;
    app_support::exit_code_for(&rendered)
}

fn perform_dependency_check<F: FnOnce() -> anyhow::Result<()>>(
    dependency_check: F,
) -> Result<(), CliError> {
    dependency_check().map_err(|error| {
        CliError::dependency(anyhow::Error::msg(format!(
            "Failed to initialize dependency checks: {error}"
        )))
    })
}

fn build_startup_context() -> Result<StartupContext, CliError> {
    let cwd = std::env::current_dir().map_err(|error| {
        CliError::runtime(anyhow::Error::msg(format!(
            "Failed to determine current directory for observability config resolution: {error}"
        )))
    })?;
    let observability_config = services::config::resolve_observability_runtime_config(&cwd)
        .map_err(|error| app_support::classify_observability_configuration_error(&error))?;
    services::config::init_database_retry_config_from_environment(&cwd);
    let startup_diagnostic = app_support::invalid_discovered_config_guidance(&observability_config);
    Ok(StartupContext {
        observability_config,
        startup_diagnostic,
    })
}

fn initialize_runtime(startup: StartupContext) -> Result<AppRuntime, CliError> {
    let logger =
        services::observability::Logger::from_resolved_config(&startup.observability_config)
            .map_err(|error| app_support::classify_observability_configuration_error(&error))?;
    app_support::log_startup_configuration(&logger, &startup.observability_config);
    Ok(AppRuntime {
        logger,
        fs: services::capabilities::StdFsOps,
        git: services::capabilities::ProcessGitOps,
        startup_diagnostic: startup.startup_diagnostic,
    })
}

async fn run_command_lifecycle<I, StdoutW, StderrW>(
    args: I,
    runtime: &AppRuntime,
    stdout: &mut StdoutW,
    stderr: &mut StderrW,
) -> Result<(), CliError>
where
    I: IntoIterator<Item = String>,
    StdoutW: Write,
    StderrW: Write,
{
    let context = runtime.context();
    run_command_lifecycle_with_context(
        args,
        &context,
        runtime.startup_diagnostic.as_deref(),
        stdout,
        stderr,
    )
    .await
}

async fn run_command_lifecycle_with_context<I, L, StdoutW, StderrW>(
    args: I,
    context: &AppContext<'_, L>,
    startup_diagnostic: Option<&str>,
    stdout: &mut StdoutW,
    stderr: &mut StderrW,
) -> Result<(), CliError>
where
    I: IntoIterator<Item = String>,
    L: LoggerTrait,
    StdoutW: Write,
    StderrW: Write,
{
    context.logger().info(
        "sce.app.start",
        "Starting command dispatch",
        &[("component", services::observability::NAME)],
        None,
    );
    let result = dispatch_command(args, context, stderr).await;
    app_support::render_command_result(
        result,
        Some(context.logger()),
        startup_diagnostic,
        stdout,
        stderr,
    )
}

async fn dispatch_command<I, L, StderrW>(
    args: I,
    context: &AppContext<'_, L>,
    stderr: &mut StderrW,
) -> Result<String, CliError>
where
    I: IntoIterator<Item = String>,
    L: LoggerTrait,
    StderrW: Write,
{
    let command = parse_command_phase(args, context)?;
    app_support::execute_command_phase(&command, context, stderr).await
}

fn parse_command_phase<I>(
    args: I,
    context: &impl HasLogger,
) -> Result<services::command_registry::RuntimeCommand, CliError>
where
    I: IntoIterator<Item = String>,
{
    let logger = context.logger();
    let command = services::parse::command_runtime::parse_runtime_command(args, Some(logger))?;
    logger.info(
        "sce.command.parsed",
        "Command parsed",
        &[("command", command.name().as_ref())],
        None,
    );
    Ok(command)
}

#[cfg(test)]
mod doctor_reconciliation_cli_tests;

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    struct RecordingLogger(Arc<Mutex<Vec<String>>>);

    impl LoggerTrait for RecordingLogger {
        fn info(&self, event: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {
            self.0.lock().unwrap().push(event.to_string());
        }
        fn debug(
            &self,
            event: &str,
            message: &str,
            fields: &[(&str, &str)],
            session: Option<&str>,
        ) {
            self.info(event, message, fields, session);
        }
        fn warn(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn error(&self, _: &str, _: &str, _: &[(&str, &str)], _: Option<&str>) {}
        fn log_cli_error(&self, error: &CliError, _: Option<&str>) {
            self.0
                .lock()
                .unwrap()
                .push(format!("final_error:{}", error.code()));
        }
    }

    async fn run_recorded_lifecycle<StdoutW: Write, StderrW: Write>(
        args: &[&str],
        stdout: &mut StdoutW,
        stderr: &mut StderrW,
    ) -> (Result<(), CliError>, Vec<String>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let logger = RecordingLogger(events.clone());
        let fs = services::capabilities::StdFsOps;
        let git = services::capabilities::ProcessGitOps;
        let context = AppContext::new(&logger, &fs, &git, None);
        let result = Box::pin(run_command_lifecycle_with_context(
            args.iter().map(|arg| (*arg).to_string()),
            &context,
            None,
            stdout,
            stderr,
        ))
        .await;
        let events = events.lock().unwrap().clone();
        (result, events)
    }

    fn final_errors(events: &[String]) -> Vec<&str> {
        events
            .iter()
            .filter(|event| event.starts_with("final_error:"))
            .map(String::as_str)
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn command_lifecycle_logs_dispatch_events_in_order() {
        for (args, expected_events, expected_error) in [
            (
                vec!["sce", "help"],
                vec![
                    "sce.app.start",
                    "sce.command.raw_args",
                    "sce.command.parsed",
                    "sce.command.dispatch_start",
                    "sce.command.dispatch_end",
                    "sce.command.completed",
                ],
                None,
            ),
            (
                vec!["sce", "--invalid-boundary-option"],
                vec!["sce.app.start", "sce.command.raw_args"],
                Some(services::error::FailureClass::Parse),
            ),
            (
                vec![
                    "sce",
                    "config",
                    "validate",
                    "--config",
                    "/nonexistent-sce-boundary-config.json",
                ],
                vec![
                    "sce.app.start",
                    "sce.command.raw_args",
                    "sce.command.parsed",
                    "sce.command.dispatch_start",
                ],
                Some(services::error::FailureClass::Runtime),
            ),
        ] {
            let mut stdout = Vec::new();
            let (result, events) =
                run_recorded_lifecycle(&args, &mut stdout, &mut Vec::new()).await;
            if let Some(class) = expected_error {
                assert_eq!(result.unwrap_err().class(), class);
            } else {
                result.unwrap();
                assert_eq!(
                    stdout,
                    format!("{}\n", services::help::help_text()).as_bytes()
                );
            }
            let events = events
                .iter()
                .filter(|event| event.starts_with("sce."))
                .map(String::as_str)
                .collect::<Vec<_>>();
            assert_eq!(events, expected_events);
        }
    }

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn final_command_outcome_and_error_log_are_produced_once() {
        let missing_config = [
            "sce",
            "config",
            "validate",
            "--config",
            "/nonexistent-sce-outcome-config.json",
        ];

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let (result, events) =
            run_recorded_lifecycle(&["sce", "help"], &mut stdout, &mut stderr).await;
        assert!(result.is_ok());
        assert!(final_errors(&events).is_empty());
        assert_eq!(app_support::exit_code_for(&result), ExitCode::SUCCESS);
        assert_eq!(
            stdout,
            format!("{}\n", services::help::help_text()).as_bytes()
        );
        assert!(stderr.is_empty());

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let (result, events) = run_recorded_lifecycle(
            &["sce", "--invalid-outcome-option"],
            &mut stdout,
            &mut stderr,
        )
        .await;
        let error = result.unwrap_err();
        assert_eq!(error.class(), services::error::FailureClass::Parse);
        assert_eq!(
            final_errors(&events),
            [format!("final_error:{}", error.code())]
        );
        assert!(stdout.is_empty());
        assert!(!stderr.is_empty());

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let (result, events) =
            run_recorded_lifecycle(&missing_config, &mut stdout, &mut stderr).await;
        let error = result.unwrap_err();
        assert_eq!(error.class(), services::error::FailureClass::Runtime);
        assert_eq!(
            final_errors(&events),
            [format!("final_error:{}", error.code())]
        );
        assert_eq!(
            app_support::exit_code_for(&Err::<(), _>(error)),
            ExitCode::from(4)
        );
        assert!(stdout.is_empty());
        assert!(!stderr.is_empty());

        let mut stderr = Vec::new();
        let (result, events) =
            run_recorded_lifecycle(&["sce", "help"], &mut FailingWriter, &mut stderr).await;
        let error = result.unwrap_err();
        assert_eq!(error.class(), services::error::FailureClass::Runtime);
        assert_eq!(
            final_errors(&events),
            [format!("final_error:{}", error.code())]
        );
        assert!(
            String::from_utf8_lossy(&stderr).contains("Failed to write command output to stdout")
        );

        let mut stdout = Vec::new();
        let (result, events) =
            run_recorded_lifecycle(&missing_config, &mut stdout, &mut FailingWriter).await;
        let error = result.unwrap_err();
        assert_eq!(error.class(), services::error::FailureClass::Runtime);
        assert_eq!(
            final_errors(&events),
            [format!("final_error:{}", error.code())]
        );
        assert_eq!(
            app_support::exit_code_for(&Err::<(), _>(error)),
            ExitCode::from(4)
        );
        assert!(stdout.is_empty());
    }

    #[test]
    fn app_output_boundary_uses_isolated_process() {
        let sandbox = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "app::tests::isolated_app_output_boundary",
                "--nocapture",
            ])
            .current_dir(sandbox.path())
            .env("SCE_APP_BOUNDARY_CHILD", "1")
            .env("HOME", sandbox.path())
            .env("XDG_CONFIG_HOME", sandbox.path().join("config"))
            .env("XDG_STATE_HOME", sandbox.path().join("state"))
            .env("XDG_CACHE_HOME", sandbox.path().join("cache"))
            .env("NO_COLOR", "1")
            .env_remove("SCE_CONFIG_FILE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn isolated_app_output_boundary() {
        if std::env::var_os("SCE_APP_BOUNDARY_CHILD").is_none() {
            return;
        }
        for command in ["help", "unknown-boundary-command", "version"] {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let code = run_with_dependency_check_and_streams(
                ["sce", command].map(String::from),
                || {
                    assert_eq!(
                        tokio::runtime::Handle::current().runtime_flavor(),
                        tokio::runtime::RuntimeFlavor::MultiThread
                    );
                    Ok(())
                },
                &mut stdout,
                &mut stderr,
            )
            .await;
            assert_eq!(code, ExitCode::SUCCESS);
            let expected = if command == "version" {
                format!(
                    "shared-context-engineering {} ({})\n",
                    services::version::PACKAGE_VERSION,
                    option_env!("SCE_GIT_COMMIT").unwrap_or("unknown")
                )
            } else {
                format!("{}\n", services::help::help_text())
            };
            assert_eq!(stdout, expected.as_bytes());
            assert_eq!(stderr, b"");
        }
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = run_with_dependency_check_and_streams(
            ["sce", "help"].map(String::from),
            || anyhow::bail!("boundary dependency unavailable"),
            &mut stdout,
            &mut stderr,
        )
        .await;
        assert_eq!(code, ExitCode::from(5));
        assert_eq!(stdout, b"");
        assert_eq!(stderr, b"Error [SCE-ERR-DEPENDENCY]: Failed to initialize dependency checks: boundary dependency unavailable Try: verify required runtime dependencies and environment setup, then retry.\n");

        stdout.clear();
        stderr.clear();
        let missing_config = std::env::current_dir().unwrap().join("missing-config.json");
        let code = Box::pin(run_with_dependency_check_and_streams(
            [
                "sce",
                "config",
                "validate",
                "--config",
                missing_config.to_str().unwrap(),
            ]
            .map(String::from),
            || Ok(()),
            &mut stdout,
            &mut stderr,
        ))
        .await;
        assert_eq!(code, ExitCode::from(4));
        assert_eq!(stdout, b"");
        assert_eq!(
            stderr,
            b"An unexpected error occurred. Check the log files for more details.\n"
        );
    }
}
