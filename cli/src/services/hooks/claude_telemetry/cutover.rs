//! Stopped-process cutover replays.
//!
//! `fixtures/real_cutover/c2_resume` is a real Claude 2.1.329 session: process
//! one ran with legacy native settings, then Claude exited, the legacy entries
//! were removed and marked hooks installed, process two resumed the same
//! session, and process three ran after the legacy entries were recreated.
//! `observations.json` records the request counts the local receivers saw
//! during the real runs. No test here contacts any network endpoint other than
//! a loopback receiver.

#![allow(clippy::float_cmp, clippy::cast_precision_loss)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::services::setup::claude_telemetry::{
    migrate_claude_telemetry, remove_claude_telemetry, ClaudeTelemetryRemovalOutcome,
};
use crate::services::setup::config_merge::legacy_native_settings;

use super::hook_support::{Fixture, Receiver};
use super::parity::{load, replay_with, Capture, Replayed};
use super::preflight::{classify_legacy_settings, LegacySettingsPaths, LegacySettingsStatus};
use super::sender::ExportEndpoints;
use super::test_support::{points_named, string_attr};
use super::usage::read_usage_window;

fn cutover_fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/services/hooks/claude_telemetry/fixtures/real_cutover")
}

fn parity_fixture(name: &str) -> Capture {
    load(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src/services/hooks/claude_telemetry/fixtures/real")
            .join(name),
    )
}

fn resume_capture() -> Capture {
    load(&cutover_fixtures().join("c2_resume"))
}

fn observations() -> Value {
    serde_json::from_str(
        &fs::read_to_string(cutover_fixtures().join("observations.json")).expect("observations"),
    )
    .expect("observations json")
}

fn legacy_settings(receiver: &Receiver) -> String {
    serde_json::to_string_pretty(&json!({
        "otelHeadersHelper": "sce auth telemetry-headers",
        "env": {
            "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
            "OTEL_METRICS_EXPORTER": "otlp",
            "OTEL_EXPORTER_OTLP_PROTOCOL": "http/json",
            "OTEL_EXPORTER_OTLP_ENDPOINT": receiver.base(),
        },
    }))
    .expect("settings")
}

fn clean_settings() -> String {
    json!({"hooks": {}}).to_string()
}

fn write_settings(fixture: &Fixture, text: Option<&str>) {
    fs::create_dir_all(fixture.user_settings.parent().expect("parent")).expect("settings dir");
    match text {
        Some(text) => fs::write(&fixture.user_settings, text).expect("settings"),
        None => {
            let _ = fs::remove_file(&fixture.user_settings);
        }
    }
}

fn exported_tokens(receiver: &Receiver) -> BTreeMap<(String, String), f64> {
    let mut totals = BTreeMap::new();
    for request in receiver.metrics() {
        for point in points_named(&request, "claude_code.token.usage") {
            let key = (
                string_attr(&point.attributes, "model").expect("model"),
                string_attr(&point.attributes, "type").expect("type"),
            );
            *totals.entry(key).or_default() += point.value;
        }
    }
    totals
}

fn transcript_tokens(fixture: &Fixture) -> BTreeMap<(String, String), f64> {
    let mut paths = vec![fixture.transcript.clone()];
    let agents = fixture
        .transcript
        .parent()
        .expect("parent")
        .join(super::hook_support::SESSION)
        .join("subagents");
    if let Ok(entries) = fs::read_dir(agents) {
        paths.extend(entries.flatten().map(|entry| entry.path()));
    }
    let mut totals: BTreeMap<(String, String), f64> = BTreeMap::new();
    for path in paths {
        let window = read_usage_window(&path, 0, &HashSet::new()).expect("window");
        for (model, tokens) in window.totals_by_model() {
            for (kind, value) in [
                ("input", tokens.input),
                ("output", tokens.output),
                ("cacheRead", tokens.cache_read),
                ("cacheCreation", tokens.cache_creation),
            ] {
                *totals.entry((model.clone(), kind.to_string())).or_default() +=
                    value.unwrap_or(0) as f64;
            }
        }
    }
    totals
}

fn request_total(replayed: &Replayed) -> usize {
    replayed.receiver.requests().len()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn resumed_process_exports_only_usage_after_the_new_baseline() {
    let capture = resume_capture();
    let counts = RefCell::new(BTreeMap::new());
    let replayed = replay_with(&capture, Some("1"), |fixture, process, receiver| {
        counts
            .borrow_mut()
            .entry(process)
            .or_insert_with(|| receiver.requests().len());
        match process {
            1 => write_settings(fixture, Some(&clean_settings())),
            _ => write_settings(fixture, Some(&legacy_settings(receiver))),
        }
    })
    .await;
    let counts = counts.into_inner();

    assert_eq!(counts[&0], 0);
    assert_eq!(counts[&1], 0, "visible legacy settings blocked process one");
    assert!(
        counts[&2] > 0,
        "the cleaned profile exported in process two"
    );
    assert_eq!(
        request_total(&replayed),
        counts[&2],
        "recreated legacy settings blocked process three"
    );
    assert_eq!(exported_tokens(&replayed.receiver), capture.native_tokens);

    let mut history_plus_new = capture.native_tokens.clone();
    let unexported: Vec<(String, String, f64)> =
        serde_json::from_value(observations()["unexported_tokens"].clone()).expect("unexported");
    for (model, kind, value) in unexported {
        *history_plus_new.entry((model, kind)).or_default() += value;
    }
    assert_eq!(
        transcript_tokens(&replayed.fixture),
        history_plus_new,
        "exported usage plus the unexported history equals the transcript"
    );
    assert!(!replayed.fixture.session_state_exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cleanup_left_in_place_blocks_every_event() {
    let capture = resume_capture();
    let replayed = replay_with(&capture, Some("1"), |fixture, _, receiver| {
        write_settings(fixture, Some(&legacy_settings(receiver)));
    })
    .await;
    assert_eq!(request_total(&replayed), 0);
    assert!(!replayed.fixture.session_state_exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn old_unmarked_hook_invocations_send_nothing_even_with_clean_settings() {
    let capture = resume_capture();
    for marker in [None, Some("0")] {
        let replayed = replay_with(&capture, marker, |fixture, _, _| {
            write_settings(fixture, Some(&clean_settings()));
        })
        .await;
        assert_eq!(request_total(&replayed), 0);
        assert!(!replayed.fixture.session_state_exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn user_native_telemetry_elsewhere_neither_blocks_nor_vetoes_export() {
    let capture = parity_fixture("simple_prompt");
    let settings = [
        json!({"env": {
            "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
            "OTEL_EXPORTER_OTLP_PROTOCOL": "http/json",
            "OTEL_EXPORTER_OTLP_ENDPOINT": "http://localhost:4318",
        }}),
        json!({"env": {"CLAUDE_CODE_ENABLE_TELEMETRY": "true"}}),
        json!({"otelHeadersHelper": "/usr/local/bin/their-helper"}),
    ];
    for settings in settings {
        let replayed = replay_with(&capture, Some("1"), |fixture, _, _| {
            write_settings(fixture, Some(&settings.to_string()));
        })
        .await;
        assert_eq!(
            exported_tokens(&replayed.receiver),
            capture.native_tokens,
            "{settings}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreadable_settings_block_and_absent_settings_are_clean() {
    let capture = parity_fixture("simple_prompt");
    let blocked: [&dyn Fn(&Fixture); 3] = [
        &|fixture| write_settings(fixture, Some("{not json")),
        &|fixture| write_settings(fixture, Some("[1, 2]")),
        &|fixture| {
            write_settings(fixture, None);
            fs::create_dir_all(&fixture.user_settings).expect("directory in place of file");
        },
    ];
    for prepare in blocked {
        let replayed = replay_with(&capture, Some("1"), |fixture, _, _| {
            let _ = fs::remove_dir(&fixture.user_settings);
            prepare(fixture);
        })
        .await;
        assert_eq!(request_total(&replayed), 0);
        assert!(!replayed.fixture.session_state_exists());
    }
    let replayed = replay_with(&capture, Some("1"), |fixture, _, _| {
        write_settings(fixture, None);
    })
    .await;
    assert_eq!(exported_tokens(&replayed.receiver), capture.native_tokens);
}

#[test]
fn recorded_real_runs_show_native_export_and_no_reconstructed_export_while_legacy_settings_are_visible(
) {
    let recorded = observations();
    for case in [
        "unmarked_hooks_with_legacy_settings",
        "marked_hooks_with_visible_legacy_settings",
    ] {
        let counts = &recorded[case];
        assert!(
            counts["native_requests"].as_u64().expect("native") > 0,
            "{case}"
        );
        assert_eq!(counts["reconstructed_requests"], 0, "{case}");
        assert_eq!(counts["state_created"], false, "{case}");
    }
    let process = &recorded["stopped_process_cutover"];
    assert!(process["process_1_native_requests"].as_u64().expect("p1") > 0);
    assert_eq!(process["process_1_reconstructed_requests"], 0);
    assert_eq!(process["process_2_native_requests"], 0);
    assert!(
        process["process_2_reconstructed_requests"]
            .as_u64()
            .expect("p2")
            > 0
    );
    assert!(process["process_3_native_requests"].as_u64().expect("p3") > 0);
    assert_eq!(process["process_3_reconstructed_requests"], 0);
    assert_eq!(process["process_2_matches_transcript_after_baseline"], true);

    let separate = &recorded["user_native_to_separate_receiver"];
    assert!(separate["user_native_requests"].as_u64().expect("user") > 0);
    assert!(separate["reconstructed_requests"].as_u64().expect("sce") > 0);
    assert_eq!(separate["enable_flag"], "1");
}

#[test]
fn recorded_live_edit_experiment_is_negative_evidence_against_live_migration() {
    let experiment = &observations()["live_edit_experiment"];
    assert_eq!(experiment["claude_version"], "2.1.329");
    assert_eq!(experiment["hook_enable_flag"], "1");
    assert_eq!(experiment["hook_otel_variables"], 0);
    assert_eq!(experiment["reconstructed_requests"], 0);
    assert!(
        experiment["native_requests_after_settings_edit"]
            .as_u64()
            .expect("after")
            > 0
    );
    assert_eq!(
        experiment["settings_still_contain_sce_entries_after_edit"],
        false
    );
}

#[test]
fn the_setup_removal_path_agrees_with_the_runtime_preflight() {
    let directory = tempfile::tempdir().expect("tempdir");
    let settings = directory.path().join("settings.json");
    let managed = directory.path().join("managed-settings.json");
    fs::write(&settings, r#"{"theme":"dark","env":{"FOO":"bar"}}"#).expect("settings");
    let collector = ExportEndpoints::managed().host().expect("collector host");
    let paths = LegacySettingsPaths {
        user: Some(&settings),
        managed: &managed,
    };

    assert!(classify_legacy_settings(&paths, &collector).is_clean());
    fs::write(
        &settings,
        serde_json::to_vec(&legacy_native_settings(
            serde_json::from_str(r#"{"theme":"dark","env":{"FOO":"bar"}}"#).expect("json"),
        ))
        .expect("serialize"),
    )
    .expect("legacy settings");
    assert!(!classify_legacy_settings(&paths, &collector).is_clean());

    let report = remove_claude_telemetry(&settings, &managed);
    assert_eq!(report.outcome, ClaudeTelemetryRemovalOutcome::Removed);
    assert_eq!(
        classify_legacy_settings(&paths, &collector),
        LegacySettingsStatus::Clean
    );
    let after: Value =
        serde_json::from_str(&fs::read_to_string(&settings).expect("read")).expect("json");
    assert_eq!(after["theme"], "dark");
    assert_eq!(after["env"]["FOO"], "bar");
    assert!(after.get("otelHeadersHelper").is_none());
}

fn production_shaped_legacy_settings() -> String {
    serde_json::to_string_pretty(&legacy_native_settings(json!({"model": "opus"})))
        .expect("settings")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn setup_cleanup_between_processes_enables_export_without_recounting_history() {
    let capture = resume_capture();
    let counts = RefCell::new(HashSet::new());
    let outcomes = RefCell::new(Vec::new());
    let replayed = replay_with(&capture, Some("1"), |fixture, process, _| {
        let first_event_of_process = counts.borrow_mut().insert(process);
        match process {
            1 if first_event_of_process => {
                write_settings(fixture, Some(&production_shaped_legacy_settings()));
                let migration = migrate_claude_telemetry(
                    Some(&fixture.user_settings),
                    &fixture.managed_settings,
                );
                outcomes.borrow_mut().push(migration);
            }
            1 => {}
            _ => write_settings(fixture, Some(&production_shaped_legacy_settings())),
        }
    })
    .await;
    let migrations = outcomes.into_inner();

    assert_eq!(migrations.len(), 1);
    assert_eq!(
        migrations[0].removal.as_ref().map(|report| &report.outcome),
        Some(&ClaudeTelemetryRemovalOutcome::Removed)
    );
    assert!(migrations[0].status.is_clean());
    assert!(request_total(&replayed) > 0);
    assert_eq!(exported_tokens(&replayed.receiver), capture.native_tokens);
    assert!(!replayed.fixture.session_state_exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_cleanup_leaves_visible_legacy_settings_and_blocks_export() {
    let capture = resume_capture();
    let replayed = replay_with(&capture, Some("1"), |fixture, _, _| {
        let mut modified = legacy_native_settings(json!({}));
        modified["env"]["OTEL_EXPORTER_OTLP_HEADERS"] = json!("x=y");
        write_settings(fixture, Some(&modified.to_string()));
        let migration =
            migrate_claude_telemetry(Some(&fixture.user_settings), &fixture.managed_settings);
        assert!(!migration.status.is_clean());
        assert_eq!(
            fs::read_to_string(&fixture.user_settings).expect("settings"),
            modified.to_string()
        );
    })
    .await;
    assert_eq!(request_total(&replayed), 0);
    assert!(!replayed.fixture.session_state_exists());
}
