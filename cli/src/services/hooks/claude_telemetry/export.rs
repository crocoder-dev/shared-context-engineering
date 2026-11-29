use std::time::{Duration, SystemTime};

use opentelemetry::logs::{AnyValue, LogRecord as _, Logger as _, LoggerProvider as _};
use opentelemetry::{InstrumentationScope, Key, KeyValue};
use opentelemetry_sdk::logs::{LogBatch, LogExporter as _, SdkLogRecord, SdkLoggerProvider};
use opentelemetry_sdk::Resource;

use crate::services::managed_telemetry::trace_export::pinned_log_exporter;
use crate::services::managed_telemetry::ManagedBearerToken;

use super::error::ExportError;

pub(super) const EXPORT_BUDGET: Duration = Duration::from_secs(3);
const SCOPE_NAME: &str = "sce.claude_code";
const SERVICE_NAME: &str = "sce";
const IDENTIFIER_MAX_CHARS: usize = 200;

/// One allowlisted observation. Attribute keys are compile-time constants and
/// values come only from identifier or integer extraction.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Observation {
    pub(super) event_name: &'static str,
    pub(super) time: Option<SystemTime>,
    pub(super) attributes: Vec<(Key, AnyValue)>,
}

impl Observation {
    #[cfg(test)]
    pub(super) fn attribute(&self, key: &str) -> Option<&AnyValue> {
        self.attributes
            .iter()
            .find(|(candidate, _)| candidate.as_str() == key)
            .map(|(_, value)| value)
    }
}

/// Accepts short printable identifiers and rejects anything that could carry
/// paths, whitespace-separated text, or other free-form content.
pub(super) fn identifier(value: &str) -> Option<AnyValue> {
    let acceptable = !value.is_empty()
        && value.chars().count() <= IDENTIFIER_MAX_CHARS
        && value
            .chars()
            .all(|c| c.is_ascii_graphic() && c != '/' && c != '\\');
    acceptable.then(|| AnyValue::from(value.to_string()))
}

pub(super) fn int(value: u64) -> AnyValue {
    AnyValue::Int(i64::try_from(value).unwrap_or(i64::MAX))
}

/// Sends all observations of one hook invocation in a single OTLP logs request
/// and reports whether the collector accepted it.
pub(super) async fn export(
    client: reqwest::Client,
    endpoint: &'static str,
    bearer: &ManagedBearerToken,
    identity: &[(Key, AnyValue)],
    observations: &[Observation],
) -> Result<(), ExportError> {
    let mut exporter =
        pinned_log_exporter(client, bearer, endpoint, tokio::runtime::Handle::current())
            .map_err(ExportError::Exporter)?;
    exporter.set_resource(
        &Resource::builder_empty()
            .with_attributes([
                KeyValue::new("service.name", SERVICE_NAME),
                KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
            ])
            .build(),
    );
    let records = log_records(identity, observations);
    let scope = InstrumentationScope::builder(SCOPE_NAME).build();
    let batch: Vec<(&SdkLogRecord, &InstrumentationScope)> =
        records.iter().map(|record| (record, &scope)).collect();
    tokio::time::timeout(EXPORT_BUDGET, exporter.export(LogBatch::new(&batch)))
        .await
        .map_err(|_| ExportError::TimedOut)?
        .map_err(ExportError::Rejected)
}

fn log_records(identity: &[(Key, AnyValue)], observations: &[Observation]) -> Vec<SdkLogRecord> {
    let provider = SdkLoggerProvider::builder().build();
    let logger = provider.logger(SCOPE_NAME);
    let observed = SystemTime::now();
    observations
        .iter()
        .map(|observation| {
            let mut record = logger.create_log_record();
            record.set_event_name(observation.event_name);
            record.set_observed_timestamp(observed);
            if let Some(time) = observation.time {
                record.set_timestamp(time);
            }
            record.add_attributes(identity.iter().cloned());
            record.add_attributes(observation.attributes.iter().cloned());
            record
        })
        .collect()
}
