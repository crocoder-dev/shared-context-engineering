#![allow(clippy::float_cmp)]

use std::fs;

use serde_json::json;

use super::hook_support::{credential, Fixture, Receiver, Reply, BEARER, SESSION};

async fn happy_session(
    fixture: &Fixture,
    runtime: &super::gate::TelemetryRuntime<super::hook_support::FixtureCredentials>,
) {
    fixture.fire(runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(1, "p1", "hello");
    fixture.fire(runtime, "Stop", json!({})).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn authorized_marked_session_exports_with_bearer_to_injected_endpoint_only() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));

    happy_session(&fixture, &runtime).await;

    let requests = receiver.requests();
    assert!(!requests.is_empty());
    assert!(!receiver.metrics().is_empty());
    assert!(!receiver.traces().is_empty());
    for request in &requests {
        assert!(request
            .head
            .to_lowercase()
            .contains(&format!("authorization: bearer {BEARER}")));
        assert!(request
            .head
            .to_lowercase()
            .contains("application/x-protobuf"));
    }
    assert!(fixture.session_state_exists());
}

async fn assert_silent(
    fixture: &Fixture,
    receiver: &Receiver,
    runtime: &super::gate::TelemetryRuntime<super::hook_support::FixtureCredentials>,
) {
    happy_session(fixture, runtime).await;
    assert!(receiver.requests().is_empty(), "receiver saw requests");
    assert!(!fixture.session_state_exists(), "state file exists");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_activation_marker_sends_nothing_and_keeps_no_state() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    for marker in [None, Some("0"), Some("")] {
        let runtime = fixture.runtime(&receiver, marker);
        assert_silent(&fixture, &receiver, &runtime).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disabled_policy_and_withdrawn_consent_send_nothing() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    for config in [
        r#"{"telemetry":{"enabled":false}}"#,
        r#"{"auth":{"mode":"disabled"},"telemetry":{"enabled":true}}"#,
        "{}",
        "not json",
    ] {
        fs::write(&fixture.global_config, config).unwrap();
        assert_silent(&fixture, &receiver, &runtime).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_expired_or_unenrolled_credentials_send_nothing() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();

    let runtime = fixture.runtime(&receiver, Some("1"));
    *runtime.credentials.credential.lock().unwrap() = None;
    assert_silent(&fixture, &receiver, &runtime).await;

    *runtime.credentials.credential.lock().unwrap() = Some(credential("user_a", "workspace_a", 1));
    assert_silent(&fixture, &receiver, &runtime).await;

    let mut unenrolled = fixture.runtime(&receiver, Some("1"));
    unenrolled.credentials.enrolled_repository = Some("another-repository".to_string());
    assert_silent(&fixture, &receiver, &unenrolled).await;

    let mut unidentified = fixture.runtime(&receiver, Some("1"));
    unidentified.credentials.enrolled_repository = None;
    assert_silent(&fixture, &receiver, &unidentified).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn visible_legacy_settings_block_and_remove_existing_state() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    assert!(fixture.session_state_exists());

    fs::create_dir_all(fixture.user_settings.parent().unwrap()).unwrap();
    fs::write(
        &fixture.user_settings,
        r#"{"otelHeadersHelper":"sce auth telemetry-headers"}"#,
    )
    .unwrap();
    fixture.append_turn(1, "p1", "hello");
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert!(receiver.requests().is_empty());
    assert!(!fixture.session_state_exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn legacy_preflight_cases_follow_the_cutover_rules() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let host = format!("http://{}/v1/traces", receiver.address);
    let blocking = [
        r#"{"otelHeadersHelper":"sce auth telemetry-headers"}"#.to_string(),
        format!(
            r#"{{"env":{{"OTEL_EXPORTER_OTLP_ENDPOINT":"http://{}"}}}}"#,
            receiver.address
        ),
        format!(
            r#"{{"env":{{"OTEL_EXPORTER_OTLP_METRICS_ENDPOINT":"{host}"}},"otelHeadersHelper":"other-helper"}}"#
        ),
        "{ not json".to_string(),
        "[]".to_string(),
        format!("{{\"pad\":\"{}\"}}", "x".repeat(300 * 1024)),
    ];
    for settings in blocking {
        let runtime = fixture.runtime(&receiver, Some("1"));
        fs::create_dir_all(fixture.user_settings.parent().unwrap()).unwrap();
        fs::write(&fixture.user_settings, &settings).unwrap();
        assert_silent(&fixture, &receiver, &runtime).await;
    }

    fs::write(
        &fixture.managed_settings,
        r#"{"otelHeadersHelper":"sce auth telemetry-headers"}"#,
    )
    .unwrap();
    fs::write(&fixture.user_settings, "{}").unwrap();
    let runtime = fixture.runtime(&receiver, Some("1"));
    assert_silent(&fixture, &receiver, &runtime).await;
    fs::remove_file(&fixture.managed_settings).unwrap();

    let mut unavailable = fixture.runtime(&receiver, Some("1"));
    unavailable.user_settings = None;
    assert_silent(&fixture, &receiver, &unavailable).await;

    fs::remove_file(&fixture.user_settings).unwrap();
    fs::create_dir(&fixture.user_settings).unwrap();
    let runtime = fixture.runtime(&receiver, Some("1"));
    assert_silent(&fixture, &receiver, &runtime).await;
    fs::remove_dir(&fixture.user_settings).unwrap();

    let user_owned = [
        r#"{"env":{"OTEL_EXPORTER_OTLP_ENDPOINT":"http://other.example:4318","CLAUDE_CODE_ENABLE_TELEMETRY":"1"},"otelHeadersHelper":"my-helper"}"#,
        r#"{"theme":"dark"}"#,
    ];
    for settings in user_owned {
        fs::write(&fixture.user_settings, settings).unwrap();
        let runtime = fixture.runtime(&receiver, Some("1"));
        fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
        assert!(fixture.session_state_exists(), "{settings}");
        fs::remove_dir_all(&fixture.state_root).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fingerprint_change_rebaselines_without_counting_earlier_usage() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(1, "p1", "hello");

    *runtime.credentials.credential.lock().unwrap() =
        Some(credential("user_a", "workspace_b", u64::MAX / 2));
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert!(
        receiver.requests().is_empty(),
        "mismatched fingerprint must not export"
    );

    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(5, "p2", "again");
    fixture.fire(&runtime, "Stop", json!({})).await;
    let totals: f64 = receiver
        .metrics()
        .iter()
        .flat_map(super::test_support::points)
        .filter(|point| point.metric == "claude_code.token.usage")
        .map(|point| point.value)
        .sum();
    assert_eq!(
        totals, 16.0,
        "only the post-rebaseline turn is counted (11 in + 5 out)"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reenabled_consent_exports_only_usage_after_the_new_baseline() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;

    fs::write(&fixture.global_config, r#"{"telemetry":{"enabled":false}}"#).unwrap();
    fixture.append_turn(1, "p1", "withdrawn period");
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert!(!fixture.session_state_exists());

    fs::write(&fixture.global_config, r#"{"telemetry":{"enabled":true}}"#).unwrap();
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(10, "p2", "enabled period");
    fixture.fire(&runtime, "Stop", json!({})).await;

    let totals: f64 = receiver
        .metrics()
        .iter()
        .flat_map(super::test_support::points)
        .filter(|point| point.metric == "claude_code.token.usage")
        .map(|point| point.value)
        .sum();
    assert_eq!(totals, 16.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn credential_withdrawn_before_send_drops_the_measurement() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(1, "p1", "hello");

    let marker = fixture.state_root.clone();
    assert!(marker.exists());
    *runtime.credentials.credential.lock().unwrap() = Some(credential("user_a", "workspace_a", 1));
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert!(receiver.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn state_files_are_private_and_exports_carry_no_content() {
    use std::os::unix::fs::PermissionsExt;

    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(1, "p1", "SENTINEL-PROMPT-TEXT /secret/path/sentinel");
    fixture
        .fire(
            &runtime,
            "PreToolUse",
            json!({
                "tool_name": "Bash", "tool_use_id": "tu_1",
                "tool_input": {"command": "SENTINEL-TOOL-INPUT"},
            }),
        )
        .await;
    fixture
        .fire(
            &runtime,
            "PostToolUse",
            json!({
                "tool_name": "Bash", "tool_use_id": "tu_1",
                "tool_response": {"stdout": "SENTINEL-TOOL-OUTPUT"},
            }),
        )
        .await;
    fixture.fire(&runtime, "Stop", json!({})).await;

    let session_dir = fixture
        .state_root
        .join("sce/claude-telemetry")
        .join(SESSION);
    assert_eq!(
        fs::metadata(&session_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    for entry in fs::read_dir(&session_dir).unwrap().flatten() {
        assert_eq!(
            entry.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        let content = fs::read(entry.path()).unwrap();
        assert!(!String::from_utf8_lossy(&content).contains("SENTINEL"));
    }
    assert!(!receiver.requests().is_empty());
    for request in receiver.requests() {
        let body = String::from_utf8_lossy(&request.body).to_string();
        assert!(!body.contains("SENTINEL"), "{}", request.path);
        assert!(!body.contains("secret/path"));
        assert!(!body.contains(BEARER));
    }
}
