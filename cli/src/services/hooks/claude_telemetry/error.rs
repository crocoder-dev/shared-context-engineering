use std::fmt;

use super::observe::ObserveError;
use super::preflight::LegacySettingsStatus;
use super::sender::SendError;

#[derive(Debug)]
pub enum TelemetryError {
    InvalidPayload(&'static str),
    NotActivated,
    NoRepository,
    LegacySettings(LegacySettingsStatus),
    PolicyUnavailable,
    TelemetryDisabled,
    RepositoryUnidentified,
    CredentialUnavailable,
    MissingTranscriptPath,
    Observe(ObserveError),
    Send(SendError),
}

impl fmt::Display for TelemetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPayload(reason) => write!(f, "invalid hook payload: {reason}"),
            Self::NotActivated => {
                write!(f, "hook invocation lacks the telemetry activation marker")
            }
            Self::NoRepository => write!(f, "project directory is not inside a Git repository"),
            Self::LegacySettings(status) => {
                write!(
                    f,
                    "legacy Claude telemetry settings block export: {status:?}"
                )
            }
            Self::PolicyUnavailable => write!(f, "access policy could not be resolved"),
            Self::TelemetryDisabled => write!(f, "telemetry is disabled by access policy"),
            Self::RepositoryUnidentified => write!(f, "repository identity could not be resolved"),
            Self::CredentialUnavailable => {
                write!(f, "no repository-bound telemetry credential is available")
            }
            Self::MissingTranscriptPath => write!(f, "hook payload has no transcript path"),
            Self::Observe(error) => write!(f, "{error}"),
            Self::Send(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for TelemetryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Observe(error) => Some(error),
            Self::Send(error) => Some(error),
            _ => None,
        }
    }
}

impl From<ObserveError> for TelemetryError {
    fn from(error: ObserveError) -> Self {
        Self::Observe(error)
    }
}

impl From<SendError> for TelemetryError {
    fn from(error: SendError) -> Self {
        Self::Send(error)
    }
}
