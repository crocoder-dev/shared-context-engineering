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

const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
const CLAUDE_SETTINGS_FILE_NAME: &str = "settings.json";
const CLAUDE_USER_DIR_NAME: &str = ".claude";
const LINUX_MANAGED_SETTINGS_PATH: &str = "/etc/claude-code/managed-settings.json";
const MACOS_MANAGED_SETTINGS_PATH: &str =
    "/Library/Application Support/ClaudeCode/managed-settings.json";

const REMOVAL_LINE_PREFIX: &str = "Claude telemetry:";
const REMOVED_TEXT: &str =
    "removed retired SCE-managed native telemetry settings from user-level Claude settings";
const PRESERVED_TEXT: &str = "left user-level Claude settings";
const PRESERVED_MODIFIED_TEXT: &str = "unchanged; SCE-managed telemetry settings were modified";
const PRESERVED_HELPER_MISSING_TEXT: &str =
    "unchanged; they set the SCE OTLP endpoint without the SCE headers helper.";
const PRESERVED_INVALID_TEXT: &str =
    "unchanged; they could not be parsed. Fix the file, then rerun 'sce setup'.";
const PRESERVED_SYMLINK_TEXT: &str =
    "unchanged; the file is a symlink. Remove the SCE telemetry entries from its source directly (for example Nix or Home Manager).";
const PRESERVED_READ_ONLY_TEXT: &str =
    "unchanged; the file is read-only. Remove the SCE telemetry entries manually.";
const MANUAL_REMOVAL_TEXT: &str = "Remove the SCE telemetry entries manually.";
const RETIRED_TEXT: &str = "SCE no longer configures native Claude telemetry.";
const FAILED_TEXT: &str =
    "did not remove retired SCE-managed native telemetry settings from user-level Claude settings";
const CONCURRENT_MODIFICATION_TEXT: &str =
    "the file changed while setup was updating it; rerun 'sce setup'";
const READ_FAILED_TEXT: &str = "the file could not be read";
const WRITE_FAILED_TEXT: &str = "the file could not be replaced";
const MANAGED_NOTE_LINE: &str =
    "Claude telemetry: managed Claude settings also configure telemetry; SCE does not change them.";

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

pub(crate) fn reconcile_retired_claude_telemetry() -> Option<String> {
    let settings_path = resolve_claude_settings_path()?;
    format_claude_telemetry_removal_report(&remove_claude_telemetry(
        &settings_path,
        &managed_claude_settings_path(),
    ))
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

fn remove_claude_telemetry_with<R>(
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
            format!("{REMOVAL_LINE_PREFIX} {REMOVED_TEXT} '{path}'. {RETIRED_TEXT}")
        }
        ClaudeTelemetryRemovalOutcome::NotInstalled => return None,
        ClaudeTelemetryRemovalOutcome::PreservedModified(reason) => format!(
            "{REMOVAL_LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_MODIFIED_TEXT} ({}). {MANUAL_REMOVAL_TEXT} {RETIRED_TEXT}",
            modified_reason_text(*reason)
        ),
        ClaudeTelemetryRemovalOutcome::PreservedHelperMissing => format!(
            "{REMOVAL_LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_HELPER_MISSING_TEXT} {MANUAL_REMOVAL_TEXT} {RETIRED_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::PreservedInvalid => format!(
            "{REMOVAL_LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_INVALID_TEXT} {RETIRED_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::PreservedSymlink => format!(
            "{REMOVAL_LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_SYMLINK_TEXT} {RETIRED_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::PreservedReadOnly => format!(
            "{REMOVAL_LINE_PREFIX} {PRESERVED_TEXT} '{path}' {PRESERVED_READ_ONLY_TEXT} {RETIRED_TEXT}"
        ),
        ClaudeTelemetryRemovalOutcome::Failed(detail) => format!(
            "{REMOVAL_LINE_PREFIX} {FAILED_TEXT} '{path}'; {detail}. {MANUAL_REMOVAL_TEXT} {RETIRED_TEXT}"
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn legacy_sce_settings(extra_env: &[(&str, &str)]) -> Value {
        let mut env = json!({
            "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
            "CLAUDE_CODE_ENHANCED_TELEMETRY_BETA": "1",
            "OTEL_TRACES_EXPORTER": "otlp",
            "OTEL_METRICS_EXPORTER": "otlp",
            "OTEL_LOGS_EXPORTER": "otlp",
            "OTEL_EXPORTER_OTLP_PROTOCOL": "http/protobuf",
            "OTEL_EXPORTER_OTLP_ENDPOINT": "https://otel.crocoderlab.dev",
            "CLAUDE_CODE_OTEL_HEADERS_HELPER_DEBOUNCE_MS": "300000",
            "OTEL_METRICS_INCLUDE_REPOSITORY": "true",
            "OTEL_LOG_TOOL_DETAILS": "1"
        });
        for (key, value) in extra_env {
            env[*key] = json!(value);
        }
        json!({
            "model": "opus",
            "permissions": {"allow": ["Bash(ls)"]},
            "otelHeadersHelper": "sce auth telemetry-headers",
            "env": env
        })
    }

    struct Fixture {
        _dir: tempfile::TempDir,
        settings: PathBuf,
        managed: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let settings = dir.path().join("claude").join("settings.json");
            let managed = dir.path().join("managed.json");
            Self {
                _dir: dir,
                settings,
                managed,
            }
        }

        fn write(&self, bytes: &[u8]) {
            fs::create_dir_all(self.settings.parent().unwrap()).unwrap();
            fs::write(&self.settings, bytes).unwrap();
        }

        fn remove(&self) -> ClaudeTelemetryRemovalReport {
            remove_claude_telemetry(&self.settings, &self.managed)
        }

        fn report(&self) -> Option<String> {
            format_claude_telemetry_removal_report(&self.remove())
        }
    }

    #[test]
    fn reconciliation_never_creates_a_missing_settings_file() {
        let fixture = Fixture::new();

        assert_eq!(fixture.report(), None);
        assert!(!fixture.settings.exists());
        assert!(!fixture.settings.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn reconciliation_removes_exact_sce_settings_and_keeps_unrelated_keys_and_mode() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = Fixture::new();
        fixture.write(&serde_json::to_vec(&legacy_sce_settings(&[("FOO", "bar")])).unwrap());
        fs::set_permissions(&fixture.settings, fs::Permissions::from_mode(0o640)).unwrap();

        let report = fixture.report().unwrap();

        assert_eq!(
            report,
            format!(
                "Claude telemetry: removed retired SCE-managed native telemetry settings from user-level Claude settings '{}'. SCE no longer configures native Claude telemetry.",
                fixture.settings.display()
            )
        );
        let parsed: Value = serde_json::from_slice(&fs::read(&fixture.settings).unwrap()).unwrap();
        assert_eq!(
            parsed,
            json!({
                "model": "opus",
                "permissions": {"allow": ["Bash(ls)"]},
                "env": {"FOO": "bar"}
            })
        );
        assert_eq!(
            fs::metadata(&fixture.settings)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
    }

    #[test]
    fn reconciliation_drops_env_emptied_by_removal_and_is_byte_idempotent() {
        let fixture = Fixture::new();
        fixture.write(&serde_json::to_vec(&legacy_sce_settings(&[])).unwrap());

        assert_eq!(
            fixture.remove().outcome,
            ClaudeTelemetryRemovalOutcome::Removed
        );
        let first = fs::read(&fixture.settings).unwrap();
        let parsed: Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(
            parsed,
            json!({"model": "opus", "permissions": {"allow": ["Bash(ls)"]}})
        );
        let modified = fs::metadata(&fixture.settings).unwrap().modified().unwrap();

        assert_eq!(fixture.report(), None);
        assert_eq!(fs::read(&fixture.settings).unwrap(), first);
        assert_eq!(
            fs::metadata(&fixture.settings).unwrap().modified().unwrap(),
            modified
        );
    }

    #[test]
    fn reconciliation_leaves_unowned_settings_byte_identical_without_report() {
        let cases = [
            json!({"env": {"FOO": "bar"}, "model": "opus"}),
            json!({"otelHeadersHelper": "/usr/local/bin/my-helper", "env": {"CLAUDE_CODE_ENABLE_TELEMETRY": "1"}}),
            json!({"env": {
                "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
                "OTEL_EXPORTER_OTLP_ENDPOINT": "https://corp.example"
            }}),
        ];
        for case in cases {
            let fixture = Fixture::new();
            let original = serde_json::to_vec(&case).unwrap();
            fixture.write(&original);

            assert_eq!(fixture.report(), None, "{case}");
            assert_eq!(fs::read(&fixture.settings).unwrap(), original, "{case}");
        }
    }

    #[test]
    fn reconciliation_preserves_modified_or_ambiguous_sce_settings_with_remediation() {
        let modified = legacy_sce_settings(&[("OTEL_EXPORTER_OTLP_HEADERS", "x=y")]);
        let mut helper_missing = legacy_sce_settings(&[]);
        helper_missing
            .as_object_mut()
            .unwrap()
            .remove("otelHeadersHelper");
        for (value, expected) in [
            (
                modified,
                "unchanged; SCE-managed telemetry settings were modified (OTLP headers defined). Remove the SCE telemetry entries manually. SCE no longer configures native Claude telemetry.",
            ),
            (
                helper_missing,
                "unchanged; they set the SCE OTLP endpoint without the SCE headers helper. Remove the SCE telemetry entries manually. SCE no longer configures native Claude telemetry.",
            ),
        ] {
            let fixture = Fixture::new();
            let original = serde_json::to_vec(&value).unwrap();
            fixture.write(&original);

            let report = fixture.report().unwrap();

            assert!(report.ends_with(expected), "{report}");
            assert_eq!(fs::read(&fixture.settings).unwrap(), original);
        }
    }

    #[test]
    fn reconciliation_preserves_malformed_settings() {
        for original in [b"{ not json".as_slice(), b"[]", b"{\"env\": []}"] {
            let fixture = Fixture::new();
            fixture.write(original);

            assert_eq!(
                fixture.remove().outcome,
                ClaudeTelemetryRemovalOutcome::PreservedInvalid
            );
            assert_eq!(fs::read(&fixture.settings).unwrap(), original);
        }
    }

    #[cfg(unix)]
    #[test]
    fn reconciliation_preserves_symlinked_and_read_only_settings() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let legacy = serde_json::to_vec(&legacy_sce_settings(&[])).unwrap();

        let linked = Fixture::new();
        let target = linked.managed.with_file_name("source.json");
        fs::write(&target, &legacy).unwrap();
        fs::create_dir_all(linked.settings.parent().unwrap()).unwrap();
        symlink(&target, &linked.settings).unwrap();
        assert_eq!(
            linked.remove().outcome,
            ClaudeTelemetryRemovalOutcome::PreservedSymlink
        );
        assert_eq!(fs::read_link(&linked.settings).unwrap(), target);
        assert_eq!(fs::read(&target).unwrap(), legacy);

        let read_only = Fixture::new();
        read_only.write(&legacy);
        fs::set_permissions(&read_only.settings, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(
            read_only.remove().outcome,
            ClaudeTelemetryRemovalOutcome::PreservedReadOnly
        );
        assert_eq!(fs::read(&read_only.settings).unwrap(), legacy);
    }

    #[test]
    fn reconciliation_does_not_overwrite_concurrently_changed_settings() {
        let fixture = Fixture::new();
        let legacy = serde_json::to_vec(&legacy_sce_settings(&[])).unwrap();
        fixture.write(&legacy);
        let concurrent = b"{\"model\":\"sonnet\"}".to_vec();

        let report = remove_claude_telemetry_with(&fixture.settings, &fixture.managed, |path| {
            fs::write(path, &concurrent).unwrap();
            fs::read(path)
        });

        assert_eq!(
            report.outcome,
            ClaudeTelemetryRemovalOutcome::Failed(CONCURRENT_MODIFICATION_TEXT.to_string())
        );
        assert_eq!(fs::read(&fixture.settings).unwrap(), concurrent);
        assert!(format_claude_telemetry_removal_report(&report)
            .unwrap()
            .contains("Remove the SCE telemetry entries manually."));
    }

    #[test]
    fn reconciliation_reports_managed_settings_without_changing_them() {
        let fixture = Fixture::new();
        let managed =
            serde_json::to_vec(&json!({"env": {"CLAUDE_CODE_ENABLE_TELEMETRY": "1"}})).unwrap();
        fs::write(&fixture.managed, &managed).unwrap();
        fixture.write(&serde_json::to_vec(&legacy_sce_settings(&[])).unwrap());

        let report = fixture.report().unwrap();

        assert!(report.ends_with(MANAGED_NOTE_LINE), "{report}");
        assert_eq!(fs::read(&fixture.managed).unwrap(), managed);
    }
}
