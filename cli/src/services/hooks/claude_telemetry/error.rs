use std::fmt;
use std::io;
use std::path::PathBuf;

use reqwest::header::InvalidHeaderValue;

#[derive(Debug)]
pub(crate) enum TelemetryError {
    InvalidPayload(&'static str),
    NoRepository,
    PolicyUnavailable,
    TelemetryDisabled,
    RepositoryUnidentified,
    CredentialUnavailable,
    Invalidated,
    Checkpoint(CheckpointError),
    Export(ExportError),
}

#[derive(Debug)]
pub(crate) enum CheckpointError {
    InvalidSessionId,
    LockTimedOut,
    Io { path: PathBuf, source: io::Error },
}

#[derive(Debug)]
pub(crate) enum ExportError {
    Authorization(InvalidHeaderValue),
    Transport(reqwest::Error),
    Status(u16),
    InvalidResponse(prost::DecodeError),
    PartiallyRejected(i64),
    TimedOut,
}

impl fmt::Display for TelemetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPayload(reason) => write!(f, "invalid hook payload: {reason}"),
            Self::NoRepository => write!(f, "project directory is not inside a Git repository"),
            Self::PolicyUnavailable => write!(f, "access policy could not be resolved"),
            Self::TelemetryDisabled => write!(f, "telemetry is disabled by access policy"),
            Self::RepositoryUnidentified => write!(f, "repository identity could not be resolved"),
            Self::CredentialUnavailable => {
                write!(f, "no repository-bound telemetry credential is available")
            }
            Self::Invalidated => write!(
                f,
                "collection was invalidated by a concurrent unauthorized hook"
            ),
            Self::Checkpoint(error) => write!(f, "{error}"),
            Self::Export(error) => write!(f, "{error}"),
        }
    }
}

impl fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSessionId => write!(f, "Claude session id is not a safe state key"),
            Self::LockTimedOut => write!(f, "timed out waiting for the collection state lock"),
            Self::Io { path, source } => write!(
                f,
                "collection state I/O failed for '{}': {source}",
                path.display()
            ),
        }
    }
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Authorization(_) => write!(f, "bearer token is not a valid header value"),
            Self::Transport(error) => write!(f, "observation export failed: {error}"),
            Self::Status(status) => write!(f, "observation export returned HTTP {status}"),
            Self::InvalidResponse(_) => write!(f, "observation export response is not OTLP"),
            Self::PartiallyRejected(count) => {
                write!(f, "collector rejected {count} observation(s)")
            }
            Self::TimedOut => write!(f, "observation export exceeded its time budget"),
        }
    }
}

impl std::error::Error for TelemetryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Checkpoint(error) => Some(error),
            Self::Export(error) => Some(error),
            _ => None,
        }
    }
}

impl std::error::Error for CheckpointError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::InvalidSessionId | Self::LockTimedOut => None,
        }
    }
}

impl std::error::Error for ExportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Authorization(error) => Some(error),
            Self::Transport(error) => Some(error),
            Self::InvalidResponse(error) => Some(error),
            Self::Status(_) | Self::PartiallyRejected(_) | Self::TimedOut => None,
        }
    }
}

impl From<CheckpointError> for TelemetryError {
    fn from(error: CheckpointError) -> Self {
        Self::Checkpoint(error)
    }
}

impl From<ExportError> for TelemetryError {
    fn from(error: ExportError) -> Self {
        Self::Export(error)
    }
}
