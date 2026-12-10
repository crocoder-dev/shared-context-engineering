use std::io::Write;

use crate::app::{ContextWithRepoRoot, HasLogger};
use crate::services::error::{CliError, UserError};
use crate::services::sync::progress::{
    IndicatifProgressReporter, NoopProgressReporter, ProgressReporter,
};
use crate::services::sync::render_sync;
use crate::services::sync::sync::{
    run_current_sync_with_progress_and_clock, SyncProgressClock, SystemSyncProgressClock,
    TraceSyncError,
};
use crate::services::sync::SyncRequest;

pub struct SyncCommand {
    pub request: SyncRequest,
}

fn current_repo_root<C>(context: &C) -> Result<std::path::PathBuf, CliError>
where
    C: ContextWithRepoRoot,
{
    if let Some(path) = context.repo_root() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir().map_err(|err| {
            CliError::runtime(anyhow::Error::msg(format!(
                "failed to determine current directory: {err}"
            )))
        })
    }
}

#[allow(clippy::needless_pass_by_value)]
fn classify_sync_error(err: TraceSyncError) -> CliError {
    if let TraceSyncError::AuthDisabled(file) = err {
        CliError::user_with_source(UserError::AuthDisabledByConfig(file), err)
    } else if let Some(failure) = err.storage_failure() {
        CliError::user_with_source(UserError::AuthStorageUnavailable(failure), err)
    } else if err.is_authentication_failure() {
        CliError::user_with_source(UserError::NotAuthenticated, err)
    } else {
        CliError::user_with_source(UserError::UnexpectedFailure, err)
    }
}

impl SyncCommand {
    pub async fn execute_with_stderr<C, W>(
        &self,
        context: &C,
        stderr: &mut W,
    ) -> Result<String, CliError>
    where
        C: HasLogger + ContextWithRepoRoot,
        W: Write,
    {
        let clock = SystemSyncProgressClock;
        self.execute_with_stderr_and_clock(context, stderr, &clock)
            .await
    }

    async fn execute_with_stderr_and_clock<C, W, Clock>(
        &self,
        context: &C,
        stderr: &mut W,
        clock: &Clock,
    ) -> Result<String, CliError>
    where
        C: HasLogger + ContextWithRepoRoot,
        W: Write,
        Clock: SyncProgressClock,
    {
        let repo_root = current_repo_root(context)?;

        let report = match self.request.format {
            crate::services::output_format::OutputFormat::Text => {
                let mut progress = IndicatifProgressReporter::new(stderr);
                let result = run_current_sync_with_progress_and_clock(
                    &repo_root,
                    context.logger(),
                    &mut progress,
                    clock,
                )
                .await;
                if result.is_ok() {
                    progress.finish_successfully();
                }
                result
            }
            crate::services::output_format::OutputFormat::Json => {
                let mut progress = NoopProgressReporter;
                run_current_sync_with_progress_and_clock(
                    &repo_root,
                    context.logger(),
                    &mut progress,
                    clock,
                )
                .await
            }
        }
        .map_err(classify_sync_error)?;

        render_sync::render(&report, self.request.format)
            .map_err(|error| CliError::runtime(anyhow::Error::msg(format!("{error:#}"))))
    }
}
