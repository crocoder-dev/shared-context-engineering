//! Test-only hook shim for real Claude runs.
//!
//! Claude hook commands invoke this compiled test binary with
//! `real_process_shim --ignored --exact`. It stands in for the production
//! entry point, which never builds a [`TelemetryRuntime`]. Every input comes
//! from `SCE_T04_*` variables set by the experiment harness, never by the
//! production CLI.

use std::io::Read;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use crate::services::observability::traits::NoopLogger;

use super::gate::{TelemetryRuntime, ACTIVATION_MARKER_ENV};
use super::hook::observe_hook;
use super::hook_support::{credential, FixtureCredentials};
use super::sender::ExportEndpoints;

fn required(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[test]
#[ignore = "invoked as a Claude hook command by the T04 experiment harness"]
fn real_process_shim() {
    let Some(base) = required("SCE_T04_ENDPOINT_BASE") else {
        return;
    };
    let (Some(state_root), Some(settings), Some(managed), Some(config), Some(repository)) = (
        required("SCE_T04_STATE_ROOT"),
        required("SCE_T04_USER_SETTINGS"),
        required("SCE_T04_MANAGED_SETTINGS"),
        required("SCE_T04_GLOBAL_CONFIG"),
        required("SCE_T04_PROJECT_DIR_FOR_ID"),
    ) else {
        return;
    };
    let repository = crate::services::managed_telemetry::claude_helper::repository_id_for(
        std::path::Path::new(&repository),
    )
    .expect("repository id");
    let mut payload = String::new();
    let _ = std::io::stdin().read_to_string(&mut payload);
    let runtime = TelemetryRuntime {
        client: reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_secs(1))
            .no_proxy()
            .tls_certs_only(Vec::new())
            .build()
            .expect("client"),
        endpoints: ExportEndpoints::at_base(&base),
        state_root: PathBuf::from(state_root),
        activation_marker: std::env::var(ACTIVATION_MARKER_ENV).ok(),
        user_settings: Some(PathBuf::from(settings)),
        managed_settings: PathBuf::from(managed),
        global_config: Some(PathBuf::from(config)),
        credentials: FixtureCredentials {
            enrolled_repository: Some(repository),
            credential: Mutex::new(Some(credential("user_t04", "workspace_t04", u64::MAX / 2))),
        },
    };
    let project_dir = std::env::var("CLAUDE_PROJECT_DIR").ok();
    let runtime_thread = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime_thread.block_on(observe_hook(
        &runtime,
        &payload,
        project_dir.as_deref(),
        None::<&NoopLogger>,
    ));
}

#[test]
#[ignore = "local OTLP receiver for the T04 experiment harness"]
fn real_process_receiver() {
    let (Some(directory), Some(port_file), Some(seconds)) = (
        required("SCE_T04_CAPTURE_DIR"),
        required("SCE_T04_PORT_FILE"),
        required("SCE_T04_RECEIVER_SECONDS").and_then(|value| value.parse::<u64>().ok()),
    ) else {
        return;
    };
    let directory = PathBuf::from(directory);
    std::fs::create_dir_all(&directory).expect("capture dir");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async move {
            let receiver =
                super::hook_support::Receiver::start(super::hook_support::Reply::Ok).await;
            std::fs::write(&port_file, receiver.address.port().to_string()).expect("port file");
            let deadline = std::time::Instant::now() + Duration::from_secs(seconds);
            let mut written = 0_usize;
            while std::time::Instant::now() < deadline {
                let requests = receiver.requests();
                for (index, request) in requests.iter().enumerate().skip(written) {
                    let stem = format!("{index:04}");
                    std::fs::write(directory.join(format!("{stem}.head")), &request.head)
                        .expect("head");
                    std::fs::write(directory.join(format!("{stem}.body")), &request.body)
                        .expect("body");
                }
                written = requests.len();
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        });
}

#[test]
#[ignore = "summarizes SCE captures for the T04 experiment harness"]
fn real_process_summarize() {
    use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
    use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
    use opentelemetry_proto::tonic::common::v1::any_value::Value as AnyValue;
    use prost::Message;

    let Some(directory) = required("SCE_T04_CAPTURE_DIR") else {
        return;
    };
    let render = |value: &Option<opentelemetry_proto::tonic::common::v1::AnyValue>| match value
        .as_ref()
        .and_then(|any| any.value.as_ref())
    {
        Some(AnyValue::StringValue(text)) => text.clone(),
        Some(AnyValue::IntValue(number)) => number.to_string(),
        Some(AnyValue::DoubleValue(number)) => number.to_string(),
        Some(AnyValue::BoolValue(flag)) => flag.to_string(),
        _ => String::new(),
    };
    let mut entries: Vec<_> = std::fs::read_dir(&directory)
        .expect("capture dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "body"))
        .collect();
    entries.sort();
    for path in entries {
        let head = std::fs::read_to_string(path.with_extension("head")).unwrap_or_default();
        if !head.to_lowercase().contains("application/x-protobuf") {
            continue;
        }
        let body = std::fs::read(&path).expect("body");
        if head.contains("/v1/metrics") {
            let request = ExportMetricsServiceRequest::decode(body.as_slice()).expect("metrics");
            for resource in request.resource_metrics {
                for scope in resource.scope_metrics {
                    for metric in scope.metrics {
                        let Some(opentelemetry_proto::tonic::metrics::v1::metric::Data::Sum(sum)) =
                            metric.data
                        else {
                            continue;
                        };
                        for point in sum.data_points {
                            let value = match point.value {
                                Some(opentelemetry_proto::tonic::metrics::v1::number_data_point::Value::AsInt(v)) => v.to_string(),
                                Some(opentelemetry_proto::tonic::metrics::v1::number_data_point::Value::AsDouble(v)) => v.to_string(),
                                None => String::new(),
                            };
                            let attributes: Vec<String> = point
                                .attributes
                                .iter()
                                .map(|kv| format!("{}={}", kv.key, render(&kv.value)))
                                .collect();
                            println!(
                                "METRIC {} unit={} v={} start={} end={} {}",
                                metric.name,
                                metric.unit,
                                value,
                                point.start_time_unix_nano,
                                point.time_unix_nano,
                                attributes.join(",")
                            );
                        }
                    }
                }
            }
        } else if head.contains("/v1/traces") {
            let request = ExportTraceServiceRequest::decode(body.as_slice()).expect("traces");
            for resource in request.resource_spans {
                for scope in resource.scope_spans {
                    for span in scope.spans {
                        let attributes: Vec<String> = span
                            .attributes
                            .iter()
                            .map(|kv| format!("{}={}", kv.key, render(&kv.value)))
                            .collect();
                        println!(
                            "SPAN {} status={} dur_ns={} parent={} {}",
                            span.name,
                            span.status.as_ref().map_or(0, |status| status.code),
                            span.end_time_unix_nano
                                .saturating_sub(span.start_time_unix_nano),
                            hex_id(&span.parent_span_id),
                            attributes.join(",")
                        );
                    }
                }
            }
        }
    }
}

fn hex_id(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}
