//! Consent and authorization gate for reconstructed Claude telemetry.

use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use sha2::{Digest, Sha256};

use crate::services::config::resolver::{
    resolve_default_global_config_path, resolve_observability_runtime_config_with,
};
use crate::services::default_paths::enclosing_repository_root;
use crate::services::managed_telemetry::claude_helper::repository_id_for;
use crate::services::managed_telemetry::{self, auth_db_present};
use crate::services::telemetry_credential_storage::{self, TelemetryCredential};

use super::error::TelemetryError;
use super::preflight::{classify_legacy_settings, LegacySettingsPaths};
use super::sender::ExportEndpoints;

pub const ACTIVATION_MARKER_ENV: &str = "SCE_CLAUDE_TELEMETRY_HOOK";
const ACTIVATION_MARKER_VALUE: &str = "1";

pub trait CredentialSource {
    fn credential(&self, project_root: &Path) -> impl Future<Output = Option<TelemetryCredential>>;
}

pub struct AuthDbCredentials;

impl CredentialSource for AuthDbCredentials {
    async fn credential(&self, project_root: &Path) -> Option<TelemetryCredential> {
        crate::services::auth_command::authorized_repository_credential_with(
            project_root.to_path_buf(),
            auth_db_present,
            repository_id_for,
            telemetry_credential_storage::load_repository_telemetry_credential,
        )
        .await
    }
}

pub struct TelemetryRuntime<C> {
    pub client: reqwest::Client,
    pub endpoints: ExportEndpoints,
    pub state_root: PathBuf,
    pub activation_marker: Option<String>,
    pub user_settings: Option<PathBuf>,
    pub managed_settings: PathBuf,
    pub global_config: Option<PathBuf>,
    pub credentials: C,
}

pub struct Authorization {
    pub project_root: PathBuf,
    pub repository_id: String,
    pub fingerprint: String,
    pub credential: TelemetryCredential,
}

impl<C: CredentialSource> TelemetryRuntime<C> {
    pub fn activated(&self) -> bool {
        self.activation_marker.as_deref() == Some(ACTIVATION_MARKER_VALUE)
    }

    pub async fn authorize(
        &self,
        project_dir: Option<&str>,
    ) -> Result<Authorization, TelemetryError> {
        if !self.activated() {
            return Err(TelemetryError::NotActivated);
        }
        let project_dir = project_dir.ok_or(TelemetryError::NoRepository)?;
        let project_root = enclosing_repository_root(Path::new(project_dir))
            .ok_or(TelemetryError::NoRepository)?
            .to_path_buf();

        let collector_host = self.endpoints.host().ok_or(TelemetryError::NotActivated)?;
        let legacy = classify_legacy_settings(
            &LegacySettingsPaths {
                user: self.user_settings.as_deref(),
                managed: &self.managed_settings,
            },
            &collector_host,
        );
        if !legacy.is_clean() {
            return Err(TelemetryError::LegacySettings(legacy));
        }

        let policy = self.resolve_policy(&project_root)?;
        if !policy.enabled {
            return Err(TelemetryError::TelemetryDisabled);
        }
        let repository_id =
            repository_id_for(&project_root).ok_or(TelemetryError::RepositoryUnidentified)?;
        let credential = self
            .credentials
            .credential(&project_root)
            .await
            .ok_or(TelemetryError::CredentialUnavailable)?;
        let fingerprint = fingerprint(&repository_id, &credential, &policy.files);
        Ok(Authorization {
            project_root,
            repository_id,
            fingerprint,
            credential,
        })
    }

    pub async fn recheck(
        &self,
        authorization: &Authorization,
    ) -> Result<managed_telemetry::ManagedBearerToken, TelemetryError> {
        let credential = self
            .credentials
            .credential(&authorization.project_root)
            .await
            .ok_or(TelemetryError::CredentialUnavailable)?;
        match managed_telemetry::select_mode(Some(credential), current_unix_seconds()) {
            managed_telemetry::ManagedTelemetryMode::Managed { bearer, .. } => Ok(bearer),
            managed_telemetry::ManagedTelemetryMode::Noop => {
                Err(TelemetryError::CredentialUnavailable)
            }
        }
    }

    fn resolve_policy(&self, project_root: &Path) -> Result<PolicyView, TelemetryError> {
        let resolved = match &self.global_config {
            Some(global) => resolve_observability_runtime_config_with(
                project_root,
                |_| None,
                |path| Ok(fs::read_to_string(path)?),
                Path::exists,
                || Ok(global.clone()),
            ),
            None => resolve_observability_runtime_config_with(
                project_root,
                |key| std::env::var(key).ok(),
                |path| Ok(fs::read_to_string(path)?),
                Path::exists,
                resolve_default_global_config_path,
            ),
        }
        .map_err(|_| TelemetryError::PolicyUnavailable)?;
        if !resolved.validation_errors.is_empty() {
            return Err(TelemetryError::PolicyUnavailable);
        }
        Ok(PolicyView {
            enabled: resolved.access_policy.telemetry_enabled(),
            files: resolved
                .loaded_config_paths
                .iter()
                .map(|loaded| loaded.path.clone())
                .collect(),
        })
    }
}

struct PolicyView {
    enabled: bool,
    files: Vec<PathBuf>,
}

pub fn current_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn fingerprint(repository_id: &str, credential: &TelemetryCredential, files: &[PathBuf]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"repository\0");
    hasher.update(repository_id.as_bytes());
    hasher.update(b"\0binding\0");
    hasher.update(credential.identity.workspace_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(credential.identity.user_id.as_bytes());
    let mut files: Vec<&PathBuf> = files.iter().collect();
    files.sort();
    for file in files {
        hasher.update(b"\0config\0");
        hasher.update(file.to_string_lossy().as_bytes());
        match fs::metadata(file) {
            Ok(metadata) => {
                let mtime = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |elapsed| elapsed.as_nanos());
                hasher.update(format!("\0{}\0{mtime}", metadata.len()).as_bytes());
            }
            Err(_) => hasher.update(b"\0missing"),
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
