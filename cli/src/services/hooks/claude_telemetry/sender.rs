//! Bearer-authenticated OTLP sender for prebuilt requests.

use std::fmt;
use std::time::Duration;

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::trace::v1::ExportTraceServiceRequest;
use prost::Message;
use reqwest::header::{HeaderValue, AUTHORIZATION, CONTENT_TYPE};

use crate::services::managed_telemetry::{
    ManagedBearerToken, MANAGED_OTLP_METRICS_ENDPOINT, MANAGED_OTLP_TRACES_ENDPOINT,
};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
pub const TOTAL_BUDGET: Duration = Duration::from_secs(3);
pub const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;

const PROTOBUF_CONTENT_TYPE: &str = "application/x-protobuf";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExportEndpoints {
    pub traces: String,
    pub metrics: String,
}

impl ExportEndpoints {
    pub fn managed() -> Self {
        Self {
            traces: MANAGED_OTLP_TRACES_ENDPOINT.to_string(),
            metrics: MANAGED_OTLP_METRICS_ENDPOINT.to_string(),
        }
    }

    pub fn at_base(base: &str) -> Self {
        let base = base.trim_end_matches('/');
        Self {
            traces: format!("{base}/v1/traces"),
            metrics: format!("{base}/v1/metrics"),
        }
    }

    pub fn host(&self) -> Option<String> {
        reqwest::Url::parse(&self.traces)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
    }
}

#[derive(Debug)]
pub enum SendError {
    Encode,
    TooLarge { bytes: usize },
    InvalidBearer,
    Client(reqwest::Error),
    Transport(reqwest::Error),
    Rejected { status: u16 },
    BudgetExceeded,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode => write!(f, "OTLP request could not be encoded"),
            Self::TooLarge { bytes } => {
                write!(f, "OTLP request of {bytes} bytes exceeds the budget")
            }
            Self::InvalidBearer => write!(f, "bearer token is not a valid header value"),
            Self::Client(error) => write!(f, "HTTP client could not be built: {error}"),
            Self::Transport(error) => write!(f, "OTLP export failed: {error}"),
            Self::Rejected { status } => {
                write!(f, "collector rejected the export with status {status}")
            }
            Self::BudgetExceeded => write!(f, "export exceeded its total time budget"),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Client(error) | Self::Transport(error) => Some(error),
            _ => None,
        }
    }
}

pub fn pinned_client() -> Result<reqwest::Client, SendError> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(SendError::Client)
}

pub struct OtlpSender {
    client: reqwest::Client,
    endpoints: ExportEndpoints,
    authorization: HeaderValue,
}

impl OtlpSender {
    pub fn new(
        client: reqwest::Client,
        endpoints: ExportEndpoints,
        bearer: &ManagedBearerToken,
    ) -> Result<Self, SendError> {
        let mut authorization = HeaderValue::from_str(&bearer.authorization_header_value())
            .map_err(|_| SendError::InvalidBearer)?;
        authorization.set_sensitive(true);
        Ok(Self {
            client,
            endpoints,
            authorization,
        })
    }

    pub async fn send(
        &self,
        traces: Option<&ExportTraceServiceRequest>,
        metrics: Option<&ExportMetricsServiceRequest>,
    ) -> Result<(), SendError> {
        let mut payloads = Vec::new();
        if let Some(request) = traces {
            payloads.push((&self.endpoints.traces, encode_bounded(request)?));
        }
        if let Some(request) = metrics {
            payloads.push((&self.endpoints.metrics, encode_bounded(request)?));
        }
        tokio::time::timeout(TOTAL_BUDGET, async {
            let mut first_error = None;
            for (endpoint, body) in payloads {
                if let Err(error) = self.post(endpoint, body).await {
                    first_error.get_or_insert(error);
                }
            }
            first_error.map_or(Ok(()), Err)
        })
        .await
        .map_err(|_| SendError::BudgetExceeded)?
    }

    async fn post(&self, endpoint: &str, body: Vec<u8>) -> Result<(), SendError> {
        let response = self
            .client
            .post(endpoint)
            .header(AUTHORIZATION, self.authorization.clone())
            .header(CONTENT_TYPE, PROTOBUF_CONTENT_TYPE)
            .body(body)
            .send()
            .await
            .map_err(SendError::Transport)?;
        let status = response.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(SendError::Rejected {
                status: status.as_u16(),
            })
        }
    }
}

fn encode_bounded<M: Message>(message: &M) -> Result<Vec<u8>, SendError> {
    let bytes = message.encoded_len();
    if bytes > MAX_REQUEST_BYTES {
        return Err(SendError::TooLarge { bytes });
    }
    let mut buffer = Vec::with_capacity(bytes);
    message.encode(&mut buffer).map_err(|_| SendError::Encode)?;
    Ok(buffer)
}
