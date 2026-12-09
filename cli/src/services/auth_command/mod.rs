pub mod command;

use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::json;

use crate::services::agent_trace_sync::control_plane::{
    AuthenticatedControlPlaneClient, ControlPlaneError, MeResponse,
};
use crate::services::auth::{self, AuthError, DeviceAuthFlowResult};
use crate::services::config::{self, AuthMode, ResolvedAccessPolicy, ResolvedAuthRuntimeConfig};
use crate::services::db::encryption_key::CredentialAccess;
use crate::services::error::{AuthStorageFailure, CliError, UserError};
use crate::services::output_format::OutputFormat;
use crate::services::style::{label, prompt_label, prompt_value, value};
use crate::services::token_storage::{self, StoredTokens, TokenStorageError};

pub const NAME: &str = "auth";

pub type AuthFormat = OutputFormat;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AuthSubcommand {
    Login { format: AuthFormat },
    Logout { format: AuthFormat },
    Whoami { format: AuthFormat },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuthRequest {
    pub subcommand: AuthSubcommand,
}

pub async fn run_auth_subcommand(request: AuthRequest) -> Result<String, CliError> {
    match request.subcommand {
        AuthSubcommand::Login { format } => run_login(format).await,
        AuthSubcommand::Logout { format } => run_logout(format).await,
        AuthSubcommand::Whoami { format } => run_whoami(format).await,
    }
}

fn current_auth_working_dir() -> Result<PathBuf, CliError> {
    std::env::current_dir()
        .context("failed to determine current directory for auth config resolution")
        .map_err(unexpected_auth_command_error)
}

fn resolve_current_auth_config() -> Result<ResolvedAuthRuntimeConfig, CliError> {
    resolve_auth_config_in(&current_auth_working_dir()?)
}

fn resolve_auth_config_in(working_dir: &Path) -> Result<ResolvedAuthRuntimeConfig, CliError> {
    config::resolve_auth_runtime_config(working_dir).map_err(unexpected_auth_command_error)
}

fn ensure_auth_allowed(policy: &ResolvedAccessPolicy) -> Result<(), CliError> {
    let Some(file) = policy.auth_disabled_config_file() else {
        return Ok(());
    };
    Err(CliError::user_with_source(
        UserError::AuthDisabledByConfig(file),
        anyhow!(
            "auth.mode resolved to disabled (source: {})",
            policy.auth_mode.source.as_str()
        ),
    ))
}

pub async fn run_login(format: AuthFormat) -> Result<String, CliError> {
    let working_dir = current_auth_working_dir()?;
    run_login_in(&working_dir, format).await
}

pub(crate) async fn run_login_in(
    working_dir: &Path,
    format: AuthFormat,
) -> Result<String, CliError> {
    let client = reqwest::Client::new();
    let auth_config = resolve_auth_config_in(working_dir)?;
    let client_id = auth_config.workos_client_id.value.unwrap_or_default();

    let client = &client;
    let client_id = client_id.as_str();
    run_login_with(
        format,
        &auth_config.access_policy,
        || token_storage::load_tokens(CredentialAccess::Interactive),
        |stored_tokens| async move {
            maybe_renew_stored_credentials(client, client_id, stored_tokens).await
        },
        |format| async move {
            match format {
                AuthFormat::Text => run_text_login(client, client_id).await,
                AuthFormat::Json => run_login_json(client, client_id, format).await,
            }
        },
    )
    .await
}

async fn run_login_with<T, TF, R, D, RF, DF>(
    format: AuthFormat,
    policy: &ResolvedAccessPolicy,
    load_tokens: T,
    renew: R,
    device_login: D,
) -> Result<String, CliError>
where
    T: FnOnce() -> TF,
    TF: Future<Output = Result<Option<StoredTokens>, TokenStorageError>>,
    R: FnOnce(StoredTokens) -> RF,
    RF: Future<Output = Result<Option<StoredTokens>, CliError>>,
    D: FnOnce(AuthFormat) -> DF,
    DF: Future<Output = Result<String, CliError>>,
{
    ensure_auth_allowed(policy)?;
    let stored_tokens = load_tokens().await.map_err(login_storage_error)?;
    run_login_with_stored_credentials(format, stored_tokens, renew, device_login).await
}

pub async fn run_logout(format: AuthFormat) -> Result<String, CliError> {
    let deleted = token_storage::delete_tokens()
        .await
        .map_err(auth_storage_error)?;
    render_logout_result(deleted, format).map_err(unexpected_auth_command_error)
}

pub async fn run_whoami(format: AuthFormat) -> Result<String, CliError> {
    let auth_config = resolve_current_auth_config()?;
    let client = AuthenticatedControlPlaneClient::new(
        reqwest::Client::new(),
        auth_config.control_plane_base_url.value.unwrap_or_default(),
        auth::WORKOS_DEFAULT_BASE_URL,
        auth_config.workos_client_id.value.unwrap_or_default(),
        CredentialAccess::Interactive,
    );
    let client = &client;
    run_whoami_with(
        format,
        &auth_config.access_policy,
        || token_storage::load_tokens(CredentialAccess::Interactive),
        || client.me(),
    )
    .await
}

async fn run_whoami_with<T, TF, F, FF>(
    format: AuthFormat,
    policy: &ResolvedAccessPolicy,
    load_tokens: T,
    fetch_profile: F,
) -> Result<String, CliError>
where
    T: FnOnce() -> TF,
    TF: Future<Output = Result<Option<StoredTokens>, TokenStorageError>>,
    F: FnOnce() -> FF,
    FF: Future<Output = Result<MeResponse, ControlPlaneError>>,
{
    ensure_auth_allowed(policy)?;
    if load_tokens().await.map_err(auth_storage_error)?.is_none() {
        if policy.auth_mode.value == AuthMode::Mandatory {
            return Err(CliError::user_with_source(
                UserError::NotAuthenticated,
                anyhow!("auth.mode is mandatory and no stored credentials exist"),
            ));
        }
        return render_unauthenticated_whoami(format).map_err(unexpected_auth_command_error);
    }

    let profile = fetch_profile()
        .await
        .map_err(|error| map_whoami_control_plane_error(&error))?;

    render_whoami_result(&profile, format).map_err(unexpected_auth_command_error)
}

async fn maybe_renew_stored_credentials(
    client: &reqwest::Client,
    client_id: &str,
    stored_tokens: StoredTokens,
) -> Result<Option<StoredTokens>, CliError> {
    match auth::ensure_valid_token_returning_token(
        client,
        auth::WORKOS_DEFAULT_BASE_URL,
        client_id,
        &stored_tokens,
    )
    .await
    {
        Ok(token) => token_storage::save_tokens(&token, CredentialAccess::Interactive)
            .await
            .map_err(login_storage_error)
            .map(Some),
        Err(_) => Ok(None),
    }
}

async fn run_login_with_stored_credentials<R, D, RF, DF>(
    format: AuthFormat,
    stored_tokens: Option<StoredTokens>,
    renew: R,
    device_login: D,
) -> Result<String, CliError>
where
    R: FnOnce(StoredTokens) -> RF,
    RF: Future<Output = Result<Option<StoredTokens>, CliError>>,
    D: FnOnce(AuthFormat) -> DF,
    DF: Future<Output = Result<String, CliError>>,
{
    if let Some(stored_tokens) = stored_tokens {
        if let Some(renewed_tokens) = renew(stored_tokens).await? {
            return render_login_refresh_result(&renewed_tokens, format)
                .map_err(unexpected_auth_command_error);
        }
    }

    device_login(format).await
}

async fn save_new_session_tokens(token: &auth::TokenResponse) -> Result<StoredTokens, CliError> {
    token_storage::save_tokens(token, CredentialAccess::Interactive)
        .await
        .map_err(login_storage_error)
}

async fn run_text_login(client: &reqwest::Client, client_id: &str) -> Result<String, CliError> {
    let authorization =
        auth::request_device_authorization(client, auth::WORKOS_DEFAULT_BASE_URL, client_id)
            .await
            .map_err(map_login_error)?;

    write_login_prompt(&authorization).map_err(unexpected_auth_command_error)?;

    let token = auth::complete_device_auth_flow_returning_token(
        client,
        auth::WORKOS_DEFAULT_BASE_URL,
        client_id,
        &authorization,
    )
    .await
    .map_err(map_login_error)?;

    let stored_tokens = save_new_session_tokens(&token).await?;

    render_login_result(
        &DeviceAuthFlowResult {
            authorization,
            stored_tokens,
        },
        AuthFormat::Text,
    )
    .map_err(unexpected_auth_command_error)
}

async fn run_login_json(
    client: &reqwest::Client,
    client_id: &str,
    format: AuthFormat,
) -> Result<String, CliError> {
    let authorization =
        auth::request_device_authorization(client, auth::WORKOS_DEFAULT_BASE_URL, client_id)
            .await
            .map_err(map_login_error)?;

    let token = auth::complete_device_auth_flow_returning_token(
        client,
        auth::WORKOS_DEFAULT_BASE_URL,
        client_id,
        &authorization,
    )
    .await
    .map_err(map_login_error)?;

    let stored_tokens = save_new_session_tokens(&token).await?;

    render_login_result(
        &DeviceAuthFlowResult {
            authorization,
            stored_tokens,
        },
        format,
    )
    .map_err(unexpected_auth_command_error)
}

fn write_login_prompt(authorization: &auth::DeviceAuthorizationResponse) -> Result<()> {
    let mut stdout = std::io::stdout().lock();
    let browser_url = authorization
        .verification_uri_complete
        .as_deref()
        .unwrap_or(&authorization.verification_uri);
    writeln!(
        stdout,
        "{} {}",
        prompt_label("Open in browser:"),
        prompt_value(browser_url)
    )
    .context("failed to write auth verification URL to stdout")?;
    writeln!(
        stdout,
        "{} {}",
        prompt_label("Code:"),
        prompt_value(&authorization.user_code)
    )
    .context("failed to write auth user code to stdout")?;
    writeln!(stdout, "{}", value("Waiting for browser confirmation..."))
        .context("failed to write auth progress message to stdout")?;
    stdout
        .flush()
        .context("failed to flush auth prompt to stdout")?;
    Ok(())
}

fn map_login_error(error: AuthError) -> CliError {
    let user_error = match &error {
        AuthError::Io(_) => UserError::LoginAuthStorageUnavailable(AuthStorageFailure::Database),
        AuthError::Storage(storage) => UserError::LoginAuthStorageUnavailable(storage.failure()),
        _ => UserError::UnexpectedFailure,
    };
    CliError::user_with_source(user_error, error)
}

fn render_login_result(result: &DeviceAuthFlowResult, format: AuthFormat) -> Result<String> {
    let expires_at_unix_seconds = result
        .stored_tokens
        .stored_at_unix_seconds
        .saturating_add(result.stored_tokens.expires_in);

    match format {
        AuthFormat::Text => Ok(render_login_text()),
        AuthFormat::Json => serde_json::to_string_pretty(&json!({
            "status": "ok",
            "command": NAME,
            "subcommand": "login",
            "authenticated": true,
            "user_code": result.authorization.user_code,
            "verification_uri": result.authorization.verification_uri,
            "verification_uri_complete": result.authorization.verification_uri_complete,
            "token_type": result.stored_tokens.token_type,
            "scope": result.stored_tokens.scope,
            "stored_at_unix_seconds": result.stored_tokens.stored_at_unix_seconds,
            "expires_in_seconds": result.stored_tokens.expires_in,
            "expires_at_unix_seconds": expires_at_unix_seconds,
        }))
        .context("failed to serialize auth login report to JSON. Try: rerun 'sce auth login --format json'."),
    }
}

fn render_login_refresh_result(tokens: &StoredTokens, format: AuthFormat) -> Result<String> {
    let expires_at_unix_seconds = tokens
        .stored_at_unix_seconds
        .saturating_add(tokens.expires_in);

    match format {
        AuthFormat::Text => Ok(render_login_text()),
        AuthFormat::Json => serde_json::to_string_pretty(&json!({
            "status": "ok",
            "command": NAME,
            "subcommand": "login",
            "authenticated": true,
            "renewed": true,
            "token_type": tokens.token_type,
            "scope": tokens.scope,
            "stored_at_unix_seconds": tokens.stored_at_unix_seconds,
            "expires_in_seconds": tokens.expires_in,
            "expires_at_unix_seconds": expires_at_unix_seconds,
        }))
        .context("failed to serialize auth login renewal report to JSON. Try: rerun 'sce auth login --format json'."),
    }
}

fn render_login_text() -> String {
    render_login_text_with_color_policy(crate::services::style::supports_color())
}

fn render_login_text_with_color_policy(color_enabled: bool) -> String {
    crate::services::style::success_with_color_policy("✓ Authentication succeeded.", color_enabled)
}

fn render_logout_result(deleted: bool, format: AuthFormat) -> Result<String> {
    render_logout_result_with_color_policy(
        deleted,
        format,
        crate::services::style::supports_color(),
    )
}

fn render_logout_result_with_color_policy(
    deleted: bool,
    format: AuthFormat,
    color_enabled: bool,
) -> Result<String> {
    match format {
        AuthFormat::Text => Ok(if deleted {
            crate::services::style::success_with_color_policy("Logged out", color_enabled)
        } else {
            value("No user logged in")
        }),
        AuthFormat::Json => serde_json::to_string_pretty(&json!({
            "status": "ok",
            "command": NAME,
            "subcommand": "logout",
            "authenticated": false,
            "credentials_removed": deleted,
        }))
        .context("failed to serialize auth logout report to JSON. Try: rerun 'sce auth logout --format json'."),
    }
}

fn render_unauthenticated_whoami(format: AuthFormat) -> Result<String> {
    render_unauthenticated_whoami_with_color_policy(
        format,
        crate::services::style::supports_color(),
    )
}

fn render_unauthenticated_whoami_with_color_policy(
    format: AuthFormat,
    color_enabled: bool,
) -> Result<String> {
    match format {
        AuthFormat::Text => Ok(format!(
            "You are not logged in. Please log in using the {} command.",
            crate::services::style::success_with_color_policy("sce auth login", color_enabled)
        )),
        AuthFormat::Json => serde_json::to_string_pretty(&json!({
            "status": "ok",
            "command": NAME,
            "subcommand": "whoami",
            "authentication_state": "unauthenticated",
            "has_stored_credentials": false,
        }))
        .context("failed to serialize auth whoami report to JSON. Try: rerun 'sce auth whoami --format json'."),
    }
}

fn render_whoami_result(profile: &MeResponse, format: AuthFormat) -> Result<String> {
    match format {
        AuthFormat::Text => {
            let permissions = if profile.authorization.permissions.is_empty() {
                String::from("none")
            } else {
                profile.authorization.permissions.join(", ")
            };

            Ok(format!(
            "{} {}\n{} {}\n{} {}\n{} {}\n{} {}\n{} {}",
            label("Email:"),
            value(&profile.user.email),
            label("First Name:"),
            value(profile.user.first_name.as_deref().unwrap_or("")),
            label("Last Name:"),
            value(profile.user.last_name.as_deref().unwrap_or("")),
            label("Role:"),
            value(profile.authorization.role.as_deref().unwrap_or("none")),
            label("Permissions:"),
            value(&permissions),
            label("Organization Name:"),
            value(
                profile
                    .workspace
                    .as_ref()
                    .map_or("none", |workspace| workspace.name.as_str()),
            ),
            ))
        }
        AuthFormat::Json => serde_json::to_string_pretty(&json!({
            "status": "ok",
            "command": NAME,
            "subcommand": "whoami",
            "user": {
                "email": profile.user.email,
                "first_name": profile.user.first_name,
                "last_name": profile.user.last_name,
            },
            "authorization": {
                "role": profile.authorization.role,
                "permissions": profile.authorization.permissions,
            },
            "workspace": profile.workspace.as_ref().map(|workspace| json!({
                "name": workspace.name,
            })),
        }))
        .context("failed to serialize auth whoami report to JSON. Try: rerun 'sce auth whoami --format json'."),
    }
}

fn map_whoami_control_plane_error(error: &ControlPlaneError) -> CliError {
    let user_error = if error.is_authentication_failure() {
        UserError::NotAuthenticated
    } else if let Some(failure) = error.storage_failure() {
        UserError::AuthStorageUnavailable(failure)
    } else {
        UserError::UnexpectedFailure
    };

    CliError::user_with_source(
        user_error,
        anyhow!("failed to fetch authenticated user information from the Control Plane: {error}"),
    )
}

fn auth_storage_error(error: TokenStorageError) -> CliError {
    CliError::user_with_source(UserError::AuthStorageUnavailable(error.failure()), error)
}

fn login_storage_error(error: TokenStorageError) -> CliError {
    CliError::user_with_source(
        UserError::LoginAuthStorageUnavailable(error.failure()),
        error,
    )
}

fn unexpected_auth_command_error(error: anyhow::Error) -> CliError {
    CliError::user_with_source(UserError::UnexpectedFailure, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_storage_errors_carry_login_specific_guidance() {
        for (error, failure) in [
            (
                TokenStorageError::Database("failed".to_string()),
                AuthStorageFailure::Database,
            ),
            (
                TokenStorageError::CredentialAccessUnavailable,
                AuthStorageFailure::CredentialAccess,
            ),
        ] {
            assert_login_storage_guidance(&login_storage_error(error), failure);
        }
    }

    fn assert_login_storage_guidance(error: &CliError, failure: AuthStorageFailure) {
        let CliError::User {
            error: user_error, ..
        } = error
        else {
            panic!("expected a user-facing storage error");
        };
        assert_eq!(*user_error, UserError::LoginAuthStorageUnavailable(failure));
        assert_eq!(user_error.key(), "auth.storage_unavailable");
        assert_eq!(error.class().exit_code(), 4);
        let message = error
            .to_string()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        assert!(!message.contains("Retry the original command"));
        let keychain_guidance = message.contains("encryption key");
        assert_eq!(
            keychain_guidance,
            failure == AuthStorageFailure::CredentialAccess
        );
        if keychain_guidance {
            assert!(message.contains("Running login again does not help until"));
            assert!(!message.contains("Run `sce auth login` in an interactive terminal."));
        }
    }

    fn device_auth_result() -> DeviceAuthFlowResult {
        DeviceAuthFlowResult {
            authorization: auth::DeviceAuthorizationResponse {
                device_code: "device-code".to_string(),
                user_code: "ABCD-EFGH".to_string(),
                verification_uri: "https://example.test/verify".to_string(),
                verification_uri_complete: None,
                expires_in: 600,
                interval: Some(1),
            },
            stored_tokens: StoredTokens {
                access_token: "workos-access".to_string(),
                token_type: "Bearer".to_string(),
                expires_in: 3600,
                refresh_token: "workos-refresh".to_string(),
                scope: None,
                stored_at_unix_seconds: 100,
            },
        }
    }

    fn stored_tokens() -> StoredTokens {
        device_auth_result().stored_tokens
    }

    #[tokio::test]
    async fn missing_stored_credentials_use_device_login_result() {
        let output = run_login_with_stored_credentials(
            AuthFormat::Text,
            None,
            |_stored| async { unreachable!("there are no stored credentials") },
            |_format| async { Ok("device-login-complete".to_string()) },
        )
        .await
        .expect("device login should succeed");

        assert_eq!(output, "device-login-complete");
    }

    #[tokio::test]
    async fn renewed_stored_credentials_skip_device_login() {
        let output = run_login_with_stored_credentials(
            AuthFormat::Json,
            Some(stored_tokens()),
            |stored| async move { Ok(Some(stored)) },
            |_format| async { unreachable!("renewed credentials skip device login") },
        )
        .await
        .expect("renewal should succeed");

        let report: serde_json::Value = serde_json::from_str(&output).unwrap();
        assert_eq!(report["renewed"], json!(true));
        assert!(!output.contains("workos-access"));
        assert!(!output.contains("workos-refresh"));
    }

    #[test]
    fn login_reports_workos_authentication_only() {
        assert_eq!(
            render_login_text_with_color_policy(false),
            "✓ Authentication succeeded."
        );

        let device = render_login_result(&device_auth_result(), AuthFormat::Json)
            .expect("device JSON login output should render");
        let renewed = render_login_refresh_result(&stored_tokens(), AuthFormat::Json)
            .expect("renewed JSON login output should render");
        for output in [device, renewed] {
            let report: serde_json::Value = serde_json::from_str(&output).unwrap();
            assert_eq!(report["authenticated"], json!(true));
            assert!(report.get("telemetry_provisioning").is_none());
            assert!(!output.contains("workos-access"));
            assert!(!output.contains("workos-refresh"));
        }
    }
}
