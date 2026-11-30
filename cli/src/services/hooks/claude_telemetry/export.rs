use std::time::{Duration, SystemTime, UNIX_EPOCH};

use opentelemetry_proto::tonic::collector::logs::v1::{
    ExportLogsServiceRequest, ExportLogsServiceResponse,
};
use opentelemetry_proto::tonic::common::v1::{
    any_value, AnyValue, ArrayValue, InstrumentationScope, KeyValue, KeyValueList,
};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use prost::Message as _;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use sha2::{Digest as _, Sha256};

use crate::services::managed_telemetry::trace_export::bearer_authorization;
use crate::services::managed_telemetry::ManagedBearerToken;

use super::checkpoint::Binding;
use super::error::ExportError;

pub(super) const EXPORT_BUDGET: Duration = Duration::from_secs(1);
pub(super) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const REQUEST_ENVELOPE_BYTES: usize = 1024;
const RECORD_FRAMING_BYTES: usize = 6;
const SCOPE_NAME: &str = "sce.claude_code";
const SERVICE_NAME: &str = "sce";
const PROTOBUF: &str = "application/x-protobuf";
const TOKEN_MAX_LEN: usize = 128;
const NAME_MAX_LEN: usize = 200;
const VERSION_MAX_LEN: usize = 64;
const MODEL_ALIASES: [&str; 12] = [
    "<synthetic>",
    "default",
    "best",
    "sonnet",
    "opus",
    "haiku",
    "fable",
    "opusplan",
    "sonnet[1m]",
    "opus[1m]",
    "fable[1m]",
    "opusplan[1m]",
];
const ID_DOMAIN: &[u8] = b"sce.claude_code.observation.v1";

pub(super) struct Scope<'a> {
    pub(super) session_id: &'a str,
    pub(super) binding: &'a Binding,
}

impl Scope<'_> {
    pub(super) fn record(
        &self,
        event_name: &str,
        time: SystemTime,
        observation_id: String,
        attributes: Vec<KeyValue>,
    ) -> LogRecord {
        let mut all = vec![
            text("session.id", self.session_id.to_string()),
            text("sce.repository.id", self.binding.repository.clone()),
            text("sce.observation.id", observation_id),
        ];
        all.extend(attributes);
        LogRecord {
            time_unix_nano: unix_nanos(time),
            event_name: event_name.to_string(),
            attributes: all,
            ..LogRecord::default()
        }
    }

    pub(super) fn observation_id(
        &self,
        event_name: &str,
        source: &str,
        anchor: &str,
        attributes: &[KeyValue],
    ) -> String {
        let mut hasher = Sha256::new();
        hasher.update(ID_DOMAIN);
        for part in [
            self.binding.workspace.as_bytes(),
            self.binding.user.as_bytes(),
            self.binding.repository.as_bytes(),
            self.session_id.as_bytes(),
            event_name.as_bytes(),
            source.as_bytes(),
            anchor.as_bytes(),
            &KeyValueList {
                values: attributes.to_vec(),
            }
            .encode_to_vec(),
        ] {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part);
        }
        let digest = hasher.finalize();
        let mut bytes = [0_u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        uuid::Builder::from_custom_bytes(bytes)
            .into_uuid()
            .to_string()
    }
}

pub(super) fn encoded_size(record: &LogRecord) -> usize {
    record.encoded_len() + RECORD_FRAMING_BYTES
}

pub(super) fn request_budget() -> usize {
    MAX_REQUEST_BYTES - REQUEST_ENVELOPE_BYTES
}

pub(super) fn text(key: &str, value: String) -> KeyValue {
    key_value(key, any_value::Value::StringValue(value))
}

pub(super) fn int(key: &str, value: u64) -> KeyValue {
    key_value(key, int_value(value))
}

pub(super) fn boolean(key: &str, value: bool) -> KeyValue {
    key_value(key, any_value::Value::BoolValue(value))
}

pub(super) fn list(key: &str, values: Vec<Vec<KeyValue>>) -> KeyValue {
    key_value(
        key,
        any_value::Value::ArrayValue(ArrayValue {
            values: values
                .into_iter()
                .map(|values| AnyValue {
                    value: Some(any_value::Value::KvlistValue(KeyValueList { values })),
                })
                .collect(),
        }),
    )
}

pub(super) fn int_value(value: u64) -> any_value::Value {
    any_value::Value::IntValue(i64::try_from(value).unwrap_or(i64::MAX))
}

pub(super) fn key_value(key: &str, value: any_value::Value) -> KeyValue {
    KeyValue {
        key: key.to_string(),
        value: Some(AnyValue { value: Some(value) }),
        ..KeyValue::default()
    }
}

pub(super) type FieldRule = fn(&str) -> Option<String>;

pub(super) fn uuid_field(value: &str) -> Option<String> {
    uuid::Uuid::try_parse(value)
        .ok()
        .map(|parsed| parsed.hyphenated().to_string())
}

pub(super) fn token_field(value: &str) -> Option<String> {
    restricted(value, TOKEN_MAX_LEN, |byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
    })
}

pub(super) fn name_field(value: &str) -> Option<String> {
    restricted(value, NAME_MAX_LEN, |byte| {
        byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'_' | b'-' | b'.' | b':' | b'@' | b'<' | b'>' | b'[' | b']'
            )
    })
}

pub(super) fn model_field(value: &str) -> Option<String> {
    let claude_id = |id: &str| {
        let (name, tag) = id.split_once(['@', ':']).unwrap_or((id, "0"));
        name.strip_prefix("claude-").is_some_and(|rest| {
            !rest.is_empty()
                && rest.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'-' | b'.')
                })
        }) && !tag.is_empty()
            && tag.bytes().all(|byte| byte.is_ascii_alphanumeric())
    };
    let id = value.strip_suffix("[1m]").unwrap_or(value);
    let id = id
        .strip_prefix("anthropic/")
        .or_else(|| {
            id.split_once("anthropic.").and_then(|(region, id)| {
                matches!(
                    region,
                    "" | "us." | "eu." | "apac." | "jp." | "au." | "us-gov." | "global."
                )
                .then_some(id)
            })
        })
        .unwrap_or(id);
    let valid = value.len() <= NAME_MAX_LEN && (MODEL_ALIASES.contains(&value) || claude_id(id));
    valid.then(|| value.to_string())
}

pub(super) fn version_field(value: &str) -> Option<String> {
    restricted(value, VERSION_MAX_LEN, |byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+')
    })
    .filter(|version| version.as_bytes()[0].is_ascii_digit())
}

fn restricted(value: &str, max_len: usize, allowed: impl Fn(u8) -> bool) -> Option<String> {
    (!value.is_empty() && value.len() <= max_len && value.bytes().all(allowed))
        .then(|| value.to_string())
}

pub(super) async fn export(
    client: &reqwest::Client,
    endpoint: &'static str,
    bearer: &ManagedBearerToken,
    records: Vec<LogRecord>,
) -> Result<(), ExportError> {
    let request = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![
                    text("service.name", SERVICE_NAME.to_string()),
                    text("service.version", env!("CARGO_PKG_VERSION").to_string()),
                ],
                ..Resource::default()
            }),
            scope_logs: vec![ScopeLogs {
                scope: Some(InstrumentationScope {
                    name: SCOPE_NAME.to_string(),
                    ..InstrumentationScope::default()
                }),
                log_records: records,
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }],
    };
    let authorization = bearer_authorization(bearer).map_err(ExportError::Authorization)?;
    let send = async {
        let response = client
            .post(endpoint)
            .header(AUTHORIZATION, authorization)
            .header(CONTENT_TYPE, PROTOBUF)
            .body(request.encode_to_vec())
            .send()
            .await
            .map_err(ExportError::Transport)?;
        let status = response.status();
        if !status.is_success() {
            return Err(ExportError::Status(status.as_u16()));
        }
        let body = response.bytes().await.map_err(ExportError::Transport)?;
        let rejected = ExportLogsServiceResponse::decode(body)
            .map_err(ExportError::InvalidResponse)?
            .partial_success
            .map_or(0, |partial| partial.rejected_log_records);
        if rejected > 0 {
            return Err(ExportError::PartiallyRejected(rejected));
        }
        Ok(())
    };
    tokio::time::timeout(EXPORT_BUDGET, send)
        .await
        .map_err(|_| ExportError::TimedOut)?
}

fn unix_nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok())
        .unwrap_or(0)
}
