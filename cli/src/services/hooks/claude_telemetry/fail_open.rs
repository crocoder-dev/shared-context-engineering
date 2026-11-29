use std::fs;
use std::time::{Duration, Instant};

use serde_json::json;

use super::hook_support::{credential, Fixture, Receiver, Reply, SESSION};
use super::sender::{ExportEndpoints, OtlpSender, SendError, MAX_REQUEST_BYTES, TOTAL_BUDGET};

const SLACK: Duration = Duration::from_millis(1500);

async fn session_with_failure(
    fixture: &Fixture,
    runtime: &super::gate::TelemetryRuntime<super::hook_support::FixtureCredentials>,
) -> Duration {
    fixture.fire(runtime, "UserPromptSubmit", json!({})).await;
    fixture.append_turn(1, "p1", "hello");
    let started = Instant::now();
    fixture.fire(runtime, "Stop", json!({})).await;
    started.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stalled_collector_is_bounded_by_the_total_budget() {
    let receiver = Receiver::start(Reply::Stall).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    let elapsed = session_with_failure(&fixture, &runtime).await;
    assert!(elapsed < TOTAL_BUDGET + SLACK, "{elapsed:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejecting_and_unreachable_collectors_complete_without_retry() {
    let receiver = Receiver::start(Reply::Status500).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    session_with_failure(&fixture, &runtime).await;
    let sent = receiver.requests().len();
    assert!(sent >= 1);
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert_eq!(
        receiver.requests().len(),
        sent,
        "failed export must not be retried"
    );

    let dead = Fixture::new();
    let mut runtime = dead.runtime(&receiver, Some("1"));
    runtime.endpoints = ExportEndpoints::at_base("http://127.0.0.1:1");
    let elapsed = session_with_failure(&dead, &runtime).await;
    assert!(elapsed < TOTAL_BUDGET + SLACK);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_payloads_and_missing_fields_never_panic_or_send() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    for payload in [
        String::new(),
        "not json".to_string(),
        "[]".to_string(),
        r#"{"hook_event_name":"Stop"}"#.to_string(),
        r#"{"session_id":"s"}"#.to_string(),
        r#"{"hook_event_name":"Stop","session_id":"../escape"}"#.to_string(),
        r#"{"hook_event_name":"Stop","session_id":"s1"}"#.to_string(),
        r#"{"hook_event_name":"PreToolUse","session_id":"s1"}"#.to_string(),
        r#"{"hook_event_name":"Nonsense","session_id":"s1"}"#.to_string(),
    ] {
        super::hook::observe_hook(
            &runtime,
            &payload,
            Some(&fixture.project_dir()),
            None::<&crate::services::observability::traits::NoopLogger>,
        )
        .await;
    }
    assert!(receiver.requests().is_empty());
    assert!(!fixture.state_root.join("escape").exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invalid_transcripts_and_missing_events_export_nothing() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    fs::write(&fixture.transcript, "{broken json\n").unwrap();
    fixture.fire(&runtime, "Stop", json!({})).await;
    fixture.fire(&runtime, "SessionEnd", json!({})).await;
    fixture
        .fire(
            &runtime,
            "Stop",
            json!({"transcript_path": "/nonexistent/transcript.jsonl"}),
        )
        .await;
    assert!(receiver.metrics().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn corrupted_oversized_and_locked_state_never_export_or_block() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    let state_file = fixture
        .state_root
        .join("sce/claude-telemetry")
        .join(SESSION)
        .join("state.json");
    assert!(state_file.exists());

    fixture.append_turn(1, "p1", "hello");
    fs::write(&state_file, "{corrupt").unwrap();
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert!(receiver.requests().is_empty());

    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    assert!(state_file.exists());
    fs::write(&state_file, vec![b'x'; 2 * 1024 * 1024]).unwrap();
    fixture.append_turn(5, "p2", "hello");
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert!(receiver.requests().is_empty());

    fixture.fire(&runtime, "UserPromptSubmit", json!({})).await;
    let store = super::state::StateStore::new(&fixture.state_root)
        .with_lock_timeout(Duration::from_millis(50));
    let held = store
        .open_session(SESSION, false)
        .unwrap()
        .expect("session exists");
    fixture.append_turn(9, "p3", "hello");
    let started = Instant::now();
    fixture.fire(&runtime, "Stop", json!({})).await;
    assert!(started.elapsed() < super::state::DEFAULT_LOCK_TIMEOUT + SLACK);
    assert!(receiver.requests().is_empty());
    drop(held);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_credentials_fail_open() {
    let receiver = Receiver::start(Reply::Ok).await;
    let fixture = Fixture::new();
    let runtime = fixture.runtime(&receiver, Some("1"));
    *runtime.credentials.credential.lock().unwrap() = Some(credential("u", "w", 1));
    session_with_failure(&fixture, &runtime).await;
    assert!(receiver.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_requests_are_refused_before_any_network_use() {
    let receiver = Receiver::start(Reply::Ok).await;
    let runtime_fixture = Fixture::new();
    let runtime = runtime_fixture.runtime(&receiver, Some("1"));
    let bearer = match crate::services::managed_telemetry::select_mode(
        Some(credential("u", "w", u64::MAX / 2)),
        0,
    ) {
        crate::services::managed_telemetry::ManagedTelemetryMode::Managed { bearer, .. } => bearer,
        crate::services::managed_telemetry::ManagedTelemetryMode::Noop => panic!("managed"),
    };
    let sender =
        OtlpSender::new(runtime.client.clone(), runtime.endpoints.clone(), &bearer).unwrap();
    let mut request =
        opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest::default();
    request
        .resource_spans
        .push(opentelemetry_proto::tonic::trace::v1::ResourceSpans {
            schema_url: "x".repeat(MAX_REQUEST_BYTES + 1),
            ..Default::default()
        });
    let result = sender.send(Some(&request), None).await;
    assert!(matches!(result, Err(SendError::TooLarge { .. })));
    assert!(receiver.requests().is_empty());
}
