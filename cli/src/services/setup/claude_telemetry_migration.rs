use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use super::claude_telemetry::*;
use super::config_merge::legacy_native_settings;
use crate::services::hooks::claude_telemetry::preflight::LegacySettingsStatus;

const UNRELATED: &str = r#"{"env":{"FOO":"bar"},"model":"opus"}"#;

fn legacy_bytes() -> Vec<u8> {
    serde_json::to_vec_pretty(&legacy_native_settings(
        serde_json::from_str(UNRELATED).unwrap(),
    ))
    .unwrap()
}

fn migrate(dir: &Path) -> ClaudeTelemetryMigration {
    migrate_claude_telemetry(Some(&dir.join("settings.json")), &dir.join("managed.json"))
}

#[test]
fn migration_removes_exact_value_legacy_entries_and_requires_restart() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    fs::write(&settings, legacy_bytes()).unwrap();

    let migration = migrate(dir.path());

    assert_eq!(
        migration.removal.as_ref().map(|report| &report.outcome),
        Some(&ClaudeTelemetryRemovalOutcome::Removed)
    );
    assert!(migration.status.is_clean());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&settings).unwrap()).unwrap(),
        serde_json::from_str::<Value>(UNRELATED).unwrap()
    );
    let report = format_claude_telemetry_migration_report(&migration);
    assert!(report.contains("removed SCE-managed native telemetry settings"));
    assert!(report.contains("ready;"));
    assert!(report.contains(RESTART_PREREQUISITE_TEXT));
}

#[test]
fn migration_is_idempotent_and_fresh_profiles_need_no_restart() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");

    let fresh = migrate(dir.path());
    let report = format_claude_telemetry_migration_report(&fresh);
    assert!(report.contains("ready;"));
    assert!(!report.contains(RESTART_PREREQUISITE_TEXT));
    assert!(!settings.exists());

    fs::write(&settings, UNRELATED).unwrap();
    let before = fs::read(&settings).unwrap();
    let unrelated = migrate(dir.path());
    assert!(unrelated.status.is_clean());
    assert_eq!(fs::read(&settings).unwrap(), before);

    fs::write(&settings, legacy_bytes()).unwrap();
    migrate(dir.path());
    let removed = fs::read(&settings).unwrap();
    migrate(dir.path());
    assert_eq!(fs::read(&settings).unwrap(), removed);
}

#[test]
fn migration_leaves_modified_or_user_owned_settings_byte_identical_and_not_ready() {
    let modified_helper = {
        let mut value = legacy_native_settings(json!({}));
        value["env"]["OTEL_EXPORTER_OTLP_HEADERS"] = json!("x=y");
        serde_json::to_vec(&value).unwrap()
    };
    let endpoint_without_helper = {
        let mut value = legacy_native_settings(json!({}));
        value.as_object_mut().unwrap().remove("otelHeadersHelper");
        serde_json::to_vec(&value).unwrap()
    };
    for (case, original, expect_clean) in [
        ("modified", modified_helper, false),
        ("endpoint without helper", endpoint_without_helper, false),
        ("malformed", b"{ not json".to_vec(), false),
        ("array", b"[]".to_vec(), false),
        (
            "user helper",
            br#"{"otelHeadersHelper":"my-helper"}"#.to_vec(),
            true,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, &original).unwrap();

        let migration = migrate(dir.path());

        assert_eq!(fs::read(&settings).unwrap(), original, "{case}");
        assert_eq!(migration.status.is_clean(), expect_clean, "{case}");
        let report = format_claude_telemetry_migration_report(&migration);
        assert_eq!(report.contains("not ready;"), !expect_clean, "{case}");
    }
}

#[cfg(unix)]
#[test]
fn migration_preserves_symlinked_and_read_only_settings() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("source.json");
    fs::write(&target, legacy_bytes()).unwrap();
    symlink(&target, dir.path().join("settings.json")).unwrap();
    let migration = migrate(dir.path());
    assert_eq!(
        migration.removal.as_ref().map(|report| &report.outcome),
        Some(&ClaudeTelemetryRemovalOutcome::PreservedSymlink)
    );
    assert_eq!(fs::read(&target).unwrap(), legacy_bytes());
    assert!(!migration.status.is_clean());

    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    fs::write(&settings, legacy_bytes()).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o444)).unwrap();
    let migration = migrate(dir.path());
    assert_eq!(
        migration.removal.as_ref().map(|report| &report.outcome),
        Some(&ClaudeTelemetryRemovalOutcome::PreservedReadOnly)
    );
    assert_eq!(fs::read(&settings).unwrap(), legacy_bytes());
    let report = format_claude_telemetry_migration_report(&migration);
    assert!(report.contains("not ready;"));
    assert!(report.contains(RESTART_PREREQUISITE_TEXT));
}

#[test]
fn migration_never_changes_managed_settings_and_reports_them() {
    let dir = tempfile::tempdir().unwrap();
    let managed = dir.path().join("managed.json");
    fs::write(&managed, legacy_bytes()).unwrap();

    let migration = migrate(dir.path());

    assert_eq!(fs::read(&managed).unwrap(), legacy_bytes());
    assert_eq!(migration.status, LegacySettingsStatus::VisibleHelper);
    assert!(format_claude_telemetry_migration_report(&migration).contains("not ready;"));
}

#[test]
fn migration_reports_unresolvable_settings_path_as_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    let migration = migrate_claude_telemetry(None, &dir.path().join("managed.json"));
    assert_eq!(migration.status, LegacySettingsStatus::PathUnavailable);
    assert!(migration.removal.is_none());
    assert!(format_claude_telemetry_migration_report(&migration).contains("not ready;"));
}

#[test]
fn removal_detects_concurrent_modification_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("settings.json");
    fs::write(&settings, legacy_bytes()).unwrap();

    let report = remove_claude_telemetry_with(&settings, &dir.path().join("managed.json"), |_| {
        Ok(b"{}".to_vec())
    });

    assert_eq!(
        report.outcome,
        ClaudeTelemetryRemovalOutcome::Failed(CONCURRENT_MODIFICATION_TEXT.to_string())
    );
    assert_eq!(fs::read(&settings).unwrap(), legacy_bytes());
}

fn generated_claude_settings() -> Value {
    let asset = super::iter_embedded_assets_for_setup_target_with_selection(
        super::ConcreteSetupTarget::Claude,
        &[] as &[String],
    )
    .find(|asset| asset.relative_path == "settings.json")
    .expect("generated Claude settings");
    serde_json::from_slice(asset.bytes).expect("settings json")
}

fn hook_commands(settings: &Value, event: &str) -> Vec<String> {
    settings["hooks"][event]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["hooks"].as_array().into_iter().flatten())
        .filter_map(|hook| hook["command"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn generated_settings_install_no_native_telemetry() {
    let rendered = generated_claude_settings().to_string();

    assert!(!rendered.contains("otelHeadersHelper"));
    assert!(!rendered.contains("telemetry-headers"));
    assert!(!rendered.contains("OTEL_"));
    assert!(!rendered.contains("CLAUDE_CODE_ENABLE_TELEMETRY"));
}

#[test]
fn generated_mutation_scope_commands_carry_the_activation_marker() {
    let settings = generated_claude_settings();
    let mut seen = 0;
    for event in settings["hooks"].as_object().expect("hooks").keys() {
        for command in hook_commands(&settings, event) {
            let is_mutation_scope = command.ends_with("sce hooks claude-mutation-scope");
            assert_eq!(
                command.starts_with("SCE_CLAUDE_TELEMETRY_HOOK=1 bash "),
                is_mutation_scope,
                "{event}: {command}"
            );
            seen += usize::from(is_mutation_scope);
        }
    }
    assert!(seen >= 8, "observed mutation-scope registrations: {seen}");
}

#[test]
fn generated_settings_register_subagent_start_on_the_mutation_scope_command() {
    let settings = generated_claude_settings();
    let commands = hook_commands(&settings, "SubagentStart");

    assert_eq!(commands.len(), 1);
    assert!(commands[0].starts_with("SCE_CLAUDE_TELEMETRY_HOOK=1 bash "));
    assert!(commands[0].ends_with("sce hooks claude-mutation-scope"));
    assert_eq!(
        hook_commands(&settings, "SubagentStart"),
        hook_commands(&settings, "SubagentStop")
    );
}

#[test]
fn generated_settings_do_not_register_session_start_for_telemetry() {
    let settings = generated_claude_settings();
    assert!(hook_commands(&settings, "SessionStart")
        .iter()
        .all(|command| command.ends_with("sce hooks claude-model-state")));
}

#[test]
fn merging_generated_settings_twice_is_idempotent_and_keeps_user_hooks() {
    use super::config_merge::merge_or_create_claude_settings;

    let generated = serde_json::to_vec(&generated_claude_settings()).unwrap();
    let existing = serde_json::to_vec(&json!({
        "hooks": {"SubagentStart": [{"hooks": [{"type": "command", "command": "echo mine"}]}]},
        "model": "opus",
    }))
    .unwrap();

    let once =
        merge_or_create_claude_settings(Some(&existing), &generated, "settings.json").unwrap();
    let twice = merge_or_create_claude_settings(Some(&once), &generated, "settings.json").unwrap();

    assert_eq!(once, twice);
    let merged: Value = serde_json::from_slice(&once).unwrap();
    let commands = hook_commands(&merged, "SubagentStart");
    assert_eq!(
        commands
            .iter()
            .filter(|c| c.contains("claude-mutation-scope"))
            .count(),
        1
    );
    assert!(commands.contains(&"echo mine".to_string()));
    assert_eq!(merged["model"], "opus");
}
