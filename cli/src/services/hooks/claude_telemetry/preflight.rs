//! Bounded, read-only check for visible legacy SCE-managed native Claude
//! telemetry configuration.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use serde_json::Value;

pub const SETTINGS_MAX_BYTES: u64 = 256 * 1024;

const SCE_HEADERS_HELPER_MARKER: &str = "sce auth telemetry-headers";
const OTLP_ENDPOINT_KEYS: [&str; 4] = [
    "OTEL_EXPORTER_OTLP_ENDPOINT",
    "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
    "OTEL_EXPORTER_OTLP_METRICS_ENDPOINT",
    "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LegacySettingsStatus {
    Clean,
    VisibleHelper,
    VisibleCollectorEndpoint,
    PathUnavailable,
    Unreadable,
    Malformed,
    Oversized,
}

impl LegacySettingsStatus {
    pub const fn is_clean(self) -> bool {
        matches!(self, Self::Clean)
    }
}

pub struct LegacySettingsPaths<'a> {
    pub user: Option<&'a Path>,
    pub managed: &'a Path,
}

pub fn classify_legacy_settings(
    paths: &LegacySettingsPaths<'_>,
    collector_host: &str,
) -> LegacySettingsStatus {
    let Some(user) = paths.user else {
        return LegacySettingsStatus::PathUnavailable;
    };
    for path in [user, paths.managed] {
        let status = classify_file(path, collector_host);
        if !status.is_clean() {
            return status;
        }
    }
    LegacySettingsStatus::Clean
}

fn classify_file(path: &Path, collector_host: &str) -> LegacySettingsStatus {
    let bytes = match read_bounded(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return LegacySettingsStatus::Clean,
        Err(ReadFailure::Oversized) => return LegacySettingsStatus::Oversized,
        Err(ReadFailure::Io) => return LegacySettingsStatus::Unreadable,
    };
    let Ok(Value::Object(settings)) = serde_json::from_slice::<Value>(&bytes) else {
        return LegacySettingsStatus::Malformed;
    };
    if settings
        .get("otelHeadersHelper")
        .and_then(Value::as_str)
        .is_some_and(|helper| helper.contains(SCE_HEADERS_HELPER_MARKER))
    {
        return LegacySettingsStatus::VisibleHelper;
    }
    let targets_collector = settings
        .get("env")
        .and_then(Value::as_object)
        .is_some_and(|env| {
            OTLP_ENDPOINT_KEYS.iter().any(|key| {
                env.get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|endpoint| endpoint_host_matches(endpoint, collector_host))
            })
        });
    if targets_collector {
        LegacySettingsStatus::VisibleCollectorEndpoint
    } else {
        LegacySettingsStatus::Clean
    }
}

fn endpoint_host_matches(endpoint: &str, collector_host: &str) -> bool {
    reqwest::Url::parse(endpoint.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| host == collector_host.to_ascii_lowercase())
}

enum ReadFailure {
    Oversized,
    Io,
}

fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, ReadFailure> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(ReadFailure::Io),
    };
    let mut bytes = Vec::new();
    file.take(SETTINGS_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadFailure::Io)?;
    if bytes.len() as u64 > SETTINGS_MAX_BYTES {
        return Err(ReadFailure::Oversized);
    }
    Ok(Some(bytes))
}
