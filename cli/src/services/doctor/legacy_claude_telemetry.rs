use std::path::PathBuf;

use crate::services::hooks::claude_telemetry::preflight::LegacySettingsStatus;
use crate::services::hooks::claude_telemetry::production::production_legacy_settings_status;
use crate::services::lifecycle::HealthProblem;
use crate::services::setup::claude_telemetry::{
    format_claude_telemetry_removal_report, legacy_settings_remediation, legacy_settings_summary,
    managed_claude_settings_path, remove_claude_telemetry, resolve_claude_settings_path,
    ClaudeTelemetryRemovalOutcome, RESTART_PREREQUISITE_TEXT,
};

use super::types::{
    DoctorFixResultRecord, DoctorProblem, FixResult, ProblemCategory, ProblemFixability,
    ProblemKind, ProblemSeverity,
};

const NEXT_ACTION_FIX: &str = "doctor_fix";
const NEXT_ACTION_MANUAL_STEPS: &str = "manual_steps";
const REPORT_IMPACT: &str =
    "Reconstructed Claude telemetry stays off until the legacy settings are gone.";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ClaudeSettingsLocations {
    pub(super) user: Option<PathBuf>,
    pub(super) managed: PathBuf,
}

impl ClaudeSettingsLocations {
    pub(super) fn from_environment() -> Self {
        Self {
            user: resolve_claude_settings_path(),
            managed: managed_claude_settings_path(),
        }
    }

    pub(super) fn status(&self) -> LegacySettingsStatus {
        production_legacy_settings_status(self.user.as_deref(), &self.managed)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RemovalAttempt {
    NotAttempted,
    Attempted,
}

pub(super) fn problem(
    status: LegacySettingsStatus,
    attempt: RemovalAttempt,
) -> Option<DoctorProblem> {
    if status.is_clean() {
        return None;
    }
    let removable = matches!(
        status,
        LegacySettingsStatus::VisibleHelper | LegacySettingsStatus::VisibleCollectorEndpoint
    ) && attempt == RemovalAttempt::NotAttempted;
    let (fixability, next_action) = if removable {
        (ProblemFixability::AutoFixable, NEXT_ACTION_FIX)
    } else {
        (ProblemFixability::ManualOnly, NEXT_ACTION_MANUAL_STEPS)
    };
    Some(DoctorProblem {
        health: HealthProblem {
            kind: ProblemKind::LegacyClaudeTelemetrySettings,
            category: ProblemCategory::GlobalState,
            severity: ProblemSeverity::Error,
            fixability,
            summary: format!(
                "Claude telemetry is not ready: {}. {REPORT_IMPACT}",
                legacy_settings_summary(status)
            ),
            remediation: format!(
                "{} {RESTART_PREREQUISITE_TEXT}",
                legacy_settings_remediation(status)
            ),
            next_action,
        },
        scope: None,
        mutation_scope_target: None,
    })
}

pub(super) fn fix(locations: &ClaudeSettingsLocations) -> Option<DoctorFixResultRecord> {
    let user = locations.user.as_deref()?;
    let report = remove_claude_telemetry(user, &locations.managed);
    let detail = format_claude_telemetry_removal_report(&report)?;
    let outcome = match report.outcome {
        ClaudeTelemetryRemovalOutcome::Removed => FixResult::Fixed,
        ClaudeTelemetryRemovalOutcome::Failed(_) => FixResult::Failed,
        _ => FixResult::Manual,
    };
    let detail = if outcome == FixResult::Fixed {
        format!("{detail} {RESTART_PREREQUISITE_TEXT}")
    } else {
        detail
    };
    Some(DoctorFixResultRecord {
        category: ProblemCategory::GlobalState,
        outcome,
        detail,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::services::setup::config_merge::legacy_native_settings;

    fn locations(dir: &std::path::Path) -> ClaudeSettingsLocations {
        ClaudeSettingsLocations {
            user: Some(dir.join("settings.json")),
            managed: dir.join("managed.json"),
        }
    }

    fn legacy_bytes() -> Vec<u8> {
        serde_json::to_vec(&legacy_native_settings(
            serde_json::json!({"model": "opus"}),
        ))
        .unwrap()
    }

    #[test]
    fn clean_profile_has_no_problem_and_no_fix() {
        let dir = tempfile::tempdir().unwrap();
        let locations = locations(dir.path());

        assert!(problem(locations.status(), RemovalAttempt::NotAttempted).is_none());
        assert!(fix(&locations).is_none());
    }

    #[test]
    fn visible_legacy_settings_are_an_auto_fixable_not_ready_error() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), legacy_bytes()).unwrap();
        let locations = locations(dir.path());

        let found = problem(locations.status(), RemovalAttempt::NotAttempted).expect("problem");

        assert_eq!(
            found.health.kind,
            ProblemKind::LegacyClaudeTelemetrySettings
        );
        assert_eq!(found.health.severity, ProblemSeverity::Error);
        assert_eq!(found.health.fixability, ProblemFixability::AutoFixable);
        assert!(found.health.remediation.contains(RESTART_PREREQUISITE_TEXT));
    }

    #[test]
    fn fix_removes_only_user_settings_and_reports_the_restart_prerequisite() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, legacy_bytes()).unwrap();
        let locations = locations(dir.path());

        let record = fix(&locations).expect("fix record");

        assert_eq!(record.outcome, FixResult::Fixed);
        assert!(record.detail.contains(RESTART_PREREQUISITE_TEXT));
        assert!(locations.status().is_clean());
        let after: serde_json::Value =
            serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
        assert_eq!(after, serde_json::json!({"model": "opus"}));
    }

    #[test]
    fn managed_settings_are_reported_but_never_changed() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("managed.json"), legacy_bytes()).unwrap();
        let locations = locations(dir.path());

        let found = problem(locations.status(), RemovalAttempt::NotAttempted).expect("problem");
        assert_eq!(found.health.fixability, ProblemFixability::AutoFixable);
        assert!(fix(&locations).is_none());
        assert_eq!(
            fs::read(dir.path().join("managed.json")).unwrap(),
            legacy_bytes()
        );

        let after_attempt =
            problem(locations.status(), RemovalAttempt::Attempted).expect("problem");
        assert_eq!(
            after_attempt.health.fixability,
            ProblemFixability::ManualOnly
        );
    }

    #[test]
    fn unremovable_settings_become_manual_and_stay_byte_identical() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let mut modified = legacy_native_settings(serde_json::json!({}));
        modified["env"]["OTEL_EXPORTER_OTLP_HEADERS"] = serde_json::json!("x=y");
        let original = serde_json::to_vec(&modified).unwrap();
        fs::write(&settings, &original).unwrap();
        let locations = locations(dir.path());

        let record = fix(&locations).expect("fix record");

        assert_eq!(record.outcome, FixResult::Manual);
        assert_eq!(fs::read(&settings).unwrap(), original);
        let remaining = problem(locations.status(), RemovalAttempt::Attempted).expect("problem");
        assert_eq!(remaining.health.fixability, ProblemFixability::ManualOnly);
    }

    #[test]
    fn malformed_settings_are_manual_only_before_any_attempt() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("settings.json"), b"{ not json").unwrap();
        let locations = locations(dir.path());

        let found = problem(locations.status(), RemovalAttempt::NotAttempted).expect("problem");

        assert_eq!(found.health.fixability, ProblemFixability::ManualOnly);
    }
}
