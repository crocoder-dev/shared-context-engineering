//! Production wiring for reconstructed Claude telemetry.

use std::path::Path;

use crate::services::default_paths::resolve_state_data_root;
use crate::services::setup::claude_telemetry::{
    managed_claude_settings_path, resolve_claude_settings_path,
};

use super::gate::{AuthDbCredentials, TelemetryRuntime, ACTIVATION_MARKER_ENV};
use super::preflight::{classify_legacy_settings, LegacySettingsPaths, LegacySettingsStatus};
use super::sender::{pinned_client, ExportEndpoints};

/// Builds the runtime that exports to the pinned managed collector. Returns
/// `None` when the process-local prerequisites cannot be resolved, in which
/// case the hook performs no telemetry work.
pub fn production_runtime() -> Option<TelemetryRuntime<AuthDbCredentials>> {
    production_runtime_with(std::env::var(ACTIVATION_MARKER_ENV).ok())
}

fn production_runtime_with(
    activation_marker: Option<String>,
) -> Option<TelemetryRuntime<AuthDbCredentials>> {
    Some(TelemetryRuntime {
        client: pinned_client().ok()?,
        endpoints: ExportEndpoints::managed(),
        state_root: resolve_state_data_root().ok()?,
        activation_marker,
        user_settings: resolve_claude_settings_path(),
        managed_settings: managed_claude_settings_path(),
        global_config: None,
        credentials: AuthDbCredentials,
    })
}

/// Classifies the visible legacy settings surfaces against the pinned managed
/// collector host, using the same classifier as the runtime gate.
pub fn production_legacy_settings_status(
    user: Option<&Path>,
    managed: &Path,
) -> LegacySettingsStatus {
    let Some(host) = ExportEndpoints::managed().host() else {
        return LegacySettingsStatus::PathUnavailable;
    };
    classify_legacy_settings(&LegacySettingsPaths { user, managed }, &host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::managed_telemetry::{
        MANAGED_OTLP_METRICS_ENDPOINT, MANAGED_OTLP_TRACES_ENDPOINT,
    };

    #[test]
    fn production_runtime_exports_only_to_the_pinned_managed_collector() {
        let runtime = production_runtime_with(Some("1".to_string())).expect("runtime");

        assert_eq!(runtime.endpoints.traces, MANAGED_OTLP_TRACES_ENDPOINT);
        assert_eq!(runtime.endpoints.metrics, MANAGED_OTLP_METRICS_ENDPOINT);
        assert_eq!(runtime.endpoints, ExportEndpoints::managed());
        assert!(runtime.global_config.is_none());
        assert!(runtime.activated());
    }

    #[test]
    fn production_runtime_is_inactive_without_the_generated_hook_marker() {
        for marker in [None, Some("0".to_string()), Some(String::new())] {
            let runtime = production_runtime_with(marker).expect("runtime");
            assert!(!runtime.activated());
        }
    }

    #[tokio::test]
    async fn unmarked_production_invocation_is_refused_before_any_repository_work() {
        let runtime = production_runtime_with(None).expect("runtime");

        let error = runtime
            .authorize(Some("/definitely/not/a/repository"))
            .await
            .err()
            .expect("refused");

        assert!(matches!(
            error,
            super::super::error::TelemetryError::NotActivated
        ));
    }

    #[test]
    fn legacy_status_uses_the_managed_collector_host() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let managed = dir.path().join("managed.json");
        std::fs::write(
            &settings,
            format!(
                r#"{{"env":{{"OTEL_EXPORTER_OTLP_ENDPOINT":"{}"}}}}"#,
                crate::services::managed_telemetry::MANAGED_OTLP_ENDPOINT
            ),
        )
        .unwrap();

        assert_eq!(
            production_legacy_settings_status(Some(&settings), &managed),
            LegacySettingsStatus::VisibleCollectorEndpoint
        );
        std::fs::write(
            &settings,
            r#"{"env":{"OTEL_EXPORTER_OTLP_ENDPOINT":"http://localhost:4318"}}"#,
        )
        .unwrap();
        assert!(production_legacy_settings_status(Some(&settings), &managed).is_clean());
    }
}
