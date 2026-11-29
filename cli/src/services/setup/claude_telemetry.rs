use std::{
    env, fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

use super::atomic_write::write_atomically;
use super::config_merge::{
    remove_claude_telemetry_settings, settings_configure_claude_telemetry,
    ClaudeTelemetryRemovalMerge, ClaudeTelemetrySkipReason,
};
use crate::services::hooks::claude_telemetry::preflight::LegacySettingsStatus;
use crate::services::hooks::claude_telemetry::production::production_legacy_settings_status;

const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
const CLAUDE_SETTINGS_FILE_NAME: &str = "settings.json";
const CLAUDE_USER_DIR_NAME: &str = ".claude";
const LINUX_MANAGED_SETTINGS_PATH: &str = "/etc/claude-code/managed-settings.json";
const MACOS_MANAGED_SETTINGS_PATH: &str =
    "/Library/Application Support/ClaudeCode/managed-settings.json";

const LINE_PREFIX: &str = "Claude telemetry:";
const REMOVED_TEXT: &str =
    "removed SCE-managed native telemetry settings from user-level Claude settings";
const PRESERVED_TEXT: &str = "left user-level Claude settings";
const PRESERVED_MODIFIED_TEXT: &str =
    "unchanged; SCE-managed native telemetry settings were modified";
const PRESERVED_HELPER_MISSING_TEXT: &str =
    "unchanged; they set the SCE OTLP endpoint without the SCE headers helper.";
const PRESERVED_INVALID_TEXT: &str =
    "unchanged; they could not be parsed. Fix the file, then rerun 'sce setup'.";
const PRESERVED_SYMLINK_TEXT: &str =
    "unchanged; the file is a symlink. Remove the SCE telemetry entries from its source directly (for example Nix or Home Manager).";
const PRESERVED_READ_ONLY_TEXT: &str =
    "unchanged; the file is read-only. Remove the SCE telemetry entries manually.";
const MANUAL_REMOVAL_TEXT: &str = "Remove the SCE telemetry entries manually.";
const FAILED_TEXT: &str =
    "did not remove SCE-managed native telemetry settings from user-level Claude settings";
pub(super) const CONCURRENT_MODIFICATION_TEXT: &str =
    "the file changed while setup was updating it; rerun 'sce setup'";
const READ_FAILED_TEXT: &str = "the file could not be read";
const WRITE_FAILED_TEXT: &str = "the file could not be replaced";
const MANAGED_NOTE_LINE: &str =
    "Claude telemetry: managed Claude settings also configure telemetry; SCE does not change them.";
pub(crate) const RESTART_PREREQUISITE_TEXT: &str = "Close every Claude process that shares these settings (including IDE, headless, and background sessions, and each CLAUDE_CONFIG_DIR profile) before resuming: a running Claude keeps its native exporter and any token it already holds until it exits.";
const READY_TEXT: &str = "ready; Claude hooks report SCE telemetry directly, and no SCE native telemetry settings remain.";

pub(crate) fn resolve_claude_settings_path() -> Option<PathBuf> {
    if let Some(dir) = env::var_os(CLAUDE_CONFIG_DIR_ENV).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(dir).join(CLAUDE_SETTINGS_FILE_NAME));
    }
    dirs::home_dir().map(|home| {
        home.join(CLAUDE_USER_DIR_NAME)
            .join(CLAUDE_SETTINGS_FILE_NAME)
    })
}

pub(crate) fn managed_claude_settings_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from(MACOS_MANAGED_SETTINGS_PATH)
    } else {
        PathBuf::from(LINUX_MANAGED_SETTINGS_PATH)
    }
}

pub(crate) fn legacy_settings_summary(status: LegacySettingsStatus) -> &'static str {
    match status {
        LegacySettingsStatus::Clean => "no visible legacy SCE native telemetry settings",
        LegacySettingsStatus::VisibleHelper => {
            "Claude settings still configure 'sce auth telemetry-headers' as otelHeadersHelper"
        }
        LegacySettingsStatus::VisibleCollectorEndpoint => {
            "Claude settings still point an OTLP endpoint at the SCE collector"
        }
        LegacySettingsStatus::PathUnavailable => "the Claude settings path could not be resolved",
        LegacySettingsStatus::Unreadable => "Claude settings could not be read",
        LegacySettingsStatus::Malformed => "Claude settings could not be parsed",
        LegacySettingsStatus::Oversized => "Claude settings are larger than the supported size",
    }
}

pub(crate) fn legacy_settings_remediation(status: LegacySettingsStatus) -> &'static str {
    match status {
        LegacySettingsStatus::Clean => "No action is required.",
        LegacySettingsStatus::VisibleHelper | LegacySettingsStatus::VisibleCollectorEndpoint => {
            "Close all Claude processes, run 'sce setup' (or 'sce doctor --fix') for this profile, and remove any remaining entries manually at their source. Managed settings are never modified."
        }
        LegacySettingsStatus::PathUnavailable => {
            "Set CLAUDE_CONFIG_DIR or HOME, then rerun 'sce setup'."
        }
        LegacySettingsStatus::Unreadable
        | LegacySettingsStatus::Malformed
        | LegacySettingsStatus::Oversized => {
            "Fix the settings file (user and managed settings are both checked), then rerun 'sce setup'."
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ClaudeTelemetryMigration {
    pub(crate) removal: Option<ClaudeTelemetryRemovalReport>,
    pub(crate) status: LegacySettingsStatus,
}

pub(crate) fn migrate_claude_telemetry(
    settings_path: Option<&Path>,
    managed_settings_path: &Path,
) -> ClaudeTelemetryMigration {
    let removal = settings_path
        .map(|settings_path| remove_claude_telemetry(settings_path, managed_settings_path));
    ClaudeTelemetryMigration {
        removal,
        status: production_legacy_settings_status(settings_path, managed_settings_path),
    }
}

pub(crate) fn format_claude_telemetry_migration_report(
    migration: &ClaudeTelemetryMigration,
) -> String {
    let removed = migration
        .removal
        .as_ref()
        .is_some_and(|report| report.outcome == ClaudeTelemetryRemovalOutcome::Removed);
    let mut lines = Vec::new();
    if let Some(line) = migration
        .removal
        .as_ref()
        .and_then(format_claude_telemetry_removal_report)
    {
        lines.push(line);
    }
    if migration.status.is_clean() {
        lines.push(format!("{LINE_PREFIX} {READY_TEXT}"));
        if removed {
            lines.push(format!("{LINE_PREFIX} {RESTART_PREREQUISITE_TEXT}"));
        }
    } else {
        lines.push(format!(
            "{LINE_PREFIX} not ready; {}, so reconstructed telemetry stays off. {} {RESTART_PREREQUISITE_TEXT}",
            legacy_settings_summary(migration.status),
            legacy_settings_remediation(migration.status),
        ));
    }
    lines.join("\n")
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum ClaudeTelemetryRemovalOutcome {
    Removed,
    NotInstalled,
    PreservedModified(ClaudeTelemetrySkipReason),
    PreservedHelperMissing,
    PreservedInvalid,
    PreservedSymlink,
    PreservedReadOnly,
    Failed(String),
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) struct ClaudeTelemetryRemovalReport {
    pub(crate) settings_path: PathBuf,
    pub(crate) outcome: ClaudeTelemetryRemovalOutcome,
    pub(crate) managed_configures_telemetry: bool,
}

pub(crate) fn remove_claude_telemetry(
    settings_path: &Path,
    managed_settings_path: &Path,
) -> ClaudeTelemetryRemovalReport {
    remove_claude_telemetry_with(settings_path, managed_settings_path, |path| fs::read(path))
}

pub(super) fn remove_claude_telemetry_with<R>(
    settings_path: &Path,
    managed_settings_path: &Path,
    reread: R,
) -> ClaudeTelemetryRemovalReport
where
    R: FnOnce(&Path) -> std::io::Result<Vec<u8>>,
{
    let managed_configures_telemetry = read_optional(managed_settings_path)
        .ok()
        .flatten()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .is_some_and(|managed| settings_configure_claude_telemetry(&managed));
    ClaudeTelemetryRemovalReport {
        settings_path: settings_path.to_path_buf(),
        outcome: removal_outcome(settings_path, reread),
        managed_configures_telemetry,
    }
}

fn removal_outcome<R>(settings_path: &Path, reread: R) -> ClaudeTelemetryRemovalOutcome
where
    R: FnOnce(&Path) -> std::io::Result<Vec<u8>>,
{
    let original = match fs::read(settings_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ClaudeTelemetryRemovalOutcome::NotInstalled;
        }
        Err(error) => {
            return ClaudeTelemetryRemovalOutcome::Failed(format!("{READ_FAILED_TEXT}: {error}"));
        }
    };
    let source_path = settings_path.display().to_string();

    let bytes = match remove_claude_telemetry_settings(Some(&original), &source_path) {
        Err(_) => return ClaudeTelemetryRemovalOutcome::PreservedInvalid,
        Ok(ClaudeTelemetryRemovalMerge::NotInstalled) => {
            return ClaudeTelemetryRemovalOutcome::NotInstalled;
        }
        Ok(ClaudeTelemetryRemovalMerge::Modified(reason)) => {
            return ClaudeTelemetryRemovalOutcome::PreservedModified(reason);
        }
        Ok(ClaudeTelemetryRemovalMerge::HelperMissing) => {
            return ClaudeTelemetryRemovalOutcome::PreservedHelperMissing;
        }
        Ok(ClaudeTelemetryRemovalMerge::Removed(bytes)) => bytes,
    };

    let metadata = match fs::symlink_metadata(settings_path) {
        Ok(metadata) => metadata,
        Err(error) => {
            return ClaudeTelemetryRemovalOutcome::Failed(format!("{READ_FAILED_TEXT}: {error}"));
        }
    };
    if metadata.file_type().is_symlink() {
        return ClaudeTelemetryRemovalOutcome::PreservedSymlink;
    }
    if is_read_only(&metadata) {
        return ClaudeTelemetryRemovalOutcome::PreservedReadOnly;
    }
    match reread(settings_path) {
        Ok(current) if current == original => {}
        Ok(_) => {
            return ClaudeTelemetryRemovalOutcome::Failed(CONCURRENT_MODIFICATION_TEXT.to_string());
        }
        Err(error) => {
            return ClaudeTelemetryRemovalOutcome::Failed(format!("{READ_FAILED_TEXT}: {error}"));
        }
    }

    match write_atomically(settings_path, &bytes) {
        Ok(()) => ClaudeTelemetryRemovalOutcome::Removed,
        Err(error) => {
            ClaudeTelemetryRemovalOutcome::Failed(format!("{WRITE_FAILED_TEXT}: {error:#}"))
        }
    }
}

#[cfg(unix)]
fn is_read_only(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;

    metadata.permissions().mode() & 0o200 == 0
}

#[cfg(not(unix))]
fn is_read_only(metadata: &fs::Metadata) -> bool {
    metadata.permissions().readonly()
}

pub(crate) fn format_claude_telemetry_removal_report(
    report: &ClaudeTelemetryRemovalReport,
) -> Option<String> {
    let path = report.settings_path.display();
    let line = match &report.outcome {
        ClaudeTelemetryRemovalOutcome::Removed => {
            format!("{LINE_PREFIX} {REMOVED_TEXT} '{path}'.")
        }
        ClaudeTelemetryRemovalOutcome::NotInstalled => return None,
        ClaudeTelemetryRemovalOutcome::PreservedModified(reason) => format!(
            "{LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_MODIFIED_TEXT} ({}). {MANUAL_REMOVAL_TEXT}",
            modified_reason_text(*reason)
        ),
        ClaudeTelemetryRemovalOutcome::PreservedHelperMissing => format!(
            "{LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_HELPER_MISSING_TEXT} {MANUAL_REMOVAL_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::PreservedInvalid => format!(
            "{LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_INVALID_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::PreservedSymlink => format!(
            "{LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_SYMLINK_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::PreservedReadOnly => format!(
            "{LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_READ_ONLY_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::Failed(detail) => format!(
            "{LINE_PREFIX} {FAILED_TEXT} '{path}'; {detail}. {MANUAL_REMOVAL_TEXT}"
        ),
    };
    if report.managed_configures_telemetry {
        Some(format!("{line}\n{MANAGED_NOTE_LINE}"))
    } else {
        Some(line)
    }
}

fn modified_reason_text(reason: ClaudeTelemetrySkipReason) -> &'static str {
    match reason {
        ClaudeTelemetrySkipReason::UserHelperPresent => "different otelHeadersHelper",
        ClaudeTelemetrySkipReason::TelemetryDisabled => "telemetry or tracing disabled",
        ClaudeTelemetrySkipReason::PrivacySettingConflict => {
            "repository attributes or tool details opted out"
        }
        ClaudeTelemetrySkipReason::ConflictingEndpoint => "different OTLP endpoint",
        ClaudeTelemetrySkipReason::ConflictingHeaders => "OTLP headers defined",
        ClaudeTelemetrySkipReason::ConflictingProtocol => "different OTLP protocol",
        ClaudeTelemetrySkipReason::ConflictingExporter => "different telemetry exporter",
        ClaudeTelemetrySkipReason::ConflictingHelperSetting => {
            "different headers helper refresh interval"
        }
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("Failed to read '{}'", path.display())),
    }
}
